//! Машинный код обязан давать те же ответы, что интерпретатор IR (эталон смысла языка).
//! Каждая функция выполняется тремя способами — интерпретатором, машинным кодом Cranelift и
//! своего генератора (`x86_code`) — на многих входах, и ответы сравниваются.
//! Входы, на которых программа останавливается, проверяются в тестах `flick run`
//! (остановка машинного кода завершает процесс).

// Нужен перевод в машинный код (возможность `compiler`, она включена по умолчанию).
#![cfg(feature = "compiler")]

use intermediate_representation::Module;
use interpreter::{Machine, Value};
use name_resolution::{ProgramFile, resolve_names};
use native_execution::{CodeGenerator, CompiledProgram, NativeValue};
use source_files::SourceFile;
use type_checking::check_types;

fn compile(files: &[(&str, &str)]) -> Module {
    let source_files: Vec<SourceFile> = files
        .iter()
        .map(|(name, text)| SourceFile::new(*name, *text))
        .collect();
    let parsed: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    for file in &parsed {
        // Предупреждения разбора (привычный ввод) не мешают сверке — только ошибки.
        let syntax_errors: Vec<_> = file
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == diagnostics::Severity::Error)
            .collect();
        assert!(syntax_errors.is_empty(), "syntax errors: {syntax_errors:?}");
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
    // Структура ветвлений для видеокарты — у каждой функции до оптимизаций.
    for function in &module.functions {
        if let Err(error) = intermediate_representation::check_structure(function) {
            panic!("`{}` is not structured: {error}", function.name);
        }
    }
    optimization::optimize_module(&mut module);
    module
}

/// Модуль до оптимизаций (для сравнения ответов оптимизированного с исходным).
fn compile_unoptimized(lines: &[&str]) -> Module {
    let text = format!("module game\n\n{}\n", lines.join("\n"));
    let source_file = SourceFile::new("main.flick", text.as_str());
    let parsed = parser::parse(&source_file);
    let program_files = [ProgramFile {
        source_file: &source_file,
        tree: &parsed.tree,
    }];
    let program = resolve_names(&program_files);
    let typed = check_types(&program_files, &program);
    lowering::lower_program(&program_files, &program, &typed).module
}

/// Оптимизации не меняют ответов: интерпретатор на исходном и на оптимизированном модуле
/// даёт одно и то же (и остановки — те же). Возвращает число сравнений.
fn assert_optimization_keeps_answers(
    lines: &[&str],
    function: &str,
    inputs: &[Vec<Value>],
) -> usize {
    let original = compile_unoptimized(lines);
    let optimized = compile_one(lines);
    let original_id = original.function_by_name(function).expect("function");
    let optimized_id = optimized.function_by_name(function).expect("function");
    for arguments in inputs {
        let before = Machine::new(&original).call(original_id, arguments.clone());
        let after = Machine::new(&optimized).call(optimized_id, arguments.clone());
        let same = match (&before, &after) {
            (Ok(Value::Float(first)), Ok(Value::Float(second))) => {
                first.to_bits() == second.to_bits() || (first.is_nan() && second.is_nan())
            }
            (Ok(first), Ok(second)) => first == second,
            // Та же остановка (подробности сообщения у оптимизированного могут быть другими).
            (Err(first), Err(second)) => {
                std::mem::discriminant(first) == std::mem::discriminant(second)
            }
            _ => false,
        };
        assert!(
            same,
            "`{function}` with {arguments:?}: {before:?} before optimization, {after:?} after"
        );
    }
    inputs.len()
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
    // Свой генератор кода — третьим: он переводит всё, что выполняет процессор.
    let own = CompiledProgram::compile_with(module, id, CodeGenerator::Own)
        .unwrap_or_else(|error| panic!("`{function}`: the own generator failed: {error}"));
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
            is_same(&native(&expected), &actual),
            "`{function}` with {arguments:?}: the interpreter gives {expected:?}, machine code {actual:?}"
        );
        let actual = own
            .run(&native_arguments)
            .unwrap_or_else(|error| panic!("`{function}` failed (own code): {error}"));
        assert!(
            is_same(&native(&expected), &actual),
            "`{function}` with {arguments:?}: the interpreter gives {expected:?}, own machine code {actual:?}"
        );
        compared += 1;
    }
    compared
}

