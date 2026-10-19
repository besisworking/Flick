//! Машинный код обязан давать те же ответы, что интерпретатор IR (эталон смысла языка).
//! Каждая функция выполняется обоими способами на многих входах, и ответы сравниваются.
//! Входы, на которых программа останавливается, проверяются в тестах `flick run`
//! (остановка машинного кода завершает процесс).

use intermediate_representation::Module;
use interpreter::{Machine, Value};
use name_resolution::{ProgramFile, resolve_names};
use native_execution::{CompiledProgram, NativeValue};
use source_files::SourceFile;
use type_checking::check_types;

fn compile(files: &[(&str, &str)]) -> Module {
    let source_files: Vec<SourceFile> = files
        .iter()
        .map(|(name, text)| SourceFile::new(*name, *text))
        .collect();
    let parsed: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    for file in &parsed {
        assert!(
            file.diagnostics.is_empty(),
            "syntax errors: {:?}",
            file.diagnostics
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
    let errors: Vec<String> = program
        .diagnostics
        .iter()
        .chain(&typed.diagnostics)
        .flatten()
        .filter(|diagnostic| diagnostic.severity == diagnostics::Severity::Error)
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    assert!(errors.is_empty(), "the test program has errors: {errors:?}");
    let lowered = lowering::lower_program(&program_files, &program, &typed);
    assert!(
        lowered.diagnostics.iter().all(Vec::is_empty),
        "lowering failed"
    );
    let mut module = lowered.module;
    optimization::optimize_module(&mut module);
    module
}

/// Один файл модуля `game`. Для краткости тестов строка `подпись { return выражение }`
/// разворачивается в обычную запись с фигурными скобками на отдельных строках.
fn compile_one(lines: &[&str]) -> Module {
    let mut expanded = Vec::new();
    for line in lines {
        match line.split_once(" { ") {
            Some((signature, body)) if line.ends_with(" }") && line.starts_with("function") => {
                expanded.push(signature.to_string());
                expanded.push("{".to_string());
                expanded.push(format!("    {}", &body[..body.len() - 2]));
                expanded.push("}".to_string());
            }
            _ => expanded.push(line.to_string()),
        }
    }
    let text = format!("module game\n\n{}\n", expanded.join("\n"));
    compile(&[("main.flick", &text)])
}

/// Сравнивает интерпретатор и машинный код на всех наборах аргументов. Наборы, на которых
/// интерпретатор останавливает программу, пропускаются. Возвращает число сравнений.
fn assert_agreement(module: &Module, function: &str, inputs: &[Vec<Value>]) -> usize {
    let id = module
        .function_by_name(function)
        .unwrap_or_else(|| panic!("there is no function `{function}`"));
    let program = CompiledProgram::compile(module, id)
        .unwrap_or_else(|error| panic!("`{function}` does not compile: {error}"));
    let mut compared = 0;
    for arguments in inputs {
        let Ok(expected) = Machine::new(module).call(id, arguments.clone()) else {
            continue;
        };
        let native_arguments: Vec<NativeValue> = arguments.iter().map(native).collect();
        let actual = program
            .run(&native_arguments)
            .unwrap_or_else(|error| panic!("`{function}` failed: {error}"));
        assert!(
            is_same(native(&expected), actual),
            "`{function}` with {arguments:?}: the interpreter gives {expected:?}, machine code {actual:?}"
        );
        compared += 1;
    }
    compared
}

/// Равенство ответов; два NaN считаются одинаковыми ответами.
fn is_same(expected: NativeValue, actual: NativeValue) -> bool {
    match (expected, actual) {
        (NativeValue::Float(expected), NativeValue::Float(actual)) => {
            expected.to_bits() == actual.to_bits() || (expected.is_nan() && actual.is_nan())
        }
        (expected, actual) => expected == actual,
    }
}

fn native(value: &Value) -> NativeValue {
    match value {
        Value::Unit => NativeValue::Unit,
        Value::Boolean(value) => NativeValue::Boolean(*value),
        Value::Integer(value) => NativeValue::Integer(*value),
        Value::Float(value) => NativeValue::Float(*value),
        other => panic!("{other} cannot be passed to machine code"),
    }
}

fn integers(values: &[i128]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Integer(*value)])
        .collect()
}

