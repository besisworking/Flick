//! Проверка памяти на маленьких программах.

use name_resolution::{ProgramFile, resolve_names};
use source_files::SourceFile;
use type_checking::check_types;

use crate::check_memory;

/// Сообщения проверки памяти для одного файла модуля `game` (строки с 3-й).
fn messages(lines: &[&str]) -> Vec<String> {
    let text = format!("module game\n\n{}\n", lines.join("\n"));
    let source_file = SourceFile::new("main.flick", text);
    let parsed = parser::parse(&source_file);
    assert!(
        parsed.diagnostics.is_empty(),
        "syntax errors: {:?}",
        parsed.diagnostics
    );
    let files = [ProgramFile {
        source_file: &source_file,
        tree: &parsed.tree,
    }];
    let program = resolve_names(&files);
    let typed = check_types(&files, &program);
    let errors: Vec<String> = program
        .diagnostics
        .iter()
        .chain(&typed.diagnostics)
        .flatten()
        .filter(|diagnostic| diagnostic.severity == diagnostics::Severity::Error)
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    assert!(errors.is_empty(), "the test program has errors: {errors:?}");
    check_memory(&files, &program, &typed)
        .into_iter()
        .flatten()
        .map(|diagnostic| {
            let line = source_file.locate(diagnostic.span.start).line;
            format!("{line}: {}", diagnostic.message)
        })
        .collect()
}

const PARTICLE: &str = "struct Holder\n{\n    Array<uint32> values\n}\n";

#[test]
fn correct_programs_pass() {
    assert_eq!(
        messages(&[
            PARTICLE,
            "function Result<uint32, MemoryError> Run(shared Region level)",
            "{",
            "    uint32 zero = 0",
            "    let longLived = try level.NewArray(4, zero)",
            "    region frame capacity 4096",
            "    {",
            "        var scratch = try frame.NewArray(8, zero)",
            "        let holder = Holder{values: longLived}",
            "        scratch[0] = holder.values[1]",
            "        Fill(scratch, longLived)",
            "        return ok(scratch[0])",
            "    }",
            "}",
            "",
            "function void Fill(exclusive Array<uint32> target, shared Array<uint32> source)",
            "{",
            "    target[0] = source[0]",
            "}",
            "",
            "function Result<Array<uint32>, MemoryError> Make(shared Region level)",
            "{",
            "    uint32 one = 1",
            "    return level.NewArray(2, one)",
            "}",
        ]),
        Vec::<String>::new()
    );
}

#[test]
fn region_data_cannot_escape() {
    assert_eq!(
        messages(&[
            PARTICLE,
            "function Result<uint32, MemoryError> Escapes(shared Region level, exclusive Holder holder)",
            "{",
            "    uint32 zero = 0",
            "    var outer = try level.NewArray(1, zero)",
            "    region frame capacity 4096",
            "    {",
            "        let inner = try frame.NewArray(1, zero)",
            "        outer = inner",
            "        holder.values = inner",
            "        let wrapped = Holder{values: inner}",
            "        region nested capacity 64",
            "        {",
            "            let deeper = try nested.NewArray(1, zero)",
            "            let keeps = try frame.NewArray(1, Holder{values: deeper})",
            "        }",
            "        return ok(inner[0])",
            "    }",
            "}",
            "",
            "function Result<Array<uint32>, MemoryError> Leaks()",
            "{",
            "    uint32 zero = 0",
            "    region frame capacity 64",
            "    {",
            "        let values = try frame.NewArray(1, zero)",
            "        return ok(values)",
            "    }",
            "}",
        ]),
        vec![
            "15: data of region `frame` cannot be stored in `outer`: `outer` lives longer than the region",
            "16: data of region `frame` cannot be stored in data of `holder`: it would outlive its region",
            "21: data of region `nested` cannot be stored in data of region `frame`: it would outlive its region",
            "33: data of region `frame` cannot be returned: the region ends with its block",
        ]
    );
}

#[test]
fn numbers_passed_as_copies_are_not_second_names() {
    assert_eq!(
        messages(&[
            "struct Counter",
            "{",
            "    Array<uint32> values",
            "    index position",
            "    boolean isDone",
            "}",
            "",
            "extend Counter",
            "{",
            "    function void Move(exclusive this, index to, boolean done)",
            "    {",
            "        this.position = to",
            "        this.isDone = done",
            "    }",
            "",
            "    function void Keep(exclusive this, shared Array<uint32> values)",
            "    {",
            "        this.values[0] = values[0]",
            "    }",
            "}",
            "",
            "function void Use(exclusive Counter counter)",
            "{",
            "    counter.Move(counter.position + 1, counter.isDone)",
            "    counter.Keep(counter.values)",
            "}",
        ]),
        vec![
            "27: `counter` is passed as `exclusive` and also as another argument of the same call"
        ]
    );
}