/// Равенство ответов; два NaN считаются одинаковыми ответами.
fn is_same(expected: &NativeValue, actual: &NativeValue) -> bool {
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
        Value::Text(value) => NativeValue::Text(value.to_string()),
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
fn c_style_increment_desugars_to_compound_assignment() {
    let module = compile_one(&[
        "function int32 Inc()",
        "{",
        "    var x = 5",
        "    x++",
        "    x--",
        "    x++",
        "    return x",
        "}",
        "function int32 Dec(int32 start)",
        "{",
        "    var x = start",
        "    x--",
        "    x--",
        "    return x",
        "}",
    ]);
    assert_eq!(assert_agreement(&module, "game.Inc", &[Vec::new()]), 1);
    assert!(assert_agreement(&module, "game.Dec", &integers(&[0, 5, 100, -7])) > 2);
    let mut machine = Machine::new(&module);
    let inc = module.function_by_name("game.Inc").expect("функция есть");
    assert_eq!(
        machine.call(inc, Vec::new()).expect("без остановки"),
        Value::Integer(6)
    );
}

#[test]
fn lossless_widening_matches_explicit_conversion() {
    let module = compile_one(&[
        "function int64 Widen(int32 x)",
        "{",
        "    return x",
        "}",
        "function int64 Mixed(int32 a, int64 b)",
        "{",
        "    return a + b",
        "}",
        "function float64 ToFloat(float32 f)",
        "{",
        "    return f",
        "}",
        "function float64 IntToFloat(int16 n)",
        "{",
        "    return n",
        "}",
        "function int64 Unsigned(uint32 u)",
        "{",
        "    return u",
        "}",
        "function boolean Compare(int32 a, int64 b)",
        "{",
        "    return a < b",
        "}",
        "function int64 Assign(int32 x)",
        "{",
        "    var total = int64.From(0)",
        "    total = x",
        "    total += 5",
        "    return total",
        "}",
    ]);
    let inputs = integers(&[
        0,
        1,
        -1,
        7,
        1000,
        -1000,
        i128::from(i32::MAX),
        i128::from(i32::MIN),
    ]);
    assert!(assert_agreement(&module, "game.Widen", &inputs) > 5);
    assert!(assert_agreement(&module, "game.Assign", &inputs) > 5);
    let pairs = integer_pairs(&[0, 1, -1, 7, 1000, i128::from(i32::MAX)]);
    assert!(assert_agreement(&module, "game.Mixed", &pairs) > 10);
    assert!(assert_agreement(&module, "game.Compare", &pairs) > 10);
    assert!(
        assert_agreement(
            &module,
            "game.IntToFloat",
            &integers(&[0, 1, -1, 9, 32767, -32768])
        ) > 3
    );
    assert!(assert_agreement(&module, "game.Unsigned", &integers(&[0, 1, 4_000_000_000])) > 1);
    assert!(assert_agreement(&module, "game.ToFloat", &floats(&[0.0, 1.5, -2.5])) > 1);
}

#[test]
fn fields_with_defaults_can_be_omitted_in_literals() {
    let module = compile_one(&[
        "struct Body",
        "{",
        "    float32 x",
        "    float32 mass = 1.0",
        "    int32 hits = 0",
        "}",
        "function float32 Defaults()",
        "{",
        "    let b = Body{x: 5.0}",
        "    return b.x + b.mass + float32.FromNearest(b.hits)",
        "}",
        "function float32 Override()",
        "{",
        "    let b = Body{x: 5.0, mass: 2.5, hits: 3}",
        "    return b.x + b.mass + float32.FromNearest(b.hits)",
        "}",
        "function float32 AllDefaults()",
        "{",
        "    let b = Body{x: 0.0}",
        "    return b.mass",
        "}",
    ]);
    for function in ["game.Defaults", "game.Override", "game.AllDefaults"] {
        assert_eq!(
            assert_agreement(&module, function, &[Vec::new()]),
            1,
            "{function}"
        );
    }
    let mut machine = Machine::new(&module);
    let defaults = module
        .function_by_name("game.Defaults")
        .expect("функция есть");
    assert_eq!(
        machine.call(defaults, Vec::new()).expect("без остановки"),
        Value::Float(6.0)
    );
}

#[test]
fn typed_literals_shorthand_fields_and_zero_filled_arrays() {
    let module = compile_one(&[
        "struct Point",
        "{",
        "    float32 x",
        "    float32 y",
        "}",
        "function float32 Typed()",
        "{",
        "    let b = uint8{200}",
        "    let f = float64{1.5}",
        "    return float32.From(b) + float32.FromNearest(f)",
        "}",
        "function float32 Shorthand(float32 x, float32 y)",
        "{",
        "    let p = Point{y, x}",
        "    return p.x * 10.0 + p.y",
        "}",
        "function int32 ZeroNumbers()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        var values = match (frame.NewArray<uint8>(3))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        return int32.From(values[0]) + int32.From(values[2])",
        "    }",
        "}",
        "function boolean ZeroBools()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        var flags = match (frame.NewArray<boolean>(2))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return true",
        "        }",
        "        return flags[0]",
        "    }",
        "}",
    ]);
    assert_eq!(assert_agreement(&module, "game.Typed", &[Vec::new()]), 1);
    assert_eq!(
        assert_agreement(&module, "game.ZeroNumbers", &[Vec::new()]),
        1
    );
    assert_eq!(
        assert_agreement(&module, "game.ZeroBools", &[Vec::new()]),
        1
    );
    let pairs = [
        vec![Value::Float(3.0), Value::Float(4.0)],
        vec![Value::Float(0.0), Value::Float(9.0)],
    ];
    assert_eq!(assert_agreement(&module, "game.Shorthand", &pairs), 2);
    // Сокращение — по имени: `Point{y, x}` кладёт x в поле x, y в поле y.
    let mut machine = Machine::new(&module);
    let shorthand = module
        .function_by_name("game.Shorthand")
        .expect("функция есть");
    assert_eq!(
        machine
            .call(shorthand, vec![Value::Float(3.0), Value::Float(4.0)])
            .expect("без остановки"),
        Value::Float(34.0)
    );
}

#[test]
fn lambda_without_capture_runs_as_a_function_value() {
    let module = compile_one(&[
        "realtime function int32 Apply(int32 x, realtime function int32(int32) f)",
        "{",
        "    return f(x)",
        "}",
        "function int32 Check()",
        "{",
        "    return Apply(5, (a) => a * 2)",
        "}",
        "function int32 BlockBody()",
        "{",
        "    return Apply(7, (a) => { return a + 1 })",
        "}",
    ]);
    assert_eq!(assert_agreement(&module, "game.Check", &[Vec::new()]), 1);
    assert_eq!(
        assert_agreement(&module, "game.BlockBody", &[Vec::new()]),
        1
    );
    let mut machine = Machine::new(&module);
    let check = module.function_by_name("game.Check").expect("функция есть");
    assert_eq!(
        machine.call(check, Vec::new()).expect("без остановки"),
        Value::Integer(10)
    );
    let mut machine = Machine::new(&module);
    let block = module
        .function_by_name("game.BlockBody")
        .expect("функция есть");
    assert_eq!(
        machine.call(block, Vec::new()).expect("без остановки"),
        Value::Integer(8)
    );
}

#[test]
fn capturing_lambda_specializes_the_callee() {
    let module = compile_one(&[
        "realtime function int32 Apply(int32 x, realtime function int32(int32) f)",
        "{",
        "    return f(x)",
        "}",
        "realtime function int32 Twice(int32 x, realtime function int32(int32) f)",
        "{",
        "    return f(x) + f(x + 1)",
        "}",
        "realtime function T Pick<T>(T first, T second, realtime function boolean(T, T) before)",
        "{",
        "    return before(first, second) ? first : second",
        "}",
        "realtime function int32 Inner(int32 x, realtime function int32(int32) f)",
        "{",
        "    return f(x) + 1",
        "}",
        "realtime function int32 Outer(int32 x, realtime function int32(int32) f)",
        "{",
        "    return Inner(x, f) * 2",
        "}",
        "function int32 Forwarded()",
        "{",
        "    let bonus = 3",
        "    return Outer(4, (a) => a + bonus)",
        "}",
        "function int32 Check()",
        "{",
        "    let limit = 10",
        "    return Twice(5, (a) => a * limit)",
        "}",
        "function int32 BlockBody()",
        "{",
        "    let base = 3",
        "    var scale = 2",
        "    return Twice(4, (a) => {",
        "        let step = a + base",
        "        return step * scale",
        "    })",
        "}",
        "function int32 Generic()",
        "{",
        "    let bias = 2",
        "    return Pick(9, 4, (a, b) => a + bias < b)",
        "}",
        "function int32 FromParameter(int32 limit)",
        "{",
        "    return Apply(5, (a) => a + limit)",
        "}",
        "function int32 Snapshot()",
        "{",
        "    var limit = 1",
        "    let first = Apply(5, (a) => a + limit)",
        "    limit = 2",
        "    let second = Apply(5, (a) => a + limit)",
        "    return first * 100 + second",
        "}",
    ]);
    // Захваченное читается на месте аргумента; параметр-функция зовётся прямо, сколько угодно раз.
    assert_eq!(assert_agreement(&module, "game.Check", &[Vec::new()]), 1);
    assert_eq!(
        assert_agreement(&module, "game.BlockBody", &[Vec::new()]),
        1
    );
    assert_eq!(assert_agreement(&module, "game.Generic", &[Vec::new()]), 1);
    assert_eq!(
        assert_agreement(
            &module,
            "game.FromParameter",
            &[vec![Value::Integer(7)], vec![Value::Integer(-3)]]
        ),
        2
    );
    assert_eq!(assert_agreement(&module, "game.Snapshot", &[Vec::new()]), 1);
    // Проброс: Outer передаёт свой параметр-функцию Inner — разворачиваются оба.
    assert_eq!(
        assert_agreement(&module, "game.Forwarded", &[Vec::new()]),
        1
    );
    let mut machine = Machine::new(&module);
    let check = module.function_by_name("game.Check").expect("функция есть");
    assert_eq!(
        machine.call(check, Vec::new()).expect("без остановки"),
        Value::Integer(110)
    );
    let mut machine = Machine::new(&module);
    let block = module
        .function_by_name("game.BlockBody")
        .expect("функция есть");
    assert_eq!(
        machine.call(block, Vec::new()).expect("без остановки"),
        Value::Integer(30)
    );
    let mut machine = Machine::new(&module);
    let generic = module
        .function_by_name("game.Generic")
        .expect("функция есть");
    assert_eq!(
        machine.call(generic, Vec::new()).expect("без остановки"),
        Value::Integer(4)
    );
    let mut machine = Machine::new(&module);
    let snapshot = module
        .function_by_name("game.Snapshot")
        .expect("функция есть");
    assert_eq!(
        machine.call(snapshot, Vec::new()).expect("без остановки"),
        Value::Integer(607)
    );
    let mut machine = Machine::new(&module);
    let forwarded = module
        .function_by_name("game.Forwarded")
        .expect("функция есть");
    assert_eq!(
        machine.call(forwarded, Vec::new()).expect("без остановки"),
        Value::Integer(16)
    );
}

#[test]
fn mutating_captures_reach_the_caller() {
    let module = compile_one(&[
        "realtime function int32 Apply(int32 x, realtime function int32(int32) f)",
        "{",
        "    return f(x)",
        "}",
        "realtime function int32 Twice(int32 x, realtime function int32(int32) f)",
        "{",
        "    return f(x) + f(x + 1)",
        "}",
        "function int32 Counter()",
        "{",
        "    var count = 0",
        "    let sum = Twice(5, (a) => {",
        "        count += 1",
        "        return a + count",
        "    })",
        "    return sum * 10 + count",
        "}",
        "function int32 BumpInner(exclusive int32 total)",
        "{",
        "    let done = Apply(1, (a) => {",
        "        total += a",
        "        return total",
        "    })",
        "    return done + total",
        "}",
        "function int32 Bump(int32 start)",
        "{",
        "    var total = start",
        "    return BumpInner(total)",
        "}",
        "function int32 Nested()",
        "{",
        "    var count = 0",
        "    let outer = Apply(10, (a) => {",
        "        let inner = Apply(a, (b) => {",
        "            count += 1",
        "            return b + count",
        "        })",
        "        return inner + count",
        "    })",
        "    return outer * 10 + count",
        "}",
    ]);
    // Счётчик меняется на каждом вызове лямбды и виден вызывающему после вызова.
    assert_eq!(assert_agreement(&module, "game.Counter", &[Vec::new()]), 1);
    // Захват exclusive-параметра вызывающего: указатель едет через две копии.
    assert_eq!(
        assert_agreement(&module, "game.Bump", &[vec![Value::Integer(10)]]),
        1
    );
    // Вложенная лямбда меняет захват внешней: указатель проходит обе специализации.
    assert_eq!(assert_agreement(&module, "game.Nested", &[Vec::new()]), 1);
    let mut machine = Machine::new(&module);
    let counter = module
        .function_by_name("game.Counter")
        .expect("функция есть");
    assert_eq!(
        machine.call(counter, Vec::new()).expect("без остановки"),
        Value::Integer(142)
    );
    let mut machine = Machine::new(&module);
    let bump = module.function_by_name("game.Bump").expect("функция есть");
    assert_eq!(
        machine
            .call(bump, vec![Value::Integer(10)])
            .expect("без остановки"),
        Value::Integer(22)
    );
    let mut machine = Machine::new(&module);
    let nested = module
        .function_by_name("game.Nested")
        .expect("функция есть");
    assert_eq!(
        machine.call(nested, Vec::new()).expect("без остановки"),
        Value::Integer(121)
    );
}

#[test]
fn region_grow_array_extends_the_last_allocation() {
    let module = compile_one(&[
        "struct Pair",
        "{",
        "    int32 first",
        "    int32 second",
        "}",
        "function int32 InPlace()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        var values = match (frame.NewArray(2, 0))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        values[0] = 4",
        "        var grown = match (frame.GrowArray(values, 6, 0))",
        "        {",
        "            Ok(bigger) => bigger",
        "            Error(_) => return -2",
        "        }",
        "        if (grown.count != 6)",
        "        {",
        "            return -3",
        "        }",
        "        grown[5] = 9",
        "        return grown[0] * 10 + grown[5]",
        "    }",
        "}",
        "function int32 NotLast()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        var values = match (frame.NewArray(2, 0))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        var tail = match (frame.NewArray(2, 0))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        tail[0] = 1",
        "        match (frame.GrowArray(values, 6, 0))",
        "        {",
        "            Ok(_) => return 1",
        "            Error(MemoryError.RegionFull) => return 2",
        "        }",
        "    }",
        "}",
        "function int32 Full()",
        "{",
        "    region frame capacity 16",
        "    {",
        "        var values = match (frame.NewArray(2, 0))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        match (frame.GrowArray(values, 6, 0))",
        "        {",
        "            Ok(_) => return 1",
        "            Error(MemoryError.RegionFull) => return 2",
        "        }",
        "    }",
        "}",
        "function int32 Structs()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        var values = match (frame.NewArray(1, Pair{first: 1, second: 2}))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        var grown = match (frame.GrowArray(values, 3, Pair{first: 0, second: 0}))",
        "        {",
        "            Ok(bigger) => bigger",
        "            Error(_) => return -2",
        "        }",
        "        grown[2].first = 5",
        "        return grown[0].first * 10 + grown[2].first",
        "    }",
        "}",
    ]);
    // Рост на месте: данные те же, число новое; заполнитель заполнил новые места.
    assert_eq!(assert_agreement(&module, "game.InPlace", &[Vec::new()]), 1);
    // Не последнее выделение и нехватка места — понятный отказ, данные не тронуты.
    assert_eq!(assert_agreement(&module, "game.NotLast", &[Vec::new()]), 1);
    assert_eq!(assert_agreement(&module, "game.Full", &[Vec::new()]), 1);
    // Структуры заполняются элемент за элементом (не `rep stos`).
    assert_eq!(assert_agreement(&module, "game.Structs", &[Vec::new()]), 1);
    let mut machine = Machine::new(&module);
    let in_place = module
        .function_by_name("game.InPlace")
        .expect("функция есть");
    assert_eq!(
        machine.call(in_place, Vec::new()).expect("без остановки"),
        Value::Integer(49)
    );
    let mut machine = Machine::new(&module);
    let not_last = module
        .function_by_name("game.NotLast")
        .expect("функция есть");
    assert_eq!(
        machine.call(not_last, Vec::new()).expect("без остановки"),
        Value::Integer(2)
    );
    let mut machine = Machine::new(&module);
    let full = module.function_by_name("game.Full").expect("функция есть");
    assert_eq!(
        machine.call(full, Vec::new()).expect("без остановки"),
        Value::Integer(2)
    );
    let mut machine = Machine::new(&module);
    let structs = module
        .function_by_name("game.Structs")
        .expect("функция есть");
    assert_eq!(
        machine.call(structs, Vec::new()).expect("без остановки"),
        Value::Integer(15)
    );
}

#[test]
fn capturing_lambda_with_exclusive_parameter_changes_elements() {
    let module = compile_one(&[
        "realtime function void Bump(exclusive Array<int32> values, realtime function void(exclusive int32) action)",
        "{",
        "    for (exclusive int32 value in values)",
        "    {",
        "        action(value)",
        "    }",
        "}",
        "function int32 Check()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        var values = match (frame.NewArray(3, 0))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        let step = 5",
        "        Bump(values, (x) => { x = x + step })",
        "        return values[0] * 100 + values[1] * 10 + values[2]",
        "    }",
        "}",
    ]);
    // Параметр лямбды — exclusive: элемент меняется на месте, захват читается.
    assert_eq!(assert_agreement(&module, "game.Check", &[Vec::new()]), 1);
    let mut machine = Machine::new(&module);
    let check = module.function_by_name("game.Check").expect("функция есть");
    assert_eq!(
        machine.call(check, Vec::new()).expect("без остановки"),
        Value::Integer(555)
    );
}

#[test]
fn printing_composite_values_runs_on_every_executor() {
    let module = compile_one(&[
        "struct Point",
        "{",
        "    int32 x",
        "    int32 y",
        "}",
        "enum Shape",
        "{",
        "    Circle(float32)",
        "    Rect(Point, Point)",
        "    Empty",
        "}",
        "may_block function int32 Show(shared Region frame, Point point, Shape shape)",
        "{",
        "    var values = match (frame.NewArray(3, 0))",
        "    {",
        "        Ok(created) => created",
        "        Error(_) => return -1",
        "    }",
        "    values[1] = 9",
        "    Console.PrintLine(point)",
        "    Console.PrintLine(shape)",
        "    Console.PrintLine(values)",
        "    Console.PrintLine(Option.Some(point))",
        "    return point.x + point.y",
        "}",
        "function int32 Check()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        return Show(frame, Point{x: 2, y: 3}, Shape.Rect(Point{x: 1, y: 1}, Point{x: 4, y: 4}))",
        "    }",
        "}",
    ]);
    // Разложение печати исполняется без остановок на всех трёх; ответ — сумма полей.
    assert_eq!(assert_agreement(&module, "game.Check", &[Vec::new()]), 1);
    let mut machine = Machine::new(&module);
    let check = module.function_by_name("game.Check").expect("функция есть");
    assert_eq!(
        machine.call(check, Vec::new()).expect("без остановки"),
        Value::Integer(5)
    );
}

#[test]
fn try_wraps_the_error_into_the_functions_single_variant() {
    let module = compile_one(&[
        "enum FileError",
        "{",
        "    Missing",
        "}",
        "enum LoadError",
        "{",
        "    File(FileError)",
        "}",
        "function Result<int32, FileError> Read(boolean present)",
        "{",
        "    return present ? ok(5) : error(FileError.Missing)",
        "}",
        "function Result<int32, LoadError> Load(boolean present)",
        "{",
        "    let value = try Read(present)",
        "    return ok(value * 2)",
        "}",
        "function int32 Check(boolean present)",
        "{",
        "    match (Load(present))",
        "    {",
        "        Ok(value) => return value",
        "        Error(LoadError.File(_)) => return -1",
        "    }",
        "}",
    ]);
    for flag in [true, false] {
        assert_eq!(
            assert_agreement(&module, "game.Check", &[vec![Value::Boolean(flag)]]),
            1
        );
    }
    // Ошибка обёрнута именно в LoadError.File: вложенный шаблон совпал.
    let mut machine = Machine::new(&module);
    let check = module.function_by_name("game.Check").expect("функция есть");
    assert_eq!(
        machine
            .call(check, vec![Value::Boolean(false)])
            .expect("без остановки"),
        Value::Integer(-1)
    );
}

#[test]
fn pattern_in_condition_and_let_else_bind_names() {
    let module = compile_one(&[
        "function Option<int32> Find(boolean present, int32 value)",
        "{",
        "    return present ? Option.Some(value) : Option.None",
        "}",
        "function Option<int32> Next(int32 remaining)",
        "{",
        "    return remaining > 0 ? Option.Some(remaining) : Option.None",
        "}",
        "function int32 IfIs(boolean present)",
        "{",
        "    if (Find(present, 7) is Some(slot))",
        "    {",
        "        return slot * 10",
        "    }",
        "    return -1",
        "}",
        "function int32 IfIsElse(boolean present)",
        "{",
        "    if (Find(present, 7) is Some(slot))",
        "    {",
        "        return slot",
        "    }",
        "    else",
        "    {",
        "        return 99",
        "    }",
        "}",
        "function int32 IfIsAnd(boolean present)",
        "{",
        "    if (Find(present, 7) is Some(slot) && slot > 5)",
        "    {",
        "        return slot",
        "    }",
        "    return 0",
        "}",
        "function int32 LetElse(boolean present)",
        "{",
        "    let Some(slot) = Find(present, 7) else { return -1 }",
        "    return slot * 100",
        "}",
        "function int32 WhileIs()",
        "{",
        "    mutable int32 remaining = 3",
        "    mutable int32 total = 0",
        "    while (Next(remaining) is Some(step)) maximum_iterations 10",
        "    {",
        "        total += step",
        "        remaining -= 1",
        "    }",
        "    return total",
        "}",
    ]);
    for flag in [true, false] {
        let input = [vec![Value::Boolean(flag)]];
        for function in ["game.IfIs", "game.IfIsElse", "game.IfIsAnd", "game.LetElse"] {
            assert_eq!(assert_agreement(&module, function, &input), 1, "{function}");
        }
    }
    assert_eq!(assert_agreement(&module, "game.WhileIs", &[Vec::new()]), 1);
    // Имена шаблона привязаны: let-else даёт удвоенное значение, иначе — запасное.
    let mut machine = Machine::new(&module);
    let let_else = module
        .function_by_name("game.LetElse")
        .expect("функция есть");
    assert_eq!(
        machine
            .call(let_else, vec![Value::Boolean(true)])
            .expect("без остановки"),
        Value::Integer(700)
    );
    let mut machine = Machine::new(&module);
    assert_eq!(
        machine
            .call(let_else, vec![Value::Boolean(false)])
            .expect("без остановки"),
        Value::Integer(-1)
    );
}

#[test]
fn conditional_expression_evaluates_only_the_chosen_branch() {
    let module = compile_one(&[
        "function int32 Pick(boolean flag, int32 whenTrue, int32 whenFalse)",
        "{",
        "    return flag ? whenTrue : whenFalse",
        "}",
        "function int32 Counted(exclusive int32 calls)",
        "{",
        "    calls += 1",
        "    return 7",
        "}",
        "function int32 ShortCircuit(boolean flag)",
        "{",
        "    mutable int32 calls = 0",
        "    let value = flag ? 10 : Counted(calls)",
        "    return value * 100 + calls",
        "}",
        "function int32 Nested(boolean first, boolean second)",
        "{",
        "    return first ? 1 : (second ? 2 : 3)",
        "}",
        "function float32 Typed(boolean flag)",
        "{",
        "    return flag ? 1 : 2.5",
        "}",
    ]);
    let flags = [
        vec![Value::Boolean(true), Value::Integer(5), Value::Integer(9)],
        vec![Value::Boolean(false), Value::Integer(5), Value::Integer(9)],
    ];
    assert_eq!(assert_agreement(&module, "game.Pick", &flags), 2);
    for flag in [true, false] {
        assert_eq!(
            assert_agreement(&module, "game.ShortCircuit", &[vec![Value::Boolean(flag)]]),
            1
        );
        assert_eq!(
            assert_agreement(&module, "game.Typed", &[vec![Value::Boolean(flag)]]),
            1
        );
    }
    let pairs = [
        vec![Value::Boolean(true), Value::Boolean(true)],
        vec![Value::Boolean(false), Value::Boolean(true)],
        vec![Value::Boolean(false), Value::Boolean(false)],
    ];
    assert_eq!(assert_agreement(&module, "game.Nested", &pairs), 3);
    // Невыбранная ветвь не вычисляется: счётчик вызовов не тронут.
    let mut machine = Machine::new(&module);
    let function = module
        .function_by_name("game.ShortCircuit")
        .expect("функция есть");
    assert_eq!(
        machine
            .call(function, vec![Value::Boolean(true)])
            .expect("без остановки"),
        Value::Integer(1000)
    );
    let mut machine = Machine::new(&module);
    assert_eq!(
        machine
            .call(function, vec![Value::Boolean(false)])
            .expect("без остановки"),
        Value::Integer(701)
    );
}

#[test]
fn compound_assignment_matches_plain_arithmetic() {
    let module = compile_one(&[
        "function int32 Compound(int32 start, int32 step)",
        "{",
        "    var x = start",
        "    x += step",
        "    x -= 3",
        "    x *= 2",
        "    x /= 4",
        "    x %= 7",
        "    var bits = start",
        "    bits &= step",
        "    bits |= 1",
        "    bits ^= 3",
        "    bits <<= 2",
        "    bits >>= 1",
        "    return x * 1000 + bits",
        "}",
        "function index Slot(exclusive int32 calls)",
        "{",
        "    calls += 1",
        "    return index.FromChecked(calls - 1).Or(0)",
        "}",
        "function int32 Once()",
        "{",
        "    mutable int32 answer = 0",
        "    region frame capacity 1024",
        "    {",
        "        var values = match (frame.NewArray(3, 10))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        mutable int32 calls = 0",
        "        values[Slot(calls)] += 5",
        "        answer = values[0] * 100 + calls",
        "    }",
        "    return answer",
        "}",
        "function float32 Lanes()",
        "{",
        "    var position = vector3_float32.Filled(1.0)",
        "    position.x += 1.5",
        "    position.y *= 3.0",
        "    return position.x + position.y",
        "}",
        "struct Vec2",
        "{",
        "    float32 x",
        "    float32 y",
        "}",
        "extend Vec2",
        "{",
        "    operator(+) function Vec2 Add(this, Vec2 other)",
        "    {",
        "        return Vec2{x: this.x + other.x, y: this.y + other.y}",
        "    }",
        "}",
        "function float32 Overloaded()",
        "{",
        "    var total = Vec2{x: 1.0, y: 2.0}",
        "    total += Vec2{x: 10.0, y: 20.0}",
        "    return total.x + total.y",
        "}",
        "struct Body",
        "{",
        "    vector3_float32 position",
        "    vector3_float32 velocity",
        "}",
        "function float32 ColumnsField()",
        "{",
        "    mutable float32 answer = 0.0",
        "    region frame capacity 4096",
        "    {",
        "        let start = Body{position: vector3_float32.Filled(0.0), velocity: vector3_float32.Filled(1.0)}",
        "        var bodies = match (frame.NewColumns(4, start))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1.0",
        "        }",
        "        bodies[0].position += bodies[0].velocity.Scaled(0.5)",
        "        answer = bodies[0].position.x",
        "    }",
        "    return answer",
        "}",
    ]);
    let small = integer_pairs(&[0, 1, 2, 3, 5, 7, -1, -5]);
    assert!(assert_agreement(&module, "game.Compound", &small) > 30);
    for function in [
        "game.Once",
        "game.Lanes",
        "game.Overloaded",
        "game.ColumnsField",
    ] {
        assert_eq!(
            assert_agreement(&module, function, &[Vec::new()]),
            1,
            "{function}"
        );
    }
    // Место вычисляется один раз: `Slot` позван однажды, изменён первый элемент.
    let mut machine = Machine::new(&module);
    let once = module.function_by_name("game.Once").expect("функция есть");
    assert_eq!(
        machine.call(once, Vec::new()).expect("без остановки"),
        Value::Integer(1501)
    );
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
        // 32 бита делятся 32-битной командой, 64 — 64-битной; `MIN / -1` — остановка.
        "function int32 Divide32(int32 first, int32 second) { return first / second }",
        "function int32 Remainder32(int32 first, int32 second) { return first % second }",
        "function uint32 DivideUnsigned32(uint32 first, uint32 second) { return first / second }",
        "function uint32 RemainderUnsigned32(uint32 first, uint32 second) { return first % second }",
        "function int64 Divide64(int64 first, int64 second) { return first / second }",
        "function int64 Remainder64(int64 first, int64 second) { return first % second }",
        "function int16 Divide16(int16 first, int16 second) { return first / second }",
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
    let wide = integer_pairs(&[i128::from(i32::MIN), -7, -1, 0, 1, 3, i128::from(i32::MAX)]);
    for function in ["game.Divide32", "game.Remainder32"] {
        assert!(
            assert_agreement(&module, function, &wide) > 20,
            "{function}"
        );
    }
    let wide_unsigned =
        integer_pairs(&[0, 1, 3, 7, i128::from(u32::MAX) - 1, i128::from(u32::MAX)]);
    for function in ["game.DivideUnsigned32", "game.RemainderUnsigned32"] {
        assert!(
            assert_agreement(&module, function, &wide_unsigned) > 20,
            "{function}"
        );
    }
    for function in ["game.Divide64", "game.Remainder64"] {
        assert!(assert_agreement(&module, function, &big) > 20, "{function}");
    }
    let short = integer_pairs(&[-32768, -7, -1, 0, 1, 3, 32767]);
    assert!(assert_agreement(&module, "game.Divide16", &short) > 20);
}

#[test]
fn wrapping_saturating_and_optional_arithmetic() {
    let module = compile_one(&[
        "function int8 Wrap(int8 first, int8 second) { return first.AddWrapping(second) }",
        "function int8 WrapMultiply(int8 first, int8 second) { return first.MultiplyWrapping(second) }",
        "function int8 Saturate(int8 first, int8 second) { return first.AddSaturating(second) }",
        "function int8 SaturateDown(int8 first, int8 second) { return first.SubtractSaturating(second) }",
        "function uint8 SaturateUnsigned(uint8 first, uint8 second) { return first.SubtractSaturating(second) }",
        "function int32 Checked(int8 first, int8 second)",
        "{",
        "    return match (first.MultiplyChecked(second))",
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
        "    return match (int16.FromChecked(value))",
        "    {",
        "        Some(narrow) => int32.From(narrow)",
        "        None => 99999",
        "    }",
        "}",
        "function int64 NarrowUnsigned(int64 value)",
        "{",
        "    return match (uint8.FromChecked(value))",
        "    {",
        "        Some(narrow) => int64.From(narrow)",
        "        None => -1",
        "    }",
        "}",
        "function int64 Truncate(float64 value)",
        "{",
        "    return match (int32.FromChecked(value))",
        "    {",
        "        Some(whole) => int64.From(whole)",
        "        None => -999",
        "    }",
        "}",
        "function float64 ToFloat(int32 value) { return float64.From(value) }",
        "function float64 Promote(float32 value) { return float64.From(value) }",
        "function int64 TruncateSmall(float32 value)",
        "{",
        "    return match (int32.FromChecked(value))",
        "    {",
        "        Some(whole) => int64.From(whole)",
        "        None => -999",
        "    }",
        "}",
        "function int64 TruncateWide(float64 value)",
        "{",
        "    return match (int64.FromChecked(value))",
        "    {",
        "        Some(whole) => whole",
        "        None => -999",
        "    }",
        "}",
        "function uint64 TruncateUnsigned(float64 value)",
        "{",
        "    return match (uint64.FromChecked(value))",
        "    {",
        "        Some(whole) => whole",
        "        None => 7",
        "    }",
        "}",
        "function float64 WideToFloat(int64 value)",
        "{",
        "    return match (float64.FromChecked(value))",
        "    {",
        "        Some(real) => real",
        "        None => -0.5",
        "    }",
        "}",
        "function float32 WideToSmallFloat(int64 value)",
        "{",
        "    return match (float32.FromChecked(value))",
        "    {",
        "        Some(real) => real",
        "        None => -0.5",
        "    }",
        "}",
        "function float64 UnsignedToFloat(uint64 value)",
        "{",
        "    return match (float64.FromChecked(value))",
        "    {",
        "        Some(real) => real",
        "        None => -0.5",
        "    }",
        "}",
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
    // Границы, где максимум типа не записывается дробным числом точно.
    let edges = [
        -2_147_483_648.0,
        2_147_483_520.0,
        2_147_483_648.0,
        -9_223_372_036_854_775_808.0,
        9_223_372_036_854_774_784.0,
        9_223_372_036_854_775_808.0,
        18_446_744_073_709_549_568.0,
        18_446_744_073_709_551_616.0,
        -1.0,
    ];
    assert_eq!(
        assert_agreement(&module, "game.TruncateSmall", &floats(&edges)),
        9
    );
    assert_eq!(
        assert_agreement(&module, "game.TruncateWide", &floats(&edges)),
        9
    );
    assert_eq!(
        assert_agreement(&module, "game.TruncateUnsigned", &floats(&edges)),
        9
    );
    let wide_integers = [
        i128::from(i64::MIN),
        i128::from(i64::MIN) + 1,
        -(1 << 53) - 1,
        -(1 << 24) - 1,
        -1,
        0,
        1 << 24,
        (1 << 24) + 1,
        1 << 53,
        (1 << 53) + 1,
        i128::from(i64::MAX) - 511,
        i128::from(i64::MAX),
    ];
    assert_eq!(
        assert_agreement(&module, "game.WideToFloat", &integers(&wide_integers)),
        12
    );
    assert_eq!(
        assert_agreement(&module, "game.WideToSmallFloat", &integers(&wide_integers)),
        12
    );
    let unsigned = [
        0,
        1,
        1 << 53,
        (1 << 53) + 1,
        i128::from(u64::MAX) - 2047,
        i128::from(u64::MAX),
    ];
    assert_eq!(
        assert_agreement(&module, "game.UnsignedToFloat", &integers(&unsigned)),
        6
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

#[test]
fn regions_allocate_and_release() {
    let module = compile_one(&[
        "struct Particle",
        "{",
        "    float32 x",
        "    float32 speed",
        "    uint8 kind",
        "}",
        "",
        "function Result<uint64, MemoryError> SumOfDoubled(index count)",
        "{",
        "    region scratch capacity 1024",
        "    {",
        "        uint64 zero = 0",
        "        var numbers = try scratch.NewArray(count, zero)",
        "        mutable uint64 next = 1",
        "        for (exclusive uint64 number in numbers)",
        "        {",
        "            number = next * 2",
        "            next = next + 1",
        "        }",
        "        mutable uint64 total = 0",
        "        for (let number in numbers)",
        "        {",
        "            total = total + number",
        "        }",
        "        return ok(total)",
        "    }",
        "}",
        "",
        "function uint64 Sum(index count)",
        "{",
        "    return match (SumOfDoubled(count))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => 999999",
        "    }",
        "}",
        "",
        "/// Новый регион на каждом шаге, массивы структур, выход через `break`.",
        "function float32 Simulate(index rounds, index count)",
        "{",
        "    mutable float32 total = 0.0",
        "    for (let round in 0..rounds)",
        "    {",
        "        region frame capacity 4096",
        "        {",
        "            if (round == 50)",
        "            {",
        "                break",
        "            }",
        "            let start = Particle{x: 1.0, speed: 0.5, kind: 3}",
        "            match (frame.NewArray(count, start))",
        "            {",
        "                Ok(particles) =>",
        "                {",
        "                    var moving = particles",
        "                    for (exclusive Particle particle in moving)",
        "                    {",
        "                        particle.x = particle.x + particle.speed",
        "                    }",
        "                    for (let particle in moving)",
        "                    {",
        "                        total = total + particle.x",
        "                    }",
        "                }",
        "                Error(_) =>",
        "                {",
        "                    total = total - 1.0",
        "                }",
        "            }",
        "        }",
        "    }",
        "    return total",
        "}",
    ]);
    // 128 чисел по 8 байт ровно заполняют 1024 байта, 129 уже не помещаются.
    assert_eq!(
        assert_agreement(
            &module,
            "game.Sum",
            &integers(&[0, 1, 4, 127, 128, 129, 1_000_000])
        ),
        7
    );
    let pairs: Vec<Vec<Value>> = [(0, 5), (3, 10), (10, 1000), (100, 100), (2, 400)]
        .iter()
        .map(|(rounds, count)| vec![Value::Integer(*rounds), Value::Integer(*count)])
        .collect();
    assert_eq!(assert_agreement(&module, "game.Simulate", &pairs), 5);
}

#[test]
fn texts_are_constants_compared_by_bytes() {
    let module = compile_one(&[
        "constant Text Greeting = \"Hello, world\"",
        "",
        "function Text Describe(int32 code)",
        "{",
        "    return match (code)",
        "    {",
        "        0 => \"\"",
        "        1 => Greeting",
        "        2 => \"Привет\"",
        "        _ => \"unknown\"",
        "    }",
        "}",
        "",
        "function int32 Classify(Text command)",
        "{",
        "    return match (command)",
        "    {",
        "        \"\" => 0",
        "        \"jump\" => 1",
        "        \"crouch-and-reload\" => 2",
        "        _ => 3",
        "    }",
        "}",
        "",
        "function boolean Same(Text first, Text second)",
        "{",
        "    return first == second",
        "}",
        "",
        "function boolean Different(Text first, Text second)",
        "{",
        "    return first != second",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Describe", &integers(&[0, 1, 2, 3])),
        4
    );
    let texts = |values: &[&str]| -> Vec<Vec<Value>> {
        values
            .iter()
            .map(|value| vec![Value::Text((*value).into())])
            .collect()
    };
    assert_eq!(
        assert_agreement(
            &module,
            "game.Classify",
            &texts(&[
                "",
                "jump",
                "jum",
                "jumps",
                "crouch-and-reload",
                "crouch-and-reloaD",
                "Ж"
            ])
        ),
        7
    );
    let pairs: Vec<Vec<Value>> = [
        ("", ""),
        ("a", ""),
        ("abcdefgh", "abcdefgh"),
        ("abcdefgh", "abcdefgx"),
        ("abcdefghi", "abcdefghi"),
        ("abcdefghi", "abcdefghj"),
        ("xbcdefghijklmnopq", "abcdefghijklmnopq"),
        ("Привет", "Привет"),
    ]
    .iter()
    .map(|(first, second)| vec![Value::Text((*first).into()), Value::Text((*second).into())])
    .collect();
    assert_eq!(assert_agreement(&module, "game.Same", &pairs), 8);
    assert_eq!(assert_agreement(&module, "game.Different", &pairs), 8);
}

#[test]
fn integer_minimum_maximum_and_absolute_match_the_interpreter() {
    let module = compile_one(&[
        "function int8 Smaller(int8 first, int8 second) { return first.Minimum(second) }",
        "function int8 Larger(int8 first, int8 second) { return first.Maximum(second) }",
        "function uint8 SmallerUnsigned(uint8 first, uint8 second) { return first.Minimum(second) }",
        "function uint8 LargerUnsigned(uint8 first, uint8 second) { return first.Maximum(second) }",
        "function int8 Absolute(int8 value) { return value.Absolute() }",
    ]);
    let signed = integer_pairs(&INT8_EDGES);
    let unsigned = integer_pairs(&UINT8_EDGES);
    assert_eq!(assert_agreement(&module, "game.Smaller", &signed), 81);
    assert_eq!(assert_agreement(&module, "game.Larger", &signed), 81);
    assert_eq!(
        assert_agreement(&module, "game.SmallerUnsigned", &unsigned),
        49
    );
    assert_eq!(
        assert_agreement(&module, "game.LargerUnsigned", &unsigned),
        49
    );
    // −128 — переполнение (модуля нет в int8), остальные восемь сравниваются.
    assert_eq!(
        assert_agreement(&module, "game.Absolute", &integers(&INT8_EDGES)),
        8
    );
    let absolute = module.function_by_name("game.Absolute").expect("Absolute");
    assert!(
        Machine::new(&module)
            .call(absolute, vec![Value::Integer(-128)])
            .is_err()
    );
}

#[test]
fn option_and_result_methods_match_the_interpreter() {
    let module = compile(&[(
        "main.flick",
        "module game\n\n\
         function Option<int32> Half(int32 value)\n{\n    if (value % 2 == 0)\n    {\n        return Option.Some(value / 2)\n    }\n    return Option.None\n}\n\n\
         function Result<int64, uint8> Checked(int32 value)\n{\n    if (value < 0)\n    {\n        return error(1)\n    }\n    return ok(int64.From(value) * 3)\n}\n\n\
         function int32 HalfOr(int32 value)\n{\n    return Half(value).Or(-100)\n}\n\n\
         function boolean HasHalf(int32 value)\n{\n    return Half(value).IsSome() && !Half(value).IsNone()\n}\n\n\
         function int64 TripleOr(int32 value)\n{\n    return Checked(value).Or(7)\n}\n\n\
         function boolean Failed(int32 value)\n{\n    return Checked(value).IsError() && !Checked(value).IsOk()\n}\n",
    )]);
    let values = integers(&[-7, -2, 0, 1, 4, 9, 1000]);
    for function in [
        "game.HalfOr",
        "game.HasHalf",
        "game.TripleOr",
        "game.Failed",
    ] {
        assert_eq!(
            assert_agreement(&module, function, &values),
            7,
            "{function}"
        );
    }
    let half_or = module.function_by_name("game.HalfOr").expect("HalfOr");
    let answer = |value| {
        Machine::new(&module)
            .call(half_or, vec![Value::Integer(value)])
            .expect("HalfOr")
    };
    assert_eq!(answer(8), Value::Integer(4));
    assert_eq!(answer(9), Value::Integer(-100));
}

/// Сколько обращений к элементам функция делает без проверки границ и сколько — с ней.
fn bounds_checks(module: &Module, name: &str) -> (usize, usize) {
    let id = module.function_by_name(name).expect(name);
    let mut proven = 0;
    let mut checked = 0;
    for block in &module.functions[id.0].blocks {
        for instruction in &block.instructions {
            match instruction.operation {
                intermediate_representation::Operation::ArrayElementAddressInside { .. } => {
                    proven += 1;
                }
                intermediate_representation::Operation::ArrayElementAddress { .. } => {
                    checked += 1;
                }
                _ => {}
            }
        }
    }
    (proven, checked)
}

#[test]
fn bounds_checks_are_removed_only_where_proven() {
    let module = compile_one(&[
        "constant Array<int64> Numbers = [5, 7, 9, 11]",
        "constant Array<int64> Short = [1, 2]",
        "",
        "function int64 Sum(index limit)",
        "{",
        "    let values = Numbers[0..limit]",
        "    mutable int64 total = 0",
        "    for (let place in 0..values.count)",
        "    {",
        "        total = total + values[place]",
        "    }",
        "    return total",
        "}",
        "",
        "function int64 OtherArray(index limit)",
        "{",
        "    let values = Numbers[0..limit]",
        "    let other = Short",
        "    mutable int64 total = 0",
        "    for (let place in 0..values.count)",
        "    {",
        "        total = total + other[place]",
        "    }",
        "    return total",
        "}",
        "",
        "function int64 NextOne(index limit)",
        "{",
        "    let values = Numbers[0..limit]",
        "    mutable int64 total = 0",
        "    for (let place in 0..values.count)",
        "    {",
        "        total = total + values[place + 1]",
        "    }",
        "    return total",
        "}",
        "",
        "function int64 Guarded(index place)",
        "{",
        "    let values = Numbers",
        "    if (place < values.count)",
        "    {",
        "        return values[place]",
        "    }",
        "    if (values.count > place)",
        "    {",
        "        return 1",
        "    }",
        "    return values[place]",
        "}",
        "",
        "function int64 OneTooFar(index limit)",
        "{",
        "    let values = Numbers[0..limit]",
        "    mutable int64 total = 0",
        "    mutable index place = 0",
        "    while (place <= values.count) maximum_iterations 8",
        "    {",
        "        total = total + values[place]",
        "        place = place + 1",
        "    }",
        "    return total",
        "}",
    ]);
    assert_eq!(bounds_checks(&module, "game.Sum"), (1, 0));
    assert_eq!(bounds_checks(&module, "game.OtherArray"), (0, 1));
    assert_eq!(bounds_checks(&module, "game.NextOne"), (0, 1));
    // `values[place]` после `return` под условием — без проверки; последнее — вне условия.
    assert_eq!(bounds_checks(&module, "game.Guarded"), (1, 1));
    assert_eq!(bounds_checks(&module, "game.OneTooFar"), (0, 1));
    let limits = integers(&[0, 1, 2, 3, 4]);
    for function in [
        "game.Sum",
        "game.OtherArray",
        "game.NextOne",
        "game.OneTooFar",
    ] {
        assert_agreement(&module, function, &limits);
    }
    assert_eq!(
        assert_agreement(&module, "game.Guarded", &integers(&[0, 1, 2, 3])),
        4
    );
    // Выход за границы остаётся остановкой там, где проверка осталась.
    let one_too_far = module.function_by_name("game.OneTooFar").unwrap();
    assert!(matches!(
        Machine::new(&module).call(one_too_far, vec![Value::Integer(2)]),
        Err(interpreter::Trap::IndexOutOfBounds { .. })
    ));
}

#[test]
fn scaled_sums_are_one_address_computation() {
    // `2·x + 1`, `4·x + y`, `8·y + x` без проверки переполнения: произведение, которое нужно
    // только сложению, выводится вместе с ним одной `lea`.
    let module = compile_one(&[
        "function uint64 Scaled(uint64 x)",
        "{",
        "    let y = x ^ 12345",
        "    let first = x.MultiplyWrapping(2).AddWrapping(1)",
        "    let second = x.MultiplyWrapping(4).AddWrapping(y)",
        "    let third = y.AddWrapping(x.MultiplyWrapping(8))",
        "    let fourth = uint64.From(2).MultiplyWrapping(y).AddWrapping(4294967295)",
        "    return first ^ (second << 1) ^ (third << 2) ^ (fourth << 3)",
        "}",
    ]);
    let values = integers(&[0, 1, 2, 3, 1000, 4294967296, 9223372036854775807, 77777]);
    assert_eq!(assert_agreement(&module, "game.Scaled", &values), 8);
}

#[test]
fn one_comparison_serves_several_selections_and_late_stores() {
    // Одно сравнение — условие двух `select` (меньшее и большее): `cmp` + `cmov` у
    // каждого. Доказанный адрес `values[i]` считается до чтения соседа, а пишется после:
    // запись сливается с ним (массив и номер доживают до записи).
    let module = compile_one(&[
        "function int64 Order(int64 first, int64 second)",
        "{",
        "    mutable int64 low = second",
        "    mutable int64 high = first",
        "    if (first < second)",
        "    {",
        "        low = first",
        "        high = second",
        "    }",
        "    return low * 1000 + high",
        "}",
        "",
        "function Result<int64, MemoryError> SpreadIn(index count)",
        "{",
        "    region scratch capacity 4096",
        "    {",
        "        var values = try scratch.NewArray(count, int64.From(3))",
        "        for (index i in 0..values.count)",
        "        {",
        "            values[i] = int64.FromWrapping(i) * 7 - 20",
        "        }",
        "        for (index i in 0..values.count)",
        "        {",
        "            values[i] = values[(i + 1) % values.count] * 2 + values[i]",
        "        }",
        "        mutable int64 total = 0",
        "        for (let value in values)",
        "        {",
        "            total = total.MultiplyWrapping(31).AddWrapping(value)",
        "        }",
        "        return ok(total)",
        "    }",
        "}",
        "",
        "function int64 Spread(index count)",
        "{",
        "    return match (SpreadIn(count))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => -1",
        "    }",
        "}",
    ]);
    assert_eq!(
        assert_agreement(
            &module,
            "game.Order",
            &integer_pairs(&[-5, 0, 3, 3, 100, -100])
        ),
        36
    );
    assert_eq!(
        assert_agreement(&module, "game.Spread", &integers(&[1, 2, 3, 10, 57])),
        5
    );
}

#[test]
fn values_live_through_inner_loops_give_their_registers_to_them() {
    // Внешнее состояние (`c`–`h`, `total`) живёт через внутренний цикл, но в нём не нужно:
    // внутри цикла его регистры берут значения цикла, на выходах (по условию и по `break`)
    // оно читается обратно.
    let module = compile_one(&[
        "function uint64 Pressure(uint64 seed)",
        "{",
        "    mutable uint64 a = seed + 1",
        "    mutable uint64 b = seed.MultiplyWrapping(3)",
        "    mutable uint64 c = seed ^ 85",
        "    mutable uint64 d = seed + 7",
        "    mutable uint64 e = seed.MultiplyWrapping(5)",
        "    mutable uint64 f = seed ^ 170",
        "    mutable uint64 g = seed + 11",
        "    mutable uint64 h = seed.MultiplyWrapping(7)",
        "    mutable uint64 total = 0",
        "    for (index outer in 0..4)",
        "    {",
        "        mutable uint64 x = a",
        "        mutable uint64 y = b",
        "        mutable uint64 z = 0",
        "        mutable uint64 w = 1",
        "        mutable uint64 v = 2",
        "        for (index inner in 0..6)",
        "        {",
        "            x = x.MultiplyWrapping(31).AddWrapping(y)",
        "            y = y ^ (x >> 3)",
        "            z = z.AddWrapping(x ^ y)",
        "            w = w.MultiplyWrapping(3) ^ z",
        "            v = v.AddWrapping(w >> 1)",
        "            if (v % 7 == 3)",
        "            {",
        "                break",
        "            }",
        "        }",
        "        total = total.AddWrapping(x ^ y ^ z ^ w ^ v)",
        "        a = a.AddWrapping(c)",
        "        c = c ^ d",
        "        d = d.AddWrapping(e)",
        "        e = e ^ f",
        "        f = f.AddWrapping(g)",
        "        g = g ^ h",
        "        h = h.AddWrapping(total)",
        "        b = b.AddWrapping(a)",
        "    }",
        "    return total ^ a ^ b ^ c ^ d ^ e ^ f ^ g ^ h",
        "}",
    ]);
    let seeds = integers(&[0, 1, 2, 3, 17, 1000, 123456789, 9876543210]);
    assert_eq!(assert_agreement(&module, "game.Pressure", &seeds), 8);
}

#[test]
fn new_loop_state_waits_for_the_last_read_of_the_old() {
    // `next` вычислено, пока старое `x` ещё читается: команда `next` переносится ниже этого
    // чтения и занимает регистр `x` (без пересылки на каждом шаге). Ответы — те же.
    let module = compile_one(&[
        "function uint32 Escape(float32 real)",
        "{",
        "    let imaginary = real * 0.5",
        "    var x = 0.0",
        "    var y = 0.0",
        "    var count = uint32.From(0)",
        "    while (count < 50 && x * x + y * y <= 4.0) maximum_iterations 50",
        "    {",
        "        let next = x * x - y * y + real",
        "        y = 2.0 * x * y + imaginary",
        "        x = next",
        "        count = count + 1",
        "    }",
        "    return count",
        "}",
        "",
        "function uint64 Mix(uint64 seed)",
        "{",
        "    mutable uint64 a = seed",
        "    mutable uint64 b = seed ^ 12345",
        "    mutable uint64 c = seed.MultiplyWrapping(7)",
        "    for (index step in 0..20)",
        "    {",
        "        let next = (a ^ c).MultiplyWrapping(31)",
        "        c = c.AddWrapping(a >> 3)",
        "        b = b ^ (a << 5) ^ c",
        "        a = next",
        "    }",
        "    return a ^ b ^ c",
        "}",
    ]);
    let points = floats(&[-2.0, -1.5, -0.75, -0.5, -0.1, 0.0, 0.25, 0.3, 0.5, 1.0]);
    assert_eq!(assert_agreement(&module, "game.Escape", &points), 10);
    let seeds = integers(&[0, 1, 2, 3, 17, 1000, 123456789, 9876543210]);
    assert_eq!(assert_agreement(&module, "game.Mix", &seeds), 8);
    // В теле цикла `Escape` оба новых значения (`y` и `x`) стоят после удвоения старого `x`.
    let escape = &module.functions[module.function_by_name("game.Escape").expect("Escape").0];
    let float_sum =
        |instruction: &intermediate_representation::Instruction| match instruction.operation {
            intermediate_representation::Operation::Binary {
                operator: intermediate_representation::BinaryOperator::Add,
                left,
                right,
                ..
            } if escape.value_types[instruction.result.0]
                == intermediate_representation::IrType::Float32 =>
            {
                Some(left == right)
            }
            _ => None,
        };
    let sums_after_doubling = escape
        .blocks
        .iter()
        .find_map(|block| {
            let doubling = block
                .instructions
                .iter()
                .position(|instruction| float_sum(instruction) == Some(true))?;
            Some(
                block.instructions[doubling + 1..]
                    .iter()
                    .filter(|instruction| float_sum(instruction) == Some(false))
                    .count(),
            )
        })
        .expect("the loop doubles `x`");
    assert_eq!(sums_after_doubling, 2);
}

#[test]
fn indices_below_the_length_of_a_constant_table_need_no_check() {
    // Постоянная таблица из 4 элементов: `x & 3`, `(x >> 62)`, `x % 4` в неё всегда
    // попадают, `x & 7` — нет.
    let module = compile_one(&[
        "constant Array<int64> Table = [5, 7, 9, 11]",
        "",
        "function int64 Masked(uint64 x)",
        "{",
        "    let table = Table",
        "    return table[index.From(x & 3)] + table[index.From(x >> 62)] * 10 + table[index.From(x % 4)] * 100",
        "}",
        "",
        "function int64 Wide(uint64 x)",
        "{",
        "    let table = Table",
        "    return table[index.From(x & 7)]",
        "}",
        "",
        "function int64 Bytes(uint8 byte)",
        "{",
        "    let table = Table",
        "    return table[index.From(byte >> 6)]",
        "}",
    ]);
    assert_eq!(bounds_checks(&module, "game.Masked"), (3, 0));
    assert_eq!(bounds_checks(&module, "game.Wide"), (0, 1));
    assert_eq!(bounds_checks(&module, "game.Bytes"), (1, 0));
    let values = integers(&[0, 1, 2, 3, 5, 6, 7, 1000, 9223372036854775807]);
    assert_eq!(assert_agreement(&module, "game.Masked", &values), 9);
    assert_eq!(assert_agreement(&module, "game.Wide", &values), 5);
    assert_eq!(
        assert_agreement(&module, "game.Bytes", &integers(&[0, 63, 64, 128, 255])),
        5
    );
}

#[test]
fn bounds_checks_follow_from_earlier_checks() {
    let module = compile_one(&[
        "constant Array<int64> Numbers = [5, 7, 9, 11]",
        "",
        "function int64 PickLarger(index place)",
        "{",
        "    let values = Numbers",
        "    let left = values[place]",
        "    let right = values[place + 1]",
        "    mutable index chosen = place",
        "    if (left < right)",
        "    {",
        "        chosen = place + 1",
        "    }",
        "    return values[chosen] * 10",
        "}",
        "",
        "function int64 Wrapped(index step)",
        "{",
        "    let values = Numbers",
        "    return values[step % values.count] + values[(step / 2) & 1]",
        "}",
        "",
        "function int64 GuardedLoop(index place, index times)",
        "{",
        "    let values = Numbers",
        "    mutable int64 total = 0",
        "    if (place < values.count)",
        "    {",
        "        for (let _ in 0..times)",
        "        {",
        "            total = total + values[place]",
        "        }",
        "    }",
        "    return total",
        "}",
        "",
        "function int64 Descend(index start)",
        "{",
        "    let values = Numbers",
        "    mutable int64 total = values[start]",
        "    mutable index hole = start",
        "    while (hole < 2) maximum_iterations 8",
        "    {",
        "        let child = hole * 2 + 1",
        "        total = total + values[child]",
        "        hole = child",
        "    }",
        "    return total * 100 + values[hole]",
        "}",
    ]);
    // Выбор из двух проверенных номеров — без проверки.
    assert_eq!(bounds_checks(&module, "game.PickLarger"), (1, 2));
    // `% count` меньше `count`; `(x / 2) & 1` не больше 1 — меньше длины постоянной таблицы.
    assert_eq!(bounds_checks(&module, "game.Wrapped"), (2, 0));
    // Условие перед циклом верно и на каждом его шаге.
    assert_eq!(bounds_checks(&module, "game.GuardedLoop"), (1, 0));
    // `hole` — либо `start`, либо `child`: оба проверены.
    assert_eq!(bounds_checks(&module, "game.Descend"), (1, 2));
    let places = integers(&[0, 1, 2, 3, 4, 7]);
    assert_eq!(assert_agreement(&module, "game.PickLarger", &places), 3);
    assert_eq!(
        assert_agreement(&module, "game.Wrapped", &integers(&[0, 1, 2, 5, 9, 1000])),
        6
    );
    assert_eq!(assert_agreement(&module, "game.Descend", &places), 4);
    assert_eq!(
        assert_agreement(
            &module,
            "game.GuardedLoop",
            &integer_pairs(&[0, 1, 3, 4, 9])
        ),
        25
    );
    let call = |name: &str, arguments: Vec<Value>| {
        let function = module.function_by_name(name).expect(name);
        Machine::new(&module).call(function, arguments)
    };
    // values[1] = 7 < values[2] = 9: выбран 2 → 90; у 3 соседа нет — остановка.
    assert_eq!(
        call("game.PickLarger", vec![Value::Integer(1)]),
        Ok(Value::Integer(90))
    );
    assert!(matches!(
        call("game.PickLarger", vec![Value::Integer(3)]),
        Err(interpreter::Trap::IndexOutOfBounds { .. })
    ));
    // 0 → 1 → 3: (5 + 7 + 11)·100 + 11.
    assert_eq!(
        call("game.Descend", vec![Value::Integer(0)]),
        Ok(Value::Integer(2311))
    );
}

#[test]
fn repeated_loads_see_every_write_that_may_change_them() {
    let module = compile_one(&[
        "struct Pair",
        "{",
        "    int64 first",
        "    int64 second",
        "}",
        "",
        "struct Bag",
        "{",
        "    Array<int64> items",
        "    int64 bonus",
        "}",
        "",
        "extend Bag",
        "{",
        "    function void Raise(exclusive this)",
        "    {",
        "        for (let place in 0..this.items.count)",
        "        {",
        "            this.items[place] = this.items[place] + this.bonus",
        "        }",
        "    }",
        "",
        "    function void Grow(exclusive this)",
        "    {",
        "        this.bonus = this.bonus + 1",
        "    }",
        "",
        "    function int64 RaiseTwice(exclusive this)",
        "    {",
        "        this.Raise()",
        "        let before = this.bonus",
        "        this.Grow()",
        "        this.Raise()",
        "        return before * 1000 + this.bonus * 100 + this.items[0] + this.items[1]",
        "    }",
        "}",
        "",
        "function int64 Fields(exclusive Pair pair, int64 value)",
        "{",
        "    pair.first = value",
        "    pair.second = value * 2",
        "    let first = pair.first",
        "    pair.first = first + pair.second",
        "    return pair.first * 10 + pair.second",
        "}",
        "",
        "function int64 WholeElements(int64 seed)",
        "{",
        "    region frame capacity 1024",
        "    {",
        "        var pairs = match (frame.NewArray(3, Pair{first: seed, second: 0}))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        mutable int64 total = 0",
        "        for (exclusive Pair pair in pairs)",
        "        {",
        "            pair.second = pair.first + 1",
        "            pairs[0] = Pair{first: total, second: 7}",
        "            total = total + pair.first * 10 + pair.second",
        "        }",
        "        var pair = Pair{first: 1, second: 2}",
        "        return total * 1000 + Fields(pair, seed)",
        "    }",
        "    return -2",
        "}",
        "",
        "function int64 Bags(int64 seed)",
        "{",
        "    region frame capacity 1024",
        "    {",
        "        var items = match (frame.NewArray(2, seed))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        var bag = Bag{items: items, bonus: 3}",
        "        return bag.RaiseTwice()",
        "    }",
        "    return -2",
        "}",
    ]);
    // В `Raise` ручка массива читается один раз, обращение — без проверки границ.
    assert_eq!(bounds_checks(&module, "game.Bag.Raise"), (1, 0));
    let seeds = integers(&[0, 1, 5, -4]);
    assert_eq!(assert_agreement(&module, "game.WholeElements", &seeds), 4);
    assert_eq!(assert_agreement(&module, "game.Bags", &seeds), 4);
    let call = |name: &str, seed: i128| {
        let function = module.function_by_name(name).expect(name);
        Machine::new(&module)
            .call(function, vec![Value::Integer(seed)])
            .expect(name)
    };
    // Первый шаг: pair = pairs[0]; запись `pairs[0] = {0, 7}` меняет и `pair`:
    // 0·10 + 7 = 7. Дальше элементы 1 и 2: (5·10 + 6)·2 = 112. Итог 119; Fields(5) = 160.
    assert_eq!(call("game.WholeElements", 5), Value::Integer(119_160));
    // Raise (+3), Grow (bonus 4), Raise (+4): элементы 1 + 7 = 8 каждый.
    assert_eq!(call("game.Bags", 1), Value::Integer(3000 + 400 + 16));
}

/// Сколько чтений памяти стоит в блоках, лежащих в цикле (блок достижим из самого себя).
fn loads_in_loops(module: &Module, name: &str) -> usize {
    let id = module.function_by_name(name).expect(name);
    let function = &module.functions[id.0];
    let successors: Vec<Vec<usize>> = function
        .blocks
        .iter()
        .map(|block| {
            block
                .terminator
                .targets()
                .iter()
                .map(|target| target.0)
                .collect()
        })
        .collect();
    let in_loop = |start: usize| {
        let mut seen = vec![false; successors.len()];
        let mut pending = successors[start].clone();
        while let Some(block) = pending.pop() {
            if block == start {
                return true;
            }
            if !seen[block] {
                seen[block] = true;
                pending.extend(successors[block].iter().copied());
            }
        }
        false
    };
    function
        .blocks
        .iter()
        .enumerate()
        .filter(|(index, _)| in_loop(*index))
        .flat_map(|(_, block)| &block.instructions)
        .filter(|instruction| {
            matches!(
                instruction.operation,
                intermediate_representation::Operation::Load { .. }
            )
        })
        .count()
}

#[test]
fn loop_invariants_move_out_only_when_safe() {
    let module = compile_one(&[
        "struct Bag",
        "{",
        "    Array<int64> items",
        "    int64 bonus",
        "}",
        "",
        "extend Bag",
        "{",
        "    function void Raise(exclusive this)",
        "    {",
        "        for (let place in 0..this.items.count)",
        "        {",
        "            this.items[place] = this.items[place] + this.bonus",
        "        }",
        "    }",
        "",
        "    function void RaiseGrowing(exclusive this)",
        "    {",
        "        for (let place in 0..this.items.count)",
        "        {",
        "            this.items[place] = this.items[place] + this.bonus",
        "            this.bonus = this.bonus + 1",
        "        }",
        "    }",
        "}",
        "",
        "function int64 Bags(int64 seed)",
        "{",
        "    region frame capacity 1024",
        "    {",
        "        var items = match (frame.NewArray(3, seed))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1",
        "        }",
        "        var bag = Bag{items: items, bonus: 2}",
        "        bag.Raise()",
        "        bag.RaiseGrowing()",
        "        return bag.items[0] * 10000 + bag.items[1] * 100 + bag.items[2] + bag.bonus",
        "    }",
        "}",
        "",
        "function int64 GuardedDivision(int64 total, int64 divisor)",
        "{",
        "    mutable int64 sum = 0",
        "    for (let step in 0..4)",
        "    {",
        "        if (divisor != 0)",
        "        {",
        "            sum = sum + total / divisor",
        "        }",
        "        sum = sum + int64.From(step)",
        "    }",
        "    return sum",
        "}",
        "",
        "function Option<int64> Maybe(int64 value)",
        "{",
        "    if (value > 0)",
        "    {",
        "        return Option.Some(value)",
        "    }",
        "    return Option.None",
        "}",
        "",
        "function int64 GuardedVariant(int64 value)",
        "{",
        "    let found = Maybe(value)",
        "    mutable int64 sum = 0",
        "    for (let step in 0..3)",
        "    {",
        "        match (found)",
        "        {",
        "            Some(inner) => sum = sum + inner",
        "            None => sum = sum - 1",
        "        }",
        "    }",
        "    return sum",
        "}",
    ]);
    // `this.bonus` читается перед циклом; в цикле — только элемент.
    assert_eq!(loads_in_loops(&module, "game.Bag.Raise"), 1);
    // Поле меняется в цикле — читается на каждом шаге (или берётся записанное).
    assert!(loads_in_loops(&module, "game.Bag.RaiseGrowing") >= 1);
    let seeds = integers(&[0, 1, 5, -4]);
    assert_eq!(assert_agreement(&module, "game.Bags", &seeds), 4);
    assert_eq!(
        assert_agreement(&module, "game.GuardedDivision", &integer_pairs(&[0, 7, -3])),
        9
    );
    assert_eq!(assert_agreement(&module, "game.GuardedVariant", &seeds), 4);
    let call = |name: &str, arguments: Vec<Value>| {
        let function = module.function_by_name(name).expect(name);
        Machine::new(&module).call(function, arguments).expect(name)
    };
    // 1 + 2 = 3 у всех, затем +2, +3, +4; bonus 5.
    assert_eq!(
        call("game.Bags", vec![Value::Integer(1)]),
        Value::Integer(5 * 10000 + 6 * 100 + 7 + 5)
    );
    // Деление на ноль не выполняется: оно под условием.
    assert_eq!(
        call(
            "game.GuardedDivision",
            vec![Value::Integer(7), Value::Integer(0)]
        ),
        Value::Integer(6)
    );
    assert_eq!(
        call("game.GuardedVariant", vec![Value::Integer(-1)]),
        Value::Integer(-3)
    );
}

#[test]
fn several_values_match_together() {
    let module = compile_one(&[
        "enum Mode",
        "{",
        "    Menu",
        "    Playing",
        "    Paused",
        "}",
        "",
        "function Mode ModeOf(int32 number)",
        "{",
        "    return match (number % 3)",
        "    {",
        "        0 => Mode.Menu",
        "        1 => Mode.Playing",
        "        _ => Mode.Paused",
        "    }",
        "}",
        "",
        "function Option<int32> Maybe(int32 number)",
        "{",
        "    if (number > 0)",
        "    {",
        "        return Option.Some(number)",
        "    }",
        "    return Option.None",
        "}",
        "",
        "function int32 Step(int32 mode, int32 key, int32 extra)",
        "{",
        "    return match (ModeOf(mode), key % 4, Maybe(extra), extra % 2 == 0)",
        "    {",
        "        (Menu, 0, _, _) => 10",
        "        (Playing, 1, Some(value), true) => 20 + value",
        "        (Playing, 1, Some(value), false) => 30 + value",
        "        (Paused, _, None, _) => 40",
        "        (current, 3, _, flag) => match (current, flag)",
        "        {",
        "            (Menu, true) => 50",
        "            (_, false) => 60",
        "            _ => 70",
        "        }",
        "        _ => 80",
        "    }",
        "}",
    ]);
    let mut inputs = Vec::new();
    for mode in 0..3 {
        for key in 0..4 {
            for extra in [-2, 0, 3, 4] {
                inputs.push(vec![
                    Value::Integer(mode),
                    Value::Integer(key),
                    Value::Integer(extra),
                ]);
            }
        }
    }
    assert_eq!(assert_agreement(&module, "game.Step", &inputs), 48);
    let step = module.function_by_name("game.Step").expect("Step");
    let answer = |mode: i128, key: i128, extra: i128| {
        Machine::new(&module)
            .call(
                step,
                vec![
                    Value::Integer(mode),
                    Value::Integer(key),
                    Value::Integer(extra),
                ],
            )
            .expect("Step")
    };
    assert_eq!(answer(0, 0, 0), Value::Integer(10));
    assert_eq!(answer(1, 1, 4), Value::Integer(24));
    assert_eq!(answer(1, 1, 3), Value::Integer(33));
    assert_eq!(answer(2, 2, 0), Value::Integer(40));
    assert_eq!(answer(0, 3, 4), Value::Integer(50));
    assert_eq!(answer(1, 3, 3), Value::Integer(60));
    assert_eq!(answer(2, 3, 4), Value::Integer(70));
    assert_eq!(answer(2, 2, 4), Value::Integer(80));
}

#[test]
fn floats_convert_to_narrow_integers() {
    let module = compile_one(&[
        "function int8 ToInt8(float32 value) { return int8.FromChecked(value).Or(99) }",
        "function uint8 ToUint8(float64 value) { return uint8.FromChecked(value).Or(99) }",
        "function int16 ToInt16(float64 value) { return int16.FromChecked(value).Or(99) }",
        "function uint16 ToUint16(float32 value) { return uint16.FromChecked(value).Or(99) }",
    ]);
    let values = floats(&[
        0.0,
        -0.0,
        1.9,
        -1.9,
        127.5,
        128.0,
        -128.9,
        -129.0,
        255.9,
        256.0,
        32767.0,
        32768.0,
        -32768.5,
        65535.0,
        65536.0,
        f64::INFINITY,
        f64::NAN,
    ]);
    for function in [
        "game.ToInt8",
        "game.ToUint8",
        "game.ToInt16",
        "game.ToUint16",
    ] {
        assert_eq!(
            assert_agreement(&module, function, &values),
            17,
            "{function}"
        );
    }
}

#[test]
fn float_bits_match_the_interpreter() {
    let module = compile_one(&[
        "function uint32 Bits32(float32 value) { return value.Bits() }",
        "function uint64 Bits64(float64 value) { return value.Bits() }",
        "function float32 FromBits32(uint32 raw) { return float32.FromBits(raw) }",
        "function float64 FromBits64(uint64 raw) { return float64.FromBits(raw) }",
        "function boolean RoundTrip(float32 value) { return float32.FromBits(value.Bits()) == value }",
    ]);
    let numbers = floats(&[0.0, -0.0, 1.5, -2.25, 1e10, f64::INFINITY, f64::NAN]);
    assert_eq!(assert_agreement(&module, "game.Bits32", &numbers), 7);
    assert_eq!(assert_agreement(&module, "game.Bits64", &numbers), 7);
    assert_eq!(assert_agreement(&module, "game.RoundTrip", &numbers), 7);
    let words = integers(&[0, 1, 0x3FC0_0000, 0x8000_0000, 0x7F80_0000, 0x7FC0_0000]);
    assert_eq!(assert_agreement(&module, "game.FromBits32", &words), 6);
    let wide = integers(&[0, 1, 0x3FF8_0000_0000_0000, 0x8000_0000_0000_0000]);
    assert_eq!(assert_agreement(&module, "game.FromBits64", &wide), 4);
    let call = |name: &str, value: Value| {
        let function = module.function_by_name(name).expect(name);
        Machine::new(&module)
            .call(function, vec![value])
            .expect(name)
    };
    assert_eq!(
        call("game.Bits32", Value::Float(1.5)),
        Value::Integer(0x3FC0_0000)
    );
    assert_eq!(
        call("game.Bits64", Value::Float(-0.0)),
        Value::Integer(0x8000_0000_0000_0000)
    );
    assert_eq!(
        call("game.FromBits32", Value::Integer(0x4049_0FDB)),
        Value::Float(f64::from(std::f32::consts::PI))
    );
}

#[test]
fn bit_counting_matches_the_interpreter_at_every_width() {
    let module = compile_one(&[
        "function int8 Ones8(int8 value) { return value.OnesCount() }",
        "function int8 Leading8(int8 value) { return value.LeadingZerosCount() }",
        "function int8 Trailing8(int8 value) { return value.TrailingZerosCount() }",
        "function uint16 Ones16(uint16 value) { return value.OnesCount() }",
        "function uint16 Leading16(uint16 value) { return value.LeadingZerosCount() }",
        "function uint16 Trailing16(uint16 value) { return value.TrailingZerosCount() }",
        "function int32 Ones32(int32 value) { return value.OnesCount() }",
        "function int32 Leading32(int32 value) { return value.LeadingZerosCount() }",
        "function int32 Trailing32(int32 value) { return value.TrailingZerosCount() }",
        "function uint64 Ones64(uint64 value) { return value.OnesCount() }",
        "function uint64 Leading64(uint64 value) { return value.LeadingZerosCount() }",
        "function uint64 Trailing64(uint64 value) { return value.TrailingZerosCount() }",
    ]);
    let widths: [(&str, Vec<i128>); 4] = [
        ("8", INT8_EDGES.to_vec()),
        ("16", vec![0, 1, 2, 0x80, 0x8000, 0xFFFF, 0x1234]),
        (
            "32",
            vec![0, 1, -1, i32::MIN.into(), i32::MAX.into(), 0x0F00, -256],
        ),
        (
            "64",
            vec![0, 1, u64::MAX.into(), 1 << 63, 0xF0_0000_0000, 12345],
        ),
    ];
    for (width, values) in widths {
        for kind in ["Ones", "Leading", "Trailing"] {
            let name = format!("game.{kind}{width}");
            assert_eq!(
                assert_agreement(&module, &name, &integers(&values)),
                values.len(),
                "{name}"
            );
        }
    }
    // Ответы по определению: у нуля — ширина типа, у −1 в int8 — восемь единиц.
    let call = |name: &str, value: i128| {
        let function = module.function_by_name(name).expect(name);
        Machine::new(&module)
            .call(function, vec![Value::Integer(value)])
            .expect(name)
    };
    assert_eq!(call("game.Leading64", 0), Value::Integer(64));
    assert_eq!(call("game.Trailing16", 0), Value::Integer(16));
    assert_eq!(call("game.Ones8", -1), Value::Integer(8));
    assert_eq!(call("game.Leading8", -1), Value::Integer(0));
    assert_eq!(call("game.Trailing32", 0x0F00), Value::Integer(8));
    assert_eq!(call("game.Leading16", 0x80), Value::Integer(8));
}

#[test]
fn float_math_matches_the_interpreter() {
    let module = compile_one(&[
        "function float32 Root32(float32 value) { return value.SquareRoot() }",
        "function float64 Root64(float64 value) { return value.SquareRoot() }",
        "function float64 Absolute(float64 value) { return value.Absolute() }",
        "function float32 Floor(float32 value) { return value.Floor() }",
        "function float64 Ceiling(float64 value) { return value.Ceiling() }",
        "function float64 Round(float64 value) { return value.Round() }",
        "function float32 Truncate(float32 value) { return value.Truncate() }",
        "function float64 Smaller(float64 first, float64 second) { return first.Minimum(second) }",
        "function float32 Larger(float32 first, float32 second) { return first.Maximum(second) }",
        // Ветвления по сравнению дробных (слитые `vucomis*` + `jcc`): NaN — «ложь», с `!` —
        // «истина».
        "function int32 Branches(float64 first, float64 second)",
        "{",
        "    mutable int32 bits = 0",
        "    if (first < second) { bits = bits + 1 }",
        "    if (first > second) { bits = bits + 2 }",
        "    if (first <= second) { bits = bits + 4 }",
        "    if (first >= second) { bits = bits + 8 }",
        "    if (!(first < second)) { bits = bits + 16 }",
        "    if (!(first >= second)) { bits = bits + 32 }",
        "    return bits",
        "}",
        // Выбор дробного по сравнению дробных (`vcmpss` + `vblendvps`).
        "function float64 PickLess(float64 a, float64 b)",
        "{",
        "    mutable float64 r = a",
        "    if (a < b)",
        "    {",
        "        r = b",
        "    }",
        "    return r",
        "}",
        "function float64 PickGreater(float64 a, float64 b)",
        "{",
        "    mutable float64 r = a",
        "    if (a > b)",
        "    {",
        "        r = b",
        "    }",
        "    return r",
        "}",
        "function float64 PickAtMost(float64 a, float64 b)",
        "{",
        "    mutable float64 r = a",
        "    if (a <= b)",
        "    {",
        "        r = b",
        "    }",
        "    return r",
        "}",
        "function float64 PickAtLeast(float64 a, float64 b)",
        "{",
        "    mutable float64 r = a",
        "    if (a >= b)",
        "    {",
        "        r = b",
        "    }",
        "    return r",
        "}",
        "function float64 PickEqual(float64 a, float64 b)",
        "{",
        "    mutable float64 r = a",
        "    if (a == b)",
        "    {",
        "        r = 7.0",
        "    }",
        "    return r",
        "}",
        "function float64 PickDifferent(float64 a, float64 b)",
        "{",
        "    mutable float64 r = a",
        "    if (a != b)",
        "    {",
        "        r = 7.0",
        "    }",
        "    return r",
        "}",
        "function float32 PickNarrow(float64 a, float64 b)",
        "{",
        "    mutable float32 r = 1.5",
        "    if (a < b)",
        "    {",
        "        r = 2.5",
        "    }",
        "    return r",
        "}",
        "function float64 PickByFlag(boolean flag, float64 a, float64 b)",
        "{",
        "    mutable float64 r = a",
        "    if (flag)",
        "    {",
        "        r = b",
        "    }",
        "    return r",
        "}",
    ]);
    let values = [
        -2.5,
        -1.5,
        -0.5,
        -0.0,
        0.0,
        0.49999997,
        0.5,
        1.5,
        2.5,
        2.0,
        1e10,
        -7.3,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    for function in [
        "game.Root32",
        "game.Root64",
        "game.Absolute",
        "game.Floor",
        "game.Ceiling",
        "game.Round",
        "game.Truncate",
    ] {
        assert_eq!(
            assert_agreement(&module, function, &floats(&values)),
            values.len(),
            "{function}"
        );
    }
    let pairs: Vec<Vec<Value>> = [
        (1.0, 2.0),
        (2.0, 1.0),
        (-0.0, 0.0),
        (0.0, -0.0),
        (f64::NAN, 1.0),
        (1.0, f64::NAN),
        (-3.5, f64::NEG_INFINITY),
    ]
    .iter()
    .map(|(first, second)| vec![Value::Float(*first), Value::Float(*second)])
    .collect();
    assert_eq!(assert_agreement(&module, "game.Smaller", &pairs), 7);
    assert_eq!(assert_agreement(&module, "game.Larger", &pairs), 7);
    assert_eq!(assert_agreement(&module, "game.Branches", &pairs), 7);
    for function in [
        "game.PickLess",
        "game.PickGreater",
        "game.PickAtMost",
        "game.PickAtLeast",
        "game.PickEqual",
        "game.PickDifferent",
        "game.PickNarrow",
    ] {
        assert_eq!(assert_agreement(&module, function, &pairs), 7, "{function}");
    }
    let flagged: Vec<Vec<Value>> = [true, false]
        .iter()
        .map(|flag| vec![Value::Boolean(*flag), Value::Float(1.5), Value::Float(-2.0)])
        .collect();
    assert_eq!(assert_agreement(&module, "game.PickByFlag", &flagged), 2);
}

#[test]
fn simd_vectors_match_the_interpreter() {
    let module = compile_one(&[
        "struct Particle",
        "{",
        "    vector3_float32 position",
        "    vector3_float32 velocity",
        "    vector2_float32 size",
        "}",
        "",
        "function vector3_float32 Make(float32 x, float32 y, float32 z)",
        "{",
        "    return vector3_float32{x: x, y: y, z: z}",
        "}",
        "",
        "function float32 Dot(float32 x, float32 y, float32 z)",
        "{",
        "    let first = Make(x, y, z)",
        "    let second = vector3_float32{x: 0.5, y: -2.0, z: 3.0}",
        "    return first.Dot(second)",
        "}",
        "",
        "function float32 Arithmetic(float32 x, float32 y, float32 z)",
        "{",
        "    let first = Make(x, y, z)",
        "    let second = vector3_float32.Filled(3.0)",
        "    let mixed = -(first + second) * first - second / first",
        "    return mixed.x + mixed.y * 10.0 + mixed.z * 100.0",
        "}",
        "",
        "function float32 Length(float32 x, float32 y, float32 z)",
        "{",
        "    return Make(x, y, z).Length()",
        "}",
        "",
        "function float32 Components(float32 x, float32 y, float32 z)",
        "{",
        "    var vector = vector4_float32{w: 4.0, z: z, y: y, x: x}",
        "    vector.y = vector.x * 2.0",
        "    vector.w = vector.w + vector.z",
        "    let limited = vector.Minimum(vector4_float32.Filled(5.0)).Maximum(vector4_float32.Filled(-5.0))",
        "    let positive = limited.Absolute().SquareRoot()",
        "    return positive.x + positive.y + positive.z + positive.w",
        "}",
        "",
        "/// Векторы в структурах и в массиве региона: память, выравнивание, `vector2` в 8 байтах.",
        "function float32 Simulate(index count, float32 step)",
        "{",
        "    region frame capacity 65536",
        "    {",
        "        let start = Particle{",
        "            position: vector3_float32.Filled(0.0),",
        "            velocity: vector3_float32{x: 1.0, y: 2.0, z: -1.0},",
        "            size: vector2_float32{x: 0.25, y: 0.5}",
        "        }",
        "        return match (frame.NewArray(count, start))",
        "        {",
        "            Ok(particles) => Advance(particles, step)",
        "            Error(_) => -1.0",
        "        }",
        "    }",
        "}",
        "",
        "function float32 Advance(Array<Particle> particles, float32 step)",
        "{",
        "    var moving = particles",
        "    mutable float32 total = 0.0",
        "    for (exclusive Particle particle in moving)",
        "    {",
        "        particle.position = particle.position + particle.velocity.Scaled(step)",
        "        particle.velocity.y = particle.velocity.y - 9.8 * step",
        "        particle.size.x = particle.size.x + step",
        "    }",
        "    for (let particle in moving)",
        "    {",
        "        total = total + particle.position.Dot(particle.velocity) + particle.size.x * particle.size.y",
        "    }",
        "    return total",
        "}",
    ]);
    let triples: Vec<Vec<Value>> = [
        (1.0, 2.0, 3.0),
        (-1.5, 0.25, 8.0),
        (0.0, 0.0, 0.0),
        (1e20, -1e20, 3.0),
        (0.1, 0.2, 0.3),
        (f64::NAN, 1.0, -1.0),
    ]
    .iter()
    .map(|(x, y, z)| vec![Value::Float(*x), Value::Float(*y), Value::Float(*z)])
    .collect();
    for function in [
        "game.Dot",
        "game.Arithmetic",
        "game.Length",
        "game.Components",
    ] {
        assert_eq!(
            assert_agreement(&module, function, &triples),
            triples.len(),
            "{function}"
        );
    }
    let runs: Vec<Vec<Value>> = [(0, 0.5), (1, 0.016), (7, 0.25), (100, 0.01), (5000, 0.1)]
        .iter()
        .map(|(count, step)| vec![Value::Integer(*count), Value::Float(*step)])
        .collect();
    assert_eq!(assert_agreement(&module, "game.Simulate", &runs), 5);
}

#[test]
fn device_registers_are_read_and_written_in_place() {
    let module = compile_one(&[
        "hardware_permissions",
        "{",
        "    map_device_registers",
        "}",
        "",
        "registers Device",
        "{",
        "    uint32 control at 0x0",
        "    {",
        "        bit enable at 0",
        "        bits mode at 4..7",
        "        bit interrupts at 31",
        "    }",
        "    read_only uint32 status at 0x4",
        "    {",
        "        bit ready at 0",
        "        bits count at 8..15",
        "    }",
        "    uint8 small at 0x8",
        "    {",
        "        bits low at 0..3",
        "        bits high at 4..7",
        "    }",
        "    uint64 wide at 0x10",
        "    {",
        "        bits top at 48..63",
        "    }",
        "    write_only uint16 doorbell at 0x18",
        "}",
        "",
        "touches_hardware function uint64 Exercise(uint64 address, uint32 mode, boolean enable)",
        "{",
        "    hardware",
        "    {",
        "        let device = Device.At(address)",
        "        device.control.Write(enable: enable, mode: mode)",
        "        device.control.Modify(interrupts: true)",
        "        device.small.Write(low: 3, high: 12)",
        "        device.small.Modify(low: 9)",
        "        device.wide.Write(top: 65535)",
        "        device.doorbell.WriteValue(513)",
        "        let control = device.control.Read()",
        "        let small = device.small.Read()",
        "        let status = device.status.Read()",
        "        mutable uint64 result = uint64.From(control.value)",
        "        if (control.enable && control.interrupts && !status.ready)",
        "        {",
        "            result = result + 1000000",
        "        }",
        "        result = result + uint64.From(control.mode) * 100",
        "        result = result + uint64.From(small.value) * 10000000000 + uint64.From(small.high)",
        "        return result + uint64.From(status.count) + device.wide.Read().value",
        "    }",
        "}",
    ]);
    // Каждый запуск получает свою обнулённую «память устройства»: интерпретатор тоже
    // начинает с нулей.
    let cases: [(i128, bool); 5] = [(0, false), (5, true), (15, true), (16, true), (7, false)];
    let mut devices: Vec<Vec<u64>> = cases.iter().map(|_| vec![0u64; 8]).collect();
    // Адрес берётся у изменяемой памяти: в неё пишет машинный код.
    let inputs: Vec<Vec<Value>> = cases
        .iter()
        .zip(devices.iter_mut())
        .map(|((mode, enable), device)| {
            vec![
                Value::Integer(device.as_mut_ptr() as i128),
                Value::Integer(*mode),
                Value::Boolean(*enable),
            ]
        })
        .collect();
    // Режим 16 не помещается в 4 бита: интерпретатор останавливается, этот случай пропущен.
    assert_eq!(assert_agreement(&module, "game.Exercise", &inputs), 4);
    // Машинный код писал в настоящую память: проверяем байты.
    let control = devices[1][0] as u32;
    assert_eq!(control, 1 | (5 << 4) | (1 << 31));
    let small = (devices[1][1] & 0xFF) as u8;
    assert_eq!(small, 9 | (12 << 4));
    assert_eq!(devices[1][2], 0xFFFF << 48);
    assert_eq!(devices[1][3] & 0xFFFF, 513);
}

#[test]
fn small_structs_travel_in_registers() {
    // Рекурсивные функции не встраиваются: структуры действительно идут через вызовы.
    let module = compile_one(&[
        "struct Mixed",
        "{",
        "    boolean flag",
        "    int64 count",
        "    float64 weight",
        "    vector3_float32 direction",
        "}",
        "",
        "struct Point",
        "{",
        "    float32 x",
        "    float32 y",
        "    float32 z",
        "}",
        "",
        "function Mixed Step(Mixed state, int64 depth)",
        "{",
        "    if (depth == 0)",
        "    {",
        "        return state",
        "    }",
        "    let next = Mixed{",
        "        flag: !state.flag,",
        "        count: state.count + depth,",
        "        weight: state.weight * 1.5,",
        "        direction: state.direction + vector3_float32.Filled(1.0)",
        "    }",
        "    return Step(next, depth - 1)",
        "}",
        "",
        "function Point Walk(Point point, int64 steps)",
        "{",
        "    if (steps == 0)",
        "    {",
        "        return point",
        "    }",
        "    return Walk(Point{x: point.y, y: point.z, z: point.x + 1.0}, steps - 1)",
        "}",
        "",
        "function float64 Run(int64 depth)",
        "{",
        "    let start = Mixed{flag: true, count: 1, weight: 2.0, direction: vector3_float32{x: 0.5, y: -1.0, z: 2.0}}",
        "    let finish = Step(start, depth)",
        "    let point = Walk(Point{x: 1.0, y: 2.0, z: 3.0}, depth)",
        "    mutable float64 total = finish.weight + float64.From(finish.direction.Dot(finish.direction))",
        "    total = total + float64.From(point.x * 100.0 + point.y * 10.0 + point.z)",
        "    if (finish.flag)",
        "    {",
        "        total = total + 1000000.0",
        "    }",
        "    let count = match (float64.FromChecked(finish.count))",
        "    {",
        "        Some(exact) => exact",
        "        None => 0.0",
        "    }",
        "    return total + 1000.0 * count",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Run", &integers(&[0, 1, 2, 5, 10])),
        5
    );
}

#[test]
fn processor_counter_grows_and_pause_waits() {
    let module = compile_one(&[
        "function int64 SpinAndCount(int64 rounds)",
        "{",
        "    let start = Processor.ReadTimestampCounter()",
        "    mutable int64 done = 0",
        "    while (done < rounds) maximum_iterations 1000",
        "    {",
        "        Processor.Pause()",
        "        done = done + 1",
        "    }",
        "    let finish = Processor.ReadTimestampCounter()",
        "    if (finish >= start)",
        "    {",
        "        return done",
        "    }",
        "    return -1",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.SpinAndCount", &integers(&[0, 1, 10, 500])),
        4
    );
}

#[test]
fn processor_features_agree_and_include_the_baseline() {
    // Биты возможностей одинаковы в интерпретаторе и машинном коде; AVX2 (бит 3) есть всегда.
    let module = compile_one(&[
        "function int64 Feature(int64 bit)",
        "{",
        "    let bits = Processor.Features()",
        "    if (bit < 0 || bit > 63)",
        "    {",
        "        return -1",
        "    }",
        "    let shift = uint64.FromWrapping(bit)",
        "    return int64.FromWrapping((bits >> shift) & 1)",
        "}",
    ]);
    assert_eq!(
        assert_agreement(
            &module,
            "game.Feature",
            &integers(&[0, 2, 3, 8, 13, 63, 64])
        ),
        7
    );
}

#[test]
fn choices_without_branches_agree() {
    // `if` без вычислений в ветвях становится `select`: результаты — как с ветвлением.
    let module = compile_one(&[
        "function int64 Choose(int64 value)",
        "{",
        "    mutable int64 larger = value",
        "    if (value < 7)",
        "    {",
        "        larger = 7",
        "    }",
        "    mutable float64 half = 0.5",
        "    if (value % 2 == 0)",
        "    {",
        "        half = -0.5",
        "    }",
        "    mutable boolean flag = false",
        "    if (value > 100)",
        "    {",
        "        flag = true",
        "    }",
        "    if (flag)",
        "    {",
        "        return larger * 2",
        "    }",
        "    if (half < 0.0)",
        "    {",
        "        return larger + 1",
        "    }",
        "    return larger",
        "}",
    ]);
    let optimized = module
        .functions
        .iter()
        .find(|function| function.name == "game.Choose")
        .unwrap();
    let selects = optimized
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter(|instruction| {
            matches!(
                instruction.operation,
                intermediate_representation::Operation::Select { .. }
            )
        })
        .count();
    assert!(selects >= 1, "{selects} selects");
    assert_eq!(
        assert_agreement(
            &module,
            "game.Choose",
            &integers(&[
                -5,
                0,
                1,
                6,
                7,
                8,
                101,
                102,
                i64::MAX as i128,
                i64::MIN as i128
            ])
        ),
        // `i64::MAX · 2` останавливает программу в обоих исполнителях.
        9
    );
}

#[test]
fn numbers_from_bytes_agree() {
    // Чтение и запись чисел байтами в обоих порядках; за концом — остановка в обоих.
    let module = compile_one(&[
        "function uint64 Mixed(index at)",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        uint8 zero = 0",
        "        match (frame.NewArray(16, zero))",
        "        {",
        "            Ok(made) =>",
        "            {",
        "                var bytes = made",
        "                for (let i in 0..bytes.count)",
        "                {",
        "                    bytes[i] = uint8.FromWrapping(i * 37 + 11)",
        "                }",
        "                bytes.WriteBigEndian16(at, 0xBEEF)",
        "                mutable uint64 total = uint64.From(bytes.ReadLittleEndian16(at))",
        "                total = total * 65536 + uint64.From(bytes.ReadBigEndian32(at))",
        "                total = total.MultiplyWrapping(31).AddWrapping(bytes.ReadLittleEndian64(at))",
        "                bytes.WriteLittleEndian32(at, 0xCAFEF00D)",
        "                return total.AddWrapping(bytes.ReadBigEndian64(at))",
        "            }",
        "            Error(_) => return 0",
        "        }",
        "    }",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Mixed", &integers(&[0, 3, 8, 9, 15, 16, 100])),
        3
    );
}

#[test]
fn match_guards_and_alternatives_agree() {
    let module = compile_one(&[
        "enum Shape",
        "{",
        "    Circle(float32 radius)",
        "    Point",
        "    Line(int32 length)",
        "}",
        "",
        "function int32 Classify(int32 value)",
        "{",
        "    let maybe = IfPositive(value)",
        "    let shape = match (value % 3)",
        "    {",
        "        0 => Shape.Point",
        "        1 => Shape.Line(value)",
        "        _ => Shape.Circle(1.0)",
        "    }",
        "    let kind = match (shape)",
        "    {",
        "        Point | Circle(_) => 100",
        "        Line(length) if length > 50 => 200",
        "        Line(_) => 300",
        "    }",
        "    return kind + match (maybe, Option.Some(value % 4))",
        "    {",
        "        (Some(a), Some(b)) if a % 4 == b && a > 10 => 1",
        "        (Some(_), None) | (None, Some(_)) => 2",
        "        _ => 3",
        "    }",
        "}",
        "",
        "function Option<int32> IfPositive(int32 value)",
        "{",
        "    if (value > 0)",
        "    {",
        "        return Option.Some(value)",
        "    }",
        "    return Option.None",
        "}",
    ]);
    assert_eq!(
        assert_agreement(
            &module,
            "game.Classify",
            &integers(&[-7, -1, 0, 1, 5, 11, 12, 52, 55, 100])
        ),
        10
    );
}

#[test]
fn memory_barrier_keeps_values_in_order() {
    let module = compile_one(&[
        "function int64 Fenced(int64 value)",
        "{",
        "    mutable int64 data = value",
        "    Processor.MemoryBarrier()",
        "    data = data * 2",
        "    Processor.MemoryBarrier()",
        "    return data + 1",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Fenced", &integers(&[0, 1, -7, 1000])),
        4
    );
}

#[test]
fn waiting_ends_by_condition_or_deadline() {
    let module = compile_one(&[
        "hardware_permissions",
        "{",
        "    map_device_registers",
        "}",
        "",
        "registers Device",
        "{",
        "    uint32 status at 0x0",
        "    {",
        "        bit ready at 0",
        "    }",
        "}",
        "",
        "function int32 Describe(Result<void, WaitError> outcome)",
        "{",
        "    return match (outcome)",
        "    {",
        "        Ok(_) => 1",
        "        Error(TimedOut) => 2",
        "    }",
        "}",
        "",
        "function int32 Wait(boolean ready, uint64 timeout)",
        "{",
        "    return Describe(Processor.WaitUntil(ready, timeoutMicroseconds: timeout))",
        "}",
        "",
        "touches_hardware function int32 WaitForDevice(uint64 address, boolean makeReady)",
        "{",
        "    hardware",
        "    {",
        "        let device = Device.At(address)",
        "        device.status.Write(ready: makeReady)",
        "        let outcome = Processor.WaitUntil(device.status.Read().ready, timeoutMicroseconds: 200)",
        "        return Describe(outcome)",
        "    }",
        "}",
    ]);
    let cases: Vec<Vec<Value>> = [(true, 0), (true, 1000), (false, 0), (false, 300)]
        .iter()
        .map(|(ready, timeout)| vec![Value::Boolean(*ready), Value::Integer(*timeout)])
        .collect();
    assert_eq!(assert_agreement(&module, "game.Wait", &cases), 4);
    let mut devices: Vec<Vec<u64>> = vec![vec![0u64; 2], vec![0u64; 2]];
    let inputs: Vec<Vec<Value>> = devices
        .iter_mut()
        .zip([true, false])
        .map(|(device, ready)| {
            vec![
                Value::Integer(device.as_mut_ptr() as i128),
                Value::Boolean(ready),
            ]
        })
        .collect();
    assert_eq!(assert_agreement(&module, "game.WaitForDevice", &inputs), 2);
}

#[test]
fn parallel_tasks_give_the_same_result() {
    let module = compile_one(&[
        "task void Double(exclusive int64 value)",
        "{",
        "    value = value * 2",
        "}",
        "",
        "task void AddTen(exclusive int64 value)",
        "{",
        "    value = value + 10",
        "}",
        "",
        "function int64 Frame(int64 start)",
        "{",
        "    var first = start",
        "    var second = start",
        "    parallel",
        "    {",
        "        Double(first)",
        "        AddTen(second)",
        "    }",
        "    return first * 1000 + second",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Frame", &integers(&[0, 1, -7, 1000])),
        4
    );
}

#[test]
fn parallel_tasks_share_nothing_and_agree() {
    let module = compile_one(&[
        "struct Settings",
        "{",
        "    float32 scale",
        "    int64 offset",
        "}",
        "",
        "task void Accumulate(exclusive Array<int64> values, Settings settings, vector2_float32 bias)",
        "{",
        "    for (exclusive int64 value in values)",
        "    {",
        "        value = value + settings.offset",
        "    }",
        "    values[0] = values[0] + 1000",
        "}",
        "",
        "task void Square(exclusive Array<int64> values)",
        "{",
        "    for (exclusive int64 value in values)",
        "    {",
        "        value = value * value",
        "    }",
        "}",
        "",
        "task void Nested(exclusive Array<int64> left, exclusive Array<int64> right)",
        "{",
        "    parallel",
        "    {",
        "        Square(left)",
        "        Square(right)",
        "    }",
        "}",
        "",
        "function int64 Sum(shared Array<int64> values)",
        "{",
        "    mutable int64 total = 0",
        "    for (let value in values)",
        "    {",
        "        total = total + value",
        "    }",
        "    return total",
        "}",
        "",
        "function Result<int64, MemoryError> Run(index count)",
        "{",
        "    region frame capacity 1048576",
        "    {",
        "        int64 seven = 7",
        "        var first = try frame.NewArray(count + 1, seven)",
        "        var second = try frame.NewArray(count + 2, seven)",
        "        var third = try frame.NewArray(count + 3, seven)",
        "        var fourth = try frame.NewArray(count + 4, seven)",
        "        var fifth = try frame.NewArray(count + 5, seven)",
        "        let settings = Settings{scale: 2.0, offset: 3}",
        "        parallel",
        "        {",
        "            Accumulate(first, settings, vector2_float32{x: 1.0, y: 2.0})",
        "            Square(second)",
        "            Nested(third, fourth)",
        "            Accumulate(fifth, settings, vector2_float32.Filled(0.5))",
        "        }",
        "        return ok(Sum(first) + Sum(second) * 10 + Sum(third) * 100 + Sum(fourth) * 1000 + Sum(fifth) * 10000)",
        "    }",
        "}",
        "",
        "function int64 Frame(index count)",
        "{",
        "    return match (Run(count))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => -1",
        "    }",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Frame", &integers(&[0, 1, 10, 1000])),
        4
    );
}

/// Сравнивает вывод (`Console.Print`) интерпретатора и машинного кода.
fn assert_same_output(module: &Module, function: &str, arguments: &[Value]) -> String {
    let id = module
        .function_by_name(function)
        .unwrap_or_else(|| panic!("there is no function `{function}`"));
    let mut machine = Machine::new(module);
    machine
        .call(id, arguments.to_vec())
        .unwrap_or_else(|trap| panic!("`{function}` stopped: {trap}"));
    let expected = machine.output().to_string();
    let program = CompiledProgram::compile(module, id)
        .unwrap_or_else(|error| panic!("`{function}` does not compile: {error}"));
    let native_arguments: Vec<NativeValue> = arguments.iter().map(native).collect();
    let (_, actual) = program
        .run_capturing_output(&native_arguments)
        .unwrap_or_else(|error| panic!("`{function}` failed: {error}"));
    assert_eq!(expected, actual, "`{function}` prints differently");
    actual
}

#[test]
fn printing_matches_character_for_character() {
    let module = compile_one(&[
        "may_block function void Show(int64 number, float64 real)",
        "{",
        "    Console.PrintLine(\"Привет, Flick!\")",
        "    Console.Print(\"number = \")",
        "    Console.PrintLine(number)",
        "    uint64 big = 18446744073709551615",
        "    Console.PrintLine(big)",
        "    int8 small = -128",
        "    Console.PrintLine(small)",
        "    Console.PrintLine(real)",
        "    float32 tenth = 0.1",
        "    Console.PrintLine(tenth)",
        "    Console.PrintLine(1.0)",
        "    Console.PrintLine(number > 0)",
        "    Console.PrintLine(vector3_float32{x: 1.0, y: -2.5, z: 0.1})",
        "    Console.PrintLine(vector2_float32.Filled(3.0))",
        "    Console.PrintLine()",
        "    Console.Print(1.0 / 0.0)",
        "    Console.Print(\" \")",
        "    Console.PrintLine(-1.0 / 0.0)",
        "}",
    ]);
    let output = assert_same_output(
        &module,
        "game.Show",
        &[Value::Integer(-42), Value::Float(2.5e-7)],
    );
    assert_eq!(
        output,
        "Привет, Flick!\nnumber = -42\n18446744073709551615\n-128\n2.5e-7\n0.1\n1.0\nfalse\n<1.0, -2.5, 0.1>\n<3.0, 3.0>\n\ninf -inf\n"
    );
}

#[test]
fn texts_are_built_in_regions_and_parsed() {
    let module = compile_one(&[
        "may_block function void Report(int32 score, index capacity)",
        "{",
        "    region frame capacity capacity",
        "    {",
        "        match (frame.TextOf(score))",
        "        {",
        "            Ok(digits) =>",
        "            {",
        "                match (frame.Concatenate(\"Счёт: \", digits))",
        "                {",
        "                    Ok(line) =>",
        "                    {",
        "                        Console.PrintLine(line)",
        "                        Console.PrintLine(line.byteCount)",
        "                    }",
        "                    Error(_) => Console.PrintLine(\"нет места для строки\")",
        "                }",
        "                match (int32.Parse(digits))",
        "                {",
        "                    Some(back) => Console.PrintLine(back == score)",
        "                    None => Console.PrintLine(\"не число\")",
        "                }",
        "            }",
        "            Error(_) => Console.PrintLine(\"нет места для числа\")",
        "        }",
        "        float32 tenth = 0.1",
        "        match (frame.TextOf(tenth))",
        "        {",
        "            Ok(text) => Console.PrintLine(text)",
        "            Error(_) => Console.PrintLine(\"-\")",
        "        }",
        "        match (frame.TextOf(vector2_float32{x: 1.5, y: -2.0}))",
        "        {",
        "            Ok(text) => Console.PrintLine(text)",
        "            Error(_) => Console.PrintLine(\"-\")",
        "        }",
        "        match (frame.TextOf(score > 0))",
        "        {",
        "            Ok(text) => Console.PrintLine(text)",
        "            Error(_) => Console.PrintLine(\"-\")",
        "        }",
        "    }",
        "}",
        "",
        "may_block function void Numbers()",
        "{",
        "    match (uint8.Parse(\"255\"))",
        "    {",
        "        Some(value) => Console.PrintLine(value)",
        "        None => Console.PrintLine(\"нет\")",
        "    }",
        "    match (uint8.Parse(\"256\"))",
        "    {",
        "        Some(value) => Console.PrintLine(value)",
        "        None => Console.PrintLine(\"нет\")",
        "    }",
        "    match (int64.Parse(\"-9223372036854775808\"))",
        "    {",
        "        Some(value) => Console.PrintLine(value)",
        "        None => Console.PrintLine(\"нет\")",
        "    }",
        "    match (float64.Parse(\"2.5e3\"))",
        "    {",
        "        Some(value) => Console.PrintLine(value)",
        "        None => Console.PrintLine(\"нет\")",
        "    }",
        "    match (float32.Parse(\"abc\"))",
        "    {",
        "        Some(value) => Console.PrintLine(value)",
        "        None => Console.PrintLine(\"нет\")",
        "    }",
        "    Console.PrintLine(\"ёж\".byteCount)",
        "}",
    ]);
    let roomy = assert_same_output(
        &module,
        "game.Report",
        &[Value::Integer(-1234), Value::Integer(256)],
    );
    assert_eq!(roomy, "Счёт: -1234\n15\ntrue\n0.1\n<1.5, -2.0>\nfalse\n");
    // 5 байтов числа помещаются, строке (ещё 15) места нет, «0.1» (3) занимает остаток.
    let tight = assert_same_output(
        &module,
        "game.Report",
        &[Value::Integer(-1234), Value::Integer(8)],
    );
    assert_eq!(tight, "нет места для строки\ntrue\n0.1\n-\n-\n");
    let numbers = assert_same_output(&module, "game.Numbers", &[]);
    assert_eq!(numbers, "255\nнет\n-9223372036854775808\n2500.0\nнет\n4\n");
}

#[test]
fn constant_tables_slices_and_copies() {
    let module = compile_one(&[
        "struct Weapon",
        "{",
        "    Text name",
        "    uint32 damage",
        "    float32 range",
        "}",
        "",
        "enum Element",
        "{",
        "    Fire",
        "    Ice(uint32 power)",
        "}",
        "",
        "constant Array<int32> Primes = [2, 3, 5, 7, 11, 13]",
        "constant uint32 Bonus = 100",
        "constant Array<Weapon> Weapons = [",
        "    Weapon{name: \"Меч\", damage: 12, range: 1.5},",
        "    Weapon{name: \"Лук\", damage: 7 + Bonus, range: 30.0}",
        "]",
        "constant Array<Array<uint8>> Rows = [[1, 2], [], [3, 4, 5]]",
        "constant Array<Element> Elements = [Element.Fire, Element.Ice(9)]",
        "",
        "function int32 SumOf(Array<int32> values)",
        "{",
        "    mutable int32 total = 0",
        "    for (let value in values)",
        "    {",
        "        total = total + value",
        "    }",
        "    return total",
        "}",
        "",
        "function int32 PrimeSum(index start, index end)",
        "{",
        "    return SumOf(Primes[start..end])",
        "}",
        "",
        "function uint64 Tables(index which)",
        "{",
        "    let weapon = Weapons[which]",
        "    mutable uint64 total = uint64.From(weapon.damage) + uint64.From(weapon.name.byteCount)",
        "    for (let row in Rows)",
        "    {",
        "        total = total * 10 + uint64.From(row.count)",
        "        for (let cell in row)",
        "        {",
        "            total = total + uint64.From(cell)",
        "        }",
        "    }",
        "    let local = [0.5, 0.25]",
        "    if (local[1] < weapon.range)",
        "    {",
        "        total = total + 1000",
        "    }",
        "    uint64 bonus = match (Elements[which])",
        "    {",
        "        Fire => 1",
        "        Ice(power) => uint64.From(power)",
        "    }",
        "    return total + bonus",
        "}",
        "",
        "/// Копия в регионе изменяема; срезы копии видят её элементы.",
        "function int32 Doubled(index capacity)",
        "{",
        "    mutable int32 result = -1",
        "    region frame capacity capacity",
        "    {",
        "        match (frame.CopyOf(Primes))",
        "        {",
        "            Ok(copy) =>",
        "            {",
        "                var values = copy",
        "                for (exclusive int32 value in values[1..4])",
        "                {",
        "                    value = value * 2",
        "                }",
        "                values[0] = values[5] + values[1..3][1]",
        "                result = SumOf(values) + SumOf(Primes)",
        "            }",
        "            Error(_) =>",
        "            {",
        "            }",
        "        }",
        "    }",
        "    return result",
        "}",
    ]);
    // 2+3+5 = 10, 7+11+13 = 31, пустой срез = 0.
    assert_eq!(
        assert_agreement(
            &module,
            "game.PrimeSum",
            &[(0, 3), (3, 6), (4, 4), (0, 6)]
                .map(|(start, end)| vec![Value::Integer(start), Value::Integer(end)])
        ),
        4
    );
    assert_eq!(
        assert_agreement(&module, "game.Tables", &integers(&[0, 1])),
        2
    );
    // 6 чисел по 4 байта: 24 байта помещаются, 23 — нет.
    assert_eq!(
        assert_agreement(&module, "game.Doubled", &integers(&[24, 23, 1024])),
        3
    );
    let answer = |function: &str, argument: i128| {
        let id = module.function_by_name(function).unwrap();
        Machine::new(&module)
            .call(id, vec![Value::Integer(argument)])
            .unwrap()
    };
    assert_eq!(answer("game.Tables", 0), Value::Integer(19516));
    assert_eq!(answer("game.Tables", 1), Value::Integer(114524));
    assert_eq!(answer("game.Doubled", 24), Value::Integer(118));
    assert_eq!(answer("game.Doubled", 23), Value::Integer(-1));
}

#[test]
fn slice_outside_its_array_stops_the_program() {
    let module = compile_one(&[
        "constant Array<int32> Primes = [2, 3, 5]",
        "",
        "function index Count(index start, index end)",
        "{",
        "    return Primes[start..end].count",
        "}",
    ]);
    let id = module.function_by_name("game.Count").unwrap();
    for (start, end) in [(2, 1), (0, 4)] {
        let mut machine = Machine::new(&module);
        let trap = machine
            .call(id, vec![Value::Integer(start), Value::Integer(end)])
            .unwrap_err();
        assert!(
            matches!(trap, interpreter::Trap::SliceOutOfBounds { .. }),
            "{trap}"
        );
    }
}

/// После встраивания в начале тела цикла оказывается `if`, ветки которого сходятся снова.
/// Поворот циклов не должен принимать такое `if` за начало цикла.
#[test]
fn an_inlined_branch_at_the_start_of_a_loop_is_not_a_loop_header() {
    let module = compile_one(&[
        "struct Counter",
        "{",
        "    int32 value",
        "}",
        "",
        "extend Counter",
        "{",
        "    function Option<int32> Take(exclusive this)",
        "    {",
        "        if (this.value == 0)",
        "        {",
        "            return Option.None",
        "        }",
        "        this.value = this.value - 1",
        "        return Option.Some(this.value)",
        "    }",
        "}",
        "",
        "function int32 Drain(int32 rounds)",
        "{",
        "    var counter = Counter{value: 5}",
        "    mutable int32 total = 0",
        "    for (let round in 0..rounds)",
        "    {",
        "        let taken = match (counter.Take())",
        "        {",
        "            Some(value) => value * (round + 1)",
        "            None => -round",
        "        }",
        "        total = total + taken",
        "    }",
        "    return total",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Drain", &integers(&[0, 1, 3, 6, 10])),
        5
    );
    let id = module.function_by_name("game.Drain").unwrap();
    // 4·1 + 3·2 + 2·3 + 1·4 + 0·5 − 5 − 6 = 9.
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(7)])
            .unwrap(),
        Value::Integer(9)
    );
}

#[test]
fn structs_and_enums_compare_field_by_field() {
    let module = compile_one(&[
        "struct Point",
        "{",
        "    int32 x",
        "    float32 y",
        "}",
        "",
        "struct Named",
        "{",
        "    Text name",
        "    Point where",
        "}",
        "",
        "enum Shape",
        "{",
        "    Empty",
        "    Dot(Point center)",
        "    Line(Point from, Point to)",
        "}",
        "",
        "function boolean Same<Equatable T>(T first, T second)",
        "{",
        "    return first == second",
        "}",
        "",
        "function Shape Make(int32 kind, int32 value)",
        "{",
        "    let point = Point{x: value, y: 0.5}",
        "    if (kind == 0)",
        "    {",
        "        return Shape.Empty",
        "    }",
        "    if (kind == 1)",
        "    {",
        "        return Shape.Dot(point)",
        "    }",
        "    return Shape.Line(point, Point{x: 1, y: 2.0})",
        "}",
        "",
        "function int32 Compare(int32 kind, int32 first, int32 second)",
        "{",
        "    mutable int32 flags = 0",
        "    if (Make(kind, first) == Make(kind, second))",
        "    {",
        "        flags = flags + 1",
        "    }",
        "    if (Make(kind, first) != Make(2 - kind, first))",
        "    {",
        "        flags = flags + 2",
        "    }",
        "    let a = Named{name: \"ёж\", where: Point{x: first, y: 1.0}}",
        "    let b = Named{name: \"ёж\", where: Point{x: second, y: 1.0}}",
        "    if (Same(a, b))",
        "    {",
        "        flags = flags + 4",
        "    }",
        "    let found = int32.Parse(\"42\")",
        "    if (found == Option.Some(first))",
        "    {",
        "        flags = flags + 8",
        "    }",
        "    if (found != Option.None)",
        "    {",
        "        flags = flags + 16",
        "    }",
        "    return flags",
        "}",
    ]);
    assert_eq!(
        assert_agreement(
            &module,
            "game.Compare",
            &[
                (0, 1, 1),
                (1, 3, 3),
                (1, 3, 4),
                (2, 42, 42),
                (2, 42, 7),
                (1, 42, 42),
            ]
            .map(|(kind, first, second)| vec![
                Value::Integer(kind),
                Value::Integer(first),
                Value::Integer(second)
            ])
        ),
        6
    );
    let id = module.function_by_name("game.Compare").unwrap();
    let answer = |kind: i128, first: i128, second: i128| {
        Machine::new(&module)
            .call(
                id,
                vec![
                    Value::Integer(kind),
                    Value::Integer(first),
                    Value::Integer(second),
                ],
            )
            .unwrap()
    };
    // Равные формы, разные виды, равные Named, 42 найдено, Parse удался.
    assert_eq!(answer(2, 42, 42), Value::Integer(1 + 2 + 4 + 8 + 16));
    // Точки различаются полем x: формы и Named не равны; вид 2 - 1 тот же, `!=` ложно.
    assert_eq!(answer(1, 3, 4), Value::Integer(16));
    // Виды 1 и 1 (2 - 1): одинаковые, поэтому `!=` не срабатывает.
    assert_eq!(answer(1, 3, 3), Value::Integer(1 + 4 + 16));
}

/// Вызов через контракт переводится в вызов метода самого типа в каждой копии функции.
#[test]
fn generic_contract_methods_get_a_copy_per_type() {
    let module = compile_one(&[
        "contract Store",
        "{",
        "    function T Pick<Comparable T>(this, T first, T second)",
        "    function index Count(this)",
        "}",
        "",
        "struct Shelf",
        "{",
        "    index items",
        "}",
        "",
        "struct Pair<V>",
        "{",
        "    V value",
        "    boolean wantsSmaller",
        "}",
        "",
        "extend Shelf fulfills Store",
        "{",
        "    function U Pick<Comparable U>(this, U first, U second)",
        "    {",
        "        if (first < second)",
        "        {",
        "            return second",
        "        }",
        "        return first",
        "    }",
        "",
        "    function index Count(this)",
        "    {",
        "        return this.items",
        "    }",
        "}",
        "",
        "extend Pair<V> fulfills Store",
        "{",
        "    function T Pick<Comparable T>(this, T first, T second)",
        "    {",
        "        if ((first < second) == this.wantsSmaller)",
        "        {",
        "            return first",
        "        }",
        "        return second",
        "    }",
        "",
        "    function index Count(this)",
        "    {",
        "        return 2",
        "    }",
        "}",
        "",
        "function int64 Score<Store S>(S store, int64 value)",
        "{",
        "    let number = store.Pick(value, 10)",
        "    let fraction = store.Pick(1.5, 2.5)",
        "    let word = store.Pick(\"apple\", \"pear\")",
        "    mutable int64 score = number * 100 + int64.FromChecked(fraction * 2.0).Or(0)",
        "    if (word == \"pear\")",
        "    {",
        "        score = score + 1000",
        "    }",
        "    return score + int64.FromWrapping(store.Count())",
        "}",
        "",
        "function int64 Run(int64 value)",
        "{",
        "    return Score(Shelf{items: 4}, value) + Score(Pair<uint8>{value: 1, wantsSmaller: true}, value) * 100000",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Run", &integers(&[0, 5, 10, 20, -7])),
        5
    );
}

#[test]
fn contracts_call_the_method_of_each_type() {
    let module = compile_one(&[
        "contract Shape",
        "{",
        "    realtime function float32 Area(this)",
        "    realtime function void Scale(exclusive this, float32 factor)",
        "}",
        "",
        "struct Circle",
        "{",
        "    float32 radius",
        "}",
        "",
        "struct Rectangle",
        "{",
        "    float32 width",
        "    float32 height",
        "}",
        "",
        "struct Box<T>",
        "{",
        "    T inner",
        "    float32 padding",
        "}",
        "",
        "extend Circle fulfills Shape",
        "{",
        "    realtime function float32 Area(this)",
        "    {",
        "        return 3.0 * this.radius * this.radius",
        "    }",
        "",
        "    realtime function void Scale(exclusive this, float32 factor)",
        "    {",
        "        this.radius = this.radius * factor",
        "    }",
        "}",
        "",
        "extend Rectangle fulfills Shape",
        "{",
        "    realtime function float32 Area(this)",
        "    {",
        "        return this.width * this.height",
        "    }",
        "",
        "    realtime function void Scale(exclusive this, float32 factor)",
        "    {",
        "        this.width = this.width * factor",
        "        this.height = this.height * factor",
        "    }",
        "}",
        "",
        "extend Box<T> fulfills Shape",
        "{",
        "    realtime function float32 Area(this)",
        "    {",
        "        return this.padding",
        "    }",
        "",
        "    realtime function void Scale(exclusive this, float32 factor)",
        "    {",
        "        this.padding = this.padding * factor",
        "    }",
        "}",
        "",
        "realtime function float32 TotalArea<Shape T>(Array<T> shapes)",
        "{",
        "    mutable float32 total = 0.0",
        "    for (let shape in shapes)",
        "    {",
        "        total = total + shape.Area()",
        "    }",
        "    return total",
        "}",
        "",
        "realtime function float32 Grown<Shape T>(T shape, float32 factor)",
        "{",
        "    var copy = shape",
        "    copy.Scale(factor)",
        "    return copy.Area()",
        "}",
        "",
        "function float32 Run(float32 factor)",
        "{",
        "    let circles = [Circle{radius: 1.0}, Circle{radius: 2.0}]",
        "    let rectangles = [Rectangle{width: 2.0, height: 3.0}]",
        "    let box = Box<int32>{inner: 5, padding: 7.0}",
        "    return TotalArea(circles) + TotalArea(rectangles) + Grown(Rectangle{width: 1.0, height: 1.0}, factor) + Grown(box, factor)",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Run", &floats(&[0.0, 1.0, 2.0, 3.0, -1.5])),
        5
    );
    let id = module.function_by_name("game.Run").unwrap();
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Float(3.0)])
            .unwrap(),
        Value::Float(51.0)
    );
}

/// Атомарная ячейка, общая для задач `parallel`: машинный код идёт на нескольких ядрах,
/// интерпретатор — по очереди; ответ один.
#[test]
fn atomic_cells_are_shared_by_parallel_tasks() {
    let module = compile_one(&[
        "task void Count(shared Atomic<uint64> counter, uint64 times)",
        "{",
        "    for (let _ in 0..times)",
        "    {",
        "        counter.AddWrapping(1)",
        "    }",
        "}",
        "",
        "function Result<uint64, MemoryError> CountTogether(uint64 times)",
        "{",
        "    region frame capacity 1024",
        "    {",
        "        let counter = try frame.NewAtomic(uint64.From(0))",
        "        parallel",
        "        {",
        "            Count(counter, times)",
        "            Count(counter, times)",
        "            Count(counter, times)",
        "            Count(counter, times)",
        "        }",
        "        return ok(counter.Load())",
        "    }",
        "}",
        "",
        "function uint64 Run(uint64 times)",
        "{",
        "    return match (CountTogether(times))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => 0",
        "    }",
        "}",
        "",
        "function int32 Flags()",
        "{",
        "    mutable int32 result = 0",
        "    region frame capacity 64",
        "    {",
        "        match (frame.NewAtomic(false))",
        "        {",
        "            Ok(flag) =>",
        "            {",
        "                if (flag.ExchangeIfEqual(false, true) == false)",
        "                {",
        "                    result = result + 1",
        "                }",
        "                if (flag.ExchangeIfEqual(false, true) == true)",
        "                {",
        "                    result = result + 10",
        "                }",
        "                if (flag.Exchange(false))",
        "                {",
        "                    result = result + 100",
        "                }",
        "                flag.Store(true)",
        "                if (flag.Load())",
        "                {",
        "                    result = result + 1000",
        "                }",
        "            }",
        "            Error(_) =>",
        "            {",
        "            }",
        "        }",
        "    }",
        "    return result",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Run", &integers(&[0, 1, 1000, 25000])),
        4
    );
    assert_eq!(assert_agreement(&module, "game.Flags", &[Vec::new()]), 1);
    let id = module.function_by_name("game.Flags").unwrap();
    assert_eq!(
        Machine::new(&module).call(id, Vec::new()).unwrap(),
        Value::Integer(1111)
    );
}

#[test]
fn wrapping_and_nearest_conversions() {
    let module = compile_one(&[
        "function int64 Wrap(int64 value)",
        "{",
        "    let small = uint8.FromWrapping(value)",
        "    let signed = int8.FromWrapping(value)",
        "    let wide = uint64.FromWrapping(value)",
        "    let middle = int16.FromWrapping(wide)",
        "    return int64.From(small) * 1000000 + int64.From(signed) * 1000 + int64.From(middle)",
        "}",
        "",
        "function float64 Near(int64 value, float64 fraction)",
        "{",
        "    let single = float32.FromNearest(value)",
        "    let narrowed = float32.FromNearest(fraction)",
        "    let huge = float32.FromNearest(uint64.FromWrapping(value))",
        "    let back = float64.FromNearest(single)",
        "    return back + float64.From(narrowed) + float64.From(huge) / 1000000000000.0",
        "}",
    ]);
    assert_eq!(
        assert_agreement(
            &module,
            "game.Wrap",
            &integers(&[
                0,
                1,
                -1,
                127,
                128,
                255,
                256,
                -129,
                65535,
                65536,
                i64::MAX as i128,
                i64::MIN as i128
            ])
        ),
        12
    );
    let id = module.function_by_name("game.Wrap").unwrap();
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(-1)])
            .unwrap(),
        Value::Integer(255 * 1_000_000 - 1000 - 1)
    );
    let inputs: Vec<Vec<Value>> = [
        (0, 0.1),
        (16_777_217, 1e40),
        (-3, -2.5e-30),
        (i64::MAX as i128, std::f64::consts::PI),
        (i64::MIN as i128, f64::NAN),
        (123_456_789_012_345, -0.0),
    ]
    .iter()
    .map(|(integer, float)| vec![Value::Integer(*integer), Value::Float(*float)])
    .collect();
    assert_eq!(assert_agreement(&module, "game.Near", &inputs), 6);
}

#[test]
fn texts_are_ordered_split_into_characters_and_built_from_bytes() {
    let module = compile_one(&[
        "function uint32 SumOfCharacters(Text text)",
        "{",
        "    mutable uint32 sum = 0",
        "    for (let character in text.Characters())",
        "    {",
        "        sum = sum + character",
        "    }",
        "    return sum",
        "}",
        "",
        "function index CountCharacters(Text text)",
        "{",
        "    mutable index count = 0",
        "    for (let _ in text.Characters())",
        "    {",
        "        count = count + 1",
        "        if (count > 3)",
        "        {",
        "            continue",
        "        }",
        "    }",
        "    return count",
        "}",
        "",
        "function int32 Order(Text first, Text second)",
        "{",
        "    mutable int32 answer = 0",
        "    if (first < second) { answer = answer + 1 }",
        "    if (first <= second) { answer = answer + 10 }",
        "    if (first > second) { answer = answer + 100 }",
        "    if (first >= second) { answer = answer + 1000 }",
        "    return answer",
        "}",
        "",
        "function uint8 ByteAt(Text text, index position)",
        "{",
        "    return text.Bytes()[position]",
        "}",
        "",
        "may_block function void Rebuild(Text text, index start, index end, index capacity)",
        "{",
        "    region frame capacity capacity",
        "    {",
        "        match (frame.TextFromBytes(text.Bytes()[start..end]))",
        "        {",
        "            Ok(part) => Console.PrintLine(part)",
        "            Error(InvalidUtf8) => Console.PrintLine(\"invalid\")",
        "            Error(RegionFull) => Console.PrintLine(\"full\")",
        "        }",
        "    }",
        "}",
    ]);
    let texts = |values: &[&str]| -> Vec<Vec<Value>> {
        values
            .iter()
            .map(|value| vec![Value::Text((*value).into())])
            .collect()
    };
    let samples = ["", "a", "ёж", "aé€🦔", "ёж и 🦔!", "日本語のテキスト"];
    assert_eq!(
        assert_agreement(&module, "game.SumOfCharacters", &texts(&samples)),
        samples.len()
    );
    assert_eq!(
        assert_agreement(&module, "game.CountCharacters", &texts(&samples)),
        samples.len()
    );
    let words = ["", "a", "app", "apple", "banana", "ё", "z", "Ж", "apple"];
    let mut pairs = Vec::new();
    for first in words {
        for second in words {
            pairs.push(vec![Value::Text(first.into()), Value::Text(second.into())]);
        }
    }
    assert_eq!(
        assert_agreement(&module, "game.Order", &pairs),
        words.len() * words.len()
    );
    let positions: Vec<Vec<Value>> = (0..5)
        .map(|position| vec![Value::Text("ёжa".into()), Value::Integer(position)])
        .collect();
    // Байт за концом текста — остановка программы, такой набор пропускается.
    assert_eq!(assert_agreement(&module, "game.ByteAt", &positions), 5);
    let rebuild = |start: i128, end: i128, capacity: i128| {
        assert_same_output(
            &module,
            "game.Rebuild",
            &[
                Value::Text("ёж и 🦔".into()),
                Value::Integer(start),
                Value::Integer(end),
                Value::Integer(capacity),
            ],
        )
    };
    assert_eq!(rebuild(0, 4, 64), "ёж\n");
    assert_eq!(rebuild(0, 3, 64), "invalid\n");
    assert_eq!(rebuild(8, 12, 64), "🦔\n");
    assert_eq!(rebuild(0, 12, 4), "full\n");
}

/// Задача ждёт флаг, который ставит задача, идущая после неё: интерпретатор переключает
/// задачи на `Processor.Pause()` и атомарных операциях, поэтому не зависает.
#[test]
fn tasks_wait_for_each_other_through_atomic_cells() {
    let module = compile_one(&[
        "task void WaitThenAnswer(shared Atomic<boolean> ready, shared Atomic<uint64> answer)",
        "{",
        "    while (!ready.Load()) maximum_iterations 1000000000",
        "    {",
        "        Processor.Pause()",
        "    }",
        "    let _ = answer.AddWrapping(40)",
        "}",
        "",
        "task void Prepare(shared Atomic<boolean> ready, shared Atomic<uint64> answer)",
        "{",
        "    let _ = answer.AddWrapping(2)",
        "    ready.Store(true)",
        "}",
        "",
        "function Result<uint64, MemoryError> Together()",
        "{",
        "    region frame capacity 1024",
        "    {",
        "        let ready = try frame.NewAtomic(false)",
        "        let answer = try frame.NewAtomic(uint64.From(0))",
        "        parallel",
        "        {",
        "            WaitThenAnswer(ready, answer)",
        "            Prepare(ready, answer)",
        "        }",
        "        return ok(answer.Load())",
        "    }",
        "}",
        "",
        "function uint64 Run()",
        "{",
        "    return match (Together())",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => 0",
        "    }",
        "}",
    ]);
    let id = module.function_by_name("game.Run").unwrap();
    assert_eq!(
        Machine::new(&module).call(id, Vec::new()).unwrap(),
        Value::Integer(42)
    );
    assert_eq!(assert_agreement(&module, "game.Run", &[Vec::new()]), 1);
}

/// Функции как значения: параметр, поле структуры, переменная, обобщённая функция.
#[test]
fn functions_are_values() {
    let module = compile_one(&[
        "realtime function boolean IsLess(int32 left, int32 right)",
        "{",
        "    return left < right",
        "}",
        "",
        "realtime function boolean IsGreater(int32 left, int32 right)",
        "{",
        "    return left > right",
        "}",
        "",
        "function void Double(exclusive int32 value)",
        "{",
        "    value = value * 2",
        "}",
        "",
        "struct Sorter",
        "{",
        "    public realtime function boolean(int32, int32) compare",
        "}",
        "",
        "extend Sorter",
        "{",
        "    function int32 Pick(this, int32 a, int32 b)",
        "    {",
        "        if (this.compare(a, b))",
        "        {",
        "            return a",
        "        }",
        "        return b",
        "    }",
        "}",
        "",
        "realtime function int32 Best(Array<int32> values, realtime function boolean(int32, int32) better)",
        "{",
        "    mutable int32 best = values[0]",
        "    for (let value in values)",
        "    {",
        "        if (better(value, best))",
        "        {",
        "            best = value",
        "        }",
        "    }",
        "    return best",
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
        "function int32 Go()",
        "{",
        "    let numbers = [5, 3, 9, 1, 7]",
        "    let smallest = Best(numbers, IsLess)",
        "    let largest = Best(numbers, IsGreater)",
        "    let sorter = Sorter{compare: IsGreater}",
        "    function void(exclusive int32) change = Double",
        "    mutable int32 value = 21",
        "    change(value)",
        "    function int32(int32, int32) biggest = Larger",
        "    return smallest * 1000 + largest * 100 + sorter.Pick(4, 6) * 10 + biggest(value, 3) - 42",
        "}",
    ]);
    assert_eq!(assert_agreement(&module, "game.Go", &[Vec::new()]), 1);
    let id = module.function_by_name("game.Go").unwrap();
    assert_eq!(
        Machine::new(&module).call(id, Vec::new()).unwrap(),
        Value::Integer(1960)
    );
}

/// `dynamic Shape`: разные типы в одном массиве, метод выбирается во время выполнения;
/// `exclusive this` меняет копию в регионе.
#[test]
fn dynamic_values_call_the_method_of_their_type() {
    let module = compile_one(&[
        "contract Shape",
        "{",
        "    function float32 Area(this)",
        "    function void Grow(exclusive this, float32 factor)",
        "}",
        "",
        "struct Circle",
        "{",
        "    float32 radius",
        "}",
        "",
        "struct Rectangle",
        "{",
        "    float32 width",
        "    float32 height",
        "}",
        "",
        "extend Circle fulfills Shape",
        "{",
        "    function float32 Area(this)",
        "    {",
        "        return 3.0 * this.radius * this.radius",
        "    }",
        "",
        "    function void Grow(exclusive this, float32 factor)",
        "    {",
        "        this.radius = this.radius * factor",
        "    }",
        "}",
        "",
        "extend Rectangle fulfills Shape",
        "{",
        "    function float32 Area(this)",
        "    {",
        "        return this.width * this.height",
        "    }",
        "",
        "    function void Grow(exclusive this, float32 factor)",
        "    {",
        "        this.width = this.width * factor",
        "    }",
        "}",
        "",
        "function float32 Total(Array<dynamic Shape> shapes)",
        "{",
        "    mutable float32 sum = 0.0",
        "    for (let shape in shapes)",
        "    {",
        "        sum = sum + shape.Area()",
        "    }",
        "    return sum",
        "}",
        "",
        "function Result<float32, MemoryError> Build()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        dynamic Shape circle = try frame.NewDynamic(Circle{radius: 1.0})",
        "        dynamic Shape box = try frame.NewDynamic(Rectangle{width: 2.0, height: 3.0})",
        "        var shapes = try frame.NewArray(3, circle)",
        "        shapes[1] = box",
        "        var grown = circle",
        "        grown.Grow(2.0)",
        "        return ok(Total(shapes))",
        "    }",
        "}",
        "",
        "function float32 Go()",
        "{",
        "    return match (Build())",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => -1.0",
        "    }",
        "}",
    ]);
    assert_eq!(assert_agreement(&module, "game.Go", &[Vec::new()]), 1);
    let id = module.function_by_name("game.Go").unwrap();
    assert_eq!(
        Machine::new(&module).call(id, Vec::new()).unwrap(),
        Value::Float(30.0)
    );
}

/// Цикл по курсору: `Next` на каждом шаге; `maximum_iterations` — обещание числа шагов.
#[test]
fn loops_go_over_cursors() {
    let module = compile_one(&[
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
        "realtime function int32 Sum(int32 start, index limit)",
        "{",
        "    let countdown = Countdown{left: start}",
        "    mutable int32 total = 0",
        "    for (var value in countdown) maximum_iterations limit",
        "    {",
        "        value = value * 2",
        "        if (value == 4)",
        "        {",
        "            continue",
        "        }",
        "        total = total * 10 + value",
        "    }",
        "    return total + countdown.left",
        "}",
    ]);
    let inputs: Vec<Vec<Value>> = [(5, 10), (3, 3), (0, 0), (4, 2)]
        .iter()
        .map(|(start, limit)| vec![Value::Integer(*start), Value::Integer(*limit)])
        .collect();
    // (4, 2): пятый шаг превышает обещание — остановка, этот набор пропускается.
    assert_eq!(assert_agreement(&module, "game.Sum", &inputs), 3);
    let id = module.function_by_name("game.Sum").unwrap();
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(5), Value::Integer(10)])
            .unwrap(),
        Value::Integer(8620 + 5)
    );
}

/// `text.Part(start, end)`: часть текста без копирования; граница внутри символа или за
/// концом — остановка.
#[test]
fn text_parts_share_the_bytes() {
    let module = compile_one(&[
        "may_block function void Show(Text text, index start, index end)",
        "{",
        "    let part = text.Part(start, end)",
        "    Console.PrintLine(part)",
        "    Console.PrintLine(part.byteCount)",
        "}",
    ]);
    let show = |start: i128, end: i128| {
        assert_same_output(
            &module,
            "game.Show",
            &[
                Value::Text("ёж и 🦔".into()),
                Value::Integer(start),
                Value::Integer(end),
            ],
        )
    };
    assert_eq!(show(0, 4), "ёж\n4\n");
    assert_eq!(show(8, 12), "🦔\n4\n");
    assert_eq!(show(5, 5), "\n0\n");
}

/// Разделы региона (правило E): две задачи выделяют память одновременно, каждая в своём
/// разделе; непересекающиеся срезы одного массива — разным задачам.
#[test]
fn partitions_allocate_in_parallel() {
    let module = compile_one(&[
        "task void Fill(shared Region part, int32 seed, exclusive Array<int64> answer, index slot)",
        "{",
        "    match (part.NewArray(100, seed))",
        "    {",
        "        Ok(created) =>",
        "        {",
        "            var values = created",
        "            mutable int64 sum = 0",
        "            mutable int32 next = seed",
        "            for (exclusive int32 value in values)",
        "            {",
        "                value = next",
        "                next = next + 1",
        "            }",
        "            for (let value in values)",
        "            {",
        "                sum = sum + int64.From(value)",
        "            }",
        "            answer[slot] = sum",
        "        }",
        "        Error(_) => { answer[slot] = -1 }",
        "    }",
        "}",
        "",
        "function Result<int64, MemoryError> Run(index partitionSize)",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        let first = try frame.NewPartition(partitionSize)",
        "        let second = try frame.NewPartition(partitionSize)",
        "        int64 zero = 0",
        "        var answer = try frame.NewArray(2, zero)",
        "        parallel",
        "        {",
        "            Fill(first, 1, answer[0..1], 0)",
        "            Fill(second, 1000, answer[1..2], 0)",
        "        }",
        "        return ok(answer[0] + answer[1])",
        "    }",
        "}",
        "",
        "function int64 Go(index partitionSize)",
        "{",
        "    return match (Run(partitionSize))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => -2",
        "    }",
        "}",
    ]);
    let id = module.function_by_name("game.Go").unwrap();
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(512)])
            .unwrap(),
        Value::Integer(110000)
    );
    assert_eq!(
        assert_agreement(&module, "game.Go", &integers(&[512, 300, 100_000])),
        3
    );
}

/// Память устройства (правило F): запись и чтение чисел по значению, проверка границ до
/// обращения; интерпретатор хранит байты сам, машинный код пишет в настоящую память.
#[test]
fn device_memory_is_read_and_written_by_value() {
    let module = compile(&[(
        "ring.flick",
        "module drivers.ring\n\nhardware_permissions\n{\n    dma_memory\n}\n\ntouches_hardware function Result<uint64, MemoryError> Exercise(index readAt)\n{\n    hardware\n    {\n        let buffer = try RegionDma.Allocate(64)\n        buffer.Write<uint32>(0, 0x12345678)\n        buffer.Write<uint8>(8, 255)\n        buffer.Write<uint64>(56, 7)\n        let low = buffer.Read<uint16>(0)\n        let byte = buffer.Read<uint8>(3)\n        let far = buffer.Read<uint64>(readAt)\n        let size = buffer.ByteCount()\n        let device = buffer.DeviceAddress()\n        buffer.Release()\n        return ok(uint64.From(low) + uint64.From(byte) * 100000 + far + uint64.From(size) * 1000000 + (device & 0))\n    }\n}\n\ntouches_hardware function uint64 Go(index readAt)\n{\n    return match (Exercise(readAt))\n    {\n        Ok(value) => value\n        Error(_) => 0\n    }\n}\n",
    )]);
    // 57: восемь байт с 57-го выходят за 64 — остановка, этот набор пропускается.
    assert_eq!(
        assert_agreement(&module, "drivers.ring.Go", &integers(&[56, 0, 8, 57])),
        3
    );
    let id = module.function_by_name("drivers.ring.Go").unwrap();
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(56)])
            .unwrap(),
        Value::Integer(65_822_143)
    );
}