fn integer_pairs(values: &[i128]) -> Vec<Vec<Value>> {
    let mut pairs = Vec::new();
    for left in values {
        for right in values {
            pairs.push(vec![Value::Integer(*left), Value::Integer(*right)]);
        }
    }
    pairs
}

fn floats(values: &[f64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Float(*value)])
        .collect()
}

const INT8_EDGES: [i128; 9] = [-128, -127, -100, -1, 0, 1, 27, 100, 127];
const UINT8_EDGES: [i128; 7] = [0, 1, 5, 127, 128, 250, 255];

#[test]
fn the_example_program() {
    let module = compile(&[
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
    ]);
    let compared = assert_agreement(
        &module,
        "engine.math.SumOfSquares",
        &integers(&[-5, 0, 1, 2, 10, 1000, 100_000]),
    );
    assert_eq!(compared, 7);
}

#[test]
fn checked_arithmetic_of_every_width() {
    let module = compile_one(&[
        "function int8 Add8(int8 first, int8 second) { return first + second }",
        "function int8 Subtract8(int8 first, int8 second) { return first - second }",
        "function int8 Multiply8(int8 first, int8 second) { return first * second }",
        "function int8 Divide8(int8 first, int8 second) { return first / second }",
        "function int8 Remainder8(int8 first, int8 second) { return first % second }",
        "function uint8 AddUnsigned(uint8 first, uint8 second) { return first + second }",
        "function uint8 SubtractUnsigned(uint8 first, uint8 second) { return first - second }",
        "function uint8 DivideUnsigned(uint8 first, uint8 second) { return first / second }",
        "function int64 Multiply64(int64 first, int64 second) { return first * second }",
        "function int8 Negate8(int8 value) { return -value }",
    ]);
    let signed = integer_pairs(&INT8_EDGES);
    let unsigned = integer_pairs(&UINT8_EDGES);
    for function in [
        "game.Add8",
        "game.Subtract8",
        "game.Multiply8",
        "game.Divide8",
        "game.Remainder8",
    ] {
        assert!(
            assert_agreement(&module, function, &signed) > 20,
            "{function}"
        );
    }
    for function in [
        "game.AddUnsigned",
        "game.SubtractUnsigned",
        "game.DivideUnsigned",
    ] {
        assert!(
            assert_agreement(&module, function, &unsigned) > 10,
            "{function}"
        );
    }
    let big = integer_pairs(&[
        i128::from(i64::MIN),
        -3_037_000_500,
        -1,
        0,
        2,
        3_037_000_499,
        i128::from(i64::MAX),
    ]);
    assert!(assert_agreement(&module, "game.Multiply64", &big) > 10);
    assert!(assert_agreement(&module, "game.Negate8", &integers(&INT8_EDGES)) == 8);
}

#[test]
fn wrapping_saturating_and_optional_arithmetic() {
    let module = compile_one(&[
        "function int8 Wrap(int8 first, int8 second) { return first.WrappingAdd(second) }",
        "function int8 WrapMultiply(int8 first, int8 second) { return first.WrappingMultiply(second) }",
        "function int8 Saturate(int8 first, int8 second) { return first.SaturatingAdd(second) }",
        "function int8 SaturateDown(int8 first, int8 second) { return first.SaturatingSubtract(second) }",
        "function uint8 SaturateUnsigned(uint8 first, uint8 second) { return first.SaturatingSubtract(second) }",
        "function int32 Checked(int8 first, int8 second)",
        "{",
        "    return match (first.CheckedMultiply(second))",
        "    {",
        "        Some(product) => int32.From(product)",
        "        None => -1000",
        "    }",
        "}",
    ]);
    let signed = integer_pairs(&INT8_EDGES);
    for function in [
        "game.Wrap",
        "game.WrapMultiply",
        "game.Saturate",
        "game.SaturateDown",
        "game.Checked",
    ] {
        assert_eq!(
            assert_agreement(&module, function, &signed),
            81,
            "{function}"
        );
    }
    assert_eq!(
        assert_agreement(
            &module,
            "game.SaturateUnsigned",
            &integer_pairs(&UINT8_EDGES)
        ),
        49
    );
}

