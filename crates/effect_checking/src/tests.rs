use name_resolution::{ProgramFile, resolve_names};
use source_files::SourceFile;
use type_checking::check_types;

use crate::check_effects;

/// Сообщения проверки эффектов: `error: ... (help: ...)`. Текст обязан быть без ошибок
/// разбора, имён и типов, чтобы тест проверял именно эффекты.
fn effect_messages(files: &[(&str, &str)]) -> Vec<String> {
    let source_files: Vec<SourceFile> = files
        .iter()
        .map(|(name, text)| SourceFile::new(*name, *text))
        .collect();
    let parsed: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    for parsed_file in &parsed {
        assert!(
            parsed_file.diagnostics.is_empty(),
            "{:?}",
            parsed_file.diagnostics
        );
    }
    let program_files: Vec<ProgramFile> = source_files
        .iter()
        .zip(&parsed)
        .map(|(source_file, parsed_file)| ProgramFile {
            source_file,
            tree: &parsed_file.tree,
        })
        .collect();
    let program = resolve_names(&program_files);
    let typed = check_types(&program_files, &program);
    for diagnostic in program
        .diagnostics
        .iter()
        .chain(&typed.diagnostics)
        .flatten()
    {
        assert!(
            diagnostic.severity != diagnostics::Severity::Error,
            "the test text has errors before effects: {diagnostic:?}"
        );
    }

    check_effects(&program_files, &program, &typed)
        .into_iter()
        .flatten()
        .map(|diagnostic| match &diagnostic.help {
            Some(help) => format!("error: {} (help: {help})", diagnostic.message),
            None => format!("error: {}", diagnostic.message),
        })
        .collect()
}

fn lines(items: &[&str]) -> String {
    items.join("\n") + "\n"
}

/// Один файл модуля `game`.
fn messages_of(body: &[&str]) -> Vec<String> {
    let text = format!("module game\n\n{}", lines(body));
    effect_messages(&[("main.flick", &text)])
}