#[test]
fn texts_passed_as_copies_are_not_second_names() {
    // Байты текста не меняются никогда: текст из `this` рядом с `exclusive this` — не
    // второе имя изменяемых данных. Массив из `this` — по-прежнему второе.
    assert_eq!(
        messages(&[
            "struct Writer",
            "{",
            "    Text source",
            "    Array<uint8> output",
            "    index count",
            "}",
            "",
            "extend Writer",
            "{",
            "    function Text Name(this)",
            "    {",
            "        return this.source.Part(0, 1)",
            "    }",
            "",
            "    function void Write(exclusive this, Text part)",
            "    {",
            "        this.count = this.count + part.byteCount",
            "    }",
            "",
            "    function void Copy(exclusive this, shared Array<uint8> bytes)",
            "    {",
            "        this.output[0] = bytes[0]",
            "    }",
            "",
            "    function void WriteName(exclusive this)",
            "    {",
            "        this.Write(this.Name())",
            "        let source = this.source",
            "        this.Write(source)",
            "        this.Copy(this.output)",
            "    }",
            "}",
        ]),
        vec!["32: `this` is passed as `exclusive` and also as another argument of the same call"]
    );
}

#[test]
fn one_changing_name_at_a_time() {
    assert_eq!(
        messages(&[
            PARTICLE,
            "function void Copy(exclusive Array<uint32> target, shared Array<uint32> source)",
            "{",
            "    target[0] = source[0]",
            "}",
            "",
            "function Result<void, MemoryError> Use(exclusive Holder holder)",
            "{",
            "    region frame capacity 4096",
            "    {",
            "        uint32 zero = 0",
            "        var first = try frame.NewArray(4, zero)",
            "        var second = try frame.NewArray(4, zero)",
            "        let alias = first",
            "        Copy(first, second)",
            "        Copy(first, first)",
            "        Copy(first, alias)",
            "        Copy(holder.values, holder.values)",
            "        for (exclusive uint32 value in first)",
            "        {",
            "            value = first[0]",
            "        }",
            "    }",
            "    return ok()",
            "}",
        ]),
        vec![
            "22: `first` is passed as `exclusive` and also as another argument of the same call",
            "23: `first` is passed as `exclusive` and also as another argument of the same call",
            "24: `holder` is passed as `exclusive` and also as another argument of the same call",
            "27: `first` cannot be used while `for (exclusive ...)` changes its elements",
        ]
    );
}

#[test]
fn regions_only_allocate() {
    assert_eq!(
        messages(&[
            "function void Run()",
            "{",
            "    region frame capacity 64",
            "    {",
            "        let copy = frame",
            "        Take(frame)",
            "    }",
            "}",
            "",
            "function void Take(shared Region memory)",
            "{",
            "}",
        ]),
        vec![
            "7: a region can only allocate or be passed to a `Region` parameter",
            "7: a region cannot be copied, stored or returned",
        ]
    );
}

#[test]
fn allocations_in_a_callers_region_are_separate_data() {
    assert_eq!(
        messages(&[
            "function void Copy(exclusive Array<uint32> target, shared Array<uint32> source)",
            "{",
            "    target[0] = source[0]",
            "}",
            "",
            "function Result<Array<uint32>, MemoryError> Build(shared Region frame)",
            "{",
            "    uint32 zero = 0",
            "    var first = try frame.NewArray(4, zero)",
            "    let second = try frame.NewArray(4, zero)",
            "    Copy(first, second)",
            "    Fill(first, frame)",
            "    return ok(first)",
            "}",
            "",
            "function void Fill(exclusive Array<uint32> values, shared Region frame)",
            "{",
            "}",
        ]),
        Vec::<String>::new()
    );
}