#[test]
fn shifts_bits_and_logic() {
    let module = compile_one(&[
        "function int8 ShiftLeft(int8 value, uint8 amount) { return value << amount }",
        "function int8 ShiftRight(int8 value, uint8 amount) { return value >> amount }",
        "function uint8 ShiftRightUnsigned(uint8 value, uint8 amount) { return value >> amount }",
        "function uint8 Bits(uint8 first, uint8 second) { return (first & second) | (first ^ ~second) }",
        "function boolean Logic(int32 first, int32 second)",
        "{",
        "    return (first != 0 && second / first > 1) || !(second == 3)",
        "}",
    ]);
    let shifts: Vec<Vec<Value>> = INT8_EDGES
        .iter()
        .flat_map(|value| {
            (0..9).map(move |amount| vec![Value::Integer(*value), Value::Integer(amount)])
        })
        .collect();
    assert_eq!(assert_agreement(&module, "game.ShiftLeft", &shifts), 72);
    assert_eq!(assert_agreement(&module, "game.ShiftRight", &shifts), 72);
    let unsigned_shifts: Vec<Vec<Value>> = UINT8_EDGES
        .iter()
        .flat_map(|value| {
            (0..8).map(move |amount| vec![Value::Integer(*value), Value::Integer(amount)])
        })
        .collect();
    assert_eq!(
        assert_agreement(&module, "game.ShiftRightUnsigned", &unsigned_shifts),
        56
    );
    assert_eq!(
        assert_agreement(&module, "game.Bits", &integer_pairs(&UINT8_EDGES)),
        49
    );
    assert_eq!(
        assert_agreement(&module, "game.Logic", &integer_pairs(&[-3, 0, 1, 3, 7])),
        25
    );
}