/// Сообщения без подсказок.
fn short(messages: Vec<String>) -> Vec<String> {
    messages
        .into_iter()
        .map(|message| {
            message
                .split(" (help: ")
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

const EXAMPLE_PROGRAM: [(&str, &str); 3] = [
    (
        "engine/math.flick",
        include_str!("../../../examples/program/engine/math.flick"),
    ),
    (
        "game/input.flick",
        include_str!("../../../examples/program/game/input.flick"),
    ),
    (
        "game/simulation.flick",
        include_str!("../../../examples/program/game/simulation.flick"),
    ),
];

#[test]
fn example_program_respects_its_effects() {
    assert_eq!(effect_messages(&EXAMPLE_PROGRAM), Vec::<String>::new());
}

#[test]
fn realtime_code_calls_only_realtime_code() {
    assert_eq!(
        messages_of(&[
            "function int32 Slow()",
            "{",
            "    return 1",
            "}",
            "realtime function int32 Fast()",
            "{",
            "    return 2",
            "}",
            "realtime function int32 Frame(int32 value)",
            "{",
            "    let wide = int64.From(value)",
            "    return Fast() + Slow() + value.AddWrapping(1)",
            "}",
        ]),
        vec![
            "error: `Frame` is `realtime`, but it calls `Slow`, which is not \
             (help: mark `Slow` as `realtime` if it always finishes in bounded time)"
        ]
    );
}

#[test]
fn realtime_loops_are_bounded() {
    assert_eq!(
        short(messages_of(&[
            "realtime function void Frame(Array<int32> values, boolean running)",
            "{",
            "    for (let value in values)",
            "    {",
            "    }",
            "    while (running) maximum_iterations 100",
            "    {",
            "    }",
            "    while (running)",
            "    {",
            "    }",
            "    loop",
            "    {",
            "        break",
            "    }",
            "}",
            "interrupt_handler function void OnTimer(InterruptFrame frame)",
            "{",
            "    while (frame.flags > 0)",
            "    {",
            "    }",
            "}",
        ])),
        vec![
            "error: `while` in `realtime` code needs `maximum_iterations`",
            "error: an endless `loop` is not allowed in `realtime` code",
            "error: `while` in `interrupt_handler` code needs `maximum_iterations`",
        ]
    );
}

#[test]
fn realtime_code_cannot_recurse() {
    assert_eq!(
        short(messages_of(&[
            "realtime function int32 Countdown(int32 value)",
            "{",
            "    if (value == 0)",
            "    {",
            "        return 0",
            "    }",
            "    return Countdown(value - 1)",
            "}",
            "realtime function int32 Ping(int32 value)",
            "{",
            "    return Pong(value)",
            "}",
            "realtime function int32 Pong(int32 value)",
            "{",
            "    return Ping(value)",
            "}",
            "function int32 Ordinary(int32 value)",
            "{",
            "    return Ordinary(value)",
            "}",
        ])),
        vec![
            "error: `Countdown` is `realtime` and calls itself",
            "error: `realtime` functions `Ping`, `Pong` call each other in a cycle",
        ]
    );
}

#[test]
fn waiting_is_visible_up_the_call_graph() {
    assert_eq!(
        messages_of(&[
            "may_block function void ReadDisk()",
            "{",
            "}",
            "may_block function void LoadLevel()",
            "{",
            "    ReadDisk()",
            "}",
            "function void Start()",
            "{",
            "    ReadDisk()",
            "}",
            "realtime function void Frame()",
            "{",
            "    ReadDisk()",
            "}",
        ]),
        vec![
            "error: `ReadDisk` may block, so `Start` must be marked `may_block` \
             (help: add `may_block` before `function`: waiting must be visible in the code)",
            "error: `realtime` code cannot call `ReadDisk`: it may block \
             (help: pass the work to non-realtime code through a queue)",
        ]
    );
}

#[test]
fn hardware_access_is_visible_and_permitted() {
    assert_eq!(
        short(messages_of(&[
            "touches_hardware function void Reset()",
            "{",
            "    hardware",
            "    {",
            "    }",
            "}",
            "function void Hidden()",
            "{",
            "    hardware",
            "    {",
            "    }",
            "}",
            "function void Caller()",
            "{",
            "    Reset()",
            "}",
        ])),
        vec![
            "error: module `game` uses `hardware` but has no `hardware_permissions`",
            "error: `Hidden` uses `hardware`, so it must be marked `touches_hardware`",
            "error: module `game` uses `hardware` but has no `hardware_permissions`",
            "error: `Reset` touches hardware, so `Caller` must be marked `touches_hardware`",
        ]
    );
}

#[test]
fn a_module_with_permissions_may_use_hardware() {
    assert_eq!(
        messages_of(&[
            "hardware_permissions",
            "{",
            "    map_device_registers",
            "}",
            "realtime touches_hardware function void Acknowledge()",
            "{",
            "    hardware",
            "    {",
            "    }",
            "}",
            "interrupt_handler touches_hardware function void OnDevice(InterruptFrame frame)",
            "{",
            "    Acknowledge()",
            "}",
        ]),
        Vec::<String>::new()
    );
}

#[test]
fn compile_time_code_and_constants_call_only_compile_time_functions() {
    assert_eq!(
        short(messages_of(&[
            "compile_time function int32 TableSize()",
            "{",
            "    return Double(8)",
            "}",
            "compile_time function int32 Square(int32 value)",
            "{",
            "    return value * value",
            "}",
            "function int32 Double(int32 value)",
            "{",
            "    return value * 2",
            "}",
            "constant int32 Good = Square(4)",
            "constant int32 Bad = Double(4)",
            "constant int64 Converted = int64.From(Good)",
        ])),
        vec![
            "error: `compile_time` function `TableSize` can only call `compile_time` functions; `Double` is not one",
            "error: constant `Bad` can only call `compile_time` functions; `Double` is not one",
        ]
    );
}

#[test]
fn some_effects_cannot_be_combined() {
    assert_eq!(
        messages_of(&[
            "realtime may_block function void Wait()",
            "{",
            "}",
            "compile_time touches_hardware function void Probe()",
            "{",
            "}",
        ]),
        vec![
            "error: a function cannot be both `realtime` and `may_block` \
             (help: `realtime` code must never wait)",
            "error: a function cannot be both `compile_time` and `touches_hardware` \
             (help: the compiler has no access to the hardware of the target machine)",
        ]
    );
}

#[test]
fn methods_have_effects_too() {
    assert_eq!(
        short(messages_of(&[
            "struct Counter",
            "{",
            "    int32 value",
            "}",
            "extend Counter",
            "{",
            "    function int32 Slow(this)",
            "    {",
            "        return this.value",
            "    }",
            "    realtime function int32 Fast(this)",
            "    {",
            "        return this.Slow()",
            "    }",
            "}",
        ])),
        vec!["error: `Counter.Fast` is `realtime`, but it calls `Counter.Slow`, which is not"]
    );
}

#[test]
fn printing_may_block() {
    assert_eq!(
        short(messages_of(&[
            "may_block function void Report(int32 score)",
            "{",
            "    Console.PrintLine(score)",
            "}",
            "",
            "function void Quiet(int32 score)",
            "{",
            "    Console.PrintLine(score)",
            "}",
            "",
            "realtime function void Frame(int32 score)",
            "{",
            "    Console.Print(score)",
            "}",
        ])),
        vec![
            "error: `Console.PrintLine` may block, so `Quiet` must be marked `may_block`",
            "error: `realtime` code cannot call `Console.Print`: it may block",
        ]
    );
}

#[test]
fn files_and_sleeping_may_block() {
    assert_eq!(
        short(messages_of(&[
            "function boolean Check(Text path)",
            "{",
            "    return File.Exists(path)",
            "}",
            "",
            "realtime function void Frame()",
            "{",
            "    Clock.Sleep(10)",
            "}",
            "",
            "realtime function uint64 Now()",
            "{",
            "    return Clock.Nanoseconds()",
            "}",
        ])),
        vec![
            "error: `File.Exists` may block, so `Check` must be marked `may_block`",
            "error: `realtime` code cannot call `Clock.Sleep`: it may block",
        ]
    );
}

#[test]
fn contract_methods_bound_their_implementations() {
    assert_eq!(
        short(messages_of(&[
            "contract Sound",
            "{",
            "    realtime function float32 Sample(this)",
            "}",
            "",
            "struct Tone",
            "{",
            "    float32 level",
            "}",
            "",
            "struct Recording",
            "{",
            "    float32 level",
            "}",
            "",
            "extend Tone fulfills Sound",
            "{",
            "    realtime function float32 Sample(this)",
            "    {",
            "        return this.level",
            "    }",
            "}",
            "",
            "extend Recording fulfills Sound",
            "{",
            "    may_block function float32 Sample(this)",
            "    {",
            "        return this.level",
            "    }",
            "}",
            "",
            "realtime function float32 Mix<Sound T>(T first, T second)",
            "{",
            "    return first.Sample() + second.Sample()",
            "}",
        ])),
        vec![
            "error: `Recording.Sample` fulfills `Sound.Sample`, which is `realtime`, so it must be `realtime` too",
            "error: `Recording.Sample` fulfills `Sound.Sample`, which is not `may_block`, so it must not block",
        ]
    );
}

#[test]
fn manual_memory_order_needs_a_permission() {
    assert_eq!(
        short(messages_of(&[
            "realtime function uint64 Peek(Atomic<uint64> counter)",
            "{",
            "    counter.StoreRelease(5)",
            "    return counter.LoadRelaxed() + counter.Load()",
            "}",
        ])),
        vec![
            "error: `StoreRelease` sets the memory order by hand, but module `game` does not list `concurrency_primitives`",
            "error: `LoadRelaxed` sets the memory order by hand, but module `game` does not list `concurrency_primitives`",
        ]
    );
    assert_eq!(
        messages_of(&[
            "hardware_permissions",
            "{",
            "    concurrency_primitives",
            "}",
            "",
            "realtime function uint64 Peek(Atomic<uint64> counter)",
            "{",
            "    counter.StoreRelease(5)",
            "    return counter.LoadAcquire()",
            "}",
        ]),
        Vec::<String>::new()
    );
}

#[test]
fn calls_of_function_values_follow_their_type() {
    assert_eq!(
        short(messages_of(&[
            "realtime function int32 Apply(realtime function int32(int32) step, int32 value)",
            "{",
            "    return step(value)",
            "}",
            "realtime function int32 Again(int32 value)",
            "{",
            "    realtime function int32(int32) self = Again",
            "    return Apply(self, value)",
            "}",
            "realtime function void CallsBlocking(may_block function void(int32) wait)",
            "{",
            "    wait(1)",
            "}",
            "function void Plain(touches_hardware function void() poke)",
            "{",
            "    poke()",
            "}",
        ])),
        vec![
            "error: `realtime` functions `Again`, `Apply` call each other in a cycle",
            "error: `realtime` code cannot call `wait`: it may block",
            "error: `poke` touches hardware, so `Plain` must be marked `touches_hardware`",
        ]
    );
}

#[test]
fn realtime_loops_over_cursors_are_bounded() {
    assert_eq!(
        short(messages_of(&[
            "struct Countdown",
            "{",
            "    int32 left",
            "}",
            "extend Countdown",
            "{",
            "    realtime function Option<int32> Next(exclusive this)",
            "    {",
            "        if (this.left == 0)",
            "        {",
            "            return Option.None",
            "        }",
            "        this.left = this.left - 1",
            "        return Option.Some(this.left)",
            "    }",
            "}",
            "realtime function int32 Sum(Countdown countdown)",
            "{",
            "    mutable int32 total = 0",
            "    for (let value in countdown)",
            "    {",
            "        total = total + value",
            "    }",
            "    for (let value in countdown) maximum_iterations 10",
            "    {",
            "        total = total + value",
            "    }",
            "    return total",
            "}",
        ])),
        vec!["error: a loop over a cursor in `realtime` code needs `maximum_iterations`"]
    );
}

#[test]
fn hardware_operations_need_their_permissions() {
    let text = lines(&[
        "module drivers.disk",
        "",
        "hardware_permissions",
        "{",
        "    port_io",
        "}",
        "",
        "registers Controller",
        "{",
        "    uint32 status at 0x0",
        "}",
        "",
        "touches_hardware function Result<index, MemoryError> Start(uint64 address)",
        "{",
        "    hardware",
        "    {",
        "        let controller = Controller.At(address)",
        "        let buffer = try RegionDma.Allocate(4096)",
        "        let size = buffer.ByteCount()",
        "        buffer.Release()",
        "        return ok(size)",
        "    }",
        "}",
    ]);
    assert_eq!(
        short(effect_messages(&[("disk.flick", &text)])),
        vec![
            "error: using device registers needs the permission `map_device_registers`, but module `drivers.disk` does not list it",
            "error: using device memory needs the permission `dma_memory`, but module `drivers.disk` does not list it",
            "error: using device memory needs the permission `dma_memory`, but module `drivers.disk` does not list it",
            "error: using device memory needs the permission `dma_memory`, but module `drivers.disk` does not list it",
        ]
    );
}

#[test]
fn only_the_processor_and_tests_call_interrupt_handlers() {
    assert_eq!(
        short(messages_of(&[
            "interrupt_handler function void OnTimer(InterruptFrame frame)",
            "{",
            "}",
            "function void Wrong(InterruptFrame frame)",
            "{",
            "    OnTimer(frame)",
            "}",
            "test TimerTicks",
            "{",
            "    OnTimer(InterruptFrame{instructionPointer: 0, codeSegment: 8, flags: 2, stackPointer: 0, stackSegment: 16})",
            "}",
        ])),
        vec!["error: `OnTimer` is an interrupt handler: only the processor calls it"]
    );
}

#[test]
fn interrupt_entries_need_a_permission_and_cannot_be_called() {
    let text = lines(&[
        "module kernel.interrupts",
        "",
        "hardware_permissions",
        "{",
        "    port_io",
        "}",
        "",
        "interrupt_handler touches_hardware function void OnTimer(InterruptFrame frame)",
        "{",
        "}",
        "",
        "touches_hardware function uint64 TimerEntry()",
        "{",
        "    mutable uint64 address = 0",
        "    hardware",
        "    {",
        "        address = Processor.InterruptEntryAddress(OnTimer)",
        "    }",
        "    return address",
        "}",
        "",
        "test TimerValue",
        "{",
        "    let handler = OnTimer",
        "    handler(InterruptFrame{instructionPointer: 0, codeSegment: 8, flags: 2, stackPointer: 0, stackSegment: 16})",
        "}",
    ]);
    assert_eq!(
        short(effect_messages(&[("interrupts.flick", &text)])),
        vec![
            "error: using the entry address of an interrupt handler needs the permission `cpu_special_registers`, but module `kernel.interrupts` does not list it",
            "error: `handler` is the processor's entry of an interrupt handler and cannot be called",
        ]
    );
}

#[test]
fn assembly_needs_its_permission() {
    let text = lines(&[
        "module kernel.cpu",
        "",
        "hardware_permissions",
        "{",
        "    port_io",
        "}",
        "",
        "touches_hardware function void Halt()",
        "{",
        "    hardware",
        "    {",
        "        assembly",
        "        {",
        "            \"hlt\"",
        "        }",
        "    }",
        "}",
    ]);
    assert_eq!(
        short(effect_messages(&[("cpu.flick", &text)])),
        vec![
            "error: using `assembly` needs the permission `inline_assembly`, but module `kernel.cpu` does not list it"
        ]
    );
}

#[test]
fn kernels_run_gpu_code_only() {
    assert_eq!(
        short(messages_of(&[
            "realtime function float32 Twice(float32 value)",
            "{",
            "    return value * 2.0",
            "}",
            "",
            "function float32 Slow(float32 value)",
            "{",
            "    return value",
            "}",
            "",
            "realtime function uint64 Wide(uint32 value)",
            "{",
            "    return uint64.From(value)",
            "}",
            "",
            "kernel(64) function void Good(GpuThread thread, exclusive GpuArray<float32> numbers, shared GpuArray<float32> weights)",
            "{",
            "    numbers[thread.index] = Twice(numbers[thread.index]) * weights[0]",
            "}",
            "",
            "kernel(64) function void Bad(GpuThread thread, exclusive GpuArray<float32> numbers)",
            "{",
            "    numbers[thread.index + 1] = Slow(1.0)",
            "    let wide = Wide(thread.index)",
            "}",
            "",
            "function void Caller(GpuThread thread, exclusive GpuArray<float32> numbers, GpuArray<float32> weights)",
            "{",
            "    Good(thread, numbers, weights)",
            "}",
        ])),
        vec![
            "error: `Wide` runs on the GPU (kernel `Bad` calls it), so it cannot use `uint64`",
            "error: kernel `Bad` writes into `numbers`, so each thread uses only its own element: `numbers[thread.index]`",
            "error: `Bad` is `realtime`, but it calls `Slow`, which is not",
            "error: kernel `Bad` runs on the GPU, so it cannot use `uint64`",
            "error: `Good` is a kernel: it runs on the GPU, so it is started, not called",
        ]
    );
}

#[test]
fn shaders_run_gpu_code_only() {
    assert_eq!(
        short(messages_of(&[
            "struct Pixel",
            "{",
            "    vector4_float32 position",
            "}",
            "",
            "function float32 Slow(float32 value)",
            "{",
            "    return value",
            "}",
            "",
            "fragment function vector4_float32 Shade(Pixel pixel, float32 brightness)",
            "{",
            "    let level = Slow(brightness)",
            "    let wide = uint64.From(1)",
            "    return pixel.position",
            "}",
            "",
            "realtime function vector4_float32 Caller(Pixel pixel)",
            "{",
            "    return Shade(pixel, 1.0)",
            "}",
        ])),
        vec![
            "error: `Shade` is `realtime`, but it calls `Slow`, which is not",
            "error: shader `Shade` runs on the GPU, so it cannot use `uint64`",
            "error: `Shade` is a fragment shader: the GPU runs it while drawing, so it is not called",
        ]
    );
}

#[test]
fn gpu_atomic_arrays_stay_in_the_kernel() {
    assert_eq!(
        short(messages_of(&[
            "realtime function void Helper(GpuArrayAtomic<uint32> counts)",
            "{",
            "}",
            "",
            "kernel(64) function void Count(GpuThread thread, shared GpuArrayAtomic<uint32> counts)",
            "{",
            "    counts.AddWrapping(0, 1)",
            "    let total = counts.Count()",
            "    Helper(counts)",
            "}",
        ])),
        vec![
            "error: `Helper` runs on the GPU (kernel `Count` calls it), so it cannot take a `GpuArrayAtomic`",
            "error: kernel `Count` uses `counts` only through its atomic operations: `counts.AddWrapping(i, 1)`",
        ]
    );
}

#[test]
fn group_values_stay_in_the_kernel() {
    assert_eq!(
        short(messages_of(&[
            "realtime function float32 First(GroupValues<float32> values)",
            "{",
            "    return values[0]",
            "}",
            "",
            "kernel(64) function void Share(GpuThread thread, exclusive GpuArray<float32> sums)",
            "{",
            "    let all = thread.ShareWithGroup(sums[thread.index])",
            "    let count = all.Count()",
            "    let copy = all",
            "    sums[thread.index] = all[count - 1] + First(all)",
            "}",
        ])),
        vec![
            "error: `First` cannot take `GroupValues`: they exist only in the kernel that shared them",
            "error: kernel `Share` reads `all` only by thread: `all[i]` or `all.Count()`",
            "error: kernel `Share` reads `all` only by thread: `all[i]` or `all.Count()`",
        ]
    );
}

#[test]
fn group_results_are_written_by_one_thread() {
    assert_eq!(
        short(messages_of(&[
            "kernel(64) function void Totals(GpuThread thread, exclusive GpuArray<uint32> sums, exclusive GpuArray<uint32> mixed)",
            "{",
            "    if (thread.localIndex == 0)",
            "    {",
            "        sums[thread.groupIndex] = 1",
            "        mixed[thread.groupIndex] = 2",
            "    }",
            "    else",
            "    {",
            "        sums[thread.groupIndex] = 3",
            "    }",
            "    mixed[thread.index] = 4",
            "    if (thread.localIndex == 1)",
            "    {",
            "        sums[thread.groupIndex] = 5",
            "    }",
            "}",
        ])),
        vec![
            "error: kernel `Totals` writes into `sums`, so each thread uses only its own element: `sums[thread.index]`",
            "error: kernel `Totals` writes `mixed` both by thread (`[thread.index]`) and by group (`[thread.groupIndex]`)",
            "error: kernel `Totals` writes into `sums`, so each thread uses only its own element: `sums[thread.index]`",
        ]
    );
}

#[test]
fn textures_follow_the_own_point_rule() {
    assert_eq!(
        short(messages_of(&[
            "struct Painted",
            "{",
            "    vector4_float32 position",
            "    vector2_float32 surface",
            "}",
            "",
            "realtime function vector4_float32 Helper(GpuTexture image)",
            "{",
            "    return image.Read(0, 0)",
            "}",
            "",
            "kernel(8, 8) function void Good(GpuThread thread, shared GpuTexture source, exclusive GpuTexture target)",
            "{",
            "    let size = vector2_float32{x: float32.FromNearest(source.Width()), y: 1.0}",
            "    let mixed = source.Sample(size) + source.Read(0, thread.y) + target.Read(thread.x, thread.y)",
            "    target.Write(thread.x, thread.y, mixed)",
            "}",
            "",
            "kernel(8, 8) function void Bad(GpuThread thread, exclusive GpuTexture target)",
            "{",
            "    target.Write(thread.y, thread.x, target.Read(0, 0))",
            "    let smooth = target.Sample(vector2_float32{x: 0.5, y: 0.5})",
            "    let other = Helper(target)",
            "}",
            "",
            "fragment function vector4_float32 Shade(Painted pixel, shared GpuTexture albedo)",
            "{",
            "    return albedo.Sample(pixel.surface) * albedo.Read(0, 0)",
            "}",
            "",
            "realtime function vector4_float32 Pick(GpuArray<vector4_float32> colors)",
            "{",
            "    return vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 1.0}",
            "}",
            "",
            "fragment function vector4_float32 Palette(Painted pixel, shared GpuArray<vector4_float32> colors)",
            "{",
            "    return colors[colors.Count() - 1] + Pick(colors)",
            "}",
        ])),
        vec![
            "error: `Helper` runs on the GPU (kernel `Bad` calls it), so it cannot take a `GpuTexture`",
            "error: kernel `Bad` writes into `target`, so each thread uses only its own point: `target.Write(thread.x, thread.y, color)`",
            "error: kernel `Bad` writes into `target`, so each thread uses only its own point: `target.Read(thread.x, thread.y)`",
            "error: kernel `Bad` writes into `target`, so it cannot `Sample` it: other threads change the points it would read",
            "error: kernel `Bad` uses `target` only through its methods: `target.Read(x, y)`, `target.Sample(point)`",
            "error: `Pick` runs on the GPU (shader `Palette` calls it), so it cannot take a `GpuArray`",
            "error: shader `Palette` uses `colors` only by its elements: `colors[i]`",
        ]
    );
}

#[test]
fn lambda_effects_must_fit_the_parameter() {
    // Ожидание в лямбде для realtime-параметра — ошибка, даже если вызывающий может ждать.
    assert_eq!(
        short(messages_of(&[
            "realtime function int32 Apply(int32 x, realtime function int32(int32) f)",
            "{",
            "    return f(x)",
            "}",
            "may_block function int32 Caller()",
            "{",
            "    return Apply(5, (a) => {",
            "        Console.PrintLine(a)",
            "        return a",
            "    })",
            "}",
        ])),
        vec![
            "error: a lambda for a `realtime` parameter cannot call `Console.PrintLine`: it may block",
        ]
    );
}

#[test]
fn lambda_for_realtime_parameter_needs_bounded_loops() {
    // Вызывающий не realtime, но параметр обещает ограниченное время: предел обязателен.
    assert_eq!(
        short(messages_of(&[
            "realtime function int32 Apply(int32 x, realtime function int32(int32) f)",
            "{",
            "    return f(x)",
            "}",
            "function int32 Caller()",
            "{",
            "    return Apply(5, (a) => {",
            "        var total = a",
            "        while (total > 0)",
            "        {",
            "            total -= 1",
            "        }",
            "        return total",
            "    })",
            "}",
        ])),
        vec!["error: `while` in `realtime` code needs `maximum_iterations`"]
    );
}

#[test]
fn blocking_lambda_lifts_may_block_to_the_caller() {
    // Лямбда ждёт внутри вызова: ожидание видно и у вызывающего (подъём эффекта).
    let messages = short(messages_of(&[
        "may_block function int32 Apply(int32 x, may_block function int32(int32) f)",
        "{",
        "    return f(x)",
        "}",
        "function int32 Caller()",
        "{",
        "    return Apply(5, (a) => {",
        "        Console.PrintLine(a)",
        "        return a",
        "    })",
        "}",
    ]));
    assert!(
        messages.iter().any(|message| message
            .contains("`Console.PrintLine` may block, so `Caller` must be marked `may_block`")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message
                .contains("`Apply` may block, so `Caller` must be marked `may_block`")),
        "{messages:?}"
    );
}

#[test]
fn realtime_lambda_for_realtime_parameter_passes() {
    assert_eq!(
        messages_of(&[
            "realtime function int32 Apply(int32 x, realtime function int32(int32) f)",
            "{",
            "    return f(x)",
            "}",
            "realtime function int32 Caller()",
            "{",
            "    let limit = 7",
            "    return Apply(5, (a) => a + limit)",
            "}",
        ]),
        Vec::<String>::new()
    );
}