/// Порты ввода-вывода: в процессе — модель (чтение отдаёт записанное), одинаковая у
/// интерпретатора и машинного кода.
#[test]
fn ports_are_read_and_written() {
    let module = compile(&[(
        "serial.flick",
        "module boot.serial\n\nhardware_permissions\n{\n    port_io\n}\n\n/// Первый последовательный порт: байт данных и состояние линии.\nconstant uint16 SerialData = 0x3F8\n\ntouches_hardware function uint32 Send(uint8 byte)\n{\n    hardware\n    {\n        Port.Write<uint8>(SerialData, byte)\n        Port.Write<uint16>(0x3FC, 0x0B03)\n        let echoed = Port.Read<uint8>(SerialData)\n        let control = Port.Read<uint16>(0x3FC)\n        let wide = Port.Read<uint32>(0x80)\n        return uint32.From(echoed) + uint32.From(control) * 1000 + wide\n    }\n}\n",
    )]);
    assert_eq!(
        assert_agreement(&module, "boot.serial.Send", &integers(&[65, 0, 255])),
        3
    );
}

/// Файлы и часы — службы системы: интерпретатор и машинный код пишут, читают и удаляют
/// настоящий файл и получают одинаковые ответы, в том числе ошибки (`NotFound`,
/// `RegionFull`, `InvalidUtf8`).
#[test]
fn files_and_clock_are_system_services() {
    let directory = std::env::temp_dir().join(format!("flick-files-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("note.txt");
    // В тексте Flick `\` — начало особого знака; Windows понимает и `/`.
    let path = path.to_str().unwrap().replace('\\', "/");
    let source = format!(
        "module game\n\n\
may_block function index Exercise(index mode)\n\
{{\n\
    let path = \"{path}\"\n\
    var score = mode - mode\n\
    match (File.WriteText(path, \"привет, файл\"))\n\
    {{\n\
        Ok(_) => {{ score = score + 1 }}\n\
        Error(_) => {{ return 1 }}\n\
    }}\n\
    if (File.Exists(path))\n\
    {{\n\
        score = score + 10\n\
    }}\n\
    region frame capacity 64\n\
    {{\n\
        match (frame.ReadFileText(path))\n\
        {{\n\
            Ok(text) => {{ score = score + text.byteCount * 100 }}\n\
            Error(_) => {{ return 2 }}\n\
        }}\n\
    }}\n\
    region small capacity 8\n\
    {{\n\
        match (small.ReadFile(path))\n\
        {{\n\
            Ok(_) => {{ return 3 }}\n\
            Error(RegionFull) => {{ score = score + 10000 }}\n\
            Error(_) => {{ return 4 }}\n\
        }}\n\
    }}\n\
    if (mode == 1)\n\
    {{\n\
        region frame capacity 64\n\
        {{\n\
            uint8 filler = 0x41\n\
            match (frame.NewArray(2, filler))\n\
            {{\n\
                Ok(broken) =>\n\
                {{\n\
                    var bytes = broken\n\
                    bytes[0] = 0xFF\n\
                    match (File.Write(path, bytes))\n\
                    {{\n\
                        Ok(_) => {{ score = score + 100000 }}\n\
                        Error(_) => {{ return 5 }}\n\
                    }}\n\
                }}\n\
                Error(_) => {{ return 13 }}\n\
            }}\n\
            match (frame.ReadFileText(path))\n\
            {{\n\
                Ok(_) => {{ return 6 }}\n\
                Error(InvalidUtf8) => {{ score = score + 1000000 }}\n\
                Error(_) => {{ return 7 }}\n\
            }}\n\
            match (frame.ReadFile(path))\n\
            {{\n\
                Ok(bytes) => {{ score = score + index.From(bytes[0]) * 10000000 }}\n\
                Error(_) => {{ return 8 }}\n\
            }}\n\
        }}\n\
    }}\n\
    match (File.Delete(path))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 9 }}\n\
    }}\n\
    match (File.Delete(path))\n\
    {{\n\
        Ok(_) => {{ return 10 }}\n\
        Error(NotFound) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 11 }}\n\
    }}\n\
    let start = Clock.Nanoseconds()\n\
    Clock.Sleep(200)\n\
    if (Clock.Nanoseconds() - start < 200000)\n\
    {{\n\
        return 12\n\
    }}\n\
    return score\n\
}}\n"
    );
    let module = compile(&[("main.flick", &source)]);
    let id = module.function_by_name("game.Exercise").unwrap();
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(1)])
            .unwrap(),
        Value::Integer(1 + 10 + 2200 + 10000 + 100000 + 1000000 + 2550000000)
    );
    assert_eq!(
        assert_agreement(&module, "game.Exercise", &integers(&[0, 1])),
        2
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

/// Ветка `match` может быть выходом (`=> return x`) или присваиванием; раздел региона можно
/// получить и через `match`; `NewDynamic<dynamic Shape>` называет контракт явно.
#[test]
fn match_arms_partitions_and_explicit_dynamic() {
    let module = compile_one(&[
        "task void Fill(shared Region part, int32 seed, exclusive Array<int64> answer, index slot)",
        "{",
        "    match (part.NewArray(10, seed))",
        "    {",
        "        Ok(values) => answer[slot] = int64.From(values[9])",
        "        Error(_) => answer[slot] = -1",
        "    }",
        "}",
        "",
        "function int64 Go()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        int64 zero = 0",
        "        match (frame.NewArray(2, zero))",
        "        {",
        "            Ok(created) =>",
        "            {",
        "                var answer = created",
        "                match (frame.NewPartition(512))",
        "                {",
        "                    Ok(first) =>",
        "                    {",
        "                        match (frame.NewPartition(512))",
        "                        {",
        "                            Ok(second) =>",
        "                            {",
        "                                parallel",
        "                                {",
        "                                    Fill(first, 1, answer[0..1], 0)",
        "                                    Fill(second, 100, answer[1..2], 0)",
        "                                }",
        "                                match (first.Concatenate(\"a\", \"b\"))",
        "                                {",
        "                                    Ok(text) => return answer[0] + answer[1] + 1000",
        "                                    Error(_) => return -3",
        "                                }",
        "                            }",
        "                            Error(_) => return -2",
        "                        }",
        "                    }",
        "                    Error(_) => return -1",
        "                }",
        "            }",
        "            Error(_) => return -4",
        "        }",
        "    }",
        "}",
    ]);
    assert_eq!(assert_agreement(&module, "game.Go", &[Vec::new()]), 1);
    assert_eq!(
        Machine::new(&module)
            .call_by_name("game.Go", Vec::new())
            .unwrap(),
        Value::Integer(1101)
    );
    let module = compile_one(&[
        "contract Shape",
        "{",
        "    function float32 Area(this)",
        "}",
        "",
        "struct Square { float32 side }",
        "extend Square fulfills Shape",
        "{",
        "    function float32 Area(this) { return this.side * this.side }",
        "}",
        "",
        "function float32 Total(dynamic Shape shape) { return shape.Area() }",
        "",
        "function float32 Go()",
        "{",
        "    region frame capacity 1024",
        "    {",
        "        match (frame.NewDynamic<dynamic Shape>(Square{side: 3.0}))",
        "        {",
        "            Ok(shape) => return Total(shape)",
        "            Error(_) => return 0.0",
        "        }",
        "    }",
        "}",
    ]);
    assert_eq!(assert_agreement(&module, "game.Go", &[Vec::new()]), 1);
}

/// Ядро видеокарты без видеокарты: `Gpu.Run` обходит сетку потоков, у каждого — свой
/// `GpuThread`; число потоков не кратно размеру группы. Интерпретатор и машинный код
/// согласны, ответ совпадает с расчётом по формулам `gpu-v1.md`.
#[test]
fn kernels_run_on_the_processor() {
    let module = compile_one(&[
        "realtime function uint32 Encode(GpuThread thread)",
        "{",
        "    return thread.x + 100 * thread.y + 10000 * thread.localIndex + 1000000 * thread.groupIndex",
        "}",
        "",
        "kernel(4, 2) function void Record(GpuThread thread, exclusive GpuArray<uint32> codes, shared GpuArray<uint32> offsets)",
        "{",
        "    codes[thread.index] = Encode(thread) + offsets[thread.index % offsets.Count()]",
        "}",
        "",
        "may_block function Result<uint64, GpuError> Run(uint32 width, uint32 height)",
        "{",
        "    uint32 seven = 7",
        "    uint32 zero = 0",
        "    var codes = try Gpu.NewArray(width * height, seven)",
        "    let offsets = try Gpu.NewArray(3, zero)",
        "    try Gpu.Run(Record, width, height, codes, offsets)",
        "    mutable uint64 total = 0",
        "    for (let i in 0..width * height)",
        "    {",
        "        total = total + uint64.From(codes.Read(i))",
        "    }",
        "    return ok(total)",
        "}",
        "",
        "may_block function uint64 Go(uint32 width, uint32 height)",
        "{",
        "    return match (Run(width, height))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => 0",
        "    }",
        "}",
    ]);
    let expected = |width: u64, height: u64| -> u64 {
        let groups_x = width.div_ceil(4);
        let mut total = 0;
        for y in 0..height {
            for x in 0..width {
                let local = (x % 4) + (y % 2) * 4;
                let group = (x / 4) + (y / 2) * groups_x;
                total += x + 100 * y + 10000 * local + 1_000_000 * group;
            }
        }
        total
    };
    for (width, height) in [(10u64, 3u64), (4, 2), (1, 1), (9, 5)] {
        assert_eq!(
            Machine::new(&module)
                .call_by_name(
                    "game.Go",
                    vec![Value::Integer(width.into()), Value::Integer(height.into())]
                )
                .unwrap(),
            Value::Integer(expected(width, height).into()),
            "{width}×{height}"
        );
    }
    assert_eq!(
        assert_agreement(&module, "game.Go", &integer_pairs(&[10, 3, 4, 2, 9, 5])),
        36
    );
}

/// Счётчики видеокарты на процессоре: гистограмма, наименьшее и наибольшее, обмен по
/// условию. Ответ не зависит от порядка потоков, поэтому его можно сверить с формулой.
#[test]
fn gpu_atomic_arrays_run_on_the_processor() {
    let module = compile_one(&[
        "kernel(64) function void Count(GpuThread thread, shared GpuArray<uint32> values, shared GpuArrayAtomic<uint32> histogram, shared GpuArrayAtomic<int32> extremes)",
        "{",
        "    let value = values[thread.index]",
        "    let previous = histogram.AddWrapping(value % 8, 1)",
        "    let signed = int32.FromWrapping(value) - 50",
        "    extremes.Minimum(0, signed)",
        "    extremes.Maximum(1, signed)",
        "    // Первый поток, увидевший 0 в ячейке 2, ставит туда 1 — ровно один раз.",
        "    if (extremes.ExchangeIfEqual(2, 0, 1) == 0)",
        "    {",
        "        extremes.AddWrapping(3, 1)",
        "    }",
        "    extremes.SubtractWrapping(4, int32.FromWrapping(previous - previous))",
        "    extremes.Exchange(5, 9)",
        "}",
        "",
        "may_block function Result<uint64, GpuError> Run(uint32 count)",
        "{",
        "    uint32 zero = 0",
        "    int32 none = 0",
        "    var values = try Gpu.NewArray(count, zero)",
        "    for (let i in 0..count)",
        "    {",
        "        values.Write(i, i * 7 % 101)",
        "    }",
        "    let histogram = try Gpu.NewArrayAtomic(8, zero)",
        "    let extremes = try Gpu.NewArrayAtomic(6, none)",
        "    try Gpu.Run(Count, count, values, histogram, extremes)",
        "    mutable uint64 total = 0",
        "    for (let bucket in 0..histogram.Count())",
        "    {",
        "        total = total * 3 + uint64.From(histogram.Load(bucket))",
        "    }",
        "    total = total * 1000 + uint64.From(uint32.FromWrapping(extremes.Load(0) + 100))",
        "    total = total * 1000 + uint64.From(uint32.FromWrapping(extremes.Load(1) + 100))",
        "    total = total * 10 + uint64.From(uint32.FromWrapping(extremes.Load(3)))",
        "    total = total * 10 + uint64.From(uint32.FromWrapping(extremes.Load(5)))",
        "    return ok(total)",
        "}",
        "",
        "may_block function uint64 Go(uint32 count)",
        "{",
        "    return match (Run(count))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => 0",
        "    }",
        "}",
    ]);
    let expected = |count: u64| -> u64 {
        let values: Vec<u64> = (0..count).map(|i| i * 7 % 101).collect();
        let mut total = 0u64;
        for bucket in 0..8 {
            let in_bucket = values.iter().filter(|value| *value % 8 == bucket).count() as u64;
            total = total.wrapping_mul(3).wrapping_add(in_bucket);
        }
        let signed: Vec<i64> = values.iter().map(|value| *value as i64 - 50).collect();
        let minimum = signed.iter().copied().min().unwrap_or(0).min(0);
        let maximum = signed.iter().copied().max().unwrap_or(0).max(0);
        total = total * 1000 + (minimum + 100) as u64;
        total = total * 1000 + (maximum + 100) as u64;
        total = total * 10 + u64::from(count > 0);
        total * 10 + if count > 0 { 9 } else { 0 }
    };
    for count in [1u64, 5, 100, 130] {
        assert_eq!(
            Machine::new(&module)
                .call_by_name("game.Go", vec![Value::Integer(count.into())])
                .unwrap(),
            Value::Integer(expected(count).into()),
            "{count} threads"
        );
    }
    assert_eq!(
        assert_agreement(
            &module,
            "game.Go",
            &[
                vec![Value::Integer(1)],
                vec![Value::Integer(100)],
                vec![Value::Integer(130)]
            ]
        ),
        3
    );
}

/// Обмен внутри группы на процессоре: поток видит значения всех потоков своей группы,
/// обмен в цикле, поток с `return` дальше не работает, но группа его ждёт (его ячейка —
/// ноль). Ответ сверяется с расчётом по правилам `gpu-v1.md`.
#[test]
fn group_sharing_runs_on_the_processor() {
    let module = compile_one(&[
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
        "",
        "may_block function Result<uint64, GpuError> Run(uint32 count, uint32 rounds, uint32 quiet)",
        "{",
        "    uint32 zero = 0",
        "    var values = try Gpu.NewArray(count, zero)",
        "    for (let i in 0..count)",
        "    {",
        "        values.Write(i, i * 7 % 23 + 1)",
        "    }",
        "    var sums = try Gpu.NewArray(count, zero)",
        "    try Gpu.Run(GroupSums, count, values, sums, rounds, quiet)",
        "    mutable uint64 total = 0",
        "    for (let i in 0..count)",
        "    {",
        "        total = (total * 31 + uint64.From(sums.Read(i))) % 1000000007",
        "    }",
        "    return ok(total)",
        "}",
        "",
        "may_block function uint64 Go(uint32 count, uint32 rounds, uint32 quiet)",
        "{",
        "    return match (Run(count, rounds, quiet))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => 0",
        "    }",
        "}",
    ]);
    let expected = |count: u64, rounds: u64, quiet: u64| -> u64 {
        let values: Vec<u64> = (0..count).map(|i| i * 7 % 23 + 1).collect();
        let mut sums = vec![0u64; count as usize];
        for group in 0..count.div_ceil(8) {
            let alive = |local: u64| {
                let index = group * 8 + local;
                index < count && index != quiet
            };
            let all: Vec<u64> = (0..8)
                .map(|local| {
                    if alive(local) {
                        values[(group * 8 + local) as usize]
                    } else {
                        0
                    }
                })
                .collect();
            let mut totals = [all.iter().sum::<u64>(); 8];
            for _ in 0..rounds {
                let again: Vec<u64> = (0..8)
                    .map(|local| {
                        if alive(local) {
                            totals[local as usize] + local
                        } else {
                            0
                        }
                    })
                    .collect();
                for local in 0..8u64 {
                    if alive(local) {
                        totals[local as usize] = again[((local + 1) % 8) as usize];
                    }
                }
            }
            for local in 0..8u64 {
                if alive(local) {
                    sums[(group * 8 + local) as usize] = totals[local as usize];
                }
            }
        }
        sums.iter()
            .fold(0u64, |total, sum| (total * 31 + *sum) % 1_000_000_007)
    };
    let cases = [(8u64, 0u64, 99u64), (20, 1, 3), (21, 3, 17), (5, 2, 0)];
    for (count, rounds, quiet) in cases {
        assert_eq!(
            Machine::new(&module)
                .call_by_name(
                    "game.Go",
                    vec![
                        Value::Integer(count.into()),
                        Value::Integer(rounds.into()),
                        Value::Integer(quiet.into())
                    ]
                )
                .unwrap_or_else(|trap| panic!("{trap:?}")),
            Value::Integer(expected(count, rounds, quiet).into()),
            "{count} threads, {rounds} rounds, {quiet} quiet"
        );
    }
    let inputs: Vec<Vec<Value>> = cases
        .iter()
        .map(|(count, rounds, quiet)| {
            vec![
                Value::Integer((*count).into()),
                Value::Integer((*rounds).into()),
                Value::Integer((*quiet).into()),
            ]
        })
        .collect();
    assert_eq!(assert_agreement(&module, "game.Go", &inputs), 4);
}

/// Сумма группы деревом и обмен векторами в `if` с общим условием на процессоре: тот же
/// расчёт, что у исполнителя SPIR-V (`gpu_code/tests/execution.rs`).
#[test]
fn group_reduction_runs_on_the_processor() {
    let module = compile_one(&[
        "kernel(16) function void Reduce(GpuThread thread, shared GpuArray<float32> values, exclusive GpuArray<float32> partial, exclusive GpuArray<vector2_float32> spread, uint32 count)",
        "{",
        "    mutable float32 mine = 0.0",
        "    if (thread.index < count)",
        "    {",
        "        mine = values[thread.index]",
        "    }",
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
        "    if (sum > 10.0)",
        "    {",
        "        let pairs = thread.ShareWithGroup(vector2_float32{x: mine, y: sum})",
        "        spread[thread.index] = pairs[(thread.localIndex + 3) % pairs.Count()]",
        "    }",
        "    partial[thread.index] = sum",
        "}",
        "",
        "may_block function Result<float32, GpuError> Run(uint32 count)",
        "{",
        "    uint32 threads = (count + 15) / 16 * 16",
        "    var values = try Gpu.NewArray(threads, 0.0)",
        "    for (let i in 0..count)",
        "    {",
        "        values.Write(i, float32.FromNearest(i) * 0.37 - 1.5)",
        "    }",
        "    var partial = try Gpu.NewArray(threads, 0.0)",
        "    var spread = try Gpu.NewArray(threads, vector2_float32{x: 0.0, y: 0.0})",
        "    try Gpu.Run(Reduce, threads, values, partial, spread, count)",
        "    mutable float32 total = 0.0",
        "    for (let i in 0..threads)",
        "    {",
        "        let pair = spread.Read(i)",
        "        total = total + partial.Read(i) + pair.x * 0.5 + pair.y * 0.25",
        "    }",
        "    return ok(total)",
        "}",
        "",
        "may_block function float32 Go(uint32 count)",
        "{",
        "    return match (Run(count))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => -1.0",
        "    }",
        "}",
    ]);
    let expected = |count: u32| -> f32 {
        let threads = count.div_ceil(16) * 16;
        let values: Vec<f32> = (0..count).map(|i| (i as f32) * 0.37 - 1.5).collect();
        let mut total = 0.0f32;
        for group in 0..(threads / 16) as usize {
            let mut mine: Vec<f32> = (0..16)
                .map(|local| values.get(group * 16 + local).copied().unwrap_or(0.0))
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
                let (x, y) = if sum > 10.0 {
                    (mine[(local + 3) % 16], sum)
                } else {
                    (0.0, 0.0)
                };
                total = total + sum + x * 0.5 + y * 0.25;
            }
        }
        total
    };
    for count in [16u32, 37, 5] {
        let Value::Float(actual) = Machine::new(&module)
            .call_by_name("game.Go", vec![Value::Integer(count.into())])
            .unwrap_or_else(|trap| panic!("{trap:?}"))
        else {
            panic!("not a float");
        };
        assert_eq!(
            (actual as f32).to_bits(),
            expected(count).to_bits(),
            "{count} values"
        );
    }
    assert_eq!(
        assert_agreement(
            &module,
            "game.Go",
            &[
                vec![Value::Integer(16)],
                vec![Value::Integer(37)],
                vec![Value::Integer(5)]
            ]
        ),
        3
    );
}