#[test]
fn parallel_tasks_must_not_share_changed_data() {
    let lines = [
        "struct World",
        "{",
        "    Array<float32> positions",
        "    Array<float32> sounds",
        "}",
        "",
        "task void Move(exclusive Array<float32> positions, shared Array<float32> sounds)",
        "{",
        "}",
        "",
        "task void Mix(exclusive Array<float32> sounds)",
        "{",
        "}",
        "",
        "task void Draw(shared Array<float32> positions)",
        "{",
        "}",
        "",
        "function void Frame(exclusive World world, exclusive Array<float32> other)",
        "{",
        "    parallel",
        "    {",
        "        Mix(other)",
        "        Draw(world.positions)",
        "    }",
        "    parallel",
        "    {",
        "        Move(world.positions, world.sounds)",
        "        Draw(world.positions)",
        "    }",
        "    parallel",
        "    {",
        "        Move(world.positions, other)",
        "        Mix(world.sounds)",
        "        Mix(world.sounds)",
        "    }",
        "}",
    ];
    assert_eq!(
        messages(&lines),
        vec![
            "30: `world` is changed by `Move` and also used by `Draw` in the same `parallel` block",
            "36: `world` is changed by `Mix` and also used by `Mix` in the same `parallel` block",
            "37: `world` is changed by `Mix` and also used by `Mix` in the same `parallel` block",
        ]
    );
}

#[test]
fn parallel_tasks_get_their_own_regions() {
    let lines = [
        "task void Fill(shared Region frame, exclusive int32 total)",
        "{",
        "}",
        "",
        "function void Frame()",
        "{",
        "    var first = 0",
        "    var second = 0",
        "    region frame capacity 1024",
        "    {",
        "        region other capacity 1024",
        "        {",
        "            parallel",
        "            {",
        "                Fill(frame, first)",
        "                Fill(other, second)",
        "            }",
        "            parallel",
        "            {",
        "                Fill(frame, first)",
        "                Fill(frame, second)",
        "            }",
        "        }",
        "    }",
        "}",
    ];
    assert_eq!(
        messages(&lines),
        vec!["22: the same region is passed to `Fill` and `Fill` in one `parallel` block"]
    );
}

#[test]
fn texts_built_in_a_region_stay_in_it() {
    assert_eq!(
        messages(&[
            "function Result<Text, MemoryError> Label(shared Region level, int32 score)",
            "{",
            "    let kept = try level.TextOf(score)",
            "    mutable Text outer = \"нет\"",
            "    region frame capacity 64",
            "    {",
            "        let digits = try frame.TextOf(score)",
            "        let line = try frame.Concatenate(\"Счёт: \", digits)",
            "        outer = line",
            "        return ok(line)",
            "    }",
            "}",
            "",
            "function Result<Text, MemoryError> Constant(shared Region level)",
            "{",
            "    let joined = try level.Concatenate(\"a\", \"b\")",
            "    return ok(joined)",
            "}",
        ]),
        vec![
            "11: data of region `frame` cannot be stored in `outer`: `outer` lives longer than the region",
            "12: data of region `frame` cannot be returned: the region ends with its block",
        ]
    );
}

#[test]
fn constant_tables_never_change() {
    assert_eq!(
        messages(&[
            "constant Array<int32> Primes = [2, 3, 5]",
            "",
            "function void Change(exclusive Array<int32> values)",
            "{",
            "}",
            "",
            "function Result<int32, MemoryError> Use(shared Region frame)",
            "{",
            "    var table = Primes",
            "    table[0] = 1",
            "    for (exclusive int32 value in table)",
            "    {",
            "    }",
            "    Change(table)",
            "    Change(table[0..2])",
            "    var copy = try frame.CopyOf(Primes)",
            "    copy[0] = 1",
            "    Change(copy[1..3])",
            "    let local = [1, 2]",
            "    return ok(Primes[0] + local[1])",
            "}",
            "",
            "function Array<int32> Keep()",
            "{",
            "    return Primes",
            "}",
        ]),
        vec![
            "12: this would change read-only data (a constant table or the bytes of a text)",
            "13: `for (exclusive ...)` would change read-only data (a constant table or the bytes of a text)",
            "16: an `exclusive` parameter may change read-only data (a constant table or the bytes of a text)",
            "17: an `exclusive` parameter may change read-only data (a constant table or the bytes of a text)",
        ]
    );
}

