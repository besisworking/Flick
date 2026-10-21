//! Ядра Flick → SPIR-V → исполнитель SPIR-V. Ответы сверяются с формулами и с
//! интерпретатором IR (та же функция, вызванная на процессоре).

use gpu_code::simulator::{Dispatch, GpuTrap, Simulator};
use gpu_code::{GpuProgram, generate, trap_codes};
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
    let gpu = generate(&lowered.module, &lowered.kernels, &lowered.shaders)
        .unwrap_or_else(|error| panic!("{error}"));
    let simulator = Simulator::new(&gpu.words).unwrap_or_else(|error| panic!("{error}"));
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
        "        1 => Shape.Square(float32.NearestFrom(number))",
        "        _ => Shape.Box(1.5, float32.NearestFrom(number) * 0.25)",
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
        "    let small = match (uint32.TryFrom(total))",
        "    {",
        "        Some(value) => int32.WrappingFrom(value % 1000)",
        "        None => -1",
        "    }",
        "    let wrapped = total.WrappingMultiply(1000003)",
        "    let saturated = number.SaturatingAdd(2147483600)",
        "    let shifted = (number << 3) >> 1",
        "    let area = Area(ShapeOf(number))",
        "    let rounded = match (int32.TryFrom(area.Round()))",
        "    {",
        "        Some(value) => value",
        "        None => 0",
        "    }",
        "    var result = wrapped ^ saturated ^ shifted + small + rounded",
        "    if (same)",
        "    {",
        "        result = result + 1",
        "    }",
        "    return result",
        "}",
        "",
        "kernel(32) function void Compute(GpuThread thread, exclusive GpuArray<int32> results)",
        "{",
        "    results[thread.index] = Mix(int32.WrappingFrom(thread.index))",
        "}",
    ];
    let (module, program, simulator) = compile(&lines);
    let count = 50u32;
    let mut buffers = vec![words(&vec![0; count as usize])];
    let push = launch(&program, "game.Compute", [count, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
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
        assert!(
            expected.to_bits() == actual.to_bits() || (expected.is_nan() && actual.is_nan()),
            "Pick({left}, {right}, {which}): processor {expected}, GPU {actual}"
        );
    }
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

/// `GpuAtomicArray`: неделимые операции видеокарты. Буфер счётчиков записываемый,
/// `shared`-массив — только для чтения (исполнитель проверяет и это); итог не зависит от
/// порядка потоков.
#[test]
fn atomic_arrays_count_on_the_gpu() {
    let (_, program, simulator) = compile(&[
        "kernel(64) function void Count(GpuThread thread, shared GpuArray<uint32> values, shared GpuAtomicArray<uint32> histogram, shared GpuAtomicArray<int32> extremes)",
        "{",
        "    let value = values[thread.index]",
        "    histogram.WrappingAdd(value % 8, 1)",
        "    let signed = int32.WrappingFrom(value) - 50",
        "    extremes.Minimum(0, signed)",
        "    extremes.Maximum(1, signed)",
        "    if (extremes.CompareExchange(2, 0, 1) == 0)",
        "    {",
        "        extremes.WrappingAdd(3, 1)",
        "    }",
        "    extremes.WrappingSubtract(4, 2)",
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
        "kernel(8) function void Outside(GpuThread thread, shared GpuAtomicArray<uint32> counts)",
        "{",
        "    counts.WrappingAdd(thread.index, 1)",
        "}",
    ]);
    let mut buffers = vec![words(&[0; 4])];
    let push = launch(&program, "game.Outside", [6, 1, 1], &[]);
    let trap = simulator
        .run(Dispatch {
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