/// Итог группы пишет поток 0 группы (`sums[thread.groupIndex]`) — на процессоре, сетка 2D.
#[test]
fn group_leaders_write_on_the_processor() {
    let module = compile_one(&[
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
        "",
        "may_block function Result<uint64, GpuError> Run()",
        "{",
        "    uint32 zero = 0",
        "    var values = try Gpu.NewArray(32, zero)",
        "    for (let i in 0..values.Count())",
        "    {",
        "        values.Write(i, i * 3 + 1)",
        "    }",
        "    var sums = try Gpu.NewArray(4, zero)",
        "    try Gpu.Run(GroupTotals, 8, 4, values, sums)",
        "    return ok(uint64.From(sums.Read(0)) + 1000 * uint64.From(sums.Read(1)) + 1000000 * uint64.From(sums.Read(2)) + 1000000000 * uint64.From(sums.Read(3)))",
        "}",
        "",
        "may_block function uint64 Go()",
        "{",
        "    return match (Run())",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => 0",
        "    }",
        "}",
    ]);
    let mut expected = [0u64; 4];
    for y in 0..4u64 {
        for x in 0..8u64 {
            expected[((x / 4) + (y / 2) * 2) as usize] += (x + y * 8) * 3 + 1;
        }
    }
    let total =
        expected[0] + 1000 * expected[1] + 1_000_000 * expected[2] + 1_000_000_000 * expected[3];
    assert_eq!(
        Machine::new(&module)
            .call_by_name("game.Go", Vec::new())
            .unwrap(),
        Value::Integer(total.into())
    );
    assert_eq!(assert_agreement(&module, "game.Go", &[Vec::new()]), 1);
}