#[test]
fn text_bytes_are_read_only_and_live_as_long_as_the_text() {
    assert_eq!(
        messages(&[
            "function void Change(Text text)",
            "{",
            "    var bytes = text.Bytes()",
            "    bytes[0] = 65",
            "}",
            "",
            "function Array<uint8> Escape(Text kept)",
            "{",
            "    mutable Array<uint8> result = kept.Bytes()",
            "    region frame capacity 64",
            "    {",
            "        match (frame.Concatenate(\"a\", \"b\"))",
            "        {",
            "            Ok(text) => { result = text.Bytes() }",
            "            Error(_) => { result = \"\".Bytes() }",
            "        }",
            "        match (frame.TextFromBytes(kept.Bytes()))",
            "        {",
            "            Ok(text) => Console.PrintLine(text.byteCount)",
            "            Error(_) => Console.PrintLine(0)",
            "        }",
            "    }",
            "    return result",
            "}",
        ]),
        vec![
            "6: this would change read-only data (a constant table or the bytes of a text)",
            "16: data of region `frame` cannot be stored in `result`: `result` lives longer than the region",
            "25: data of region `frame` cannot be returned: the region ends with its block",
        ]
    );
}

#[test]
fn callers_keep_the_promises_of_their_callees() {
    assert_eq!(
        messages(&[
            "struct Box",
            "{",
            "    Array<uint32> values",
            "}",
            "",
            "function void Keep(exclusive Box box, Array<uint32> values)",
            "{",
            "    box.values = values",
            "}",
            "",
            "function void Forward(exclusive Box box, Array<uint32> values)",
            "{",
            "    Keep(box, values)",
            "}",
            "",
            "function Result<Array<T>, MemoryError> Fill<T>(shared Region frame, T value)",
            "{",
            "    return frame.NewArray(4, value)",
            "}",
            "",
            "function Result<void, MemoryError> Caller(exclusive Box box)",
            "{",
            "    uint32 zero = 0",
            "    let outer = box.values[0..1].count",
            "    region level capacity 1024",
            "    {",
            "        let kept = try level.NewArray(1, zero)",
            "        region frame capacity 64",
            "        {",
            "            let local = try frame.NewArray(1, zero)",
            "            Keep(box, local)",
            "            Forward(box, local)",
            "            Keep(box, box.values)",
            "            let inner = try Fill(frame, kept)",
            "            let leaking = try Fill(level, local)",
            "        }",
            "    }",
            "    return ok()",
            "}",
        ]),
        vec![
            "33: `Keep` stores data of region `frame` in data of `box`, which would outlive it",
            "34: `Forward` stores data of region `frame` in data of `box`, which would outlive it",
            "35: `box` is passed as `exclusive` and also as another argument of the same call",
            "37: `Fill` stores data of region `frame` in data of region `level`, which would outlive it",
        ]
    );
}

#[test]
fn calls_through_a_contract_keep_the_promises_of_every_implementation() {
    assert_eq!(
        messages(&[
            "contract Sink",
            "{",
            "    function void Put(exclusive this, Array<uint32> values)",
            "}",
            "",
            "struct Holder",
            "{",
            "    Array<uint32> values",
            "}",
            "",
            "extend Holder fulfills Sink",
            "{",
            "    function void Put(exclusive this, Array<uint32> values)",
            "    {",
            "        this.values = values",
            "    }",
            "}",
            "",
            "function void Feed<Sink T>(exclusive T sink, Array<uint32> values)",
            "{",
            "    sink.Put(values)",
            "}",
            "",
            "function Result<void, MemoryError> Caller(exclusive Holder holder)",
            "{",
            "    uint32 zero = 0",
            "    region frame capacity 64",
            "    {",
            "        let local = try frame.NewArray(1, zero)",
            "        Feed(holder, local)",
            "    }",
            "    return ok()",
            "}",
        ]),
        vec![
            "32: `Feed` stores data of region `frame` in data of `holder`, which would outlive it"
        ]
    );
}

#[test]
fn atomic_cells_live_in_their_region() {
    assert_eq!(
        messages(&[
            "function Result<Atomic<uint64>, MemoryError> Leak()",
            "{",
            "    region frame capacity 64",
            "    {",
            "        let counter = try frame.NewAtomic(uint64.From(0))",
            "        return ok(counter)",
            "    }",
            "}",
            "",
            "function Result<Atomic<uint64>, MemoryError> Keep(shared Region level)",
            "{",
            "    let counter = try level.NewAtomic(uint64.From(0))",
            "    return ok(counter)",
            "}",
        ]),
        vec!["8: data of region `frame` cannot be returned: the region ends with its block"]
    );
}

