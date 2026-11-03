//! Проверка перевода: программа проходит все стадии, переводится в IR и выполняется
//! интерпретатором. Результат сравнивается с тем, что обещает язык.
//!
//! Каждая программа выполняется дважды — до и после оптимизаций, и ответы обязаны совпасть:
//! так тесты перевода заодно проверяют, что оптимизации не меняют смысл.

use intermediate_representation::{Module, render_module, verify_module};
use interpreter::{Machine, Trap, Value};
use name_resolution::{ProgramFile, resolve_names};
use source_files::SourceFile;
use type_checking::check_types;

use crate::lower_program;

/// Программа в двух видах: сразу после перевода и после оптимизаций.
struct Compiled {
    plain: Module,
    optimized: Module,
}

impl Compiled {
    fn versions(&self) -> [&Module; 2] {
        [&self.plain, &self.optimized]
    }
}

/// Переводит файлы в IR. Ошибки любой стадии останавливают тест.
fn lower(files: &[(&str, &str)]) -> Compiled {
    let source_files: Vec<SourceFile> = files
        .iter()
        .map(|(name, text)| SourceFile::new(*name, *text))
        .collect();
    let parsed_files: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    for parsed_file in &parsed_files {
        assert!(
            parsed_file.diagnostics.is_empty(),
            "syntax errors: {:?}",
            parsed_file.diagnostics
        );
    }
    let program_files: Vec<ProgramFile> = source_files
        .iter()
        .zip(&parsed_files)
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

    let lowered = lower_program(&program_files, &program, &typed);
    let messages: Vec<String> = lowered
        .diagnostics
        .iter()
        .flatten()
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    assert!(messages.is_empty(), "lowering failed: {messages:?}");
    let plain = lowered.module;
    let mut optimized = plain.clone();
    optimization::optimize_module(&mut optimized);
    // Каждый перевод заодно проверяет корректность IR до и после оптимизаций.
    for module in [&plain, &optimized] {
        let errors: Vec<String> = verify_module(module)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(
            errors.is_empty(),
            "the IR is malformed: {errors:#?}\n{}",
            render_module(module)
        );
    }
    // Структура ветвлений (нужна генератору SPIR-V) — у каждой функции до оптимизаций.
    let unstructured: Vec<String> = plain
        .functions
        .iter()
        .filter_map(|function| {
            intermediate_representation::check_structure(function)
                .err()
                .map(|error| format!("{}: {error}", function.name))
        })
        .collect();
    assert!(
        unstructured.is_empty(),
        "unstructured control flow: {unstructured:#?}\n{}",
        render_module(&plain)
    );
    Compiled { plain, optimized }
}

/// Один файл модуля `game`.
fn lower_one(lines: &[&str]) -> Compiled {
    let text = format!("module game\n\n{}\n", lines.join("\n"));
    lower(&[("main.flick", &text)])
}

/// Выполняет функцию до и после оптимизаций; ответы должны совпасть.
fn run(compiled: &Compiled, function: &str, arguments: Vec<Value>) -> Result<Value, Trap> {
    let plain = Machine::new(&compiled.plain).call_by_name(function, arguments.clone());
    let optimized = Machine::new(&compiled.optimized).call_by_name(function, arguments);
    assert_eq!(
        plain,
        optimized,
        "optimizations changed the result of `{function}`:\n{}",
        render_module(&compiled.optimized)
    );
    plain
}