/// Цвет → четыре байта по правилам `GpuTexture` (эталон проверки).
fn pack_color(color: [f32; 4]) -> u32 {
    let mut packed = 0;
    for (lane, value) in color.iter().enumerate() {
        let scaled = value * 255.0;
        let clamped = if scaled > 0.0 { scaled.min(255.0) } else { 0.0 };
        packed |= (clamped.round_ties_even() as u32) << (8 * lane);
    }
    packed
}

fn unpack_color(texel: u32) -> [f32; 4] {
    std::array::from_fn(|lane| ((texel >> (8 * lane)) & 255) as f32 / 255.0)
}

/// Билинейное чтение с повтором — те же шаги и тот же порядок, что у `GpuTexture.Sample`.
fn sample_texture(texels: &[u32], width: u32, height: u32, point: [f32; 2]) -> [f32; 4] {
    let axis = |coordinate: f32, size: u32| -> (u32, u32, f32) {
        let size_float = size as f32;
        let shifted = coordinate * size_float - 0.5;
        // `t − t == 0` у IR — то же, что «число конечно».
        let position = if shifted.is_finite() { shifted } else { 0.0 };
        let floor = position.floor();
        let weight = position - floor;
        let wrapped = floor - size_float * (floor / size_float).floor();
        let first = if wrapped >= 0.0 && wrapped < size_float {
            wrapped
        } else {
            0.0
        } as u32;
        let second = if first + 1 == size { 0 } else { first + 1 };
        (first, second, weight)
    };
    let (x0, x1, alpha) = axis(point[0], width);
    let (y0, y1, beta) = axis(point[1], height);
    let read = |x: u32, y: u32| unpack_color(texels[(y * width + x) as usize]);
    let corners = [
        (x0, y0, (1.0 - alpha) * (1.0 - beta)),
        (x1, y0, alpha * (1.0 - beta)),
        (x0, y1, (1.0 - alpha) * beta),
        (x1, y1, alpha * beta),
    ];
    let mut total = [0.0f32; 4];
    for (number, (x, y, weight)) in corners.into_iter().enumerate() {
        let color = read(x, y);
        for lane in 0..4 {
            let part = color[lane] * weight;
            total[lane] = if number == 0 {
                part
            } else {
                total[lane] + part
            };
        }
    }
    total
}