#[test]
fn partitions_and_disjoint_slices_follow_rule_c() {
    assert_eq!(
        messages(&[
            "task void Use(shared Region part, exclusive Array<int32> values)",
            "{",
            "}",
            "",
            "function Result<int32, MemoryError> Bad(index half, index count)",
            "{",
            "    region frame capacity 4096",
            "    {",
            "        let first = try frame.NewPartition(512)",
            "        let copy = first",
            "        int32 zero = 0",
            "        var values = try frame.NewArray(count, zero)",
            "        parallel",
            "        {",
            "            Use(first, values[0..half])",
            "            Use(first, values[half..count])",
            "        }",
            "        parallel",
            "        {",
            "            Use(frame, values[0..2])",
            "            Use(first, values[1..3])",
            "        }",
            "        return ok(0)",
            "    }",
            "}",
        ]),
        vec![
            "12: a region cannot be copied, stored or returned",
            "17: the same region is passed to `Use` and `Use` in one `parallel` block",
            "22: `values` is changed by `Use` and also used by `Use` in the same `parallel` block",
            "23: `values` is changed by `Use` and also used by `Use` in the same `parallel` block",
        ]
    );
}

#[test]
fn a_copy_of_plain_elements_outlives_its_source() {
    assert_eq!(
        messages(&[
            "function Result<Array<uint8>, MemoryError> Plain(shared Region frame)",
            "{",
            "    region scratch capacity 1024",
            "    {",
            "        uint8 zero = 0",
            "        let work = try scratch.NewArray(16, zero)",
            "        return frame.CopyOf(work[0..4])",
            "    }",
            "}",
            "",
            "function Result<Array<Array<uint8>>, MemoryError> Nested(shared Region frame)",
            "{",
            "    region scratch capacity 1024",
            "    {",
            "        uint8 zero = 0",
            "        let inner = try scratch.NewArray(4, zero)",
            "        let outer = try scratch.NewArray(2, inner)",
            "        return frame.CopyOf(outer)",
            "    }",
            "}",
        ]),
        vec![
            "20: data of region `scratch` cannot be returned: the region ends with its block",
            "20: data of region `scratch` cannot be stored in data of region `frame`: it would outlive its region",
        ]
    );
}

#[test]
fn call_results_point_only_where_the_function_takes_them() {
    assert_eq!(
        messages(&[
            "struct Cursor",
            "{",
            "    Array<uint32> data",
            "    index position",
            "}",
            "",
            "constant Array<uint32> Table = [1, 2]",
            "",
            "function Result<Array<uint32>, MemoryError> Read(shared Region frame, exclusive Cursor cursor)",
            "{",
            "    uint32 zero = 0",
            "    cursor.position = cursor.position + 1",
            "    return frame.NewArray(2, zero)",
            "}",
            "",
            "function Array<uint32> Pick(Array<uint32> first, Array<uint32> second)",
            "{",
            "    return first",
            "}",
            "",
            "function Array<uint32> Fixed(Array<uint32> unused)",
            "{",
            "    return Table",
            "}",
            "",
            "function Result<void, MemoryError> Build(shared Region work, Array<uint32> data)",
            "{",
            "    var cursor = Cursor{data: data, position: 0}",
            "    let first = try Read(work, cursor)",
            "    var all = try work.NewArray(3, first)",
            "    all[1] = try Read(work, cursor)",
            "    region frame capacity 64",
            "    {",
            "        uint32 zero = 0",
            "        let local = try frame.NewArray(1, zero)",
            "        all[2] = Pick(data, local)",
            "        all[2] = Pick(local, data)",
            "        var fixed = Fixed(local)",
            "        fixed[0] = 3",
            "    }",
            "    return ok()",
            "}",
        ]),
        vec![
            "39: data of region `frame` cannot be stored in data of region `work`: it would outlive its region",
            "41: this would change read-only data (a constant table or the bytes of a text)",
        ]
    );
}

#[test]
fn columns_of_one_value_are_separate_data() {
    assert_eq!(
        messages(&[
            "struct Body",
            "{",
            "    vector3_float32 position",
            "    vector3_float32 velocity",
            "}",
            "",
            "function void Move(exclusive Array<vector3_float32> positions, shared Array<vector3_float32> velocities)",
            "{",
            "}",
            "",
            "task void Push(exclusive Array<vector3_float32> positions)",
            "{",
            "}",
            "",
            "task void Look(shared Array<vector3_float32> velocities)",
            "{",
            "}",
            "",
            "function Result<void, MemoryError> Use(shared Region frame)",
            "{",
            "    let zero = vector3_float32{x: 0.0, y: 0.0, z: 0.0}",
            "    var bodies = try frame.NewColumns(4, Body{position: zero, velocity: zero})",
            "    Move(bodies.position, bodies.velocity)",
            "    Move(bodies.position, bodies.position)",
            "    parallel",
            "    {",
            "        Push(bodies.position)",
            "        Look(bodies.velocity)",
            "    }",
            "    parallel",
            "    {",
            "        Push(bodies.velocity)",
            "        Look(bodies.velocity)",
            "    }",
            "    return ok()",
            "}",
        ]),
        vec![
            "26: `bodies` is passed as `exclusive` and also as another argument of the same call",
            "34: `bodies` is changed by `Push` and also used by `Look` in the same `parallel` block",
        ]
    );
}