fn integer(value: i128) -> Value {
    Value::Integer(value)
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

fn vector(x: f64, y: f64, z: f64) -> Value {
    Value::Struct(vec![Value::Float(x), Value::Float(y), Value::Float(z)])
}

// ----- Пример программы -----

#[test]
fn example_program_lowers_completely() {
    let compiled = lower(&EXAMPLE_PROGRAM);
    let names: Vec<&str> = compiled
        .plain
        .functions
        .iter()
        .map(|function| function.name.as_str())
        .collect();
    // Обобщённые функции существуют только как копии для использованных типов.
    assert!(names.contains(&"engine.math.Max<float32>"), "{names:?}");
    assert!(names.contains(&"engine.math.Choose<float32>"), "{names:?}");
    assert!(!names.contains(&"engine.math.Max"));
    assert!(names.contains(&"engine.math.Vector3.Scaled"), "{names:?}");
    // Печать не падает и содержит раскладки.
    let printed = render_module(&compiled.optimized);
    assert!(printed.contains("engine.math.Vector3"), "{printed}");
}

#[test]
fn methods_read_and_change_their_value() {
    let compiled = lower(&EXAMPLE_PROGRAM);
    let scaled = run(
        &compiled,
        "engine.math.Vector3.Scaled",
        vec![vector(1.0, 2.0, 3.0), Value::Float(2.0)],
    );
    assert_eq!(scaled, Ok(vector(2.0, 4.0, 6.0)));

    // `exclusive this` получает указатель: изменение видно снаружи.
    for module in compiled.versions() {
        let mut machine = Machine::new(module);
        let pointer = machine.allocate(vector(1.0, -2.0, 3.0));
        let result = machine.call_by_name("engine.math.Vector3.Reverse", vec![pointer.clone()]);
        assert_eq!(result, Ok(Value::Unit));
        assert_eq!(machine.read(&pointer), Ok(vector(-1.0, 2.0, -3.0)));
    }
}

#[test]
fn events_change_the_controller_state() {
    let compiled = lower(&EXAMPLE_PROGRAM);
    for module in compiled.versions() {
        let mut machine = Machine::new(module);
        let state = machine.allocate(Value::Struct(vec![
            integer(0),
            integer(10),
            integer(20),
            Value::Boolean(false),
        ]));
        // InputEvent: KeyPressed = 0, MouseMoved = 1, WindowLostFocus = 2. KeyCode: Fire = 1.
        let events = machine.allocate_array(vec![
            Value::Variant {
                tag: 1,
                payload: vec![integer(5), integer(-7)],
            },
            Value::Variant {
                tag: 0,
                payload: vec![Value::Variant {
                    tag: 1,
                    payload: Vec::new(),
                }],
            },
            Value::Variant {
                tag: 2,
                payload: Vec::new(),
            },
        ]);
        let result =
            machine.call_by_name("game.simulation.ProcessInput", vec![state.clone(), events]);
        assert_eq!(result, Ok(Value::Unit));
        assert_eq!(
            machine.read(&state),
            Ok(Value::Struct(vec![
                integer(0b10),
                integer(15),
                integer(13),
                Value::Boolean(true),
            ]))
        );
    }
}

#[test]
fn errors_propagate_through_try() {
    let compiled = lower(&EXAMPLE_PROGRAM);
    for module in compiled.versions() {
        let mut machine = Machine::new(module);
        let state = machine.allocate(Value::Struct(vec![
            integer(0),
            integer(0),
            integer(0),
            Value::Boolean(false),
        ]));
        // Result: Ok = 0, Error = 1.
        let pressed = machine.call_by_name(
            "game.input.PressByScanCode",
            vec![state.clone(), integer(57)],
        );
        assert_eq!(
            pressed,
            Ok(Value::Variant {
                tag: 0,
                payload: Vec::new()
            })
        );
        let unknown = machine.call_by_name(
            "game.input.PressByScanCode",
            vec![state.clone(), integer(99)],
        );
        assert_eq!(
            unknown,
            Ok(Value::Variant {
                tag: 1,
                payload: vec![Value::Variant {
                    tag: 0,
                    payload: vec![integer(99)]
                }]
            })
        );
        let Ok(Value::Struct(fields)) = machine.read(&state) else {
            panic!("the state must stay a struct");
        };
        assert_eq!(fields[0], integer(0b01));
    }
}

#[test]
fn projectiles_move_in_place() {
    let compiled = lower(&EXAMPLE_PROGRAM);
    for module in compiled.versions() {
        let mut machine = Machine::new(module);
        let projectile = Value::Struct(vec![
            vector(0.0, 0.0, 0.0),
            vector(1.0, 2.0, 0.0),
            Value::Float(1.0),
        ]);
        let projectiles = machine.allocate_array(vec![projectile]);
        let handle = machine.allocate(projectiles.clone());
        let result = machine.call_by_name(
            "game.simulation.AdvanceProjectiles",
            vec![handle, Value::Float(0.5)],
        );
        assert_eq!(result, Ok(Value::Unit));
        let Ok(Value::Elements(elements)) = machine.read(&projectiles) else {
            panic!("the array must stay an array");
        };
        assert_eq!(
            elements[0],
            Value::Struct(vec![
                vector(0.5, 1.0, 0.0),
                vector(1.0, 2.0, 0.0),
                Value::Float(0.5)
            ])
        );
    }
}

// ----- Арифметика и циклы -----

#[test]
fn loops_and_mutable_variables() {
    let compiled = lower_one(&[
        "function int32 SumOfSquares(int32 limit)",
        "{",
        "    var total = 0",
        "    for (let number in 1..limit)",
        "    {",
        "        total = total + number * number",
        "    }",
        "    return total",
        "}",
    ]);
    assert_eq!(
        run(&compiled, "game.SumOfSquares", vec![integer(4)]),
        Ok(integer(14))
    );
    assert_eq!(
        run(&compiled, "game.SumOfSquares", vec![integer(0)]),
        Ok(integer(0))
    );
}

#[test]
fn overflow_and_division_by_zero_stop_the_program() {
    let compiled = lower_one(&[
        "function int8 Add(int8 first, int8 second)",
        "{",
        "    return first + second",
        "}",
        "",
        "function int32 Divide(int32 first, int32 second)",
        "{",
        "    return first / second",
        "}",
    ]);
    assert_eq!(
        run(&compiled, "game.Add", vec![integer(100), integer(27)]),
        Ok(integer(127))
    );
    assert!(matches!(
        run(&compiled, "game.Add", vec![integer(100), integer(28)]),
        Err(Trap::Overflow { .. })
    ));
    assert_eq!(
        run(&compiled, "game.Divide", vec![integer(1), integer(0)]),
        Err(Trap::DivisionByZero)
    );
}

#[test]
fn explicit_arithmetic_modes() {
    let compiled = lower_one(&[
        "function uint8 Wrap(uint8 value)",
        "{",
        "    return value.AddWrapping(10)",
        "}",
        "",
        "function uint8 Saturate(uint8 value)",
        "{",
        "    return value.AddSaturating(10)",
        "}",
        "",
        "function Option<uint8> Check(uint8 value)",
        "{",
        "    return value.AddChecked(10)",
        "}",
        "",
        "function Option<int8> Narrow(int32 value)",
        "{",
        "    return int8.FromChecked(value)",
        "}",
    ]);
    assert_eq!(
        run(&compiled, "game.Wrap", vec![integer(250)]),
        Ok(integer(4))
    );
    assert_eq!(
        run(&compiled, "game.Saturate", vec![integer(250)]),
        Ok(integer(255))
    );
    // Option: Some = 0, None = 1.
    let none = Value::Variant {
        tag: 1,
        payload: Vec::new(),
    };
    assert_eq!(
        run(&compiled, "game.Check", vec![integer(250)]),
        Ok(none.clone())
    );
    assert_eq!(
        run(&compiled, "game.Check", vec![integer(5)]),
        Ok(Value::Variant {
            tag: 0,
            payload: vec![integer(15)]
        })
    );
    assert_eq!(run(&compiled, "game.Narrow", vec![integer(300)]), Ok(none));
    assert_eq!(
        run(&compiled, "game.Narrow", vec![integer(-128)]),
        Ok(Value::Variant {
            tag: 0,
            payload: vec![integer(-128)]
        })
    );
}

#[test]
fn logical_operators_skip_the_right_side() {
    let compiled = lower_one(&[
        "function boolean SafeCheck(int32 divisor)",
        "{",
        "    return divisor != 0 && 10 / divisor > 2",
        "}",
    ]);
    assert_eq!(
        run(&compiled, "game.SafeCheck", vec![integer(0)]),
        Ok(Value::Boolean(false))
    );
    assert_eq!(
        run(&compiled, "game.SafeCheck", vec![integer(3)]),
        Ok(Value::Boolean(true))
    );
    assert_eq!(
        run(&compiled, "game.SafeCheck", vec![integer(4)]),
        Ok(Value::Boolean(false))
    );
}

#[test]
fn a_broken_iteration_promise_stops_the_program() {
    let compiled = lower_one(&[
        "function int32 CountTo(int32 limit)",
        "{",
        "    var counter = 0",
        "    while (counter < limit) maximum_iterations 10",
        "    {",
        "        counter = counter + 1",
        "    }",
        "    return counter",
        "}",
    ]);
    assert_eq!(
        run(&compiled, "game.CountTo", vec![integer(10)]),
        Ok(integer(10))
    );
    assert_eq!(
        run(&compiled, "game.CountTo", vec![integer(11)]),
        Err(Trap::IterationLimitExceeded)
    );
}

#[test]
fn array_indexes_are_checked() {
    let compiled = lower_one(&[
        "function int32 Pick(shared Array<int32> values, index position)",
        "{",
        "    return values[position]",
        "}",
    ]);
    for module in compiled.versions() {
        let mut machine = Machine::new(module);
        let values = machine.allocate_array(vec![integer(7), integer(8)]);
        assert_eq!(
            machine.call_by_name("game.Pick", vec![values.clone(), integer(1)]),
            Ok(integer(8))
        );
        assert_eq!(
            machine.call_by_name("game.Pick", vec![values, integer(2)]),
            Err(Trap::IndexOutOfBounds { index: 2, count: 2 })
        );
    }
}

// ----- Обобщения, match и константы -----

#[test]
fn generic_functions_get_one_copy_per_type() {
    let compiled = lower_one(&[
        "function T Larger<Comparable T>(T first, T second)",
        "{",
        "    if (first > second)",
        "    {",
        "        return first",
        "    }",
        "    return second",
        "}",
        "",
        "function int32 LargerInteger()",
        "{",
        "    return Larger(3, 9)",
        "}",
        "",
        "function float64 LargerFloat()",
        "{",
        "    float64 first = 2.5",
        "    return Larger(first, 1.0)",
        "}",
    ]);
    let copies = compiled
        .plain
        .functions
        .iter()
        .filter(|function| function.name.starts_with("game.Larger<"))
        .count();
    assert_eq!(copies, 2);
    assert_eq!(run(&compiled, "game.LargerInteger", vec![]), Ok(integer(9)));
    assert_eq!(
        run(&compiled, "game.LargerFloat", vec![]),
        Ok(Value::Float(2.5))
    );
}

#[test]
fn generic_functions_take_functions_of_their_type_parameters() {
    let compiled = lower_one(&[
        "function boolean Less(int32 first, int32 second)",
        "{",
        "    return first < second",
        "}",
        "",
        "function T Pick<T>(T first, T second, function boolean(T, T) isBefore)",
        "{",
        "    if (isBefore(second, first))",
        "    {",
        "        return second",
        "    }",
        "    return first",
        "}",
        "",
        "function int32 Smaller()",
        "{",
        "    return Pick(5, 3, Less)",
        "}",
    ]);
    assert_eq!(run(&compiled, "game.Smaller", vec![]), Ok(integer(3)));
}

#[test]
fn match_tests_patterns_in_order() {
    let compiled = lower_one(&[
        "constant int32 Special = 42",
        "",
        "enum Part",
        "{",
        "    Dot",
        "    Ring(int32 radius)",
        "}",
        "",
        "enum Shape",
        "{",
        "    Point",
        "    Circle(int32 radius)",
        "    Pair(Part first, Part second)",
        "}",
        "",
        "function int32 Describe(int32 value)",
        "{",
        "    return match (value)",
        "    {",
        "        0       => 100",
        "        Special => 200",
        "        -1      => 300",
        "        other   => other * 2",
        "    }",
        "}",
        "",
        "function int32 Size(Shape shape)",
        "{",
        "    return match (shape)",
        "    {",
        "        Point                 => 0",
        "        Circle(0)             => -1",
        "        Circle(radius)        => radius",
        "        Pair(Ring(left), _)   => left + 1000",
        "        Pair(_, _)            => 2000",
        "    }",
        "}",
    ]);
    let describe = |value| run(&compiled, "game.Describe", vec![integer(value)]);
    assert_eq!(describe(0), Ok(integer(100)));
    assert_eq!(describe(42), Ok(integer(200)));
    assert_eq!(describe(-1), Ok(integer(300)));
    assert_eq!(describe(5), Ok(integer(10)));

    let point = Value::Variant {
        tag: 0,
        payload: Vec::new(),
    };
    let circle = |radius| Value::Variant {
        tag: 1,
        payload: vec![integer(radius)],
    };
    let pair = |first, second| Value::Variant {
        tag: 2,
        payload: vec![first, second],
    };
    let dot = Value::Variant {
        tag: 0,
        payload: Vec::new(),
    };
    let ring = |radius| Value::Variant {
        tag: 1,
        payload: vec![integer(radius)],
    };
    let size = |shape| run(&compiled, "game.Size", vec![shape]);
    assert_eq!(size(point), Ok(integer(0)));
    assert_eq!(size(circle(0)), Ok(integer(-1)));
    assert_eq!(size(circle(7)), Ok(integer(7)));
    assert_eq!(size(pair(ring(3), dot.clone())), Ok(integer(1003)));
    assert_eq!(size(pair(dot.clone(), dot)), Ok(integer(2000)));
}

#[test]
fn text_constants_and_distinct_values() {
    let compiled = lower_one(&[
        "distinct type Microseconds = uint64",
        "",
        "constant Text Greeting = \"Hi\\n\"",
        "",
        "function Text Greet()",
        "{",
        "    return Greeting",
        "}",
        "",
        "function Microseconds Double(Microseconds value)",
        "{",
        "    return value + value",
        "}",
        "",
        "function Microseconds Budget()",
        "{",
        "    return Double(Microseconds{500})",
        "}",
        "",
        "function uint64 RawBudget()",
        "{",
        "    return uint64.From(Budget())",
        "}",
    ]);
    assert_eq!(
        run(&compiled, "game.Greet", vec![]),
        Ok(Value::Text("Hi\n".into()))
    );
    assert_eq!(run(&compiled, "game.Budget", vec![]), Ok(integer(1000)));
    assert_eq!(run(&compiled, "game.RawBudget", vec![]), Ok(integer(1000)));
}

#[test]
fn shifts_check_only_the_amount() {
    let compiled = lower_one(&[
        "function uint8 Shift(uint8 value, uint32 amount)",
        "{",
        "    return value << amount",
        "}",
    ]);
    assert_eq!(
        run(
            &compiled,
            "game.Shift",
            vec![integer(0b1100_0001), integer(1)]
        ),
        Ok(integer(0b1000_0010))
    );
    assert_eq!(
        run(&compiled, "game.Shift", vec![integer(1), integer(8)]),
        Err(Trap::ShiftTooLarge { amount: 8, bits: 8 })
    );
}

// ----- Регионы -----

#[test]
fn arrays_live_in_regions() {
    let compiled = lower_one(&[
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
        "function uint64 EveryRound(index rounds)",
        "{",
        "    mutable uint64 total = 0",
        "    for (let round in 0..rounds)",
        "    {",
        "        region frame capacity 64",
        "        {",
        "            if (round == 3)",
        "            {",
        "                break",
        "            }",
        "            uint64 seven = 7",
        "            let values = frame.NewArray(8, seven)",
        "            total = total + match (values)",
        "            {",
        "                Ok(array) => array[7]",
        "                Error(_) => 1000",
        "            }",
        "        }",
        "    }",
        "    return total",
        "}",
    ]);
    // Result: Ok = 0, Error = 1; MemoryError: RegionFull = 0.
    let sum = |count| run(&compiled, "game.SumOfDoubled", vec![integer(count)]);
    assert_eq!(
        sum(4),
        Ok(Value::Variant {
            tag: 0,
            payload: vec![integer(20)]
        })
    );
    // 128 чисел по 8 байт ровно заполняют 1024 байта, 129 уже не помещаются.
    assert_eq!(
        sum(128),
        Ok(Value::Variant {
            tag: 0,
            payload: vec![integer(128 * 129)]
        })
    );
    assert_eq!(
        sum(129),
        Ok(Value::Variant {
            tag: 1,
            payload: vec![Value::Variant {
                tag: 0,
                payload: Vec::new()
            }]
        })
    );
    // Каждый шаг цикла получает новый регион; `break` выходит, освободив его.
    assert_eq!(
        run(&compiled, "game.EveryRound", vec![integer(2)]),
        Ok(integer(14))
    );
    assert_eq!(
        run(&compiled, "game.EveryRound", vec![integer(10)]),
        Ok(integer(21))
    );
}

#[test]
fn small_functions_are_inlined_without_changing_results() {
    let compiled = lower_one(&[
        "function int32 Double(int32 value)",
        "{",
        "    return value * 2",
        "}",
        "",
        "function void Bump(exclusive int32 counter)",
        "{",
        "    counter = counter + 1",
        "}",
        "",
        "function int32 SumTo(int32 limit)",
        "{",
        "    mutable int32 total = 0",
        "    for (let number in 0..limit)",
        "    {",
        "        total = total + number",
        "    }",
        "    return total",
        "}",
        "",
        "function int32 Use(int32 start)",
        "{",
        "    var counter = start",
        "    Bump(counter)",
        "    Bump(counter)",
        "    return Double(counter) + SumTo(counter)",
        "}",
    ]);
    // `Use` больше никого не вызывает: все три функции встроены.
    let rendered = render_module(&compiled.optimized);
    let use_function = rendered
        .split("function ")
        .find(|text| text.starts_with("game.Use"))
        .expect("`Use` is in the module");
    assert!(!use_function.contains("call "), "{use_function}");
    for (start, expected) in [(0, 5), (3, 20), (8, 65)] {
        assert_eq!(
            run(&compiled, "game.Use", vec![integer(start)]),
            Ok(integer(expected))
        );
    }
    // Переполнение внутри встроенной функции по-прежнему останавливает программу.
    assert!(run(&compiled, "game.Use", vec![integer(2_147_483_647)]).is_err());
}

#[test]
fn temporary_structs_dissolve_into_numbers() {
    let compiled = lower_one(&[
        "struct Pair",
        "{",
        "    float32 first",
        "    float32 second",
        "}",
        "",
        "function Pair Swapped(Pair pair)",
        "{",
        "    return Pair{first: pair.second, second: pair.first}",
        "}",
        "",
        "function float32 Mix(float32 first, float32 second)",
        "{",
        "    let swapped = Swapped(Pair{first: first, second: second})",
        "    return swapped.first * 10.0 + swapped.second",
        "}",
    ]);
    let rendered = render_module(&compiled.optimized);
    let mix = rendered
        .split("function ")
        .find(|text| text.starts_with("game.Mix"))
        .expect("`Mix` is in the module");
    assert!(!mix.contains("make ") && !mix.contains("call "), "{mix}");
    assert_eq!(
        run(
            &compiled,
            "game.Mix",
            vec![Value::Float(1.0), Value::Float(2.0)]
        ),
        Ok(Value::Float(21.0))
    );
}

/// Сообщения перевода (без остановки теста): для ошибок вычисления констант.
fn lowering_messages(text: &str) -> Vec<String> {
    let source_file = SourceFile::new("main.flick", format!("module game\n\n{text}"));
    let parsed = parser::parse(&source_file);
    let program_files = [ProgramFile {
        source_file: &source_file,
        tree: &parsed.tree,
    }];
    let program = resolve_names(&program_files);
    let typed = check_types(&program_files, &program);
    lower_program(&program_files, &program, &typed)
        .diagnostics
        .into_iter()
        .flatten()
        .map(|diagnostic| diagnostic.message)
        .collect()
}

#[test]
fn constants_are_computed_by_the_compiler() {
    let compiled = lower(&[(
        "main.flick",
        &[
            "module game",
            "",
            "compile_time function int64 Factorial(int64 value)",
            "{",
            "    mutable int64 result = 1",
            "    for (let factor in 2..value + 1)",
            "    {",
            "        result = result * factor",
            "    }",
            "    return result",
            "}",
            "",
            "compile_time function int32 Square(int32 value)",
            "{",
            "    return value * value",
            "}",
            "",
            "constant int64 Twenty = Factorial(20)",
            "constant Array<int32> Squares = [Square(1), Square(2), Square(3), Square(Size)]",
            "constant int32 Size = 4",
            "",
            "function int64 Use(index position)",
            "{",
            "    return Twenty + int64.From(Squares[position])",
            "}",
        ]
        .join("\n"),
    )]);
    for module in compiled.versions() {
        let id = module.function_by_name("game.Use").unwrap();
        assert_eq!(
            Machine::new(module).call(id, vec![Value::Integer(3)]),
            Ok(Value::Integer(2_432_902_008_176_640_000 + 16))
        );
        // В коде функции — готовое число, а не вызов `Factorial`.
        let text = render_module(module);
        let body = &text[text.find("function game.Use").unwrap()..];
        let body = &body[..body.find("\n\n").unwrap_or(body.len())];
        assert!(!body.contains("call"), "{body}");
    }
}

#[test]
fn a_constant_that_fails_is_a_compile_error() {
    assert_eq!(
        lowering_messages(
            "compile_time function int32 Grow(int32 value)\n{\n    return value * 1000000\n}\n\nconstant int32 Huge = Grow(5000)\n\nfunction int32 Use()\n{\n    return Huge\n}\n"
        ),
        vec!["constant `Huge` cannot be computed at compile time: integer overflow in `*`"]
    );
}

/// Забытая память устройства возвращается системе сама: владелец кончается — в IR
/// появляется `dma_release` (и на пути `return` из ветки).
#[test]
fn forgotten_device_memory_is_released() {
    let compiled = lower(&[(
        "ring.flick",
        "module drivers.ring\n\nhardware_permissions\n{\n    dma_memory\n}\n\ntouches_hardware function uint64 Peek()\n{\n    hardware\n    {\n        match (DmaRegion.Allocate(64))\n        {\n            Ok(buffer) =>\n            {\n                buffer.Write<uint64>(0, 7)\n                return buffer.Read<uint64>(0)\n            }\n            Error(_) =>\n            {\n                return 0\n            }\n        }\n    }\n}\n",
    )]);
    let text = render_module(&compiled.plain);
    let releases = text.matches("dma_release").count();
    assert_eq!(releases, 1, "{text}");
    assert_eq!(
        run(&compiled, "drivers.ring.Peek", Vec::new()),
        Ok(integer(7))
    );
}