/// Текстуры на процессоре: ядро рисует градиент в свою точку, второе ядро сглаженно читает
/// его со сдвигом (повтор за краем) и пишет в другую текстуру; процессор читает итог.
#[test]
fn gpu_textures_run_on_the_processor() {
    let module = compile_one(&[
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
        "    let bytes = color * vector4_float32{x: 255.0, y: 255.0, z: 255.0, w: 255.0}",
        "    mutable uint64 total = start",
        "    total = total.MultiplyWrapping(31).AddWrapping(Whole(bytes.x))",
        "    total = total.MultiplyWrapping(31).AddWrapping(Whole(bytes.y * 1000.0))",
        "    total = total.MultiplyWrapping(31).AddWrapping(Whole(bytes.z))",
        "    total = total.MultiplyWrapping(31).AddWrapping(Whole(bytes.w))",
        "    return total",
        "}",
        "",
        "may_block function Result<uint64, GpuError> Run(uint32 width, uint32 height, float32 shift)",
        "{",
        "    let clear = vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0}",
        "    var image = try Gpu.NewTexture(width, height, clear)",
        "    var target = try Gpu.NewTexture(width, height, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.5})",
        "    try Gpu.Run(Paint, width, height, image)",
        "    try Gpu.Run(Smooth, width, height, image, target, shift)",
        "    // Запись с процессора: NaN и отрицательное — 0, больше 1 — 1, 0.5 — ступень 128.",
        "    image.Write(0, 0, vector4_float32{x: 0.0 / 0.0, y: -1.0, z: 2.0, w: 0.5})",
        "    mutable uint64 total = 0",
        "    for (let y in 0..height)",
        "    {",
        "        for (let x in 0..width)",
        "        {",
        "            total = Mix(total, target.Read(x, y))",
        "            total = Mix(total, image.Read(x, y))",
        "            total = Mix(total, image.Sample(vector2_float32{x: -0.3, y: 7.9}))",
        "        }",
        "    }",
        "    return ok(total)",
        "}",
        "",
        "may_block function uint64 Go(uint32 width, uint32 height, float32 shift)",
        "{",
        "    return match (Run(width, height, shift))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => 0",
        "    }",
        "}",
        "",
        "may_block function uint32 Outside()",
        "{",
        "    let clear = vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0}",
        "    return match (Gpu.NewTexture(4, 3, clear))",
        "    {",
        "        Ok(image) => uint32.FromWrapping(Whole(image.Read(1, 3).x))",
        "        Error(_) => 0",
        "    }",
        "}",
    ]);
    let expected = |width: u32, height: u32, shift: f32| -> u64 {
        let count = (width * height) as usize;
        let mut image = vec![pack_color([0.0; 4]); count];
        for y in 0..height {
            for x in 0..width {
                let color = [x as f32 / width as f32, y as f32 / height as f32, 0.25, 1.0];
                image[(y * width + x) as usize] = pack_color(color);
            }
        }
        let mut target = vec![pack_color([0.0, 0.0, 0.0, 0.5]); count];
        for y in 0..height {
            for x in 0..width {
                let point = [
                    (x as f32 + shift) / width as f32,
                    (y as f32 + 0.5) / height as f32,
                ];
                let sampled = sample_texture(&image, width, height, point);
                let own = unpack_color(target[(y * width + x) as usize]);
                let sum: [f32; 4] = std::array::from_fn(|lane| sampled[lane] + own[lane]);
                target[(y * width + x) as usize] = pack_color(sum);
            }
        }
        image[0] = pack_color([f32::NAN, -1.0, 2.0, 0.5]);
        let far = sample_texture(&image, width, height, [-0.3, 7.9]);
        let mut total = 0u64;
        for y in 0..height {
            for x in 0..width {
                let index = (y * width + x) as usize;
                for color in [unpack_color(target[index]), unpack_color(image[index]), far] {
                    let bytes = color.map(|value| value * 255.0);
                    let parts = [
                        bytes[0].round(),
                        (bytes[1] * 1000.0).round(),
                        bytes[2].round(),
                        bytes[3].round(),
                    ];
                    for part in parts {
                        total = total.wrapping_mul(31).wrapping_add(part as u64);
                    }
                }
            }
        }
        total
    };
    let inputs: Vec<(u32, u32, f32)> = vec![(1, 1, 0.0), (5, 3, 0.25), (8, 8, 0.7), (13, 9, -2.6)];
    for &(width, height, shift) in &inputs {
        assert_eq!(
            Machine::new(&module)
                .call_by_name(
                    "game.Go",
                    vec![
                        Value::Integer(width.into()),
                        Value::Integer(height.into()),
                        Value::Float(f64::from(shift)),
                    ],
                )
                .unwrap(),
            Value::Integer(expected(width, height, shift).into()),
            "{width}×{height}, shift {shift}"
        );
    }
    let arguments: Vec<Vec<Value>> = inputs
        .iter()
        .map(|&(width, height, shift)| {
            vec![
                Value::Integer(width.into()),
                Value::Integer(height.into()),
                Value::Float(f64::from(shift)),
            ]
        })
        .collect();
    assert_eq!(
        assert_agreement(&module, "game.Go", &arguments),
        inputs.len()
    );
    let outside = Machine::new(&module).call_by_name("game.Outside", Vec::new());
    assert!(
        matches!(outside, Err(interpreter::Trap::PointOutsideTexture)),
        "{outside:?}"
    );
}

const DRAWING: &[&str] = &[
    "struct Corner",
    "{",
    "    vector4_float32 place",
    "    vector4_float32 tint",
    "    uint32 layer",
    "}",
    "",
    "struct Painted",
    "{",
    "    vector4_float32 position",
    "    vector4_float32 tint",
    "    uint32 layer",
    "}",
    "",
    "vertex function Painted Pass(Corner corner)",
    "{",
    "    return Painted{position: corner.place, tint: corner.tint, layer: corner.layer}",
    "}",
    "",
    "fragment function vector4_float32 Fill(Painted pixel)",
    "{",
    "    return pixel.tint",
    "}",
    "",
    "/// Слой (целое — от первой вершины), глубина и место пикселя.",
    "fragment function vector4_float32 Describe(Painted pixel, float32 scale)",
    "{",
    "    return vector4_float32{x: float32.FromNearest(pixel.layer) / 10.0, y: pixel.position.z, z: pixel.position.x * scale, w: pixel.position.y * scale}",
    "}",
    "",
    "function Corner At(float32 x, float32 y, float32 z, float32 w, vector4_float32 tint, uint32 layer)",
    "{",
    "    return Corner{place: vector4_float32{x: x * w, y: y * w, z: z * w, w: w}, tint: tint, layer: layer}",
    "}",
    "",
    "/// Вершина шестиугольника вокруг экрана (далеко за краями).",
    "function Corner Ring(uint32 side)",
    "{",
    "    let white = vector4_float32{x: 1.0, y: 1.0, z: 1.0, w: 1.0}",
    "    mutable float32 x = 3.0",
    "    mutable float32 y = 0.0",
    "    let number = side % 6",
    "    if (number == 1) { x = 1.5",
    "y = 2.6 }",
    "    if (number == 2) { x = -1.5",
    "y = 2.6 }",
    "    if (number == 3) { x = -3.0",
    "y = 0.0 }",
    "    if (number == 4) { x = -1.5",
    "y = -2.6 }",
    "    if (number == 5) { x = 1.5",
    "y = -2.6 }",
    "    return At(x, y, 0.5, 1.0, white, 0)",
    "}",
    "",
    "/// Шесть треугольников веером вокруг точки покрывают весь экран: сколько точек картинки",
    "/// закрашено не ровно один раз.",
    "may_block function Result<uint32, GpuError> Coverage(uint32 size, float32 centerX, float32 centerY)",
    "{",
    "    let clear = vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0}",
    "    let white = vector4_float32{x: 1.0, y: 1.0, z: 1.0, w: 1.0}",
    "    var corners = try Gpu.NewArray(3, Ring(0))",
    "    uint32 zero = 0",
    "    var counts = try Gpu.NewArray(size * size, zero)",
    "    uint32 sides = 6",
    "    for (let side in 0..sides)",
    "    {",
    "        corners.Write(0, At(centerX, centerY, 0.5, 1.0, white, 0))",
    "        corners.Write(1, Ring(side))",
    "        corners.Write(2, Ring(side + 1))",
    "        var frame = try Gpu.NewTexture(size, size, clear)",
    "        try Gpu.Draw(Pass, Fill, corners, frame)",
    "        for (let y in 0..size)",
    "        {",
    "            for (let x in 0..size)",
    "            {",
    "                if (frame.Read(x, y).x > 0.5)",
    "                {",
    "                    counts.Write(y * size + x, counts.Read(y * size + x) + 1)",
    "                }",
    "            }",
    "        }",
    "    }",
    "    mutable uint32 wrong = 0",
    "    for (let i in 0..size * size)",
    "    {",
    "        if (counts.Read(i) != 1)",
    "        {",
    "            wrong = wrong + 1",
    "        }",
    "    }",
    "    return ok(wrong)",
    "}",
    "",
    "may_block function uint32 WrongPoints(uint32 size, float32 centerX, float32 centerY)",
    "{",
    "    return match (Coverage(size, centerX, centerY))",
    "    {",
    "        Ok(wrong) => wrong",
    "        Error(_) => 999",
    "    }",
    "}",
    "",
    "/// Треугольник в углу картинки 8×8 (вершины в точках (0, 0), (8, 0), (0, 8)); у второй",
    "/// вершины `w` — `farW`. Ответ — цвет точки `(x, y)` после рисования.",
    "may_block function Result<vector4_float32, GpuError> PaintCorner(uint32 x, uint32 y, float32 farW, float32 depth, boolean describe)",
    "{",
    "    let red = vector4_float32{x: 1.0, y: 0.0, z: 0.0, w: 1.0}",
    "    let green = vector4_float32{x: 0.0, y: 1.0, z: 0.0, w: 1.0}",
    "    let blue = vector4_float32{x: 0.0, y: 0.0, z: 1.0, w: 1.0}",
    "    var corners = try Gpu.NewArray(3, At(-1.0, -1.0, depth, 1.0, red, 3))",
    "    corners.Write(1, At(1.0, -1.0, depth, farW, green, 5))",
    "    corners.Write(2, At(-1.0, 1.0, depth, 1.0, blue, 7))",
    "    var frame = try Gpu.NewTexture(8, 8, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})",
    "    if (describe)",
    "    {",
    "        try Gpu.Draw(Pass, Describe, corners, frame, 0.0625)",
    "    }",
    "    else",
    "    {",
    "        try Gpu.Draw(Pass, Fill, corners, frame)",
    "    }",
    "    return ok(frame.Read(x, y))",
    "}",
    "",
    "may_block function float32 CornerLane(uint32 x, uint32 y, float32 farW, float32 depth, boolean describe, uint32 lane)",
    "{",
    "    let color = match (PaintCorner(x, y, farW, depth, describe))",
    "    {",
    "        Ok(color) => color",
    "        Error(_) => vector4_float32{x: -1.0, y: -1.0, z: -1.0, w: -1.0}",
    "    }",
    "    mutable float32 value = color.w",
    "    if (lane == 0) { value = color.x }",
    "    if (lane == 1) { value = color.y }",
    "    if (lane == 2) { value = color.z }",
    "    return value",
    "}",
    "",
    "/// Пол перед камерой, уходящий за неё (проекция: ближняя плоскость 0.5, дальняя 10):",
    "/// третья вершина за камерой (`w < 0`). Ответ — закрашена ли точка `(x, y)`.",
    "may_block function Result<boolean, GpuError> FloorPoint(uint32 x, uint32 y)",
    "{",
    "    let red = vector4_float32{x: 1.0, y: 0.0, z: 0.0, w: 1.0}",
    "    var corners = try Gpu.NewArray(3, Corner{place: vector4_float32{x: -1.0, y: 1.0, z: 1.5789474, w: 2.0}, tint: red, layer: 0})",
    "    corners.Write(1, Corner{place: vector4_float32{x: 1.0, y: 1.0, z: 1.5789474, w: 2.0}, tint: red, layer: 0})",
    "    corners.Write(2, Corner{place: vector4_float32{x: 0.0, y: 1.0, z: -2.631579, w: -2.0}, tint: red, layer: 0})",
    "    var frame = try Gpu.NewTexture(8, 8, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})",
    "    try Gpu.Draw(Pass, Fill, corners, frame)",
    "    return ok(frame.Read(x, y).x > 0.5)",
    "}",
    "",
    "may_block function boolean FloorDrawn(uint32 x, uint32 y)",
    "{",
    "    return match (FloorPoint(x, y))",
    "    {",
    "        Ok(drawn) => drawn",
    "        Error(_) => false",
    "    }",
    "}",
    "",
    "/// Два треугольника на весь экран: сначала красный на глубине 0.25, потом зелёный на",
    "/// глубине `second`. Ответ: красный и зелёный точки (3, 3), записанная глубина, ширина буфера.",
    "may_block function Result<vector4_float32, GpuError> Layers(boolean withDepth, float32 second, boolean clear)",
    "{",
    "    let red = vector4_float32{x: 1.0, y: 0.0, z: 0.0, w: 1.0}",
    "    let green = vector4_float32{x: 0.0, y: 1.0, z: 0.0, w: 1.0}",
    "    var corners = try Gpu.NewArray(3, At(-1.0, -1.0, 0.25, 1.0, red, 0))",
    "    corners.Write(1, At(3.0, -1.0, 0.25, 1.0, red, 0))",
    "    corners.Write(2, At(-1.0, 3.0, 0.25, 1.0, red, 0))",
    "    var frame = try Gpu.NewTexture(6, 5, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})",
    "    var depth = try Gpu.NewDepthBuffer(6, 5)",
    "    let initial = depth.Read(3, 3)",
    "    if (withDepth)",
    "    {",
    "        try Gpu.DrawWithDepth(Pass, Fill, corners, frame, depth)",
    "    }",
    "    else",
    "    {",
    "        try Gpu.Draw(Pass, Fill, corners, frame)",
    "    }",
    "    if (clear)",
    "    {",
    "        depth.Clear()",
    "    }",
    "    corners.Write(0, At(-1.0, -1.0, second, 1.0, green, 0))",
    "    corners.Write(1, At(3.0, -1.0, second, 1.0, green, 0))",
    "    corners.Write(2, At(-1.0, 3.0, second, 1.0, green, 0))",
    "    if (withDepth)",
    "    {",
    "        try Gpu.DrawWithDepth(Pass, Fill, corners, frame, depth)",
    "    }",
    "    else",
    "    {",
    "        try Gpu.Draw(Pass, Fill, corners, frame)",
    "    }",
    "    let color = frame.Read(3, 3)",
    "    return ok(vector4_float32{x: color.x, y: color.y, z: depth.Read(3, 3), w: initial + float32.FromNearest(depth.Width())})",
    "}",
    "",
    "may_block function float32 LayersLane(boolean withDepth, float32 second, boolean clear, uint32 lane)",
    "{",
    "    let result = match (Layers(withDepth, second, clear))",
    "    {",
    "        Ok(result) => result",
    "        Error(_) => vector4_float32{x: -1.0, y: -1.0, z: -1.0, w: -1.0}",
    "    }",
    "    mutable float32 value = result.w",
    "    if (lane == 0) { value = result.x }",
    "    if (lane == 1) { value = result.y }",
    "    if (lane == 2) { value = result.z }",
    "    return value",
    "}",
    "",
    "fragment(blend: alpha) function vector4_float32 Glass(Painted pixel)",
    "{",
    "    return pixel.tint",
    "}",
    "",
    "fragment(blend: add) function vector4_float32 Glow(Painted pixel)",
    "{",
    "    return pixel.tint",
    "}",
    "",
    "fragment(faces: front) function vector4_float32 Solid(Painted pixel)",
    "{",
    "    return pixel.tint",
    "}",
    "",
    "/// Треугольник на весь экран цвета `tint` поверх фона `background`; `mode`: 0 — прозрачность,",
    "/// 1 — сложение, 2 — только лицевые (вершины по часовой стрелке на экране), 3 — то же",
    "/// против часовой. Ответ — цвет точки (2, 2).",
    "may_block function Result<vector4_float32, GpuError> Over(vector4_float32 background, vector4_float32 tint, uint32 mode)",
    "{",
    "    var corners = try Gpu.NewArray(3, At(-1.0, -1.0, 0.5, 1.0, tint, 0))",
    "    corners.Write(1, At(3.0, -1.0, 0.5, 1.0, tint, 0))",
    "    corners.Write(2, At(-1.0, 3.0, 0.5, 1.0, tint, 0))",
    "    if (mode == 3)",
    "    {",
    "        corners.Write(1, At(-1.0, 3.0, 0.5, 1.0, tint, 0))",
    "        corners.Write(2, At(3.0, -1.0, 0.5, 1.0, tint, 0))",
    "    }",
    "    var frame = try Gpu.NewTexture(4, 4, background)",
    "    if (mode == 0)",
    "    {",
    "        try Gpu.Draw(Pass, Glass, corners, frame)",
    "    }",
    "    else if (mode == 1)",
    "    {",
    "        try Gpu.Draw(Pass, Glow, corners, frame)",
    "    }",
    "    else",
    "    {",
    "        try Gpu.Draw(Pass, Solid, corners, frame)",
    "    }",
    "    return ok(frame.Read(2, 2))",
    "}",
    "",
    "/// Случаи проверки: фон, цвет треугольника и способ (см. `Over`).",
    "may_block function float32 OverLane(uint32 case, uint32 lane)",
    "{",
    "    mutable vector4_float32 background = vector4_float32{x: 1.0, y: 0.0, z: 0.0, w: 1.0}",
    "    mutable vector4_float32 tint = vector4_float32{x: 0.0, y: 0.0, z: 1.0, w: 1.0}",
    "    mutable uint32 mode = case",
    "    if (case == 0) { tint = vector4_float32{x: 0.0, y: 1.0, z: 0.0, w: 0.25} }",
    "    if (case == 4)",
    "    {",
    "        tint = vector4_float32{x: 0.0, y: 3.0, z: -1.0, w: 0.25}",
    "        mode = 0",
    "    }",
    "    if (case == 1)",
    "    {",
    "        background = vector4_float32{x: 0.25, y: 0.5, z: 0.0, w: 1.0}",
    "        tint = vector4_float32{x: 0.5, y: 0.25, z: 0.0, w: 0.25}",
    "    }",
    "    let color = match (Over(background, tint, mode))",
    "    {",
    "        Ok(color) => color",
    "        Error(_) => vector4_float32{x: -1.0, y: -1.0, z: -1.0, w: -1.0}",
    "    }",
    "    mutable float32 value = color.w",
    "    if (lane == 0) { value = color.x }",
    "    if (lane == 1) { value = color.y }",
    "    if (lane == 2) { value = color.z }",
    "    return value",
    "}",
];

/// Рисование на процессоре по правилам Vulkan: покрытие без щелей и наложений, смешивание
/// значений (с поправкой на перспективу), целые от первой вершины, отсечение по глубине и
/// по камере; интерпретатор и машинный код совпадают.
#[test]
fn drawing_follows_the_vulkan_rules() {
    let lines: Vec<&str> = DRAWING.to_vec();
    let module = compile_one(&lines);
    let machine = || Machine::new(&module);
    let float = |value: f32| Value::Float(f64::from(value));
    // Центр веера — в центре точки (4.5, 4.5) и между центрами.
    for (size, center_x, center_y) in [(8u32, 0.125f32, 0.125f32), (8, 0.0, 0.0), (9, -0.31, 0.47)]
    {
        let arguments = vec![
            Value::Integer(size.into()),
            float(center_x),
            float(center_y),
        ];
        assert_eq!(
            machine()
                .call_by_name("game.WrongPoints", arguments.clone())
                .unwrap(),
            Value::Integer(0),
            "{size}, center ({center_x}, {center_y})"
        );
        assert_eq!(
            assert_agreement(&module, "game.WrongPoints", &[arguments]),
            1
        );
    }
    let lane = |x: u32, y: u32, far_w: f32, depth: f32, describe: bool, lane: u32| -> f32 {
        let arguments = vec![
            Value::Integer(x.into()),
            Value::Integer(y.into()),
            float(far_w),
            float(depth),
            Value::Boolean(describe),
            Value::Integer(lane.into()),
        ];
        assert_eq!(
            assert_agreement(&module, "game.CornerLane", std::slice::from_ref(&arguments)),
            1
        );
        match machine()
            .call_by_name("game.CornerLane", arguments)
            .unwrap()
        {
            Value::Float(value) => value as f32,
            other => panic!("{other:?}"),
        }
    };
    let near = |actual: f32, expected: f32| {
        assert!(
            (actual - expected).abs() <= 0.5 / 255.0 + 1e-6,
            "{actual} is not {expected}"
        );
    };
    // Точка (1, 2): центр (1.5, 2.5); веса вершин 0.5, 0.1875, 0.3125.
    near(lane(1, 2, 1.0, 0.25, false, 0), 0.5);
    near(lane(1, 2, 1.0, 0.25, false, 1), 0.1875);
    near(lane(1, 2, 1.0, 0.25, false, 2), 0.3125);
    // У второй вершины w = 2: веса, делённые на w, — 0.5, 0.09375, 0.3125 (сумма 0.90625).
    near(lane(1, 2, 2.0, 0.25, false, 0), 0.5 / 0.90625);
    near(lane(1, 2, 2.0, 0.25, false, 1), 0.09375 / 0.90625);
    near(lane(1, 2, 2.0, 0.25, false, 2), 0.3125 / 0.90625);
    // Целое — от первой вершины (3), глубина, центр точки.
    near(lane(1, 2, 1.0, 0.25, true, 0), 0.3);
    near(lane(1, 2, 1.0, 0.25, true, 1), 0.25);
    near(lane(1, 2, 1.0, 0.25, true, 2), 1.5 * 0.0625);
    near(lane(1, 2, 1.0, 0.25, true, 3), 2.5 * 0.0625);
    // Вне треугольника (центр (6.5, 6.5)), за дальней плоскостью, за камерой — не рисуется.
    near(lane(6, 6, 1.0, 0.25, false, 3), 0.0);
    near(lane(1, 2, 1.0, 1.5, false, 3), 0.0);
    near(lane(1, 2, -1.0, 0.25, false, 3), 0.0);
    // Отсечение по плоскости камеры: видна трапеция внизу — строки 6 и 7, шире книзу.
    let floor = |x: u32, y: u32| -> bool {
        let arguments = vec![Value::Integer(x.into()), Value::Integer(y.into())];
        assert_eq!(
            assert_agreement(&module, "game.FloorDrawn", std::slice::from_ref(&arguments)),
            1
        );
        machine()
            .call_by_name("game.FloorDrawn", arguments)
            .unwrap()
            == Value::Boolean(true)
    };
    for (x, y, drawn) in [
        (4, 6, true),
        (4, 7, true),
        (1, 7, true),
        (6, 7, true),
        (0, 7, false),
        (7, 7, false),
        (4, 5, false),
        (2, 6, true),
        (1, 6, false),
    ] {
        assert_eq!(floor(x, y), drawn, "({x}, {y})");
    }
    // Буфер глубины: ближнее закрывает дальнее, нарисованное позже; равная глубина не
    // проходит («меньше»); после `Clear` рисуется снова; без буфера — поздний поверх.
    let layers = |with_depth: bool, second: f32, clear: bool| -> [f32; 4] {
        std::array::from_fn(|index| {
            let arguments = vec![
                Value::Boolean(with_depth),
                float(second),
                Value::Boolean(clear),
                Value::Integer(index as i128),
            ];
            assert_eq!(
                assert_agreement(&module, "game.LayersLane", std::slice::from_ref(&arguments)),
                1
            );
            match machine()
                .call_by_name("game.LayersLane", arguments)
                .unwrap()
            {
                Value::Float(value) => value as f32,
                other => panic!("{other:?}"),
            }
        })
    };
    // Красный, зелёный, записанная глубина, начальная глубина + ширина буфера.
    assert_eq!(layers(true, 0.75, false), [1.0, 0.0, 0.25, 7.0]);
    assert_eq!(layers(true, 0.25, false), [1.0, 0.0, 0.25, 7.0]);
    assert_eq!(layers(true, 0.125, false), [0.0, 1.0, 0.125, 7.0]);
    assert_eq!(layers(true, 0.75, true), [0.0, 1.0, 0.75, 7.0]);
    assert_eq!(layers(false, 0.75, false), [0.0, 1.0, 1.0, 7.0]);
    // Смешивание и стороны.
    let over = |case: u32| -> [f32; 4] {
        std::array::from_fn(|index| {
            let arguments = vec![Value::Integer(case.into()), Value::Integer(index as i128)];
            assert_eq!(
                assert_agreement(&module, "game.OverLane", std::slice::from_ref(&arguments)),
                1
            );
            match machine().call_by_name("game.OverLane", arguments).unwrap() {
                Value::Float(value) => value as f32,
                other => panic!("{other:?}"),
            }
        })
    };
    // Фон уже хранится ступенями 1/255, поэтому смесь — с точностью до ступени.
    let near_all = |actual: [f32; 4], expected: [f32; 4]| {
        for (actual, expected) in actual.iter().zip(expected) {
            assert!(
                (actual - expected).abs() <= 1.0 / 255.0 + 1e-6,
                "{actual} is not {expected}"
            );
        }
    };
    // Зелёное стекло с прозрачностью 0.25 поверх красного; цвет шейдера больше 1 и меньше 0
    // сначала обрезается.
    near_all(over(0), [0.75, 0.25, 0.0, 1.0]);
    near_all(over(4), [0.75, 0.25, 0.0, 1.0]);
    // Сложение: сумма, больше 1 — 1.
    near_all(over(1), [0.75, 0.75, 0.0, 1.0]);
    // Только лицевые: по часовой стрелке на экране не рисуется, против — рисуется.
    near_all(over(2), [1.0, 0.0, 0.0, 1.0]);
    near_all(over(3), [0.0, 0.0, 1.0, 1.0]);
}