#[test]
fn texts_with_values_live_only_while_the_call_runs() {
    assert_eq!(
        messages(&[
            "struct Keeper",
            "{",
            "    Text kept",
            "}",
            "extend Keeper",
            "{",
            "    function void Keep(exclusive this, Text text)",
            "    {",
            "        this.kept = text",
            "    }",
            "}",
            "function index Length(Text text)",
            "{",
            "    return text.byteCount",
            "}",
            "function Text Same(Text text)",
            "{",
            "    return text",
            "}",
            "function void Use(int32 score)",
            "{",
            "    var keeper = Keeper{kept: \"\"}",
            "    let length = Length($\"{score}\")",
            "    keeper.Keep($\"{score}\")",
            "    let same = Same($\"{score}\")",
            "}",
        ]),
        vec![
            "26: `Keep` keeps this text, but a text with values lives only while the call runs",
            "27: `Same` returns this text, but a text with values lives only while the call runs",
        ]
    );
}

#[test]
fn lambda_read_capture_conflicts_with_exclusive_argument() {
    // Захват читает те же данные, что вызов меняет через exclusive-аргумент (правило C).
    assert_eq!(
        messages(&[
            "realtime function int32 First(exclusive Array<int32> values, realtime function int32(int32) f)",
            "{",
            "    return f(values[0])",
            "}",
            "function int32 Run(exclusive Array<int32> values)",
            "{",
            "    return First(values, (a) => values[1] + a)",
            "}",
        ]),
        vec!["9: `values` is passed as `exclusive` and also as another argument of the same call",]
    );
}

#[test]
fn lambda_mutating_capture_conflicts_with_exclusive_argument() {
    // Захват меняется телом и те же данные переданы exclusive: два писателя (правило C).
    assert_eq!(
        messages(&[
            "realtime function int32 First(exclusive Array<int32> values, realtime function int32(int32) f)",
            "{",
            "    return f(values[0])",
            "}",
            "function int32 Run(exclusive Array<int32> values)",
            "{",
            "    return First(values, (a) => {",
            "        values[0] = a + 1",
            "        return a",
            "    })",
            "}",
        ]),
        vec![
            "9: `values` is passed as `exclusive` and also as another argument of the same call",
            "9: `values` is passed as `exclusive` and also as another argument of the same call",
        ]
    );
}

#[test]
fn parallel_tasks_with_conflicting_captures() {
    // Захват, изменяемый лямбдой одной задачи, виден другой задаче того же parallel.
    assert_eq!(
        messages(&[
            "task void Bump(exclusive Array<int32> target, realtime function int32(int32) f)",
            "{",
            "    target[0] = f(target[0])",
            "}",
            "task void Peek(shared Array<int32> values)",
            "{",
            "    let first = values[0]",
            "}",
            "function void Run(exclusive Array<int32> target, exclusive Array<int32> values)",
            "{",
            "    parallel",
            "    {",
            "        Bump(target, (a) => {",
            "            values[0] = a + 1",
            "            return a",
            "        })",
            "        Peek(values)",
            "    }",
            "}",
        ]),
        vec![
            "15: `values` is changed by `Bump` and also used by `Peek` in the same `parallel` block",
        ]
    );
}

#[test]
fn number_copy_alongside_mutating_capture_passes() {
    // Число без слова — копия в регистре: изменение захвата не создаёт второго имени.
    assert_eq!(
        messages(&[
            "realtime function int32 Apply(int32 x, realtime function int32(int32) f)",
            "{",
            "    return f(x)",
            "}",
            "function int32 Run()",
            "{",
            "    var count = 5",
            "    return Apply(count, (a) => {",
            "        count += 1",
            "        return a + count",
            "    })",
            "}",
        ]),
        Vec::<String>::new()
    );
}