#[test]
fn conversions() {
    let module = compile_one(&[
        "function int64 Widen(int8 value) { return int64.From(value) }",
        "function int32 Narrow(int64 value)",
        "{",
        "    return match (int16.TryFrom(value))",
        "    {",
        "        Some(narrow) => int32.From(narrow)",
        "        None => 99999",
        "    }",
        "}",
        "function int64 NarrowUnsigned(int64 value)",
        "{",
        "    return match (uint8.TryFrom(value))",
        "    {",
        "        Some(narrow) => int64.From(narrow)",
        "        None => -1",
        "    }",
        "}",
        "function int64 Truncate(float64 value)",
        "{",
        "    return match (int32.TryFrom(value))",
        "    {",
        "        Some(whole) => int64.From(whole)",
        "        None => -999",
        "    }",
        "}",
        "function float64 ToFloat(int32 value) { return float64.From(value) }",
        "function float64 Promote(float32 value) { return float64.From(value) }",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Widen", &integers(&INT8_EDGES)),
        9
    );
    let wide = [
        i128::from(i64::MIN),
        -40_000,
        -32_768,
        -32_769,
        -1,
        0,
        255,
        256,
        32_767,
        32_768,
        i128::from(i64::MAX),
    ];
    assert_eq!(
        assert_agreement(&module, "game.Narrow", &integers(&wide)),
        11
    );
    assert_eq!(
        assert_agreement(&module, "game.NarrowUnsigned", &integers(&wide)),
        11
    );
    let reals = [
        -2_147_483_649.0,
        -2_147_483_648.5,
        -2.7,
        -0.5,
        0.0,
        2.7,
        2_147_483_647.9,
        2_147_483_648.0,
        f64::NAN,
        f64::INFINITY,
    ];
    assert_eq!(
        assert_agreement(&module, "game.Truncate", &floats(&reals)),
        10
    );
    assert_eq!(
        assert_agreement(
            &module,
            "game.ToFloat",
            &integers(&[i128::from(i32::MIN), -1, 0, 7, i128::from(i32::MAX)])
        ),
        5
    );
    assert_eq!(
        assert_agreement(&module, "game.Promote", &floats(&[-1.5, 0.1, 3.25, 1e30])),
        4
    );
}

#[test]
fn floats_round_like_the_interpreter() {
    let module = compile_one(&[
        "function float32 Mix(float32 first, float32 second) { return first * 0.1 + second / 3.0 - first % second }",
        "function float64 Mix64(float64 first, float64 second) { return first * 0.1 + second / 3.0 - first % second }",
        "function boolean Less(float64 first, float64 second) { return first < second || first == second }",
    ]);
    let values = [-7.5, -0.0, 0.1, 1.0, 3.0, 1e10, f64::NAN];
    let mut pairs = Vec::new();
    for first in values {
        for second in values {
            pairs.push(vec![Value::Float(first), Value::Float(second)]);
        }
    }
    assert_eq!(assert_agreement(&module, "game.Mix", &pairs), 49);
    assert_eq!(assert_agreement(&module, "game.Mix64", &pairs), 49);
    assert_eq!(assert_agreement(&module, "game.Less", &pairs), 49);
}

#[test]
fn structs_enums_and_calls() {
    let module = compile_one(&[
        "struct Vector2",
        "{",
        "    float32 x",
        "    float32 y",
        "}",
        "",
        "enum Shape",
        "{",
        "    Point",
        "    Circle(int32 radius)",
        "    Box(Vector2 corner, int16 depth)",
        "}",
        "",
        "function Vector2 Add(Vector2 first, Vector2 second)",
        "{",
        "    return Vector2{x: first.x + second.x, y: first.y + second.y}",
        "}",
        "",
        "function Shape MakeShape(int32 kind)",
        "{",
        "    if (kind == 0)",
        "    {",
        "        return Shape.Point",
        "    }",
        "    if (kind < 0)",
        "    {",
        "        return Shape.Circle(-kind)",
        "    }",
        "    return Shape.Box(Vector2{x: 1.5, y: 2.0}, 7)",
        "}",
        "",
        "function int32 Measure(int32 kind)",
        "{",
        "    return match (MakeShape(kind))",
        "    {",
        "        Point => 0",
        "        Circle(radius) => radius * 2",
        "        Box(corner, depth) => int32.From(depth) + 100",
        "    }",
        "}",
        "",
        "/// Составное значение меняется в цикле: параметр блока копируется при каждом переходе.",
        "function float32 Walk(int32 steps)",
        "{",
        "    var position = Vector2{x: 0.0, y: 0.0}",
        "    var previous = position",
        "    for (let step in 0..steps)",
        "    {",
        "        let next = Add(position, Vector2{x: 1.0, y: 0.5})",
        "        previous = position",
        "        position = next",
        "    }",
        "    return position.x * 10.0 + position.y + previous.x",
        "}",
        "",
        "function int32 Fibonacci(int32 index)",
        "{",
        "    if (index < 2)",
        "    {",
        "        return index",
        "    }",
        "    return Fibonacci(index - 1) + Fibonacci(index - 2)",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Measure", &integers(&[-5, -1, 0, 1, 9])),
        5
    );
    assert_eq!(
        assert_agreement(&module, "game.Walk", &integers(&[0, 1, 2, 10, 100])),
        5
    );
    assert_eq!(
        assert_agreement(&module, "game.Fibonacci", &integers(&[0, 1, 2, 10, 20])),
        5
    );
}

#[test]
fn generic_copies_and_mutable_structs() {
    let module = compile_one(&[
        "struct Counter",
        "{",
        "    int64 total",
        "    int64 steps",
        "}",
        "",
        "extend Counter",
        "{",
        "    function void Count(exclusive this, int64 amount)",
        "    {",
        "        this.total = this.total + amount",
        "        this.steps = this.steps + 1",
        "    }",
        "}",
        "",
        "function T Larger<Comparable T>(T first, T second)",
        "{",
        "    if (first > second)",
        "    {",
        "        return first",
        "    }",
        "    return second",
        "}",
        "",
        "function int64 Run(int64 limit)",
        "{",
        "    mutable Counter counter = Counter{total: 0, steps: 0}",
        "    mutable int64 index = 0",
        "    int64 three = 3",
        "    while (index < limit) maximum_iterations 1000",
        "    {",
        "        counter.Count(Larger(index, three))",
        "        index = index + 1",
        "    }",
        "    if (Larger(2.5, 1.0) > 2.0)",
        "    {",
        "        return counter.total * 1000 + counter.steps",
        "    }",
        "    return -1",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Run", &integers(&[0, 1, 5, 100, 1000])),
        5
    );
}