/// `Ok(_)` и `Ok()` у `Result<void, E>`: у `void` нет значения в раскладке варианта.
#[test]
fn void_results_match_with_and_without_a_wildcard() {
    let module = compile_one(&[
        "enum Problem",
        "{",
        "    Bad",
        "}",
        "",
        "function Result<void, Problem> Check(int32 value)",
        "{",
        "    if (value < 0)",
        "    {",
        "        return error(Problem.Bad)",
        "    }",
        "    return ok()",
        "}",
        "",
        "function int32 Classify(int32 value)",
        "{",
        "    let first = match (Check(value))",
        "    {",
        "        Ok(_) => 10",
        "        Error(_) => 20",
        "    }",
        "    let second = match (Check(value))",
        "    {",
        "        Ok() => 1",
        "        Error(Bad) => 2",
        "    }",
        "    return first + second",
        "}",
    ]);
    for (value, expected) in [(5, 11), (-5, 22)] {
        assert_eq!(
            Machine::new(&module)
                .call_by_name("game.Classify", vec![Value::Integer(value)])
                .unwrap(),
            Value::Integer(expected)
        );
    }
    assert_eq!(
        assert_agreement(&module, "game.Classify", &integers(&[5, -5])),
        2
    );
}

/// `Columns<T>`: поля — каждое в своём столбце; элемент собирается и раскладывается, поле
/// элемента и столбец — одни данные. Нет места под столбец — `Error`.
#[test]
fn columns_keep_each_field_in_its_own_array() {
    let module = compile_one(&[
        "struct Body",
        "{",
        "    vector3_float32 position",
        "    vector3_float32 velocity",
        "    float32 mass",
        "    uint32 tag",
        "}",
        "",
        "function void Move(exclusive Array<vector3_float32> positions, shared Array<vector3_float32> velocities, float32 seconds)",
        "{",
        "    for (let i in 0..positions.count)",
        "    {",
        "        positions[i] = positions[i] + velocities[i].Scaled(seconds)",
        "    }",
        "}",
        "",
        "function float32 Run(int32 count)",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        let start = Body{position: vector3_float32{x: 0.0, y: 0.0, z: 0.0}, velocity: vector3_float32{x: 1.0, y: 2.0, z: 3.0}, mass: 2.0, tag: 7}",
        "        let wanted = index.FromChecked(count).Or(0)",
        "        match (frame.NewColumns(wanted, start))",
        "        {",
        "            Ok(created) =>",
        "            {",
        "                var bodies = created",
        "                for (let i in 0..bodies.count)",
        "                {",
        "                    bodies[i].mass = float32.FromNearest(i)",
        "                    bodies[i].velocity.x = float32.FromNearest(i) * 0.5",
        "                }",
        "                Move(bodies.position, bodies.velocity, 2.0)",
        "                let last = bodies[bodies.count - 1]",
        "                bodies[0] = Body{position: last.position, velocity: last.velocity, mass: last.mass + 1.0, tag: last.tag + 1}",
        "                let first = bodies[0]",
        "                return first.position.x * 1000.0 + first.mass * 10.0 + float32.FromNearest(first.tag) + bodies.mass[0] + bodies.velocity[0].y",
        "            }",
        "            Error(_) => return -1.0",
        "        }",
        "    }",
        "}",
    ]);
    // 1…20 тел помещаются, 1000 — нет (4 КБ региона): `Error`.
    let compared = assert_agreement(&module, "game.Run", &integers(&[1, 2, 7, 20, 1000]));
    assert_eq!(compared, 5);
    let value = Machine::new(&module)
        .call_by_name("game.Run", vec![Value::Integer(7)])
        .expect("runs");
    // Последнее тело (6): скорость x = 3, положение x = 6; масса 6 + 1 = 7; метка 8; столбец
    // массы — та же 7; скорость y = 2.
    assert_eq!(value, Value::Float(6000.0 + 70.0 + 8.0 + 7.0 + 2.0));
    let refused = Machine::new(&module)
        .call_by_name("game.Run", vec![Value::Integer(1000)])
        .expect("runs");
    assert_eq!(refused, Value::Float(-1.0));
}

#[test]
fn vectors_are_compared_number_by_number() {
    let module = compile_one(&[
        "function boolean Same(float32 x, float32 y)",
        "{",
        "    let left = vector3_float32{x: x, y: y, z: 1.0}",
        "    let right = vector3_float32{x: y, y: x, z: 1.0}",
        "    return left == right",
        "}",
        "function boolean Different(float32 x, float32 y)",
        "{",
        "    return vector4_float32{x: x, y: 0.0, z: y, w: 1.0} != vector4_float32{x: y, y: 0.0, z: x, w: 1.0}",
        "}",
        "function boolean SameFlat(float32 x, float32 y)",
        "{",
        "    return vector2_float32{x: x, y: 2.0} == vector2_float32{x: y, y: 2.0}",
        "}",
    ]);
    let values = [0.0, -0.0, 1.5, -2.0, f64::NAN, f64::INFINITY];
    let mut pairs = Vec::new();
    for left in values {
        for right in values {
            pairs.push(vec![Value::Float(left), Value::Float(right)]);
        }
    }
    for function in ["game.Same", "game.Different", "game.SameFlat"] {
        assert_eq!(assert_agreement(&module, function, &pairs), pairs.len());
    }
}

#[test]
fn a_match_inside_a_statement_match_needs_no_value() {
    let module = compile_one(&[
        "function Option<int32> NumberOf(int32 value)",
        "{",
        "    if (value < 0)",
        "    {",
        "        return Option.None",
        "    }",
        "    return Option.Some(value)",
        "}",
        "function int32 Pick(int32 first, int32 second)",
        "{",
        "    mutable int32 answer = 0",
        "    match (NumberOf(first))",
        "    {",
        "        Some(a) => match (NumberOf(second))",
        "        {",
        "            Some(b) => answer = a + b",
        "            None => answer = a",
        "        }",
        "        None => answer = -1",
        "    }",
        "    return answer",
        "}",
    ]);
    assert_eq!(
        assert_agreement(&module, "game.Pick", &integer_pairs(&[-3, 0, 2, 40])),
        16
    );
}

#[test]
fn folders_are_listed_created_renamed_and_deleted() {
    let directory = std::env::temp_dir().join(format!("flick-folders-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    // В тексте Flick `\` — начало особого знака; Windows понимает и `/`.
    let base = directory.to_str().unwrap().replace('\\', "/");
    let source = format!(
        "module game\n\n\
may_block function index Exercise(index mode)\n\
{{\n\
    let base = \"{base}\"\n\
    let folder = \"{base}/box\"\n\
    var score = mode - mode\n\
    if (File.Exists(folder) || File.IsFolder(folder))\n\
    {{\n\
        return 1\n\
    }}\n\
    match (File.CreateFolder(folder))\n\
    {{\n\
        Ok(_) => {{ score = score + 1 }}\n\
        Error(_) => {{ return 2 }}\n\
    }}\n\
    match (File.CreateFolder(\"{base}/box/sub\"))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 3 }}\n\
    }}\n\
    match (File.WriteText(\"{base}/box/b.txt\", \"b\"))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 4 }}\n\
    }}\n\
    match (File.WriteText(\"{base}/box/a.txt\", \"a\"))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 5 }}\n\
    }}\n\
    if (File.IsFolder(folder) && !File.IsFolder(\"{base}/box/a.txt\") && File.Exists(\"{base}/box/a.txt\"))\n\
    {{\n\
        score = score + 10\n\
    }}\n\
    region frame capacity 256\n\
    {{\n\
        match (frame.ReadFolder(folder))\n\
        {{\n\
            Ok(names) =>\n\
            {{\n\
                if (names == \"a.txt\\nb.txt\\nsub/\\n\")\n\
                {{\n\
                    score = score + 100\n\
                }}\n\
            }}\n\
            Error(_) => {{ return 6 }}\n\
        }}\n\
        match (frame.ReadFolder(\"{base}/missing\"))\n\
        {{\n\
            Ok(_) => {{ return 7 }}\n\
            Error(NotFound) => {{ score = score + 1000 }}\n\
            Error(_) => {{ return 8 }}\n\
        }}\n\
    }}\n\
    match (File.DeleteFolder(folder))\n\
    {{\n\
        Ok(_) => {{ return 9 }}\n\
        Error(_) => {{ score = score + 10000 }}\n\
    }}\n\
    match (File.Rename(\"{base}/box/a.txt\", \"{base}/box/sub/c.txt\"))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 10 }}\n\
    }}\n\
    if (!File.Exists(\"{base}/box/a.txt\") && File.Exists(\"{base}/box/sub/c.txt\"))\n\
    {{\n\
        score = score + 100000\n\
    }}\n\
    match (File.Rename(\"{base}/box/a.txt\", \"{base}/box/d.txt\"))\n\
    {{\n\
        Ok(_) => {{ return 11 }}\n\
        Error(NotFound) => {{ score = score + 1000000 }}\n\
        Error(_) => {{ return 12 }}\n\
    }}\n\
    match (File.Delete(\"{base}/box/sub/c.txt\"))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 13 }}\n\
    }}\n\
    match (File.Delete(\"{base}/box/b.txt\"))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 14 }}\n\
    }}\n\
    match (File.DeleteFolder(\"{base}/box/sub\"))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 15 }}\n\
    }}\n\
    match (File.DeleteFolder(folder))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 16 }}\n\
    }}\n\
    if (File.Exists(folder))\n\
    {{\n\
        return 17\n\
    }}\n\
    match (File.DeleteFolder(base))\n\
    {{\n\
        Ok(_) => {{ score = score + 0 }}\n\
        Error(_) => {{ return 18 }}\n\
    }}\n\
    return score\n\
}}\n"
    );
    let module = compile(&[("main.flick", &source)]);
    let id = module.function_by_name("game.Exercise").unwrap();
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(0)])
            .unwrap(),
        Value::Integer(1 + 10 + 100 + 1000 + 10000 + 100000 + 1000000)
    );
    assert_eq!(
        assert_agreement(&module, "game.Exercise", &integers(&[0, 1])),
        2
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn whole_numbers_in_generic_code_take_the_type_of_t() {
    let source = "module game\n\n\
contract Named\n\
{\n\
    function int64 Code(this)\n\
}\n\
struct Tag\n\
{\n\
    int64 value\n\
}\n\
extend Tag fulfills Named\n\
{\n\
    function int64 Code(this)\n\
    {\n\
        return this.value * 3\n\
    }\n\
}\n\
function T Polynomial<Number T>(T value)\n\
{\n\
    mutable T total = 0\n\
    total = value * value + 2 * value + 1\n\
    if (total > 100)\n\
    {\n\
        return total / 2\n\
    }\n\
    return total\n\
}\n\
function int64 CodeOf<Hashable + Named T>(T first, T second)\n\
{\n\
    if (first == second)\n\
    {\n\
        return 0\n\
    }\n\
    return first.Code() + second.Code()\n\
}\n\
function int64 Exercise(int32 value)\n\
{\n\
    let fraction = float64.From(value) + 0.5\n\
    let whole = Polynomial(int64.From(value))\n\
    let byte = int64.From(Polynomial(uint8.FromWrapping(value % 8)))\n\
    var real = 0\n\
    if (Polynomial(fraction) == 91.125)\n\
    {\n\
        real = 364\n\
    }\n\
    if (Polynomial(fraction) == 2.25)\n\
    {\n\
        real = 9\n\
    }\n\
    let named = CodeOf(Tag{value: whole}, Tag{value: 1})\n\
    return whole * 1000000 + byte * 10000 + int64.From(real) + named\n\
}\n";
    let module = compile(&[("main.flick", source)]);
    assert_eq!(
        assert_agreement(&module, "game.Exercise", &integers(&[0, 3, 7, 12])),
        4
    );
    let id = module.function_by_name("game.Exercise").unwrap();
    // 12: целое 169 → 84; байт 12 % 8 = 4 → 25; дробное 12,5 → 182,25 → 91,125 × 4 = 364;
    // ярлыки (84 + 1) · 3 = 255.
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(12)])
            .unwrap(),
        Value::Integer(84 * 1000000 + 25 * 10000 + 364 + 255)
    );
}

#[test]
fn values_in_texts_are_shown_like_print_shows_them() {
    let source = r#"module game

function index Exercise(index mode)
{
    let score = int32.FromWrapping(mode) * 21
    float32 time = 1.5
    let name = "Аня"
    uint8 small = 200
    region frame capacity 512
    {
        match (frame.TextOf($"Счёт: {score}, {time} с, {name}, {small}, {mode > 0}, {score + (score * 2)}!\t{{x}}"))
        {
            Ok(text) =>
            {
                if (mode == 2 && text == "Счёт: 42, 1.5 с, Аня, 200, true, 126!\t{x}")
                {
                    return 1000 + text.byteCount
                }
                if (mode == 0 && text == "Счёт: 0, 1.5 с, Аня, 200, false, 0!\t{x}")
                {
                    return 2000 + text.byteCount
                }
                return text.byteCount
            }
            Error(_) => return 1
        }
    }
    region tiny capacity 8
    {
        match (tiny.TextOf($"слишком длинный текст: {score}"))
        {
            Ok(_) => return 2
            Error(_) => return 3
        }
    }
}
"#;
    let module = compile(&[("main.flick", source)]);
    let id = module.function_by_name("game.Exercise").unwrap();
    assert_eq!(
        Machine::new(&module)
            .call(id, vec![Value::Integer(2)])
            .unwrap(),
        Value::Integer(1000 + 49)
    );
    assert_eq!(
        assert_agreement(&module, "game.Exercise", &integers(&[0, 2])),
        2
    );
}

#[test]
fn fractions_in_texts_take_the_digits_asked_for() {
    let source = r#"module game

function index Exercise(index mode)
{
    float32 time = 1.005
    float64 pi = 3.14159265358979
    let place = vector3_float32{x: 1.0, y: -0.125, z: 2.5}
    let scale = float32.FromNearest(mode)
    region frame capacity 512
    {
        match (frame.TextOf($"{time:2}|{time * scale:3}|{pi:4}|{pi:0}|{place:2}|{time}"))
        {
            Ok(text) =>
            {
                if (mode == 2 && text == "1.00|2.010|3.1416|3|<1.00, -0.13, 2.50>|1.005")
                {
                    return 1
                }
                if (mode == 0 && text == "1.00|0.000|3.1416|3|<1.00, -0.13, 2.50>|1.005")
                {
                    return 2
                }
                return 3 + text.byteCount
            }
            Error(_) => return 0
        }
    }
}
"#;
    let module = compile(&[("main.flick", source)]);
    let id = module.function_by_name("game.Exercise").unwrap();
    for (mode, expected) in [(2, 1), (0, 2)] {
        assert_eq!(
            Machine::new(&module)
                .call(id, vec![Value::Integer(mode)])
                .unwrap(),
            Value::Integer(expected)
        );
    }
    assert_eq!(
        assert_agreement(&module, "game.Exercise", &integers(&[0, 2])),
        2
    );
}

#[test]
fn texts_with_values_go_into_text_parameters() {
    let source = r#"module game

function index Length(Text text)
{
    return text.byteCount
}

function index Both(Text first, Text second)
{
    if (first == "x=7" && second == "y=2.50")
    {
        return 1000000
    }
    return first.byteCount * 100 + second.byteCount
}

function Result<index, index> Checked(index value)
{
    if (value % 2 == 0)
    {
        return error(value)
    }
    return ok(value)
}

function Result<index, index> Mixed(index value)
{
    // Ошибка второго аргумента выходит из функции между текстом и вызовом.
    let sum = Both($"x={value}", $"{try Checked(value)}")
    return ok(sum)
}

function index Exercise(index mode)
{
    mutable index total = 0
    for (let round in 0..20000)
    {
        total = total + Length($"раунд {round}: {mode}")
    }
    float32 y = 2.5
    total = total + Both($"x={mode}", $"y={y:2}")
    for (let round in 0..1000)
    {
        match (Mixed(index.FromWrapping(round)))
        {
            Ok(value) => total = total + value
            Error(value) => total = total + value % 3
        }
    }
    return total
}
"#;
    let module = compile(&[("main.flick", source)]);
    assert_eq!(
        assert_agreement(&module, "game.Exercise", &integers(&[7, 123])),
        2
    );
    let id = module.function_by_name("game.Exercise").unwrap();
    let Value::Integer(seven) = Machine::new(&module)
        .call(id, vec![Value::Integer(7)])
        .unwrap()
    else {
        panic!("not a number")
    };
    assert!(seven > 1000000);
}

#[test]
fn division_by_powers_of_two_rounds_toward_zero() {
    let module = compile_one(&[
        "function int64 Half(int64 value) { return value / 2 }",
        "function int64 Eighth(int64 value) { return value / 8 }",
        "function int64 One(int64 value) { return value / 1 }",
        "function int64 HalfRest(int64 value) { return value % 2 }",
        "function int64 SixteenthRest(int64 value) { return value % 16 }",
        "function int64 Huge(int64 value) { return value / 1099511627776 }",
        "function int64 HugeRest(int64 value) { return value % 1099511627776 }",
        "function int8 SmallQuarter(int8 value) { return value / 4 }",
        "function int8 SmallRest(int8 value) { return value % 4 }",
        "function uint64 UnsignedQuarter(uint64 value) { return value / 4 }",
        "function uint64 UnsignedRest(uint64 value) { return value % 32 }",
        "function uint8 ByteHalf(uint8 value) { return value / 2 }",
    ]);
    let wide = integers(&[
        i128::from(i64::MIN),
        i128::from(i64::MIN) + 1,
        -1_099_511_627_777,
        -17,
        -16,
        -9,
        -8,
        -3,
        -2,
        -1,
        0,
        1,
        2,
        3,
        7,
        8,
        9,
        1_099_511_627_777,
        i128::from(i64::MAX),
    ]);
    for function in [
        "game.Half",
        "game.Eighth",
        "game.One",
        "game.HalfRest",
        "game.SixteenthRest",
        "game.Huge",
        "game.HugeRest",
    ] {
        assert_eq!(assert_agreement(&module, function, &wide), 19, "{function}");
    }
    let small = integers(&INT8_EDGES);
    for function in ["game.SmallQuarter", "game.SmallRest"] {
        assert_eq!(assert_agreement(&module, function, &small), 9, "{function}");
    }
    let unsigned = integers(&[0, 1, 2, 31, 32, 33, 255, i128::from(u64::MAX)]);
    for function in ["game.UnsignedQuarter", "game.UnsignedRest"] {
        assert_eq!(
            assert_agreement(&module, function, &unsigned),
            8,
            "{function}"
        );
    }
    assert_eq!(
        assert_agreement(&module, "game.ByteHalf", &integers(&UINT8_EDGES)),
        7
    );
}

/// `&&` и `||` над сравнениями и готовыми `boolean` (свой генератор — `and`/`or` вместо
/// выбора).
#[test]
fn boolean_logic_agrees() {
    let module = compile_one(&[
        "function boolean Both(int32 first, int32 second) { return first > 0 && second > 0 }",
        "function boolean Either(int32 first, int32 second) { return first > 0 || second == first }",
        "function boolean Mixed(int32 first, int32 second) { return (first > second || first == 0) && second != 3 }",
        "function boolean Stored(int32 first, int32 second)",
        "{",
        "    let small = first < 2",
        "    let large = second > 5",
        "    return small || (large && !small)",
        "}",
    ]);
    let pairs = integer_pairs(&[-3, 0, 1, 3, 7]);
    for function in ["game.Both", "game.Either", "game.Mixed", "game.Stored"] {
        assert_eq!(
            assert_agreement(&module, function, &pairs),
            25,
            "{function}"
        );
    }
}

/// Два сравнения одних дробных подряд (своё машинное — одним `vucomiss`): ребро
/// треугольника `w > 0 || (w == 0 && верх)`, а также `<` и `==` с NaN и нулями.
#[test]
fn repeated_float_compares_agree() {
    let module = compile_one(&[
        "function boolean Edge(float32 w, boolean isTopLeft) { return w > 0.0 || (w == 0.0 && isTopLeft) }",
        "function int32 Kinds(float64 a, float64 b)",
        "{",
        "    let below = a < b",
        "    let same = a == b",
        "    let above = a > b",
        "    mutable int32 bits = 0",
        "    if (below) { bits = bits + 1 }",
        "    if (same) { bits = bits + 2 }",
        "    if (above) { bits = bits + 4 }",
        "    return bits",
        "}",
    ]);
    let mut edges = Vec::new();
    for w in [-1.0, -0.0, 0.0, 2.5, f64::NAN] {
        for flag in [false, true] {
            edges.push(vec![Value::Float(w), Value::Boolean(flag)]);
        }
    }
    assert_eq!(assert_agreement(&module, "game.Edge", &edges), 10);
    let mut pairs = Vec::new();
    for a in [-1.0, -0.0, 0.0, 3.0, f64::NAN] {
        for b in [-0.0, 0.0, 3.0, f64::NAN] {
            pairs.push(vec![Value::Float(a), Value::Float(b)]);
        }
    }
    assert_eq!(assert_agreement(&module, "game.Kinds", &pairs), 20);
}

/// Переменная-структура в цикле рядом с простыми переменными: поле читается и пишется
/// (оптимизатор переводит её в параметры-поля), а собранная структура и числа идут по
/// одним переходам (свой генератор пишет адрес места структуры в регистр только после
/// пересылки чисел).
#[test]
fn structure_variables_in_loops_agree() {
    let module = compile_one(&[
        "struct Pair",
        "{",
        "    uint64 first",
        "    uint64 second",
        "}",
        "function uint64 Mix(uint64 seed)",
        "{",
        "    var state = Pair{first: seed, second: 1}",
        "    mutable uint64 count = 0",
        "    for (let _ in 0..10)",
        "    {",
        "        state.first = state.first.MultiplyWrapping(3).AddWrapping(1)",
        "        if (state.first % 2 == 0)",
        "        {",
        "            count = count + 1",
        "            state.second = state.second + state.first % 7",
        "        }",
        "    }",
        "    return count + state.first % 1000 + state.second",
        "}",
        "function uint64 Escapes(uint64 seed)",
        "{",
        "    var state = Pair{first: seed, second: 2}",
        "    mutable uint64 total = 0",
        "    for (let step in 0..5)",
        "    {",
        "        state = Pair{first: state.second, second: state.first + uint64.FromWrapping(step)}",
        "        total = total + state.first",
        "    }",
        "    return total + state.second",
        "}",
    ]);
    let seeds = integers(&[0, 1, 7, 12345, i128::from(u32::MAX)]);
    assert_eq!(assert_agreement(&module, "game.Mix", &seeds), 5);
    assert_eq!(assert_agreement(&module, "game.Escapes", &seeds), 5);
}

/// Структура-переменная, адрес которой уходит в вызов, остаётся в памяти. Её копия для
/// функции «по значению» не собирается целиком: поля читаются прямо из памяти, и в других
/// блоках тоже; сама переменная пишется по полям (интерпретатор пишет поле ещё не
/// записанной структуры). Ответы прежние.
#[test]
fn structures_left_in_memory_are_read_by_fields() {
    let module = compile_one(&[
        "struct Tables",
        "{",
        "    Array<uint32> head",
        "    Array<uint32> previous",
        "    index steps",
        "}",
        "function void Bump(exclusive Tables tables, index depth)",
        "{",
        "    tables.steps = tables.steps + 1",
        "    if (depth > 0)",
        "    {",
        "        Bump(tables, depth - 1)",
        "    }",
        "}",
        "function uint32 Follow(Tables tables, index start)",
        "{",
        "    mutable index at = start",
        "    mutable uint32 total = 0",
        "    while (at < tables.head.count)",
        "    {",
        "        total = total.AddWrapping(tables.head[at] ^ tables.previous[at % tables.previous.count])",
        "        at = at + 3",
        "    }",
        "    return total",
        "}",
        "function uint32 Walk(uint32 seed, index rounds)",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        let head = match (frame.NewArray(17, seed))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return 0",
        "        }",
        "        let previous = match (frame.NewArray(5, seed.AddWrapping(1)))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return 0",
        "        }",
        "        var tables = Tables{head: head, previous: previous, steps: 0}",
        "        mutable uint32 result = 0",
        "        for (let round in 0..rounds)",
        "        {",
        "            Bump(tables, 2)",
        "            if (round % 2 == 0)",
        "            {",
        "                result = result ^ Follow(tables, round)",
        "            }",
        "        }",
        "        return result ^ uint32.FromWrapping(tables.steps)",
        "    }",
        "}",
    ]);
    let id = module.function_by_name("game.Walk").expect("Walk");
    let function = &module.functions[id.0];
    let whole_loads = function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter(|instruction| {
            matches!(
                instruction.operation,
                intermediate_representation::Operation::Load { .. }
            ) && matches!(
                function.value_types[instruction.result.0],
                intermediate_representation::IrType::Struct(_)
            )
        })
        .count();
    assert_eq!(whole_loads, 0);
    let inputs: Vec<Vec<Value>> = [(7, 9), (0, 0), (i128::from(u32::MAX), 4), (12345, 30)]
        .iter()
        .map(|(seed, rounds)| vec![Value::Integer(*seed), Value::Integer(*rounds)])
        .collect();
    assert_eq!(assert_agreement(&module, "game.Walk", &inputs), 4);
}

/// Сколько параметров-структур у блоков функции (кроме входа: там параметры функции).
fn struct_block_parameters(module: &Module, name: &str) -> usize {
    use intermediate_representation::IrType;
    let id = module.function_by_name(name).expect(name);
    let function = &module.functions[id.0];
    function
        .blocks
        .iter()
        .skip(1)
        .flat_map(|block| &block.parameters)
        .filter(|parameter| matches!(function.value_types[parameter.0], IrType::Struct(_)))
        .count()
}

/// Лучшее найденное, которое цикл передаёт через ветки и выход (`break`) и которое выходит
/// целиком (`return`), идёт по полям: параметров-структур у блоков не остаётся, структура
/// собирается один раз перед `return`. Начало из параметра функции разбирается на поля
/// перед циклом. Ответы прежние.
#[test]
fn structures_carried_out_of_loops_travel_by_fields() {
    let module = compile_one(&[
        "struct Best",
        "{",
        "    uint64 length",
        "    uint64 distance",
        "}",
        "function Best Search(uint64 seed, uint64 limit)",
        "{",
        "    var best = Best{length: 0, distance: 0}",
        "    mutable uint64 state = seed",
        "    mutable uint64 steps = 0",
        "    while (steps < limit)",
        "    {",
        "        state = state.MultiplyWrapping(6364136223846793005).AddWrapping(1442695040888963407)",
        "        let length = (state >> 33) % 64",
        "        if (length > best.length)",
        "        {",
        "            best = Best{length: length, distance: steps}",
        "            if (length >= 60)",
        "            {",
        "                break",
        "            }",
        "        }",
        "        steps = steps + 1",
        "    }",
        "    return best",
        "}",
        "function Best Improve(Best start, uint64 seed)",
        "{",
        "    var best = start",
        "    mutable uint64 state = seed",
        "    for (let step in uint64.From(0)..20)",
        "    {",
        "        state = state.MultiplyWrapping(6364136223846793005).AddWrapping(1442695040888963407)",
        "        let length = (state >> 40) % 100",
        "        if (length > best.length)",
        "        {",
        "            best = Best{length: length, distance: best.distance + step}",
        "        }",
        "    }",
        "    return best",
        "}",
        "function uint64 Score(uint64 seed, uint64 limit)",
        "{",
        "    let found = Improve(Search(seed, limit), seed + 1)",
        "    return found.length * 1000 + found.distance",
        "}",
    ]);
    for name in ["game.Search", "game.Improve", "game.Score"] {
        assert_eq!(struct_block_parameters(&module, name), 0, "{name}");
    }
    let inputs: Vec<Vec<Value>> = [(0, 0), (1, 50), (7, 3), (12345, 50), (99, 1000)]
        .iter()
        .map(|(seed, limit)| vec![Value::Integer(*seed), Value::Integer(*limit)])
        .collect();
    assert_eq!(assert_agreement(&module, "game.Score", &inputs), 5);
}

/// Сколько проверяемых сложений и вычитаний целых осталось в функции и сколько блоков
/// получают `boolean` параметром.
fn checked_and_boolean_parameters(module: &Module, name: &str) -> (usize, usize) {
    use intermediate_representation::{ArithmeticMode, BinaryOperator, IrType, Operation};
    let id = module.function_by_name(name).expect(name);
    let function = &module.functions[id.0];
    let mut checked = 0;
    let mut boolean_parameters = 0;
    for block in function.blocks.iter().skip(1) {
        boolean_parameters += block
            .parameters
            .iter()
            .filter(|parameter| function.value_types[parameter.0] == IrType::Boolean)
            .count();
    }
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        if matches!(
            instruction.operation,
            Operation::Binary {
                operator: BinaryOperator::Add | BinaryOperator::Subtract,
                mode: ArithmeticMode::Checked,
                ..
            }
        ) {
            checked += 1;
        }
    }
    (checked, boolean_parameters)
}

/// Под условием `i < n` шаг `i + 1` переполниться не может — проверка снимается; условие
/// `a && b` цикла — два прямых перехода, без сборки `boolean`. Там, где доказательства
/// нет (`i + 2`, шаг вне условия), проверка остаётся, и ответы прежние.
#[test]
fn known_conditions_remove_checks_only_where_proven() {
    let module = compile_one(&[
        "function uint32 CountUp(uint32 limit)",
        "{",
        "    mutable uint32 count = 0",
        "    mutable uint32 total = 0",
        "    while (count < limit && total.AddWrapping(count) != 1000)",
        "    {",
        "        total = total.AddWrapping(count)",
        "        count = count + 1",
        "    }",
        "    return total",
        "}",
        "",
        "function uint8 StepTwo(uint8 limit)",
        "{",
        "    mutable uint8 count = 0",
        "    while (count < limit)",
        "    {",
        "        count = count + 2",
        "    }",
        "    return count",
        "}",
        "",
        "function int32 Last(int32 first, int32 count)",
        "{",
        "    if (first < count)",
        "    {",
        "        return count - 1",
        "    }",
        "    return first + 1",
        "}",
        "",
        "function int32 Known(int32 value)",
        "{",
        "    if (value > 10)",
        "    {",
        "        if (value > 10)",
        "        {",
        "            return (value ^ value) + value * 1",
        "        }",
        "        return 77",
        "    }",
        "    return 0 - 1",
        "}",
    ]);
    assert_eq!(
        checked_and_boolean_parameters(&module, "game.CountUp"),
        (0, 0)
    );
    // `count + 2` при `count < limit` может переполниться (254 + 2).
    assert_eq!(checked_and_boolean_parameters(&module, "game.StepTwo").0, 1);
    // `count - 1` под `first < count` — без проверки; `first + 1` вне условия — с ней.
    assert_eq!(checked_and_boolean_parameters(&module, "game.Last").0, 1);
    let text = intermediate_representation::render_module(&module);
    let known = text
        .split("function game.Known")
        .nth(1)
        .and_then(|rest| rest.split("\nfunction ").next())
        .expect("функция напечатана");
    assert!(!known.contains("77"), "повторное условие известно: {known}");
    assert!(!known.contains("xor"), "`x ^ x` — ноль: {known}");

    let small: Vec<i128> = vec![0, 1, 2, 3, 7, 45, 46, 100, 253, 254, 255];
    assert!(assert_agreement(&module, "game.CountUp", &integers(&small)) > 0);
    assert!(assert_agreement(&module, "game.StepTwo", &integers(&small)) > 0);
    let edges: Vec<i128> = vec![
        i128::from(i32::MIN),
        i128::from(i32::MIN) + 1,
        -1,
        0,
        1,
        10,
        11,
        i128::from(i32::MAX) - 1,
        i128::from(i32::MAX),
    ];
    assert!(assert_agreement(&module, "game.Last", &integer_pairs(&edges)) > 0);
    assert!(assert_agreement(&module, "game.Known", &integers(&edges)) > 0);
}

