// Ядра Flick → SPIR-V → исполнитель (`crate::engine`): исполнитель SPIR-V в проверках
// `gpu_code`, настоящая видеокарта — в проверках `gpu_device`. Ответы сверяются с формулами
// и с интерпретатором IR (та же функция, вызванная на процессоре). Файл подключается
// `include!`, поэтому здесь обычные комментарии вместо `//!`.

use crate::engine::Simulator;
use gpu_code::simulator::{Dispatch, GpuTrap, ImageSize};
use gpu_code::{GpuProgram, Sampling, generate, trap_codes};
use intermediate_representation::Module;
use interpreter::{Machine, Value};
use name_resolution::{ProgramFile, resolve_names};
use source_files::SourceFile;
use type_checking::check_types;

/// Программа модуля `game`: IR до оптимизаций и модуль SPIR-V её ядер.
fn compile(lines: &[&str]) -> (Module, GpuProgram, Simulator) {
    let text = format!("module game\n\n{}\n", lines.join("\n"));
    let source_files = [SourceFile::new("main.flick", text.as_str())];
    let parsed: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    assert!(
        parsed[0].diagnostics.is_empty(),
        "{:?}",
        parsed[0].diagnostics
    );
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
    let errors: Vec<String> = program
        .diagnostics
        .iter()
        .chain(&typed.diagnostics)
        .flatten()
        .filter(|diagnostic| diagnostic.severity == diagnostics::Severity::Error)
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    let lowered = lowering::lower_program(&program_files, &program, &typed);
    assert!(
        lowered.diagnostics.iter().all(Vec::is_empty),
        "{:?}",
        lowered.diagnostics
    );
    let gpu = generate(
        &lowered.module,
        &lowered.kernels,
        &lowered.shaders,
        &lowered.group_kernels,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let simulator = crate::engine::for_program(&gpu);
    (lowered.module, gpu, simulator)
}

fn floats(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn words(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn read_words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks(4)
        .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

/// Константы запуска: число потоков и значения по смещениям ядра.
fn launch(program: &GpuProgram, kernel: &str, threads: [u32; 3], values: &[u32]) -> Vec<u8> {
    let interface = program
        .kernels
        .iter()
        .find(|interface| interface.name == kernel)
        .unwrap_or_else(|| panic!("no kernel {kernel}"));
    let mut bytes = vec![0u8; interface.push_constant_size as usize];
    for (axis, count) in threads.iter().enumerate() {
        bytes[axis * 4..axis * 4 + 4].copy_from_slice(&count.to_le_bytes());
    }
    for (offset, value) in interface.value_offsets.iter().zip(values) {
        let offset = *offset as usize;
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[test]
fn a_kernel_scales_numbers_through_a_helper() {
    let (_, program, simulator) = compile(&[
        "realtime function float32 Twice(float32 value)",
        "{",
        "    return value * 2.0",
        "}",
        "",
        "kernel(64) function void Scale(GpuThread thread, exclusive GpuArray<float32> numbers, float32 factor)",
        "{",
        "    numbers[thread.index] = Twice(numbers[thread.index]) * factor",
        "}",
    ]);
    let input: Vec<f32> = (0..100).map(|value| value as f32 * 0.5).collect();
    let mut buffers = vec![floats(&input)];
    let push = launch(&program, "game.Scale", [100, 1, 1], &[1.5f32.to_bits()]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Scale",
            threads: [100, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap();
    assert_eq!(trap, None);
    let output: Vec<f32> = read_words(&buffers[0])
        .into_iter()
        .map(f32::from_bits)
        .collect();
    let expected: Vec<f32> = input.iter().map(|value| value * 2.0 * 1.5).collect();
    assert_eq!(output, expected);
    assert_eq!(program.kernels[0].group_size, [64, 1, 1]);
    assert!(program.kernels[0].arrays[0].is_written);
}

#[test]
fn threads_know_their_place_in_a_two_dimensional_grid() {
    let (_, program, simulator) = compile(&[
        "kernel(4, 2) function void Record(GpuThread thread, exclusive GpuArray<uint32> codes)",
        "{",
        "    codes[thread.index] = thread.x + 100 * thread.y + 10000 * thread.localIndex + 1000000 * thread.groupIndex",
        "}",
    ]);
    let (width, height) = (10u32, 3u32);
    let mut buffers = vec![words(&vec![7; (width * height) as usize])];
    let push = launch(&program, "game.Record", [width, height, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Record",
            threads: [width, height, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap();
    assert_eq!(trap, None);
    let groups_x = width.div_ceil(4);
    let mut expected = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let local = (x % 4) + (y % 2) * 4;
            let group = (x / 4) + (y / 2) * groups_x;
            expected.push(x + 100 * y + 10000 * local + 1_000_000 * group);
        }
    }
    assert_eq!(read_words(&buffers[0]), expected);
}

#[test]
fn traps_name_the_first_thread_and_the_reason() {
    let (_, program, simulator) = compile(&[
        "kernel(16) function void Grow(GpuThread thread, exclusive GpuArray<int32> values)",
        "{",
        "    values[thread.index] = values[thread.index] * 1000",
        "}",
        "",
        "kernel(16) function void Shift(GpuThread thread, shared GpuArray<int32> source, exclusive GpuArray<int32> target)",
        "{",
        "    target[thread.index] = source[thread.index + 1]",
        "}",
    ]);
    // 3 000 000 · 1000 не помещается в int32: ловушка у потока 3 (и дальше).
    let input: Vec<u32> = [1, 2, 3, 3_000_000, 5, 3_000_000]
        .iter()
        .map(|value| *value as u32)
        .collect();
    let mut buffers = vec![words(&input)];
    let push = launch(&program, "game.Grow", [6, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Grow",
            threads: [6, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap();
    assert_eq!(
        trap,
        Some(GpuTrap {
            code: trap_codes::OVERFLOW,
            thread: 3
        })
    );
    // Последний поток читает за концом массива.
    let mut buffers = vec![words(&[1, 2, 3, 4]), words(&[0, 0, 0, 0])];
    let push = launch(&program, "game.Shift", [4, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Shift",
            threads: [4, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap();
    assert_eq!(
        trap,
        Some(GpuTrap {
            code: trap_codes::INDEX_OUT_OF_BOUNDS,
            thread: 3
        })
    );
    assert_eq!(read_words(&buffers[1]), vec![2, 3, 4, 0]);
}

/// Функция с ветвлениями, циклами, `match`, структурами и преобразованиями: на видеокарте
/// (через ядро) и на процессоре (интерпретатор IR) — одни и те же ответы.
#[test]
fn gpu_code_agrees_with_the_processor() {
    let lines = [
        "enum Shape",
        "{",
        "    Point",
        "    Square(float32 side)",
        "    Box(float32 width, float32 height)",
        "}",
        "",
        "struct Pair",
        "{",
        "    int32 first",
        "    int32 second",
        "}",
        "",
        "realtime function Shape ShapeOf(int32 number)",
        "{",
        "    return match (number % 3)",
        "    {",
        "        0 => Shape.Point",
        "        1 => Shape.Square(float32.FromNearest(number))",
        "        _ => Shape.Box(1.5, float32.FromNearest(number) * 0.25)",
        "    }",
        "}",
        "",
        "realtime function float32 Area(Shape shape)",
        "{",
        "    return match (shape)",
        "    {",
        "        Point => 0.0",
        "        Square(side) => side * side",
        "        Box(width, height) => width * height",
        "    }",
        "}",
        "",
        "realtime function int32 Mix(int32 number)",
        "{",
        "    mutable int32 total = 0",
        "    for (let step in 0..number % 7) maximum_iterations 8",
        "    {",
        "        if (step % 2 == 0 && step != 4)",
        "        {",
        "            total = total + step * number",
        "        }",
        "        else",
        "        {",
        "            total = total - 3",
        "        }",
        "    }",
        "    let pair = Pair{first: total, second: number}",
        "    let same = pair == Pair{first: total, second: 5}",
        "    let small = match (uint32.FromChecked(total))",
        "    {",
        "        Some(value) => int32.FromWrapping(value % 1000)",
        "        None => -1",
        "    }",
        "    let wrapped = total.MultiplyWrapping(1000003)",
        "    let saturated = number.AddSaturating(2147483600)",
        "    let shifted = (number << 3) >> 1",
        "    let area = Area(ShapeOf(number))",
        "    let rounded = match (int32.FromChecked(area.Round()))",
        "    {",
        "        Some(value) => value",
        "        None => 0",
        "    }",
        "    let clamped = (total - 20).Absolute().Minimum(40).Maximum(number - 30)",
        "    let unsignedLarger = uint32.FromWrapping(total).Maximum(uint32.FromWrapping(number))",
        "    let floatBits = int32.FromWrapping((float32.FromNearest(number) * 1.5).Bits() >> 7)",
        "    let restored = float32.FromBits(uint32.FromWrapping(number) + 0x3F800000)",
        "    let counted = total.OnesCount() + (number * 4).ZerosTrailingCount() * 3 + number.ZerosLeadingCount() * 5",
        "    var result = wrapped ^ saturated ^ shifted + small + rounded + clamped ^ int32.FromWrapping(unsignedLarger) + counted + floatBits ^ int32.FromChecked((restored * 1000.0).Round()).Or(0)",
        "    if (same)",
        "    {",
        "        result = result + 1",
        "    }",
        "    return result",
        "}",
        "",
        "kernel(32) function void Compute(GpuThread thread, exclusive GpuArray<int32> results)",
        "{",
        "    results[thread.index] = Mix(int32.FromWrapping(thread.index))",
        "}",
    ];
    let (module, program, simulator) = compile(&lines);
    let count = 50u32;
    let mut buffers = vec![words(&vec![0; count as usize])];
    let push = launch(&program, "game.Compute", [count, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Compute",
            threads: [count, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap();
    assert_eq!(trap, None);
    let gpu = read_words(&buffers[0]);
    for number in 0..count {
        let expected = Machine::new(&module)
            .call_by_name("game.Mix", vec![Value::Integer(i128::from(number))])
            .unwrap();
        assert_eq!(
            Value::Integer(i128::from(gpu[number as usize] as i32)),
            expected,
            "Mix({number})"
        );
    }
}

/// Дробные: округления, корень, `Minimum`/`Maximum` с NaN и `±0`, `Dot`, деление — как у
/// процессора (деление и корень в исполнителе точные; на видеокарте — с её точностью).
#[test]
fn float_functions_agree_with_the_processor() {
    let lines = [
        "realtime function float32 Pick(float32 left, float32 right, uint32 which)",
        "{",
        "    let vector = vector3_float32{x: left, y: right, z: 0.5}",
        "    return match (which)",
        "    {",
        "        0 => left.Minimum(right)",
        "        1 => left.Maximum(right)",
        "        2 => left.Round()",
        "        3 => left.Floor() + right.Ceiling()",
        "        4 => left.Truncate() - right.Absolute()",
        "        5 => left.SquareRoot()",
        "        6 => vector.Dot(vector3_float32{x: right, y: left, z: 2.0})",
        "        7 => left % right",
        "        _ => left / right",
        "    }",
        "}",
        "",
        "kernel(8) function void Table(GpuThread thread, shared GpuArray<float32> numbers, exclusive GpuArray<float32> results)",
        "{",
        "    let count = numbers.Count()",
        "    let left = numbers[thread.index % count]",
        "    let right = numbers[(thread.index / count) % count]",
        "    results[thread.index] = Pick(left, right, thread.index / (count * count))",
        "}",
    ];
    let (module, program, simulator) = compile(&lines);
    let numbers = [
        0.0f32,
        -0.0,
        2.5,
        -2.5,
        3.5,
        f32::NAN,
        f32::INFINITY,
        7.25,
        -1e-3,
    ];
    let count = numbers.len() as u32;
    let threads = count * count * 9;
    let mut buffers = vec![floats(&numbers), floats(&vec![0.0; threads as usize])];
    let push = launch(&program, "game.Table", [threads, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Table",
            threads: [threads, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap();
    assert_eq!(trap, None);
    let gpu: Vec<f32> = read_words(&buffers[1])
        .into_iter()
        .map(f32::from_bits)
        .collect();
    let mut wrong = Vec::new();
    for index in 0..threads {
        let left = numbers[(index % count) as usize];
        let right = numbers[((index / count) % count) as usize];
        let which = index / (count * count);
        let expected = Machine::new(&module)
            .call_by_name(
                "game.Pick",
                vec![
                    Value::Float(f64::from(left)),
                    Value::Float(f64::from(right)),
                    Value::Integer(i128::from(which)),
                ],
            )
            .unwrap();
        let Value::Float(expected) = expected else {
            panic!("Pick gives a float");
        };
        let expected = expected as f32;
        let actual = gpu[index as usize];
        // Корень (5) и деление (8) — с допуском исполнителя (`ROUNDED_ULPS`).
        let allowed = if which == 5 || which == 8 {
            crate::engine::ROUNDED_ULPS
        } else {
            0
        };
        let same_sign = (expected.to_bits() >> 31) == (actual.to_bits() >> 31);
        let ulps = expected.to_bits().abs_diff(actual.to_bits());
        let close = expected.is_finite() && actual.is_finite() && same_sign && ulps <= allowed;
        if expected.to_bits() != actual.to_bits()
            && !(expected.is_nan() && actual.is_nan())
            && !close
        {
            wrong.push(format!(
                "Pick({left}, {right}, {which}): processor {expected}, GPU {actual}"
            ));
        }
    }
    // Все расхождения сразу: по ним видно, какое правило дробных нарушено.
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

/// Структуры с векторами в общей памяти: раскладка видеокарты — та же, что у процессора
/// (`vector3` занимает 16 байт).
#[test]
fn structs_with_vectors_keep_the_processor_layout() {
    let (_, program, simulator) = compile(&[
        "struct Particle",
        "{",
        "    vector3_float32 position",
        "    vector3_float32 velocity",
        "    float32 mass",
        "}",
        "",
        "realtime function Particle Step(Particle particle, float32 seconds)",
        "{",
        "    var moved = particle",
        "    moved.position = particle.position + particle.velocity.Scaled(seconds)",
        "    moved.mass = particle.mass * 0.5",
        "    return moved",
        "}",
        "",
        "kernel(4) function void Move(GpuThread thread, exclusive GpuArray<Particle> particles, float32 seconds)",
        "{",
        "    particles[thread.index] = Step(particles[thread.index], seconds)",
        "}",
    ]);
    let interface = &program.kernels[0];
    assert_eq!(interface.arrays[0].stride, 48);
    let mut bytes = Vec::new();
    for index in 0..5 {
        let base = index as f32;
        for value in [
            base,
            base + 1.0,
            base + 2.0,
            0.0,
            1.0,
            -2.0,
            0.5,
            0.0,
            10.0 + base,
            0.0,
            0.0,
            0.0,
        ] {
            bytes.extend_from_slice(&f32::to_le_bytes(value));
        }
    }
    let mut buffers = vec![bytes];
    let seconds = 0.25f32;
    let push = launch(&program, "game.Move", [5, 1, 1], &[seconds.to_bits()]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Move",
            threads: [5, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap();
    assert_eq!(trap, None);
    let values: Vec<f32> = read_words(&buffers[0])
        .into_iter()
        .map(f32::from_bits)
        .collect();
    for index in 0..5 {
        let base = index as f32;
        let particle = &values[index * 12..index * 12 + 12];
        let expected_position = [
            base + 1.0 * seconds,
            (base + 1.0) + -2.0 * seconds,
            (base + 2.0) + 0.5 * seconds,
        ];
        assert_eq!(&particle[0..3], &expected_position, "particle {index}");
        assert_eq!(&particle[4..7], &[1.0, -2.0, 0.5]);
        assert_eq!(particle[8], (10.0 + base) * 0.5);
    }
}

const SHADERS: &[&str] = &[
    "struct Corner",
    "{",
    "    vector3_float32 place",
    "    vector3_float32 tint",
    "    uint32 layer",
    "}",
    "",
    "struct Painted",
    "{",
    "    vector3_float32 tint",
    "    vector4_float32 position",
    "    uint32 layer",
    "}",
    "",
    "vertex function Painted Place(Corner corner, float32 scale, vector2_float32 shift)",
    "{",
    "    let moved = corner.place.Scaled(scale)",
    "    var depth = moved.z",
    "    if (corner.layer > 2)",
    "    {",
    "        depth = 0.5",
    "    }",
    "    let position = vector4_float32{x: moved.x + shift.x, y: moved.y + shift.y, z: depth, w: 1.0}",
    "    return Painted{tint: corner.tint, position: position, layer: corner.layer + 1}",
    "}",
    "",
    "fragment function vector4_float32 Shade(Painted pixel, float32 brightness, boolean inverted)",
    "{",
    "    var color = pixel.tint.Scaled(brightness)",
    "    if (inverted)",
    "    {",
    "        color = vector3_float32{x: 1.0, y: 1.0, z: 1.0} - color",
    "    }",
    "    var alpha = 1.0",
    "    if (pixel.layer > 3)",
    "    {",
    "        alpha = 0.25",
    "    }",
    "    return vector4_float32{x: color.x, y: color.y, z: color.z, w: alpha * pixel.position.x / 640.0}",
    "}",
];

/// Скрытые скорости изменения входа пиксельного шейдера при вызове одного пикселя: нули
/// у дробных полей (как у исполнителя SPIR-V, у которого нет соседей).
fn unchanging(input: &Value) -> Value {
    match input {
        Value::Struct(fields) => Value::Struct(fields.iter().map(unchanging).collect()),
        Value::Float(_) => Value::Float(0.0),
        Value::Vector(lanes) => Value::Vector(vec![0.0; lanes.len()]),
        other => other.clone(),
    }
}

fn vector_value(lanes: &[f32]) -> Value {
    Value::Vector(lanes.iter().map(|lane| f64::from(*lane)).collect())
}

fn float_bits(lanes: &[f32]) -> Vec<u32> {
    lanes.iter().map(|lane| lane.to_bits()).collect()
}

/// Биты ответа интерпретатора: числа и дорожки векторов по порядку.
fn value_bits(value: &Value) -> Vec<u32> {
    match value {
        Value::Integer(number) => vec![*number as u32],
        Value::Float(number) => vec![(*number as f32).to_bits()],
        Value::Vector(lanes) => lanes.iter().map(|lane| (*lane as f32).to_bits()).collect(),
        other => panic!("unexpected {other:?}"),
    }
}

/// Константы рисунка: значения по смещениям шейдера.
fn shader_constants(program: &GpuProgram, shader: &str, values: &[Vec<u32>]) -> Vec<u8> {
    let interface = program
        .shaders
        .iter()
        .find(|interface| interface.name == shader)
        .unwrap_or_else(|| panic!("no shader {shader}"));
    let mut bytes = vec![0u8; interface.push_constant_size as usize];
    for (offset, value) in interface.value_offsets.iter().zip(values) {
        for (lane, word) in value.iter().enumerate() {
            let start = *offset as usize + 4 * lane;
            bytes[start..start + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
    bytes
}

/// Вершинный и пиксельный шейдеры: входы — поля структуры, место на экране — встроенное
/// значение, остальное — по местам; ответы совпадают с интерпретатором.
#[test]
fn shaders_match_the_processor() {
    use gpu_code::simulator::ShaderCall;
    let (module, program, simulator) = compile(SHADERS);
    let vertex = &program.shaders[0];
    assert_eq!(vertex.name, "game.Place");
    let input_locations: Vec<Option<u32>> =
        vertex.inputs.iter().map(|slot| slot.location).collect();
    assert_eq!(input_locations, [Some(0), Some(1), Some(2)]);
    let output_locations: Vec<(Option<u32>, &str)> = vertex
        .outputs
        .iter()
        .map(|slot| (slot.location, slot.field.as_str()))
        .collect();
    assert_eq!(
        output_locations,
        [(Some(0), "tint"), (None, "position"), (Some(1), "layer")]
    );
    let fragment = &program.shaders[1];
    let fragment_inputs: Vec<(Option<u32>, &str)> = fragment
        .inputs
        .iter()
        .map(|slot| (slot.location, slot.field.as_str()))
        .collect();
    // Те же места, что у выходов вершинного шейдера: стадии стыкуются.
    assert_eq!(fragment_inputs, output_locations);

    let corners: &[([f32; 3], [f32; 3], u32)] = &[
        ([1.0, 2.0, 3.0], [0.1, 0.2, 0.3], 0),
        ([-0.5, 0.25, 0.75], [1.0, 0.5, 0.0], 3),
        ([1e30, -1e-30, 0.0], [0.0, 0.0, 1.0], 7),
    ];
    let scale = 1.5f32;
    let shift = [0.25f32, -4.0];
    let push = shader_constants(
        &program,
        "game.Place",
        &[vec![scale.to_bits()], float_bits(&shift)],
    );
    for (place, tint, layer) in corners {
        let inputs = [float_bits(place), float_bits(tint), vec![*layer]];
        let gpu = simulator
            .run_shader(ShaderCall {
                images: &[],
                buffers: &[],
                shader: "game.Place",
                inputs: &inputs,
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(gpu.trap, None);
        let expected = Machine::new(&module)
            .call_by_name(
                "game.Place",
                vec![
                    Value::Struct(vec![
                        vector_value(place),
                        vector_value(tint),
                        Value::Integer(i128::from(*layer)),
                    ]),
                    Value::Float(f64::from(scale)),
                    vector_value(&shift),
                ],
            )
            .unwrap_or_else(|error| panic!("{error:?}"));
        let Value::Struct(fields) = expected else {
            panic!("not a struct: {expected:?}");
        };
        let expected: Vec<Vec<u32>> = fields.iter().map(value_bits).collect();
        assert_eq!(gpu.outputs, expected, "corner {place:?}");

        // Пиксель получает то же, что дала вершина.
        for (brightness, inverted) in [(0.5f32, false), (2.0, true)] {
            let push = shader_constants(
                &program,
                "game.Shade",
                &[vec![brightness.to_bits()], vec![u32::from(inverted)]],
            );
            let pixel = simulator
                .run_shader(ShaderCall {
                    images: &[],
                    buffers: &[],
                    shader: "game.Shade",
                    inputs: &gpu.outputs,
                    push_constants: &push,
                })
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(pixel.trap, None);
            let expected = Machine::new(&module)
                .call_by_name(
                    "game.Shade",
                    vec![
                        Value::Struct(fields.clone()),
                        Value::Float(f64::from(brightness)),
                        Value::Boolean(inverted),
                        unchanging(&Value::Struct(fields.clone())),
                        unchanging(&Value::Struct(fields.clone())),
                    ],
                )
                .unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(pixel.outputs, vec![value_bits(&expected)]);
        }
    }
    // Ядро — не шейдер, шейдер — не ядро.
    assert!(
        simulator
            .run_shader(ShaderCall {
                images: &[],
                buffers: &[],
                shader: "game.Missing",
                inputs: &[],
                push_constants: &[],
            })
            .is_err()
    );
}

/// Ловушка в шейдере (переполнение) записывается так же, как в ядре.
#[test]
fn shader_traps_are_recorded() {
    use gpu_code::simulator::ShaderCall;
    let (_, program, simulator) = compile(&[
        "struct Vertex",
        "{",
        "    vector4_float32 position",
        "    uint32 count",
        "}",
        "",
        "vertex function Vertex Pass(Vertex vertex)",
        "{",
        "    return Vertex{position: vertex.position, count: vertex.count + 1}",
        "}",
    ]);
    assert_eq!(program.shaders[0].push_constant_size, 0);
    let run = |count: u32| {
        simulator
            .run_shader(ShaderCall {
                images: &[],
                buffers: &[],
                shader: "game.Pass",
                inputs: &[float_bits(&[0.0, 0.0, 0.0, 1.0]), vec![count]],
                push_constants: &[],
            })
            .unwrap_or_else(|error| panic!("{error}"))
    };
    assert_eq!(run(41).outputs[1], vec![42]);
    assert_eq!(run(41).trap, None);
    let trap = run(u32::MAX).trap.expect("an overflow trap");
    assert_eq!(trap.code, trap_codes::OVERFLOW);
}

/// `GpuArrayAtomic`: неделимые операции видеокарты. Буфер счётчиков записываемый,
/// `shared`-массив — только для чтения (исполнитель проверяет и это); итог не зависит от
/// порядка потоков.
#[test]
fn atomic_arrays_count_on_the_gpu() {
    let (_, program, simulator) = compile(&[
        "kernel(64) function void Count(GpuThread thread, shared GpuArray<uint32> values, shared GpuArrayAtomic<uint32> histogram, shared GpuArrayAtomic<int32> extremes)",
        "{",
        "    let value = values[thread.index]",
        "    histogram.AddWrapping(value % 8, 1)",
        "    let signed = int32.FromWrapping(value) - 50",
        "    extremes.Minimum(0, signed)",
        "    extremes.Maximum(1, signed)",
        "    if (extremes.ExchangeIfEqual(2, 0, 1) == 0)",
        "    {",
        "        extremes.AddWrapping(3, 1)",
        "    }",
        "    extremes.SubtractWrapping(4, 2)",
        "    extremes.Exchange(5, 9)",
        "    if (thread.index == 0)",
        "    {",
        "        histogram.Store(8, 77)",
        "    }",
        "    histogram.Minimum(9, value)",
        "    histogram.Maximum(10, value)",
        "}",
    ]);
    let arrays = &program.kernels[0].arrays;
    let flags: Vec<(bool, bool)> = arrays
        .iter()
        .map(|array| (array.is_written, array.is_atomic))
        .collect();
    assert_eq!(flags, [(false, false), (true, true), (true, true)]);
    let count = 150u32;
    let values: Vec<u32> = (0..count).map(|i| i * 7 % 101).collect();
    let mut histogram = vec![0u32; 11];
    histogram[9] = u32::MAX;
    let mut buffers = vec![words(&values), words(&histogram), words(&[0; 6])];
    let push = launch(&program, "game.Count", [count, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Count",
            threads: [count, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(trap, None);
    let histogram = read_words(&buffers[1]);
    for bucket in 0..8 {
        let expected = values.iter().filter(|value| **value % 8 == bucket).count() as u32;
        assert_eq!(histogram[bucket as usize], expected, "bucket {bucket}");
    }
    assert_eq!(histogram[8], 77);
    assert_eq!(histogram[9], *values.iter().min().unwrap());
    assert_eq!(histogram[10], *values.iter().max().unwrap());
    let extremes: Vec<i32> = read_words(&buffers[2])
        .into_iter()
        .map(|word| word as i32)
        .collect();
    let minimum = values.iter().map(|value| *value as i32 - 50).min().unwrap();
    let maximum = values.iter().map(|value| *value as i32 - 50).max().unwrap();
    assert_eq!(
        extremes,
        [minimum.min(0), maximum.max(0), 1, 1, -2 * count as i32, 9]
    );

    // Элемент за концом — ловушка, а не запись в чужую память.
    let (_, program, simulator) = compile(&[
        "kernel(8) function void Outside(GpuThread thread, shared GpuArrayAtomic<uint32> counts)",
        "{",
        "    counts.AddWrapping(thread.index, 1)",
        "}",
    ]);
    let mut buffers = vec![words(&[0; 4])];
    let push = launch(&program, "game.Outside", [6, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.Outside",
            threads: [6, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        trap,
        Some(GpuTrap {
            code: trap_codes::INDEX_OUT_OF_BOUNDS,
            thread: 4
        })
    );
    assert_eq!(read_words(&buffers[0]), [1, 1, 1, 1]);
}

const GROUP_SUMS: &[&str] = &[
    "kernel(8) function void GroupSums(GpuThread thread, shared GpuArray<uint32> values, exclusive GpuArray<uint32> sums, uint32 rounds, uint32 quiet)",
    "{",
    "    if (thread.index == quiet)",
    "    {",
    "        return",
    "    }",
    "    let mine = values[thread.index]",
    "    let all = thread.ShareWithGroup(mine)",
    "    mutable uint32 total = 0",
    "    for (let i in 0..all.Count())",
    "    {",
    "        total = total + all[i]",
    "    }",
    "    for (let round in 0..rounds)",
    "    {",
    "        let again = thread.ShareWithGroup(total + thread.localIndex)",
    "        total = again[(thread.localIndex + 1) % again.Count()]",
    "    }",
    "    sums[thread.index] = total",
    "}",
];

/// Ответ `GroupSums` по правилам `gpu-v1.md` (поток, который закончил, даёт ноль).
fn group_sums(values: &[u32], rounds: u32, quiet: u32) -> Vec<u32> {
    let count = values.len() as u32;
    let mut sums = vec![0u32; values.len()];
    for group in 0..count.div_ceil(8) {
        let alive = |local: u32| {
            let index = group * 8 + local;
            index < count && index != quiet
        };
        let all: Vec<u32> = (0..8)
            .map(|local| {
                if alive(local) {
                    values[(group * 8 + local) as usize]
                } else {
                    0
                }
            })
            .collect();
        let mut totals = [all.iter().sum::<u32>(); 8];
        for _ in 0..rounds {
            let again: Vec<u32> = (0..8)
                .map(|local| {
                    if alive(local) {
                        totals[local as usize] + local
                    } else {
                        0
                    }
                })
                .collect();
            for local in 0..8u32 {
                if alive(local) {
                    totals[local as usize] = again[((local + 1) % 8) as usize];
                }
            }
        }
        for local in 0..8u32 {
            if alive(local) {
                sums[(group * 8 + local) as usize] = totals[local as usize];
            }
        }
    }
    sums
}

/// Обмен внутри группы на видеокарте: общая память и барьеры; поток с `return` и лишние
/// потоки последней группы ждут у барьеров (иначе исполнитель сообщит о зависании).
#[test]
fn groups_share_values_on_the_gpu() {
    let (_, program, simulator) = compile(GROUP_SUMS);
    assert_eq!(program.kernels[0].group_memory, 64);
    for (count, rounds, quiet) in [(8u32, 0u32, 99u32), (20, 1, 3), (21, 3, 17), (5, 2, 0)] {
        let values: Vec<u32> = (0..count).map(|i| i * 7 % 23 + 1).collect();
        let mut buffers = vec![words(&values), words(&vec![0; count as usize])];
        let push = launch(&program, "game.GroupSums", [count, 1, 1], &[rounds, quiet]);
        let trap = simulator
            .run(Dispatch {
                images: &[],
                kernel: "game.GroupSums",
                threads: [count, 1, 1],
                buffers: &mut buffers,
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        assert_eq!(
            read_words(&buffers[1]),
            group_sums(&values, rounds, quiet),
            "{count} threads, {rounds} rounds, {quiet} quiet"
        );
    }
}

/// Исполнитель ловит гонки: без барьера перед записью обмена в цикле один поток пишет
/// ячейку, которую другой ещё читает.
#[test]
fn the_simulator_finds_a_missing_barrier() {
    let (_, program, _) = compile(GROUP_SUMS);
    let mut barriers = Vec::new();
    let mut position = 5;
    while position < program.words.len() {
        let count = (program.words[position] >> 16) as usize;
        if program.words[position] & 0xFFFF == 224 {
            barriers.push(position);
        }
        position += count;
    }
    // Барьеры: после первого обмена, перед и после обмена в цикле.
    assert_eq!(barriers.len(), 3);
    let mut changed = program.words.clone();
    changed.drain(barriers[1]..barriers[1] + 4);
    let simulator = Simulator::new(&changed).unwrap_or_else(|error| panic!("{error}"));
    let values: Vec<u32> = (0..16).collect();
    let mut buffers = vec![words(&values), words(&[0; 16])];
    let push = launch(&program, "game.GroupSums", [16, 1, 1], &[2, 99]);
    let error = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.GroupSums",
            threads: [16, 1, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .expect_err("a data race");
    assert!(error.contains("data race"), "{error}");
}

const REDUCE: &[&str] = &[
    "kernel(16) function void Reduce(GpuThread thread, shared GpuArray<float32> values, exclusive GpuArray<float32> partial, exclusive GpuArray<vector2_float32> spread, uint32 count)",
    "{",
    "    mutable float32 mine = 0.0",
    "    if (thread.index < count)",
    "    {",
    "        mine = values[thread.index]",
    "    }",
    "    // Сумма группы деревом: шаг за шагом половина потоков прибавляет вторую половину.",
    "    uint32 first = 0",
    "    for (let step in first..4)",
    "    {",
    "        let all = thread.ShareWithGroup(mine)",
    "        uint32 half = 8 >> step",
    "        if (thread.localIndex < half)",
    "        {",
    "            mine = mine + all[thread.localIndex + half]",
    "        }",
    "    }",
    "    let total = thread.ShareWithGroup(mine)",
    "    let sum = total[0]",
    "    // Общее для группы условие: обмен векторами внутри `if`.",
    "    if (sum > 10.0)",
    "    {",
    "        let pairs = thread.ShareWithGroup(vector2_float32{x: mine, y: sum})",
    "        spread[thread.index] = pairs[(thread.localIndex + 3) % pairs.Count()]",
    "    }",
    "    partial[thread.index] = sum",
    "}",
];

/// Сумма группы деревом, обмен векторами в `if` с общим условием: исполнитель SPIR-V
/// против расчёта на процессоре (те же сложения `float32` в том же порядке).
#[test]
fn groups_reduce_on_the_gpu() {
    let (_, program, simulator) = compile(REDUCE);
    for count in [16u32, 37, 5] {
        let threads = count.div_ceil(16) * 16;
        let values: Vec<f32> = (0..count).map(|i| (i as f32) * 0.37 - 1.5).collect();
        let mut padded = values.clone();
        padded.resize(threads as usize, 0.0);
        let mut buffers = vec![
            floats(&padded),
            floats(&vec![0.0; threads as usize]),
            floats(&vec![0.0; 2 * threads as usize]),
        ];
        let push = launch(&program, "game.Reduce", [threads, 1, 1], &[count]);
        let trap = simulator
            .run(Dispatch {
                images: &[],
                kernel: "game.Reduce",
                threads: [threads, 1, 1],
                buffers: &mut buffers,
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let partial: Vec<f32> = read_words(&buffers[1])
            .into_iter()
            .map(f32::from_bits)
            .collect();
        let spread: Vec<f32> = read_words(&buffers[2])
            .into_iter()
            .map(f32::from_bits)
            .collect();
        for group in 0..(threads / 16) as usize {
            let mut mine: Vec<f32> = (0..16)
                .map(|local| {
                    let index = group * 16 + local;
                    if index < count as usize {
                        values[index]
                    } else {
                        0.0
                    }
                })
                .collect();
            for step in 0..4 {
                let all = mine.clone();
                let half = 8 >> step;
                for local in 0..half {
                    mine[local] += all[local + half];
                }
            }
            let sum = mine[0];
            for local in 0..16 {
                let index = group * 16 + local;
                assert_eq!(partial[index].to_bits(), sum.to_bits(), "group {group}");
                let (x, y) = if sum > 10.0 {
                    (mine[(local + 3) % 16], sum)
                } else {
                    (0.0, 0.0)
                };
                assert_eq!(spread[2 * index].to_bits(), x.to_bits(), "group {group}, x");
                assert_eq!(
                    spread[2 * index + 1].to_bits(),
                    y.to_bits(),
                    "group {group}, y"
                );
            }
        }
    }
}

/// Итог группы пишет один поток: `sums[thread.groupIndex]` у потока 0 группы.
#[test]
fn group_leaders_write_group_results() {
    let (_, program, simulator) = compile(&[
        "kernel(4, 2) function void GroupTotals(GpuThread thread, shared GpuArray<uint32> values, exclusive GpuArray<uint32> sums)",
        "{",
        "    let all = thread.ShareWithGroup(values[thread.index])",
        "    if (thread.localIndex == 0)",
        "    {",
        "        mutable uint32 total = 0",
        "        for (let i in 0..all.Count())",
        "        {",
        "            total = total + all[i]",
        "        }",
        "        sums[thread.groupIndex] = total",
        "    }",
        "}",
    ]);
    // Сетка 8×4: группы 4×2 — 2×2 = 4 группы.
    let (width, height) = (8u32, 4u32);
    let values: Vec<u32> = (0..width * height).map(|i| i * 3 + 1).collect();
    let mut buffers = vec![words(&values), words(&[0; 4])];
    let push = launch(&program, "game.GroupTotals", [width, height, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            images: &[],
            kernel: "game.GroupTotals",
            threads: [width, height, 1],
            buffers: &mut buffers,
            push_constants: &push,
        })
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(trap, None);
    let mut expected = [0u32; 4];
    for y in 0..height {
        for x in 0..width {
            let group = (x / 4) + (y / 2) * 2;
            expected[group as usize] += values[(x + y * width) as usize];
        }
    }
    assert_eq!(read_words(&buffers[1]), expected);
}

const TEXTURES: &[&str] = &[
    "struct Painted",
    "{",
    "    vector4_float32 position",
    "    vector2_float32 surface",
    "}",
    "",
    "kernel(8, 8) function void Paint(GpuThread thread, exclusive GpuTexture image)",
    "{",
    "    let red = float32.FromNearest(thread.x) / float32.FromNearest(image.Width())",
    "    let green = float32.FromNearest(thread.y) / float32.FromNearest(image.Height())",
    "    image.Write(thread.x, thread.y, vector4_float32{x: red, y: green, z: 0.25, w: 1.0})",
    "}",
    "",
    "kernel(8, 8) function void Smooth(GpuThread thread, shared GpuTexture source, exclusive GpuTexture target, float32 shift)",
    "{",
    "    let width = float32.FromNearest(source.Width())",
    "    let height = float32.FromNearest(source.Height())",
    "    let point = vector2_float32{x: (float32.FromNearest(thread.x) + shift) / width, y: (float32.FromNearest(thread.y) + 0.5) / height}",
    "    let own = target.Read(thread.x, thread.y)",
    "    target.Write(thread.x, thread.y, source.Sample(point) + own)",
    "}",
    "",
    "kernel(4) function void Outside(GpuThread thread, shared GpuTexture source, exclusive GpuArray<float32> output)",
    "{",
    "    output[thread.index] = source.Read(thread.index, 0).x",
    "}",
    "",
    "fragment function vector4_float32 Shade(Painted pixel, shared GpuTexture albedo, float32 brightness)",
    "{",
    "    return albedo.Sample(pixel.surface) * vector4_float32{x: brightness, y: brightness, z: brightness, w: 1.0} + albedo.Read(1, 0)",
    "}",
    "",
    "function uint64 Whole(float32 value)",
    "{",
    "    return match (uint32.FromChecked(value.Round()))",
    "    {",
    "        Some(number) => uint64.From(number)",
    "        None => 999",
    "    }",
    "}",
    "",
    "function uint64 Mix(uint64 start, vector4_float32 color)",
    "{",
    "    mutable uint64 total = start",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.x * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.y * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.z * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.w * 255.0))",
    "    return total",
    "}",
    "",
    "/// Два ядра на процессоре; ответ — байты обеих текстур, свёрнутые в одно число.",
    "may_block function Result<uint64, GpuError> Run(uint32 width, uint32 height, float32 shift)",
    "{",
    "    var image = try Gpu.NewTexture(width, height, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})",
    "    var target = try Gpu.NewTexture(width, height, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.5})",
    "    try Gpu.Run(Paint, width, height, image)",
    "    try Gpu.Run(Smooth, width, height, image, target, shift)",
    "    mutable uint64 total = 0",
    "    for (let y in 0..height)",
    "    {",
    "        for (let x in 0..width)",
    "        {",
    "            total = Mix(total, image.Read(x, y))",
    "        }",
    "    }",
    "    for (let y in 0..height)",
    "    {",
    "        for (let x in 0..width)",
    "        {",
    "            total = Mix(total, target.Read(x, y))",
    "        }",
    "    }",
    "    return ok(total)",
    "}",
    "",
    "may_block function uint64 OnProcessor(uint32 width, uint32 height, float32 shift)",
    "{",
    "    return match (Run(width, height, shift))",
    "    {",
    "        Ok(total) => total",
    "        Error(_) => 0",
    "    }",
    "}",
    "",
    "/// То же, что пиксельный шейдер `Shade`, на процессоре: текстура после `Paint`.",
    "may_block function Result<vector4_float32, GpuError> ShadeOnProcessor(uint32 width, uint32 height, vector2_float32 surface, float32 brightness)",
    "{",
    "    var image = try Gpu.NewTexture(width, height, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})",
    "    try Gpu.Run(Paint, width, height, image)",
    "    return ok(image.Sample(surface) * vector4_float32{x: brightness, y: brightness, z: brightness, w: 1.0} + image.Read(1, 0))",
    "}",
    "",
    "may_block function vector4_float32 ShadeColor(uint32 width, uint32 height, vector2_float32 surface, float32 brightness)",
    "{",
    "    return match (ShadeOnProcessor(width, height, surface, brightness))",
    "    {",
    "        Ok(color) => color",
    "        Error(_) => vector4_float32{x: -1.0, y: -1.0, z: -1.0, w: -1.0}",
    "    }",
    "}",
];

/// Свёртка байтов, как у `Mix` в программе: каждый байт канала по очереди.
fn mix_bytes(start: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(start, |total, byte| {
        total.wrapping_mul(31).wrapping_add(u64::from(*byte))
    })
}

fn texture_size(binding: u32, width: u32, height: u32) -> ImageSize {
    ImageSize {
        binding,
        width,
        height,
        float: false,
        sampling: Sampling::default(),
        srgb: false,
        levels: 1,
    }
}

/// Текстуры в SPIR-V: ядро пишет свою точку картинки хранения, второе сглаженно читает
/// картинку со сэмплером; байты те же, что у интерпретатора. Пиксельный шейдер читает
/// текстуру так же, как процессор; точка за краем — ловушка.
#[test]
fn textures_match_the_processor() {
    use gpu_code::simulator::ShaderCall;
    let (module, program, simulator) = compile(TEXTURES);
    let interface = |name: &str| {
        program
            .kernels
            .iter()
            .find(|kernel| kernel.name == name)
            .unwrap_or_else(|| panic!("no kernel {name}"))
            .clone()
    };
    let smooth = interface("game.Smooth");
    let bindings: Vec<(u32, bool)> = smooth
        .textures
        .iter()
        .map(|texture| (texture.binding, texture.is_written))
        .collect();
    assert_eq!(bindings, [(0, false), (1, true)]);
    assert_eq!(smooth.value_offsets, [12]);
    let outside = interface("game.Outside");
    assert_eq!(outside.textures[0].binding, 0);
    assert_eq!(outside.arrays[0].binding, 1);

    for (width, height, shift) in [(1u32, 1u32, 0.0f32), (5, 3, 0.25), (13, 9, -2.6)] {
        let count = (width * height) as usize;
        let images = [texture_size(0, width, height)];
        let mut buffers = vec![vec![0u8; count * 4]];
        let push = launch(&program, "game.Paint", [width, height, 1], &[]);
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Paint",
                threads: [width, height, 1],
                buffers: &mut buffers,
                images: &images,
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let painted = buffers.remove(0);
        let target: Vec<u8> = [0u8, 0, 0, 128].repeat(count);
        let mut buffers = vec![painted.clone(), target];
        let images = [
            texture_size(0, width, height),
            texture_size(1, width, height),
        ];
        let push = launch(
            &program,
            "game.Smooth",
            [width, height, 1],
            &[shift.to_bits()],
        );
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Smooth",
                threads: [width, height, 1],
                buffers: &mut buffers,
                images: &images,
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let gpu_total = mix_bytes(mix_bytes(0, &painted), &buffers[1]);
        let processor = Machine::new(&module)
            .call_by_name(
                "game.OnProcessor",
                vec![
                    Value::Integer(width.into()),
                    Value::Integer(height.into()),
                    Value::Float(f64::from(shift)),
                ],
            )
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            processor,
            Value::Integer(gpu_total.into()),
            "{width}×{height}, shift {shift}"
        );

        // Пиксельный шейдер над той же картинкой.
        if width < 2 {
            continue;
        }
        for (surface, brightness) in [([0.3f32, 0.6f32], 0.5f32), ([-1.7, 2.05], 2.0)] {
            let push = shader_constants(&program, "game.Shade", &[vec![brightness.to_bits()]]);
            let inputs = [float_bits(&[0.0, 0.0, 0.0, 1.0]), float_bits(&surface)];
            let pixel = simulator
                .run_shader(ShaderCall {
                    shader: "game.Shade",
                    inputs: &inputs,
                    push_constants: &push,
                    buffers: std::slice::from_ref(&painted),
                    images: &[texture_size(0, width, height)],
                })
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(pixel.trap, None);
            let expected = Machine::new(&module)
                .call_by_name(
                    "game.ShadeColor",
                    vec![
                        Value::Integer(width.into()),
                        Value::Integer(height.into()),
                        vector_value(&surface),
                        Value::Float(f64::from(brightness)),
                    ],
                )
                .unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(pixel.outputs, vec![value_bits(&expected)], "{surface:?}");
        }
    }

    // Поток 3 читает точку (3, 0) картинки шириной 3 — ловушка.
    let mut buffers = vec![vec![7u8; 3 * 2 * 4], vec![0u8; 4 * 4]];
    let push = launch(&program, "game.Outside", [4, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
            kernel: "game.Outside",
            threads: [4, 1, 1],
            buffers: &mut buffers,
            images: &[texture_size(0, 3, 2)],
            push_constants: &push,
        })
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        trap,
        Some(GpuTrap {
            code: trap_codes::POINT_OUTSIDE_TEXTURE,
            thread: 3
        })
    );
    assert_eq!(read_words(&buffers[1])[0], (7.0f32 / 255.0).to_bits());
}

const ARRAY_SHADERS: &[&str] = &[
    "struct Corner",
    "{",
    "    vector4_float32 place",
    "    uint32 index",
    "}",
    "",
    "struct Painted",
    "{",
    "    vector4_float32 position",
    "    vector4_float32 tint",
    "}",
    "",
    "vertex function Painted Placed(Corner corner, shared GpuArray<vector4_float32> offsets, float32 scale)",
    "{",
    "    let offset = offsets[corner.index]",
    "    let count = float32.FromNearest(offsets.Count())",
    "    return Painted{position: corner.place + offset.Scaled(scale), tint: vector4_float32{x: count, y: 0.5, z: 0.25, w: 1.0}}",
    "}",
    "",
    "fragment function vector4_float32 Weighted(Painted pixel, shared GpuTexture picture, shared GpuArray<float32> weights)",
    "{",
    "    let color = picture.Read(0, 0)",
    "    return pixel.tint.Scaled(weights[1]) + color",
    "}",
];

/// Шейдеры читают массивы видеокарты: привязки — вместе с текстурами по порядку параметров
/// (у вершинного — с 16), длина — из привязки, номер за концом — ловушка.
#[test]
fn shaders_read_arrays() {
    use gpu_code::simulator::ShaderCall;
    let (_, program, simulator) = compile(ARRAY_SHADERS);
    let vertex = &program.shaders[0];
    let fragment = &program.shaders[1];
    assert_eq!(vertex.arrays.len(), 1);
    assert_eq!(vertex.arrays[0].binding, gpu_code::VERTEX_TEXTURE_FIRST_BINDING);
    assert!(!vertex.arrays[0].is_written);
    assert_eq!(fragment.textures[0].binding, 0);
    assert_eq!(fragment.arrays[0].binding, 1);

    let offsets: Vec<u8> = [[1.0f32, 2.0, 3.0, 0.0], [0.5, -0.5, 0.25, 0.0], [9.0, 9.0, 9.0, 9.0]]
        .iter()
        .flatten()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let mut buffers = vec![Vec::new(); 17];
    buffers[16] = offsets;
    let push = shader_constants(&program, "game.Placed", &[vec![2.0f32.to_bits()]]);
    let place = [0.25f32, 0.5, 0.75, 1.0];
    let position = vertex
        .outputs
        .iter()
        .position(|slot| slot.field == "position")
        .unwrap();
    let run = |index: u32| {
        simulator
            .run_shader(ShaderCall {
                shader: "game.Placed",
                inputs: &[float_bits(&place), vec![index]],
                push_constants: &push,
                buffers: &buffers,
                images: &[],
            })
            .unwrap_or_else(|error| panic!("{error}"))
    };
    let placed = run(1);
    assert_eq!(placed.trap, None);
    assert_eq!(placed.outputs[position], float_bits(&[1.25, -0.5, 1.25, 1.0]));
    let tint = 1 - position;
    assert_eq!(placed.outputs[tint], float_bits(&[3.0, 0.5, 0.25, 1.0]));
    assert_eq!(
        run(3).trap,
        Some(GpuTrap {
            code: trap_codes::INDEX_OUT_OF_BOUNDS,
            thread: 0
        })
    );

    // Пиксель: цвет вершины, умноженный на `weights[1]`, плюс точка текстуры.
    let weights: Vec<u8> = [0.5f32, 2.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let pixel_buffers = vec![vec![0, 51, 0, 255], weights];
    let images = [ImageSize {
        binding: 0,
        width: 1,
        height: 1,
        float: false,
        sampling: Sampling::default(),
        srgb: false,
        levels: 1,
    }];
    let push = shader_constants(&program, "game.Weighted", &[]);
    let pixel = simulator
        .run_shader(ShaderCall {
            shader: "game.Weighted",
            inputs: &placed.outputs,
            push_constants: &push,
            buffers: &pixel_buffers,
            images: &images,
        })
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(pixel.trap, None);
    assert_eq!(pixel.outputs, vec![float_bits(&[6.0, 1.2, 0.5, 3.0])]);
}

/// Вершинный шейдер с данными копии: поля копии — входы со своими местами после входов
/// вершины; шейдер получает их вторым параметром.
#[test]
fn copies_reach_the_vertex_shader() {
    use gpu_code::simulator::ShaderCall;
    let (_, program, simulator) = compile(&[
        "struct Corner",
        "{",
        "    vector4_float32 place",
        "}",
        "",
        "struct Unit",
        "{",
        "    vector2_float32 offset",
        "    uint32 layer",
        "}",
        "",
        "struct Painted",
        "{",
        "    vector4_float32 position",
        "    uint32 layer",
        "}",
        "",
        "vertex(instance: unit) function Painted Stamp(Corner corner, Unit unit, float32 size)",
        "{",
        "    let place = corner.place",
        "    return Painted{position: vector4_float32{x: place.x * size + unit.offset.x, y: place.y * size + unit.offset.y, z: place.z, w: place.w}, layer: unit.layer * 2}",
        "}",
    ]);
    let vertex = &program.shaders[0];
    let locations: Vec<(Option<u32>, &str)> = vertex
        .instance_inputs
        .iter()
        .map(|slot| (slot.location, slot.field.as_str()))
        .collect();
    assert_eq!(locations, [(Some(1), "offset"), (Some(2), "layer")]);
    assert_eq!(vertex.instance_stride, 16);
    assert_eq!(vertex.instance_inputs[1].offset, 8);
    let push = shader_constants(&program, "game.Stamp", &[vec![0.5f32.to_bits()]]);
    let result = simulator
        .run_shader(ShaderCall {
            shader: "game.Stamp",
            inputs: &[
                float_bits(&[1.0, -2.0, 0.25, 1.0]),
                float_bits(&[0.125, 3.0]),
                vec![21],
            ],
            push_constants: &push,
            buffers: &[],
            images: &[],
        })
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(result.trap, None);
    let position = vertex
        .outputs
        .iter()
        .position(|slot| slot.field == "position")
        .unwrap();
    assert_eq!(result.outputs[position], float_bits(&[0.625, 2.0, 0.25, 1.0]));
    assert_eq!(result.outputs[1 - position], vec![42]);
}

const FLOAT_TEXTURES: &[&str] = &[
    "kernel(4, 4) function void Fill(GpuThread thread, exclusive GpuTextureFloat light)",
    "{",
    "    let x = float32.FromNearest(thread.x)",
    "    let y = float32.FromNearest(thread.y)",
    "    light.Write(thread.x, thread.y, vector4_float32{x: x * 3.5 - 2.0, y: y * 7.25 + 0.5, z: -x * y, w: 16.0})",
    "}",
    "",
    "kernel(4, 4) function void Glow(GpuThread thread, shared GpuTextureFloat light, exclusive GpuTextureFloat result, float32 shift)",
    "{",
    "    let width = float32.FromNearest(light.Width())",
    "    let height = float32.FromNearest(light.Height())",
    "    let point = vector2_float32{x: (float32.FromNearest(thread.x) + shift) / width, y: (float32.FromNearest(thread.y) + 0.75) / height}",
    "    let smooth = light.Sample(point)",
    "    let exact = light.Read(thread.x, thread.y)",
    "    result.Write(thread.x, thread.y, smooth + exact + exact)",
    "}",
    "",
    "may_block function Result<uint64, GpuError> Run(uint32 width, uint32 height, float32 shift)",
    "{",
    "    var light = try Gpu.NewTextureFloat(width, height, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})",
    "    var result = try Gpu.NewTextureFloat(width, height, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})",
    "    try Gpu.Run(Fill, width, height, light)",
    "    try Gpu.Run(Glow, width, height, light, result, shift)",
    "    mutable uint64 total = 0",
    "    for (let y in 0..height)",
    "    {",
    "        for (let x in 0..width)",
    "        {",
    "            let color = result.Read(x, y)",
    "            total = Mix(total, color.x)",
    "            total = Mix(total, color.y)",
    "            total = Mix(total, color.z)",
    "            total = Mix(total, color.w)",
    "        }",
    "    }",
    "    return ok(total)",
    "}",
    "",
    "function uint64 Mix(uint64 total, float32 lane)",
    "{",
    "    return total.MultiplyWrapping(31).AddWrapping(uint64.From(lane.Bits()))",
    "}",
    "",
    "may_block function uint64 OnProcessor(uint32 width, uint32 height, float32 shift)",
    "{",
    "    return match (Run(width, height, shift))",
    "    {",
    "        Ok(total) => total",
    "        Error(_) => 0",
    "    }",
    "}",
];

/// Дробные текстуры (`GpuTextureFloat`, `Rgba32f`): значения за пределами 0…1 хранятся как
/// есть, сглаженное чтение и точная запись — те же, что у интерпретатора.
#[test]
fn float_textures_keep_any_values() {
    let (module, program, simulator) = compile(FLOAT_TEXTURES);
    let glow = program
        .kernels
        .iter()
        .find(|kernel| kernel.name == "game.Glow")
        .unwrap();
    let textures: Vec<(u32, bool, bool)> = glow
        .textures
        .iter()
        .map(|texture| (texture.binding, texture.is_written, texture.is_float))
        .collect();
    assert_eq!(textures, [(0, false, true), (1, true, true)]);
    for (width, height, shift) in [(1u32, 1u32, 0.0f32), (5, 3, 0.25), (6, 7, -1.6)] {
        let count = (width * height) as usize;
        let size = |binding| ImageSize {
            binding,
            width,
            height,
            float: true,
            sampling: Sampling::default(),
            srgb: false,
            levels: 1,
        };
        let mut buffers = vec![vec![0u8; count * 16]];
        let push = launch(&program, "game.Fill", [width, height, 1], &[]);
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Fill",
                threads: [width, height, 1],
                buffers: &mut buffers,
                images: &[size(0)],
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        // Значения за пределами 0…1 не обрезаны.
        let first = f32::from_le_bytes(buffers[0][..4].try_into().unwrap());
        assert_eq!(first, -2.0);
        buffers.push(vec![0u8; count * 16]);
        let push = launch(
            &program,
            "game.Glow",
            [width, height, 1],
            &[shift.to_bits()],
        );
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Glow",
                threads: [width, height, 1],
                buffers: &mut buffers,
                images: &[size(0), size(1)],
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let gpu_total = buffers[1].chunks_exact(4).fold(0u64, |total, lane| {
            total
                .wrapping_mul(31)
                .wrapping_add(u64::from(u32::from_le_bytes(lane.try_into().unwrap())))
        });
        let processor = Machine::new(&module)
            .call_by_name(
                "game.OnProcessor",
                vec![
                    Value::Integer(width.into()),
                    Value::Integer(height.into()),
                    Value::Float(f64::from(shift)),
                ],
            )
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            processor,
            Value::Integer(gpu_total.into()),
            "{width}×{height}, shift {shift}"
        );
    }
}

const SAMPLING: &[&str] = &[
    "kernel(8, 8) function void Paint(GpuThread thread, exclusive GpuTexture image)",
    "{",
    "    let red = float32.FromNearest(thread.x) / float32.FromNearest(image.Width())",
    "    let green = float32.FromNearest(thread.y) / float32.FromNearest(image.Height())",
    "    let blue = float32.FromNearest((thread.x * 7 + thread.y * 3) % 5) / 4.0",
    "    image.Write(thread.x, thread.y, vector4_float32{x: red, y: green, z: blue, w: 1.0})",
    "}",
    "",
    "/// Одна картинка четырьмя параметрами — у каждого свой сэмплер. Точки — внутри точек",
    "/// картинки (дробь 0,2; 0,45 или 0,7), от одной ширины левее до одной правее: ближайшая",
    "/// точка однозначна и у видеокарты.",
    "kernel(16) function void Modes(GpuThread thread, shared GpuTexture smooth, shared GpuTexture nearest, shared GpuTexture clamped, shared GpuTexture both, exclusive GpuTexture first, exclusive GpuTexture second, exclusive GpuTexture third, exclusive GpuTexture fourth)",
    "{",
    "    let width = smooth.Width()",
    "    let height = smooth.Height()",
    "    let across = float32.FromNearest(thread.x % (3 * width)) - float32.FromNearest(width) + 0.2 + 0.25 * float32.FromNearest(thread.x % 3)",
    "    let down = float32.FromNearest(thread.x * 7 % (3 * height)) - float32.FromNearest(height) + 0.2 + 0.25 * float32.FromNearest(thread.x / 3 % 3)",
    "    let point = vector2_float32{x: across / float32.FromNearest(width), y: down / float32.FromNearest(height)}",
    "    first.Write(thread.x, thread.y, smooth.Sample(point))",
    "    second.Write(thread.x, thread.y, nearest.SampleNearest(point))",
    "    third.Write(thread.x, thread.y, clamped.SampleClamped(point))",
    "    fourth.Write(thread.x, thread.y, both.SampleNearestClamped(point))",
    "}",
    "",
    "function uint64 MixColor(uint64 start, vector4_float32 color)",
    "{",
    "    mutable uint64 total = start",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.x * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.y * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.z * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.w * 255.0))",
    "    return total",
    "}",
    "",
    "function uint64 Whole(float32 value)",
    "{",
    "    return match (uint32.FromChecked(value.Round()))",
    "    {",
    "        Some(number) => uint64.From(number)",
    "        None => 999",
    "    }",
    "}",
    "",
    "may_block function Result<uint64, GpuError> Run(uint32 width, uint32 height, uint32 count)",
    "{",
    "    let zero = vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0}",
    "    var image = try Gpu.NewTexture(width, height, zero)",
    "    try Gpu.Run(Paint, width, height, image)",
    "    var first = try Gpu.NewTexture(count, 1, zero)",
    "    var second = try Gpu.NewTexture(count, 1, zero)",
    "    var third = try Gpu.NewTexture(count, 1, zero)",
    "    var fourth = try Gpu.NewTexture(count, 1, zero)",
    "    try Gpu.Run(Modes, count, image, image, image, image, first, second, third, fourth)",
    "    mutable uint64 total = 0",
    "    for (let place in 0..count)",
    "    {",
    "        total = MixColor(total, first.Read(place, 0))",
    "        total = MixColor(total, second.Read(place, 0))",
    "        total = MixColor(total, third.Read(place, 0))",
    "        total = MixColor(total, fourth.Read(place, 0))",
    "    }",
    "    return ok(total)",
    "}",
    "",
    "may_block function uint64 OnProcessor(uint32 width, uint32 height, uint32 count)",
    "{",
    "    return match (Run(width, height, count))",
    "    {",
    "        Ok(total) => total",
    "        Error(_) => 0",
    "    }",
    "}",
];

/// Способы чтения: у каждой привязки свой сэмплер; исполнитель SPIR-V читает так же, как
/// процессор, до бита. Одна текстура двумя способами — ошибка генератора.
#[test]
fn sampling_modes_match_the_processor() {
    let (module, program, simulator) = compile(SAMPLING);
    let modes = program
        .kernels
        .iter()
        .find(|kernel| kernel.name == "game.Modes")
        .expect("Modes")
        .clone();
    let samplings: Vec<Sampling> = modes
        .textures
        .iter()
        .filter(|texture| !texture.is_written)
        .map(|texture| texture.sampling)
        .collect();
    assert_eq!(
        samplings,
        [
            Sampling { nearest: false, clamped: false },
            Sampling { nearest: true, clamped: false },
            Sampling { nearest: false, clamped: true },
            Sampling { nearest: true, clamped: true },
        ]
    );
    let count = 48u32;
    for (width, height) in [(1u32, 1u32), (5, 3), (13, 9)] {
        let texels = (width * height) as usize;
        let mut buffers = vec![vec![0u8; texels * 4]];
        let push = launch(&program, "game.Paint", [width, height, 1], &[]);
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Paint",
                threads: [width, height, 1],
                buffers: &mut buffers,
                images: &[texture_size(0, width, height)],
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let painted = buffers.remove(0);
        let mut buffers = vec![painted.clone(); 4];
        buffers.extend(vec![vec![0u8; count as usize * 4]; 4]);
        let images: Vec<ImageSize> = modes
            .textures
            .iter()
            .map(|texture| {
                let (width, height) = if texture.is_written {
                    (count, 1)
                } else {
                    (width, height)
                };
                ImageSize {
                    sampling: texture.sampling,
                    ..texture_size(texture.binding, width, height)
                }
            })
            .collect();
        let push = launch(&program, "game.Modes", [count, 1, 1], &[]);
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Modes",
                threads: [count, 1, 1],
                buffers: &mut buffers,
                images: &images,
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let outputs = &buffers[4..];
        let mut total = 0u64;
        for place in 0..count as usize {
            for output in outputs {
                total = mix_bytes(total, &output[place * 4..place * 4 + 4]);
            }
        }
        let processor = Machine::new(&module)
            .call_by_name(
                "game.OnProcessor",
                vec![
                    Value::Integer(width.into()),
                    Value::Integer(height.into()),
                    Value::Integer(count.into()),
                ],
            )
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(processor, Value::Integer(total.into()), "{width}×{height}");
        // Ближайшая точка — ровно одна из точек картинки.
        for place in 0..count as usize {
            let color = &outputs[1][place * 4..place * 4 + 4];
            let found = painted.chunks_exact(4).any(|texel| texel == color);
            assert!(found, "nearest {place}: {color:?} is not a point of the picture");
        }
    }

    // Одна текстура двумя способами в одном ядре.
    let lines = [
        "kernel(4) function void Twice(GpuThread thread, shared GpuTexture image, exclusive GpuArray<vector4_float32> output)",
        "{",
        "    let point = vector2_float32{x: 0.5, y: 0.5}",
        "    output[thread.index] = image.Sample(point) + image.SampleNearest(point)",
        "}",
    ];
    let text = format!("module game\n\n{}\n", lines.join("\n"));
    let source_files = [SourceFile::new("main.flick", text.as_str())];
    let parsed: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    let program_files: Vec<ProgramFile> = source_files
        .iter()
        .zip(&parsed)
        .map(|(source_file, parsed_file)| ProgramFile {
            source_file,
            tree: &parsed_file.tree,
        })
        .collect();
    let resolved = resolve_names(&program_files);
    let typed = check_types(&program_files, &resolved);
    let lowered = lowering::lower_program(&program_files, &resolved, &typed);
    let error = generate(
        &lowered.module,
        &lowered.kernels,
        &lowered.shaders,
        &lowered.group_kernels,
    )
    .expect_err("two samplers for one texture");
    assert!(
        error.contains("reads one texture with both `Sample` and `SampleNearest`"),
        "{error}"
    );
}

const SRGB: &[&str] = &[
    "/// Пишет в текстуру sRGB: её точки ядро раскодирует при чтении и кодирует при записи.",
    "kernel(8, 8) function void Light(GpuThread thread, exclusive GpuTexture image)",
    "{",
    "    let own = image.Read(thread.x, thread.y)",
    "    let red = float32.FromNearest(thread.x) / float32.FromNearest(image.Width())",
    "    let green = float32.FromNearest(thread.y) / float32.FromNearest(image.Height())",
    "    image.Write(thread.x, thread.y, vector4_float32{x: red, y: green * green, z: own.z * 0.5 + 0.01, w: 0.75})",
    "}",
    "",
    "/// Читает текстуру sRGB сглаженно и точно, пишет в обычную и в sRGB.",
    "kernel(16) function void Look(GpuThread thread, shared GpuTexture image, exclusive GpuTexture plain, exclusive GpuTexture coded)",
    "{",
    "    let width = image.Width()",
    "    let point = vector2_float32{x: float32.FromNearest(thread.x) * 0.173 - 0.4, y: float32.FromNearest(thread.x) * 0.091 - 0.2}",
    "    let exact = image.Read(thread.x % width, thread.x / width % image.Height())",
    "    let color = image.Sample(point) + exact.Scaled(0.25)",
    "    plain.Write(thread.x, thread.y, color)",
    "    coded.Write(thread.x, thread.y, color)",
    "}",
    "",
    "function uint64 Whole(float32 value)",
    "{",
    "    return match (uint32.FromChecked(value.Round()))",
    "    {",
    "        Some(number) => uint64.From(number)",
    "        None => 999",
    "    }",
    "}",
    "",
    "function uint64 MixColor(uint64 start, vector4_float32 color)",
    "{",
    "    mutable uint64 total = start",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.x * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.y * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.z * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.w * 255.0))",
    "    return total",
    "}",
    "",
    "may_block function Result<uint64, GpuError> Run(uint32 width, uint32 height, uint32 count)",
    "{",
    "    var image = try Gpu.NewTextureSrgb(width, height, vector4_float32{x: 0.3, y: 0.3, z: 0.3, w: 1.0})",
    "    try Gpu.Run(Light, width, height, image)",
    "    let zero = vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0}",
    "    var plain = try Gpu.NewTexture(count, 1, zero)",
    "    var coded = try Gpu.NewTextureSrgb(count, 1, zero)",
    "    try Gpu.Run(Look, count, image, plain, coded)",
    "    mutable uint64 total = 0",
    "    for (let y in 0..height)",
    "    {",
    "        for (let x in 0..width)",
    "        {",
    "            total = MixColor(total, image.Read(x, y))",
    "        }",
    "    }",
    "    for (let place in 0..count)",
    "    {",
    "        total = MixColor(total, plain.Read(place, 0))",
    "        total = MixColor(total, coded.Read(place, 0))",
    "    }",
    "    return ok(total)",
    "}",
    "",
    "may_block function uint64 OnProcessor(uint32 width, uint32 height, uint32 count)",
    "{",
    "    return match (Run(width, height, count))",
    "    {",
    "        Ok(total) => total",
    "        Error(_) => 0",
    "    }",
    "}",
];

/// Ступени точки → цвет, как `Read` у текстуры (`srgb` — с раскодированием), затем свёртка
/// как у `MixColor` программы.
fn mix_texel(total: u64, bytes: &[u8], srgb: bool) -> u64 {
    bytes.iter().enumerate().fold(total, |total, (lane, byte)| {
        let value = f32::from(*byte) / 255.0;
        let value = if srgb && lane < 3 {
            intermediate_representation::srgb::decode(value)
        } else {
            value
        };
        let whole = (value * 255.0).round_ties_even();
        total.wrapping_mul(31).wrapping_add(whole as u64)
    })
}

/// Текстуры sRGB: ядро пишет и читает картинку хранения (кодирование — в самом ядре по
/// слову sRGB в константах), второе сглаженно читает её как картинку sRGB. Исполнитель
/// SPIR-V совпадает с процессором до бита.
#[test]
fn srgb_textures_match_the_processor() {
    let (module, program, simulator) = compile(SRGB);
    let kernel = |name: &str| {
        program
            .kernels
            .iter()
            .find(|kernel| kernel.name == name)
            .unwrap_or_else(|| panic!("no kernel {name}"))
            .clone()
    };
    let light = kernel("game.Light");
    let look = kernel("game.Look");
    assert_eq!(light.srgb_mask_offset, Some(12));
    let mask_offset = look.srgb_mask_offset.expect("Look writes textures") as usize;
    let count = 40u32;
    // Заливка 0,3 → ступень sRGB, как у `Gpu.NewTextureSrgb`.
    let gray = (intermediate_representation::srgb::encode(0.3) * 255.0).round_ties_even() as u8;
    for (width, height) in [(1u32, 1u32), (5, 3), (9, 7)] {
        let texels = (width * height) as usize;
        let mut buffers = vec![[gray, gray, gray, 255].repeat(texels)];
        let mut push = launch(&program, "game.Light", [width, height, 1], &[]);
        push[12..16].copy_from_slice(&1u32.to_le_bytes());
        let image = ImageSize {
            srgb: true,
            ..texture_size(0, width, height)
        };
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Light",
                threads: [width, height, 1],
                buffers: &mut buffers,
                images: &[image],
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let painted = buffers.remove(0);
        let mut buffers = vec![painted.clone(), vec![0u8; count as usize * 4], vec![
            0u8;
            count as usize
                * 4
        ]];
        let mut push = launch(&program, "game.Look", [count, 1, 1], &[]);
        push[mask_offset..mask_offset + 4].copy_from_slice(&0b10u32.to_le_bytes());
        let images = [
            ImageSize {
                srgb: true,
                ..texture_size(0, width, height)
            },
            texture_size(1, count, 1),
            ImageSize {
                srgb: true,
                ..texture_size(2, count, 1)
            },
        ];
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Look",
                threads: [count, 1, 1],
                buffers: &mut buffers,
                images: &images,
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let mut total = 0u64;
        for texel in painted.chunks_exact(4) {
            total = mix_texel(total, texel, true);
        }
        for place in 0..count as usize {
            total = mix_texel(total, &buffers[1][place * 4..place * 4 + 4], false);
            total = mix_texel(total, &buffers[2][place * 4..place * 4 + 4], true);
        }
        let processor = Machine::new(&module)
            .call_by_name(
                "game.OnProcessor",
                vec![
                    Value::Integer(width.into()),
                    Value::Integer(height.into()),
                    Value::Integer(count.into()),
                ],
            )
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(processor, Value::Integer(total.into()), "{width}×{height}");
        // Кодирование заметно: обычная и sRGB-текстура хранят один цвет разными ступенями.
        assert_ne!(buffers[1], buffers[2]);
    }
}

const MIPMAPS: &[&str] = &[
    "kernel(8, 8) function void Paint(GpuThread thread, exclusive GpuTexture image)",
    "{",
    "    let red = float32.FromNearest(thread.x) / float32.FromNearest(image.Width())",
    "    let green = float32.FromNearest(thread.y) / float32.FromNearest(image.Height())",
    "    let blue = float32.FromNearest((thread.x * 7 + thread.y * 3) % 5) / 4.0",
    "    image.Write(thread.x, thread.y, vector4_float32{x: red, y: green, z: blue, w: 1.0})",
    "}",
    "",
    "/// Явные уровни: дробные (смесь соседних и ближайший уровень); точки — внутри точек",
    "/// уровня 0.",
    "kernel(16) function void Levels(GpuThread thread, shared GpuTexture smooth, shared GpuTexture nearest, exclusive GpuTexture first, exclusive GpuTexture second, float32 bias)",
    "{",
    "    let width = smooth.Width()",
    "    let height = smooth.Height()",
    "    let across = float32.FromNearest(thread.x % (3 * width)) - float32.FromNearest(width) + 0.2 + 0.25 * float32.FromNearest(thread.x % 3)",
    "    let down = float32.FromNearest(thread.x * 7 % (3 * height)) - float32.FromNearest(height) + 0.2 + 0.25 * float32.FromNearest(thread.x / 3 % 3)",
    "    let point = vector2_float32{x: across / float32.FromNearest(width), y: down / float32.FromNearest(height)}",
    "    let level = float32.FromNearest(thread.x % 7) * 0.37 + bias - 0.5",
    "    first.Write(thread.x, thread.y, smooth.SampleLevel(point, level))",
    "    second.Write(thread.x, thread.y, nearest.SampleNearestLevel(point, level))",
    "}",
    "",
    "function uint64 Whole(float32 value)",
    "{",
    "    return match (uint32.FromChecked(value.Round()))",
    "    {",
    "        Some(number) => uint64.From(number)",
    "        None => 999",
    "    }",
    "}",
    "",
    "function uint64 MixColor(uint64 start, vector4_float32 color)",
    "{",
    "    mutable uint64 total = start",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.x * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.y * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.z * 255.0))",
    "    total = total.MultiplyWrapping(31).AddWrapping(Whole(color.w * 255.0))",
    "    return total",
    "}",
    "",
    "may_block function Result<uint64, GpuError> Run(uint32 width, uint32 height, uint32 count, float32 bias)",
    "{",
    "    let zero = vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0}",
    "    var image = try Gpu.NewTexture(width, height, zero)",
    "    try Gpu.Run(Paint, width, height, image)",
    "    try image.BuildMipmaps()",
    "    var first = try Gpu.NewTexture(count, 1, zero)",
    "    var second = try Gpu.NewTexture(count, 1, zero)",
    "    try Gpu.Run(Levels, count, image, image, first, second, bias)",
    "    mutable uint64 total = uint64.From(image.Levels())",
    "    for (let place in 0..count)",
    "    {",
    "        total = MixColor(total, first.Read(place, 0))",
    "        total = MixColor(total, second.Read(place, 0))",
    "    }",
    "    return ok(total)",
    "}",
    "",
    "/// Уровень 1 картинки 2×1 из чёрной и белой точек sRGB: среднее — в линейной яркости.",
    "may_block function Result<float32, GpuError> SrgbAverageOf()",
    "{",
    "    var image = try Gpu.NewTextureSrgb(2, 1, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 1.0})",
    "    image.Write(1, 0, vector4_float32{x: 1.0, y: 1.0, z: 1.0, w: 1.0})",
    "    try image.BuildMipmaps()",
    "    return ok(image.SampleLevel(vector2_float32{x: 0.5, y: 0.5}, 1.0).x)",
    "}",
    "",
    "/// Смесь уровней: уровень 0,25 картинки 2×1 — три четверти уровня 0 и четверть уровня 1.",
    "may_block function Result<vector4_float32, GpuError> MixedLevelOf()",
    "{",
    "    var image = try Gpu.NewTexture(2, 1, vector4_float32{x: 0.2, y: 0.0, z: 0.0, w: 1.0})",
    "    image.Write(1, 0, vector4_float32{x: 0.6, y: 1.0, z: 0.0, w: 1.0})",
    "    try image.BuildMipmaps()",
    "    return ok(image.SampleLevel(vector2_float32{x: 0.25, y: 0.5}, 0.25))",
    "}",
    "",
    "may_block function float32 MixedLevel()",
    "{",
    "    return match (MixedLevelOf())",
    "    {",
    "        Ok(color) => color.x",
    "        Error(_) => -1.0",
    "    }",
    "}",
    "",
    "may_block function float32 SrgbAverage()",
    "{",
    "    return match (SrgbAverageOf())",
    "    {",
    "        Ok(value) => value",
    "        Error(_) => -1.0",
    "    }",
    "}",
    "",
    "may_block function uint64 OnProcessor(uint32 width, uint32 height, uint32 count, float32 bias)",
    "{",
    "    return match (Run(width, height, count, bias))",
    "    {",
    "        Ok(total) => total",
    "        Error(_) => 0",
    "    }",
    "}",
];

/// Три точки прошлого уровня по оси и их веса, как у `BuildMipmaps`: чётный размер — две
/// пополам, нечётный `2n + 1` — три с весами `(n − x, n, x + 1) / (2n + 1)`.
fn axis_taps(place: u32, previous_size: u32) -> [(u32, f32); 3] {
    let half_size = previous_size / 2;
    let odd = half_size * 2 != previous_size;
    let span = (half_size * 2 + 1) as f32;
    let shares = [half_size.wrapping_sub(place), half_size, place + 1];
    let even = [0.5, 0.5, 0.0];
    std::array::from_fn(|shift| {
        let at = (2 * place + shift as u32).min(previous_size - 1);
        let weight = if odd {
            shares[shift] as f32 / span
        } else {
            even[shift]
        };
        (at, weight)
    })
}

/// Уровни детализации, как их строит `BuildMipmaps`: взвешенное среднее точек прошлого
/// уровня (`axis_taps`, в `float32`), запись — до ближайшей ступени.
fn build_levels(base: &[u8], width: u32, height: u32) -> (Vec<u8>, u32) {
    let levels = 32 - width.max(height).leading_zeros();
    let size = |level: u32| ((width >> level).max(1), (height >> level).max(1));
    let mut bytes = base.to_vec();
    let mut previous_start = 0usize;
    for level in 1..levels {
        let (previous_width, previous_height) = size(level - 1);
        let (level_width, level_height) = size(level);
        let start = bytes.len();
        for y in 0..level_height {
            for x in 0..level_width {
                let texel = |px: u32, py: u32| {
                    let at = previous_start + ((py * previous_width + px) * 4) as usize;
                    bytes[at..at + 4]
                        .iter()
                        .map(|byte| f32::from(*byte) / 255.0)
                        .collect::<Vec<f32>>()
                };
                let rows = axis_taps(y, previous_height);
                let columns = axis_taps(x, previous_width);
                let mut average = [0f32; 4];
                for (row_number, &(row, row_weight)) in rows.iter().enumerate() {
                    let mut line = [0f32; 4];
                    for (column_number, &(column, column_weight)) in columns.iter().enumerate() {
                        let color = texel(column, row);
                        for lane in 0..4 {
                            let part = color[lane] * column_weight;
                            line[lane] = if column_number == 0 { part } else { line[lane] + part };
                        }
                    }
                    for lane in 0..4 {
                        let part = line[lane] * row_weight;
                        average[lane] = if row_number == 0 { part } else { average[lane] + part };
                    }
                }
                let mut out = [0u8; 4];
                for lane in 0..4 {
                    let scaled = average[lane] * 255.0;
                    let clamped = if scaled > 0.0 { scaled.min(255.0) } else { 0.0 };
                    out[lane] = clamped.round_ties_even() as u8;
                }
                bytes.extend_from_slice(&out);
            }
        }
        previous_start = start;
    }
    (bytes, levels)
}

/// Уровни детализации: `BuildMipmaps` на процессоре и чтение уровня (`SampleLevel`,
/// `SampleNearestLevel`) — исполнитель SPIR-V совпадает с процессором до бита.
#[test]
fn mipmap_levels_match_the_processor() {
    let (module, program, simulator) = compile(MIPMAPS);
    let interface = program
        .kernels
        .iter()
        .find(|kernel| kernel.name == "game.Levels")
        .expect("Levels")
        .clone();
    let count = 42u32;
    for (width, height, bias) in [(1u32, 1u32, 0.1f32), (6, 3, 0.1), (13, 9, 0.6), (16, 16, 1.1)] {
        let texels = (width * height) as usize;
        let mut buffers = vec![vec![0u8; texels * 4]];
        let push = launch(&program, "game.Paint", [width, height, 1], &[]);
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Paint",
                threads: [width, height, 1],
                buffers: &mut buffers,
                images: &[texture_size(0, width, height)],
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let (levels_bytes, levels) = build_levels(&buffers[0], width, height);
        let mut buffers = vec![levels_bytes.clone(), levels_bytes];
        buffers.extend(vec![vec![0u8; count as usize * 4]; 2]);
        let images: Vec<ImageSize> = interface
            .textures
            .iter()
            .map(|texture| {
                if texture.is_written {
                    texture_size(texture.binding, count, 1)
                } else {
                    ImageSize {
                        sampling: texture.sampling,
                        levels,
                        ..texture_size(texture.binding, width, height)
                    }
                }
            })
            .collect();
        let push = launch(&program, "game.Levels", [count, 1, 1], &[bias.to_bits()]);
        let trap = simulator
            .run(Dispatch {
                kernel: "game.Levels",
                threads: [count, 1, 1],
                buffers: &mut buffers,
                images: &images,
                push_constants: &push,
            })
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
        let mut total = u64::from(levels);
        for place in 0..count as usize {
            total = mix_bytes(total, &buffers[2][place * 4..place * 4 + 4]);
            total = mix_bytes(total, &buffers[3][place * 4..place * 4 + 4]);
        }
        let processor = Machine::new(&module)
            .call_by_name(
                "game.OnProcessor",
                vec![
                    Value::Integer(width.into()),
                    Value::Integer(height.into()),
                    Value::Integer(count.into()),
                    Value::Float(f64::from(bias)),
                ],
            )
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(processor, Value::Integer(total.into()), "{width}×{height}, bias {bias}");
    }
    // sRGB: среднее чёрного и белого — половина яркости (ступень 188), а не ступень 128.
    let average = Machine::new(&module)
        .call_by_name("game.SrgbAverage", Vec::new())
        .unwrap_or_else(|error| panic!("{error:?}"));
    let Value::Float(average) = average else {
        panic!("{average:?}");
    };
    let expected = intermediate_representation::srgb::decode(188.0 / 255.0);
    assert_eq!(average as f32, expected);
    // Уровень 0,25: точка (0,25; 0,5) уровня 0 — ровно первая точка (51), уровень 1 —
    // среднее (0,2 + 0,6) / 2 → ступень 102.
    let mixed = Machine::new(&module)
        .call_by_name("game.MixedLevel", Vec::new())
        .unwrap_or_else(|error| panic!("{error:?}"));
    let Value::Float(mixed) = mixed else {
        panic!("{mixed:?}");
    };
    let lower = 51.0f32 / 255.0;
    let upper = 102.0f32 / 255.0;
    assert_eq!(mixed as f32, lower * 0.75 + upper * 0.25);
}