/// Условия ветвлений над командой уточняют её операнды: `candidate - 1` под
/// `candidate != 0`; разность `a - b` под `b < a` (или `b + 3 <= a`, тогда она не меньше
/// трёх, и `(a - b).Minimum(258) - 1` тоже без проверки). Без условия проверка остаётся,
/// ответы прежние.
#[test]
fn branch_conditions_bound_differences() {
    let module = compile_one(&[
        "function uint64 Previous(uint64 candidate)",
        "{",
        "    if (candidate != 0)",
        "    {",
        "        return candidate - 1",
        "    }",
        "    return 99",
        "}",
        "function uint64 Distance(uint64 position, uint64 start)",
        "{",
        "    if (start >= position)",
        "    {",
        "        return 0",
        "    }",
        "    return position - start",
        "}",
        "function uint64 LastIndex(uint64 count, uint64 position)",
        "{",
        "    if (position + 3 > count)",
        "    {",
        "        return 0",
        "    }",
        "    let limit = (count - position).Minimum(258)",
        "    return limit - 1",
        "}",
        "function uint64 Unknown(uint64 first, uint64 second)",
        "{",
        "    if (first != 0)",
        "    {",
        "        return second - first",
        "    }",
        "    return 1",
        "}",
    ]);
    // Остаётся только `position + 3` (оно может переполниться) и вычитание без условия.
    assert_eq!(
        checked_and_boolean_parameters(&module, "game.Previous").0,
        0
    );
    assert_eq!(
        checked_and_boolean_parameters(&module, "game.Distance").0,
        0
    );
    assert_eq!(
        checked_and_boolean_parameters(&module, "game.LastIndex").0,
        1
    );
    assert_eq!(checked_and_boolean_parameters(&module, "game.Unknown").0, 1);
    let edges: Vec<i128> = vec![
        0,
        1,
        2,
        3,
        4,
        258,
        262,
        i128::from(u64::MAX) - 2,
        i128::from(u64::MAX),
    ];
    assert!(assert_agreement(&module, "game.Previous", &integers(&edges)) > 0);
    assert!(assert_agreement(&module, "game.Distance", &integer_pairs(&edges)) > 0);
    assert!(assert_agreement(&module, "game.LastIndex", &integer_pairs(&edges)) > 0);
    assert!(assert_agreement(&module, "game.Unknown", &integer_pairs(&edges)) > 0);
}

/// Сколько остановок `maximum_iterations` осталось в функции после оптимизации.
fn iteration_limit_traps(module: &Module, name: &str) -> usize {
    let text = intermediate_representation::render_module(module);
    text.split(&format!("function {name}("))
        .nth(1)
        .and_then(|rest| rest.split("\nfunction ").next())
        .expect("функция напечатана")
        .matches("trap IterationLimitExceeded")
        .count()
}

/// Доказанное обещание `maximum_iterations` (прибавление, удвоение, деление пополам) не
/// проверяется; обещание на шаг меньше доказанного проверяется по-прежнему.
#[test]
fn iteration_limits_are_removed_only_where_proven() {
    let module = compile_one(&[
        "function uint32 Additive(uint32 limit)",
        "{",
        "    mutable uint32 count = 0",
        "    mutable uint32 total = 0",
        "    while (count < limit.Minimum(100)) maximum_iterations 100",
        "    {",
        "        total = total.AddWrapping(count)",
        "        count = count + 1",
        "    }",
        "    return total",
        "}",
        "",
        "function uint32 AdditiveShort(uint32 limit)",
        "{",
        "    mutable uint32 count = 0",
        "    while (count < limit.Minimum(100)) maximum_iterations 99",
        "    {",
        "        count = count + 1",
        "    }",
        "    return count",
        "}",
        "",
        "function uint8 Doubling(uint8 limit)",
        "{",
        "    mutable uint8 value = 0",
        "    mutable uint8 steps = 0",
        "    while (value < limit) maximum_iterations 8",
        "    {",
        "        value = value * 2 + 1",
        "        steps = steps + 1",
        "    }",
        "    return steps",
        "}",
        "",
        "function uint16 Halving(uint16 start)",
        "{",
        "    mutable uint16 value = start",
        "    mutable uint16 steps = 0",
        "    while (value > 0) maximum_iterations 16",
        "    {",
        "        value = value >> 1",
        "        steps = steps + 1",
        "    }",
        "    return steps",
        "}",
        "",
        "function uint16 HalvingShort(uint16 start)",
        "{",
        "    mutable uint16 value = start",
        "    while (value > 0) maximum_iterations 15",
        "    {",
        "        value = value / 2",
        "    }",
        "    return value",
        "}",
    ]);
    assert_eq!(iteration_limit_traps(&module, "game.Additive"), 0);
    assert_eq!(iteration_limit_traps(&module, "game.AdditiveShort"), 1);
    assert_eq!(iteration_limit_traps(&module, "game.Doubling"), 0);
    assert_eq!(iteration_limit_traps(&module, "game.Halving"), 0);
    assert_eq!(iteration_limit_traps(&module, "game.HalvingShort"), 1);

    let unsigned: Vec<i128> = vec![0, 1, 2, 7, 98, 99, 100, 101, 254, 255];
    assert_eq!(
        assert_agreement(&module, "game.Additive", &integers(&unsigned)),
        10
    );
    // 100 и больше — сотый шаг сверх обещания 99: остановка у всех.
    assert_eq!(
        assert_agreement(&module, "game.AdditiveShort", &integers(&unsigned)),
        6
    );
    assert_eq!(
        assert_agreement(&module, "game.Doubling", &integers(&unsigned)),
        10
    );
    let wide: Vec<i128> = vec![0, 1, 2, 3, 255, 32767, 32768, 65534, 65535];
    assert_eq!(
        assert_agreement(&module, "game.Halving", &integers(&wide)),
        9
    );
    // 32768 и больше делятся 16 раз.
    assert_eq!(
        assert_agreement(&module, "game.HalvingShort", &integers(&wide)),
        6
    );
}

/// Текст одной функции после оптимизаций.
fn function_text(module: &Module, name: &str) -> String {
    intermediate_representation::render_module(module)
        .split(&format!("function {name}("))
        .nth(1)
        .and_then(|rest| rest.split("\nfunction ").next())
        .expect("функция напечатана")
        .to_string()
}

/// Диапазоны значений (`x % 16 + 97` без проверки, `x % 16 + 250` — с ней), запись в обеих
/// ветвях — запись выбранного значения, цикл с двумя выходами, ненужный счётчик цикла,
/// `2·x` и `x / 2ᵏ`. Ответы — те же у всех генераторов, а дробные — до бита те же, что
/// посчитанные здесь же без оптимизаций.
#[test]
fn ranges_merged_stores_and_float_identities_agree() {
    let module = compile_one(&[
        "function uint64 Letters(uint64 seed, index count)",
        "{",
        "    region scratch capacity 8192",
        "    {",
        "        var data = match (scratch.NewArray(count.Minimum(4096), uint8.From(0)))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return 0",
        "        }",
        "        mutable uint64 state = seed | 1",
        "        for (let i in 0..data.count)",
        "        {",
        "            state = state ^ (state << 13)",
        "            state = state ^ (state >> 7)",
        "            let word = state % 16",
        "            if (word < 3)",
        "            {",
        "                data[i] = 32",
        "            }",
        "            else",
        "            {",
        "                data[i] = uint8.FromWrapping(97 + word)",
        "            }",
        "        }",
        "        mutable uint64 total = 0",
        "        for (let byte in data)",
        "        {",
        "            total = total * 31 % 1000000007 + uint64.From(byte)",
        "        }",
        "        return total",
        "    }",
        "}",
        "",
        "function uint8 Fits(uint8 value)",
        "{",
        "    return value % 16 + 239",
        "}",
        "",
        "function uint8 Overflows(uint8 value)",
        "{",
        "    return value % 16 + 250",
        "}",
        "",
        "function int8 SignedFits(int8 value)",
        "{",
        "    return value % 10 + 118",
        "}",
        "",
        "function int8 SignedOverflows(int8 value)",
        "{",
        "    return value % 10 + 119",
        "}",
        "",
        "function boolean AlwaysTrue(uint32 value)",
        "{",
        "    return value % 16 < 16 && value >= 0 && (value & 0xFF) <= 255",
        "}",
        "",
        "function uint32 EscapeAt(int32 column)",
        "{",
        "    let real = float32.FromNearest(column) / 16.0 - 2.0",
        "    var x = 0.0",
        "    var y = 0.0",
        "    mutable uint32 count = 0",
        "    mutable uint32 unused = 0",
        "    while (count < 64 && x * x + y * y <= 4.0) maximum_iterations 64",
        "    {",
        "        let next = x * x - y * y + real",
        "        y = 2.0 * x * y + 0.5",
        "        x = next",
        "        count = count + 1",
        "        unused = unused.AddWrapping(77)",
        "    }",
        "    return count",
        "}",
        "",
        "function float32 Powers(float32 value)",
        "{",
        "    return (2.0 * value) - value * 2.0 + value / 4.0 + value / -0.5 + value / 1024.0",
        "}",
        "",
        "function float64 WidePowers(float64 value)",
        "{",
        "    return value * 2.0 + value / 0.125 - value / 2.0",
        "}",
    ]);
    // Запись в обеих ветвях — выбор значения и одна запись.
    let letters = function_text(&module, "game.Letters");
    assert!(letters.contains("select"), "{letters}");
    // `x % 16 + 239` без проверки, `x % 16 + 250` — с ней.
    assert!(function_text(&module, "game.Fits").contains("add.wrapping"));
    assert!(!function_text(&module, "game.Overflows").contains("add.wrapping"));
    assert!(function_text(&module, "game.SignedFits").contains("add.wrapping"));
    assert!(!function_text(&module, "game.SignedOverflows").contains("add.wrapping"));
    let always = function_text(&module, "game.AlwaysTrue");
    assert!(
        !always.contains("less") && !always.contains("greater"),
        "{always}"
    );
    // Ненужный счётчик пропал, `2·x` — сложение.
    let escape = function_text(&module, "game.EscapeAt");
    assert!(!escape.contains("constant 77"), "{escape}");
    // `x·x`, `y·y`, `(x + x)·y` и `column · 0.0625` (вместо деления на 16).
    assert_eq!(escape.matches("multiply").count(), 4, "{escape}");
    assert!(!function_text(&module, "game.Powers").contains("divide"));

    let seeds: Vec<Vec<Value>> = [0, 1, 7, 12345, u64::MAX as i128]
        .iter()
        .flat_map(|seed| {
            [0, 1, 3, 100, 4096, 5000]
                .iter()
                .map(move |count| vec![Value::Integer(*seed), Value::Integer(*count)])
        })
        .collect();
    assert_eq!(assert_agreement(&module, "game.Letters", &seeds), 30);
    let all_uint8: Vec<i128> = (0..=255).collect();
    let all_int8: Vec<i128> = (-128..=127).collect();
    assert_eq!(
        assert_agreement(&module, "game.Fits", &integers(&all_uint8)),
        256
    );
    // `x % 16` от 6 — переполнение: остановка (интерпретатор), остальные сравниваются.
    assert_eq!(
        assert_agreement(&module, "game.Overflows", &integers(&all_uint8)),
        96
    );
    assert_eq!(
        assert_agreement(&module, "game.SignedFits", &integers(&all_int8)),
        256
    );
    // `x % 10 == 9` (9, 19, …, 119) — переполнение.
    assert_eq!(
        assert_agreement(&module, "game.SignedOverflows", &integers(&all_int8)),
        256 - 12
    );
    let edges = [0, 1, 15, 16, 255, 256, i128::from(u32::MAX)];
    assert_eq!(
        assert_agreement(&module, "game.AlwaysTrue", &integers(&edges)),
        7
    );
    let columns: Vec<i128> = (-8..72).collect();
    assert_eq!(
        assert_agreement(&module, "game.EscapeAt", &integers(&columns)),
        80
    );
    let specials = [
        0.0,
        -0.0,
        1.0,
        -3.5,
        f64::from(f32::MIN_POSITIVE),
        f64::from(f32::MIN_POSITIVE) / 8.0,
        f64::from(f32::MAX),
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        1e-40,
    ];
    assert_eq!(
        assert_agreement(&module, "game.Powers", &floats(&specials)),
        11
    );
    assert_eq!(
        assert_agreement(&module, "game.WidePowers", &floats(&specials)),
        11
    );
    // До бита то же, что те же действия без замен.
    let powers = module.function_by_name("game.Powers").expect("Powers");
    let wide = module
        .function_by_name("game.WidePowers")
        .expect("WidePowers");
    for special in specials {
        let narrow = special as f32;
        let expected =
            (2.0 * narrow) - narrow * 2.0 + narrow / 4.0 + narrow / -0.5 + narrow / 1024.0;
        let Ok(Value::Float(actual)) =
            Machine::new(&module).call(powers, vec![Value::Float(f64::from(narrow))])
        else {
            panic!("Powers({narrow}) answers");
        };
        assert!(
            (actual as f32).to_bits() == expected.to_bits()
                || (expected.is_nan() && actual.is_nan()),
            "Powers({narrow}) = {actual}, expected {expected}"
        );
        let expected = special * 2.0 + special / 0.125 - special / 2.0;
        let Ok(Value::Float(actual)) =
            Machine::new(&module).call(wide, vec![Value::Float(special)])
        else {
            panic!("WidePowers({special}) answers");
        };
        assert!(
            actual.to_bits() == expected.to_bits() || (expected.is_nan() && actual.is_nan()),
            "WidePowers({special}) = {actual}, expected {expected}"
        );
    }
}

/// `vector3` в структуре занимает 12 байт, следующее поле — в его хвосте (как std430): запись
/// вектора не задевает соседа в любом порядке записей; массивы `vector3` — по 16 байт.
#[test]
fn vector3_fields_share_their_tail_with_the_next_field() {
    let module = compile_one(&[
        "struct Body",
        "{",
        "    vector3_float32 place",
        "    uint32 count",
        "    vector3_float32 speed",
        "    float32 mass",
        "    vector3_float32 tint",
        "    uint8 tag",
        "}",
        "",
        "function float32 Bodies(index count, float32 step)",
        "{",
        "    region frame capacity 65536",
        "    {",
        "        let start = Body{",
        "            place: vector3_float32{x: 1.0, y: 2.0, z: 3.0},",
        "            count: 7,",
        "            speed: vector3_float32{x: 0.5, y: -1.0, z: 2.0},",
        "            mass: 4.0,",
        "            tint: vector3_float32{x: 0.1, y: 0.2, z: 0.3},",
        "            tag: 9",
        "        }",
        "        var bodies = match (frame.NewArray(count.Minimum(64), start))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1.0",
        "        }",
        "        for (let i in 0..bodies.count)",
        "        {",
        "            bodies[i].count = bodies[i].count + uint32.FromWrapping(i)",
        "            bodies[i].place = bodies[i].place + bodies[i].speed.Scaled(step)",
        "            bodies[i].mass = bodies[i].mass * 0.5",
        "            bodies[i].speed = bodies[i].speed.Scaled(0.25)",
        "            bodies[i].tag = bodies[i].tag + 1",
        "            bodies[i].tint = bodies[i].tint + bodies[i].place",
        "            if (i % 3 == 1)",
        "            {",
        "                let copy = bodies[i]",
        "                bodies[i] = Body{",
        "                    place: copy.tint,",
        "                    count: copy.count * 2,",
        "                    speed: copy.place,",
        "                    mass: copy.mass + 1.0,",
        "                    tint: copy.speed,",
        "                    tag: copy.tag",
        "                }",
        "            }",
        "        }",
        "        mutable float32 total = 0.0",
        "        for (let body in bodies)",
        "        {",
        "            total = total + body.place.x + body.place.y * 2.0 + body.place.z * 3.0",
        "            total = total + float32.FromNearest(body.count) + body.speed.Dot(body.tint)",
        "            total = total + body.mass + float32.FromNearest(body.tag) + body.tint.z",
        "        }",
        "        return total",
        "    }",
        "}",
        "",
        "function float32 Points(index count)",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        var points = match (frame.NewArray(count.Minimum(32), vector3_float32.Filled(1.5)))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return -1.0",
        "        }",
        "        for (let i in 0..points.count)",
        "        {",
        "            let lane = float32.FromNearest(i)",
        "            points[i] = vector3_float32{x: lane, y: points[i].y + lane, z: -lane}",
        "        }",
        "        mutable float32 total = 0.0",
        "        for (let point in points)",
        "        {",
        "            total = total + point.x * 3.0 + point.y + point.z * 5.0 + point.Length()",
        "        }",
        "        return total",
        "    }",
        "}",
    ]);
    let layout = intermediate_representation::DataLayout::new(&module);
    let body = module
        .structs
        .iter()
        .position(|layout| layout.name == "game.Body")
        .expect("Body");
    // place@0, count@12 (в хвосте), speed@16, mass@28, tint@32, tag@44; размер 48.
    assert_eq!(
        layout.structs[body].field_offsets,
        vec![0, 12, 16, 28, 32, 44]
    );
    assert_eq!(layout.structs[body].layout.size, 48);
    let mut cases = Vec::new();
    for count in [0, 1, 2, 5, 64, 100] {
        for step in [0.0, 0.5, -3.25] {
            cases.push(vec![Value::Integer(count), Value::Float(step)]);
        }
    }
    assert_eq!(assert_agreement(&module, "game.Bodies", &cases), 18);
    assert_eq!(
        assert_agreement(&module, "game.Points", &integers(&[0, 1, 7, 32, 40])),
        5
    );
}

/// Ненужный ответ проверяемого действия (оно остаётся ради остановки при переполнении)
/// живёт одну команду: его регистр не может быть регистром операнда, который нужен
/// дальше (раскладка по отрезкам жизни с «дырами» однажды так ошиблась).
#[test]
fn unused_checked_results_keep_their_operands() {
    let module = compile_one(&[
        "function uint32 Later(uint32 value, uint32 other)",
        "{",
        "    let unused = value + 5",
        "    let also = value * other",
        "    let third = other / value.Maximum(1)",
        "    return value * 3 + other",
        "}",
        "",
        "function uint64 InLoop(uint64 count)",
        "{",
        "    mutable uint64 total = 0",
        "    for (let i in 0..count.Minimum(100))",
        "    {",
        "        let unused = i + 1000",
        "        let quotient = total / (i + 1)",
        "        total = total + i * 2",
        "    }",
        "    return total",
        "}",
    ]);
    let pairs: Vec<Vec<Value>> = [0i128, 1, 7, 1000, i128::from(u32::MAX)]
        .iter()
        .flat_map(|value| {
            [0i128, 3, 65536]
                .iter()
                .map(move |other| vec![Value::Integer(*value), Value::Integer(*other)])
        })
        .collect();
    // `u32::MAX + 5` переполняется: эти три входа останавливаются у всех.
    assert_eq!(assert_agreement(&module, "game.Later", &pairs), 12);
    assert_eq!(
        assert_agreement(&module, "game.InLoop", &integers(&[0, 1, 2, 50, 100, 200])),
        6
    );
}

/// Диапазоны счётчиков циклов (условие цикла над переходом): там, где переполнения быть
/// не может, проверка снимается; где может — остаётся и останавливает программу так же,
/// как без оптимизаций.
#[test]
fn ranges_of_loop_counters_keep_answers() {
    let lines = [
        "function uint64 Unbounded(uint64 count)",
        "{",
        "    mutable uint64 total = 0",
        "    mutable uint64 i = 0",
        "    while (i < count) maximum_iterations 100",
        "    {",
        "        total = total.AddWrapping(i * 2 + 1)",
        "        i = i + 1",
        "    }",
        "    return total",
        "}",
        "",
        "function uint32 Squares(uint32 limit)",
        "{",
        "    mutable uint32 total = 0",
        "    mutable uint32 i = 0",
        "    while (i < limit.Minimum(1000)) maximum_iterations 1000",
        "    {",
        "        total = total.AddWrapping(i * i)",
        "        i = i + 1",
        "    }",
        "    return total",
        "}",
        "",
        "function int64 Downward(int32 start)",
        "{",
        "    mutable int64 total = 0",
        "    mutable int32 k = start",
        "    while (k > -5) maximum_iterations 400",
        "    {",
        "        total = total + int64.From(k * 1000)",
        "        k = k - 3",
        "    }",
        "    return total",
        "}",
        "",
        "function uint8 OtherCounter(uint8 start)",
        "{",
        "    mutable uint8 i = start",
        "    mutable uint8 j = 0",
        "    while (j < 10) maximum_iterations 10",
        "    {",
        "        i = i + 25",
        "        j = j + 1",
        "    }",
        "    return i",
        "}",
        "",
        "function uint16 Nested(uint16 rows, uint16 columns)",
        "{",
        "    mutable uint16 total = 0",
        "    for (let row in 0..rows.Minimum(40))",
        "    {",
        "        for (let column in 0..columns.Minimum(row + 1))",
        "        {",
        "            total = total.AddWrapping(row * 40 + column)",
        "        }",
        "    }",
        "    return total",
        "}",
        "",
        "function uint32 NotTen(uint32 start)",
        "{",
        "    mutable uint32 i = start",
        "    mutable uint32 steps = 0",
        "    while (i != 10) maximum_iterations 20",
        "    {",
        "        i = i + 1",
        "        steps = steps + 1",
        "    }",
        "    return steps * 100 + i",
        "}",
    ];
    let module = compile_one(&lines);
    // `i < 1000`: `i·i` и `i + 1` без проверок.
    let squares = function_text(&module, "game.Squares");
    assert!(
        squares.contains("multiply.wrapping") && !squares.contains("= multiply v"),
        "{squares}"
    );
    assert!(!squares.contains("IterationLimitExceeded"), "{squares}");
    let wide: Vec<i128> = vec![0, 1, 2, 50, 99, 100, 101, i128::from(u64::MAX)];
    let narrow: Vec<i128> = vec![0, 1, 7, 999, 1000, 1001, i128::from(u32::MAX)];
    let signed: Vec<i128> = vec![-10, -5, -4, 0, 1, 2, 100, 700, 1200, i128::from(i32::MAX)];
    let bytes: Vec<i128> = vec![0, 1, 5, 6, 10, 255];
    let starts: Vec<i128> = vec![0, 5, 9, 10, 11, i128::from(u32::MAX)];
    let mut grid = Vec::new();
    for rows in [0, 1, 3, 40, 100] {
        for columns in [0, 1, 5, 41, 65535] {
            grid.push(vec![Value::Integer(rows), Value::Integer(columns)]);
        }
    }
    for (function, inputs) in [
        ("game.Unbounded", integers(&wide)),
        ("game.Squares", integers(&narrow)),
        ("game.Downward", integers(&signed)),
        ("game.OtherCounter", integers(&bytes)),
        ("game.Nested", grid.clone()),
        ("game.NotTen", integers(&starts)),
    ] {
        assert_eq!(
            assert_optimization_keeps_answers(&lines, function, &inputs),
            inputs.len()
        );
        assert_agreement(&module, function, &inputs);
    }
}

/// Запись в текстуру sRGB — по порогам, чтение — по таблице ступеней: байт и цвет те же,
/// что у эталона `srgb::encoded_byte` и `srgb::decode` (у порогов, у соседних чисел и у
/// особых чисел), и у генераторов тот же ответ.
#[test]
fn srgb_textures_write_and_read_like_the_reference() {
    let module = compile_one(&[
        "may_block function Result<float32, GpuError> Run(float32 value)",
        "{",
        "    var picture = try Gpu.NewTextureSrgb(2, 1, vector4_float32.Filled(0.0))",
        "    picture.Write(1, 0, vector4_float32{x: value, y: 0.5, z: value * 0.5, w: value})",
        "    let color = picture.Read(1, 0)",
        "    return ok(color.x * 1000000.0 + color.y + color.z * 1000.0 + color.w * 0.001)",
        "}",
        "",
        "may_block function float32 Go(float32 value)",
        "{",
        "    return match (Run(value))",
        "    {",
        "        Ok(total) => total",
        "        Error(_) => -1.0",
        "    }",
        "}",
        "",
        "// Заливка при создании — `Pack(Encode(цвет))` (шаги Ньютона), запись — пороги.",
        "may_block function Result<boolean, GpuError> Compare(float32 value)",
        "{",
        "    let color = vector4_float32{x: value, y: value * 0.25, z: 1.0 - value, w: 0.5}",
        "    var picture = try Gpu.NewTextureSrgb(2, 1, color)",
        "    picture.Write(1, 0, color)",
        "    let filled = picture.Read(0, 0)",
        "    let written = picture.Read(1, 0)",
        "    return ok(filled.x == written.x && filled.y == written.y && filled.z == written.z)",
        "}",
        "",
        "may_block function boolean Same(float32 value)",
        "{",
        "    return match (Compare(value))",
        "    {",
        "        Ok(same) => same",
        "        Error(_) => false",
        "    }",
        "}",
    ]);
    let srgb = |x: f32| {
        intermediate_representation::srgb::decode_table()
            [intermediate_representation::srgb::encoded_byte(x) as usize]
    };
    let alpha = |x: f32| {
        let scaled = x * 255.0;
        let limited = if scaled < 255.0 { scaled } else { 255.0 };
        let clamped = if scaled > 0.0 { limited } else { 0.0 };
        clamped.round_ties_even() / 255.0
    };
    let mut inputs: Vec<f32> = vec![
        0.0,
        -0.0,
        -1.0,
        1.0,
        2.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.003_130_8,
        0.5,
    ];
    for threshold in &intermediate_representation::srgb::encode_thresholds()[1..] {
        let bits = threshold.to_bits();
        inputs.push(f32::from_bits(bits - 1));
        inputs.push(*threshold);
    }
    for value in &inputs {
        let Value::Float(actual) = Machine::new(&module)
            .call_by_name("game.Go", vec![Value::Float(f64::from(*value))])
            .unwrap_or_else(|trap| panic!("{trap:?}"))
        else {
            panic!("not a float");
        };
        let expected = srgb(*value) * 1_000_000.0
            + srgb(0.5)
            + srgb(*value * 0.5) * 1000.0
            + alpha(*value) * 0.001;
        assert_eq!(
            (actual as f32).to_bits(),
            expected.to_bits(),
            "value {value:e}"
        );
    }
    let cases: Vec<Vec<Value>> = inputs
        .iter()
        .map(|value| vec![Value::Float(f64::from(*value))])
        .collect();
    assert_eq!(assert_agreement(&module, "game.Go", &cases), cases.len());
    // Равномерно по битам 0…1 и у порогов: запись по порогам — тот же байт, что заливка.
    let mut evenly: Vec<Vec<Value>> = cases.clone();
    let mut bits = 0u32;
    while bits <= 1.0f32.to_bits() {
        evenly.push(vec![Value::Float(f64::from(f32::from_bits(bits)))]);
        bits += 1_048_573;
    }
    for case in &evenly {
        assert_eq!(
            Machine::new(&module).call_by_name("game.Same", case.clone()),
            Ok(Value::Boolean(true)),
            "{case:?}"
        );
    }
    assert_eq!(
        assert_agreement(&module, "game.Same", &evenly),
        evenly.len()
    );
}

/// Пересылки обратного перехода цикла делаются до сравнения (один условный переход назад),
/// только если не портят того, что нужно выходу: значения по кругу (`a, b, c = b, c, a + b`),
/// дробные константы в регистрах на время цикла и счётчики, нужные после цикла.
#[test]
fn loop_back_edges_keep_exit_values() {
    let lines = [
        "function uint64 Rotating(uint64 count)",
        "{",
        "    mutable uint64 a = 1",
        "    mutable uint64 b = 2",
        "    mutable uint64 c = 3",
        "    mutable uint64 i = 0",
        "    while (i < count.Minimum(60)) maximum_iterations 60",
        "    {",
        "        let next = a.AddWrapping(b)",
        "        a = b",
        "        b = c",
        "        c = next",
        "        i = i + 1",
        "    }",
        "    return a.MultiplyWrapping(1000003) ^ b.MultiplyWrapping(1009) ^ c ^ i",
        "}",
        "",
        "function float32 Orbit(float32 real, uint32 limit)",
        "{",
        "    var x = 0.0",
        "    var y = 0.0",
        "    mutable uint32 count = 0",
        "    while (count < limit.Minimum(100) && x * x + y * y <= 4.0) maximum_iterations 100",
        "    {",
        "        let next = x * x - y * y + real",
        "        y = 2.0 * x * y + 0.25",
        "        x = next",
        "        count = count + 1",
        "    }",
        "    return x * 3.0 + y + float32.FromNearest(count) * 100.0",
        "}",
    ];
    let module = compile_one(&lines);
    let counts = integers(&[0, 1, 2, 3, 59, 60, 61, 1000]);
    assert_optimization_keeps_answers(&lines, "game.Rotating", &counts);
    assert_eq!(
        assert_agreement(&module, "game.Rotating", &counts),
        counts.len()
    );
    let mut orbits = Vec::new();
    for real in [-2.5f64, -1.0, -0.75, 0.0, 0.25, 0.3, 1.0] {
        for limit in [0i128, 1, 5, 100, 1000] {
            orbits.push(vec![Value::Float(real), Value::Integer(limit)]);
        }
    }
    assert_optimization_keeps_answers(&lines, "game.Orbit", &orbits);
    assert_eq!(
        assert_agreement(&module, "game.Orbit", &orbits),
        orbits.len()
    );
}

#[test]
fn trace_marks_do_not_change_answers_on_any_executor() {
    let module = compile_one(&[
        "function int32 Check(int32 count)",
        "{",
        "    var total = 0",
        "    for (let number in 1..count)",
        "    {",
        "        Trace.Hit()",
        "        Trace.Value(\"number\", number)",
        "        total += number",
        "    }",
        "    Trace.Value(\"total\", total)",
        "    return total",
        "}",
    ]);
    // Отметки не влияют на ответ: три исполнителя совпадают на обоих наборах.
    let inputs = [vec![Value::Integer(5)], vec![Value::Integer(1)]];
    assert_eq!(
        assert_agreement(&module, "game.Check", &inputs),
        inputs.len()
    );
    // С включённой записью интерпретатор пишет отметки, но ответ тот же.
    let mut machine = Machine::new(&module);
    machine.enable_trace(100);
    let check = module.function_by_name("game.Check").expect("функция есть");
    assert_eq!(
        machine
            .call(check, vec![Value::Integer(5)])
            .expect("без остановки"),
        Value::Integer(10)
    );
    let events = machine.trace_events();
    assert_eq!(
        events.iter().filter(|event| event.value.is_none()).count(),
        4
    );
    assert!(
        events
            .iter()
            .any(|event| event.label == "total" && event.value.as_deref() == Some("10")),
        "итоговое значение записано: {events:?}"
    );
    // Предел отметок останавливает машину без ошибки программы.
    let mut machine = Machine::new(&module);
    machine.enable_trace(2);
    assert!(matches!(
        machine.call(check, vec![Value::Integer(5)]),
        Err(interpreter::Trap::TraceLimitReached)
    ));
    assert_eq!(
        machine
            .trace_events()
            .iter()
            .filter(|event| event.value.is_none())
            .count(),
        2
    );
}
