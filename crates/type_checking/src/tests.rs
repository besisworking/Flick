use name_resolution::{ProgramFile, resolve_names};
use source_files::SourceFile;

use crate::{check_types, render_types};

// ----- Вспомогательные функции -----

struct Analysis {
    /// `main.flick:3:5 error: message (help: ...)`.
    diagnostics: Vec<String>,
    /// Вывод `render_types`.
    types: String,
}

impl Analysis {
    /// Сообщения без места и подсказки.
    fn messages(&self) -> Vec<String> {
        self.diagnostics
            .iter()
            .map(|line| {
                let without_location = line.split_once(' ').map_or(line.as_str(), |(_, rest)| rest);
                without_location
                    .split(" (help: ")
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    }

    /// Сообщения с подсказками, без места.
    fn messages_with_help(&self) -> Vec<String> {
        self.diagnostics
            .iter()
            .map(|line| {
                line.split_once(' ')
                    .map_or(line.clone(), |(_, rest)| rest.to_string())
            })
            .collect()
    }

    fn assert_clean(&self) {
        assert!(self.diagnostics.is_empty(), "{:#?}", self.diagnostics);
    }

    /// Проверяет, что выражение с таким текстом имеет такой тип.
    fn assert_type(&self, expression: &str, expected_type: &str) {
        let suffix = format!(" {expression} : {expected_type}");
        assert!(
            self.types.lines().any(|line| line.ends_with(&suffix)),
            "no expression `{expression}` of type `{expected_type}`:\n{}",
            self.types
        );
    }
}

fn analyze(files: &[(&str, &str)]) -> Analysis {
    let source_files: Vec<SourceFile> = files
        .iter()
        .map(|(name, text)| SourceFile::new(*name, *text))
        .collect();
    let parsed_files: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    for (source_file, parsed_file) in source_files.iter().zip(&parsed_files) {
        assert!(
            parsed_file.diagnostics.is_empty(),
            "the test text of {} has syntax errors: {:?}",
            source_file.name(),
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
    let name_errors: Vec<_> = program
        .diagnostics
        .iter()
        .flatten()
        .filter(|diagnostic| diagnostic.severity == diagnostics::Severity::Error)
        .collect();
    assert!(
        name_errors.is_empty(),
        "the test text has name errors: {name_errors:?}"
    );

    let typed = check_types(&program_files, &program);
    let mut lines = Vec::new();
    for (source_file, file_diagnostics) in source_files.iter().zip(&typed.diagnostics) {
        for diagnostic in file_diagnostics {
            let position = source_file.locate(diagnostic.span.start);
            let severity = match diagnostic.severity {
                diagnostics::Severity::Error => "error",
                diagnostics::Severity::Warning => "warning",
            };
            let help = diagnostic
                .help
                .as_ref()
                .map_or(String::new(), |help| format!(" (help: {help})"));
            lines.push(format!(
                "{}:{}:{} {severity}: {}{help}",
                source_file.name(),
                position.line,
                position.column,
                diagnostic.message
            ));
        }
    }
    Analysis {
        diagnostics: lines,
        types: render_types(&typed, &program, &program_files),
    }
}

fn lines(items: &[&str]) -> String {
    items.join("\n") + "\n"
}

/// Один файл `main.flick` модуля `game`; код начинается с третьей строки.
fn analyze_one(body: &[&str]) -> Analysis {
    let text = format!("module game\n\n{}", lines(body));
    analyze(&[("main.flick", &text)])
}

/// Команды внутри функции `void Test()` с параметрами `parameters`.
fn analyze_statements(parameters: &str, statements: &[&str]) -> Analysis {
    let mut body = vec![format!("function void Test({parameters})"), "{".to_string()];
    body.extend(
        statements
            .iter()
            .map(|statement| format!("    {statement}")),
    );
    body.push("}".to_string());
    let body: Vec<&str> = body.iter().map(String::as_str).collect();
    analyze_one(&body)
}

// ----- Пример программы -----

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
fn example_program_has_no_type_errors() {
    let analysis = analyze(&EXAMPLE_PROGRAM);
    analysis.assert_clean();
    analysis.assert_type("projectiles.count", "index");
    analysis.assert_type("Option.Some(projectile)", "Option<Projectile>");
    analysis.assert_type("engine.math.Max(direction.x, 1.0)", "float32");
    analysis.assert_type("events[processed]", "InputEvent");
    analysis.assert_type("try DecodeKey(scanCode)", "KeyCode");
}

// ----- Литералы -----

#[test]
fn literals_take_the_expected_type_or_a_default() {
    let analysis = analyze_statements(
        "",
        &[
            "let whole = 5",
            "let fraction = 2.5",
            "uint8 small = 200",
            "int64 large = 0xFFFF_FFFF_FF",
            "float64 precise = 7",
            "int8 lowest = -128",
        ],
    );
    analysis.assert_type("5", "int32");
    analysis.assert_type("2.5", "float32");
    analysis.assert_type("200", "uint8");
    analysis.assert_type("7", "float64");
    analysis.assert_type("-128", "int8");
}

#[test]
fn literal_values_must_fit_their_type() {
    assert_eq!(
        analyze_statements(
            "",
            &[
                "uint8 tooLarge = 300",
                "uint32 negative = -1",
                "int8 tooSmall = -129",
                "float32 inexact = 16777217",
                "int32 notWhole = 2.5",
                "int32 huge = 99999999999999999999999999999999999999999",
                "float32 largest = 3.4028235e38",
                "float32 beyondLargest = 3.403e38",
            ]
        )
        .messages_with_help(),
        vec![
            "error: `300` does not fit in `uint8` (help: `uint8` holds values from 0 to 255)",
            "error: `-1` does not fit in `uint32` (help: `uint32` holds values from 0 to 4294967295)",
            "error: `-129` does not fit in `int8` (help: `int8` holds values from -128 to 127)",
            "error: `16777217` cannot be stored exactly in `float32` \
             (help: write it as a fraction, for example `16777216.0`)",
            "error: expected `int32`, found `float32` (help: only lossless widening is implicit; convert explicitly with `From`/`FromChecked`)",
            "error: `99999999999999999999999999999999999999999` is too large for any integer type",
            "error: `3.403e38` is too large for `float32`",
        ]
    );
}

#[test]
fn a_literal_adapts_to_the_other_operand() {
    let analysis = analyze_statements(
        "int64 count",
        &["let next = count + 1", "let previous = 1 + count"],
    );
    analysis.assert_type("count + 1", "int64");
    analysis.assert_type("1 + count", "int64");
}

// ----- Операции -----

#[test]
fn lossless_widening_is_implicit() {
    let analysis = analyze_statements(
        "int32 small, int64 large, float32 ratio, uint32 mask",
        &[
            "let sum = small + large",
            "int64 widened = small",
            "float64 precise = ratio",
            "int64 fromUnsigned = mask",
            "let compared = small < large",
        ],
    );
    analysis.assert_clean();
    analysis.assert_type("small + large", "int64");
}

#[test]
fn lossy_conversions_need_explicit_from() {
    assert_eq!(
        analyze_statements(
            "int32 small, float32 ratio",
            &["float32 scaled = small", "let mixed = ratio * small"]
        )
        .messages_with_help(),
        vec![
            "error: expected `float32`, found `int32` \
             (help: only lossless widening is implicit; convert explicitly with `From`/`FromChecked`)",
            "error: `*` needs both sides of the same type, found `float32` and `int32` \
             (help: no lossless common type; convert one side explicitly with `From`/`FromChecked`)",
        ]
    );
}

#[test]
fn operators_need_suitable_types() {
    assert_eq!(
        analyze_statements(
            "boolean flag, float32 ratio, uint32 mask, Text name",
            &[
                "let a = flag + flag",
                "let b = ratio & ratio",
                "let c = -mask",
                "let d = flag < flag",
                "let e = !mask",
                "let f = mask && flag",
                "let g = ratio..ratio",
            ]
        )
        .messages(),
        vec![
            "error: `+` cannot be applied to `boolean`",
            "error: `&` cannot be applied to `float32`",
            "error: `-` cannot be applied to `uint32`",
            "error: `<` cannot be applied to `boolean`",
            "error: expected `boolean`, found `uint32`",
            "error: expected `boolean`, found `uint32`",
            "error: `..` cannot be applied to `float32`",
        ]
    );
}

#[test]
fn comparisons_give_a_boolean_and_conditions_need_one() {
    let analysis = analyze_statements(
        "uint32 buttons",
        &[
            "let pressed = buttons & 0xFF == 0",
            "let shifted = buttons >> 8",
            "if (buttons)",
            "{",
            "}",
        ],
    );
    analysis.assert_type("buttons & 0xFF == 0", "boolean");
    analysis.assert_type("buttons >> 8", "uint32");
    assert_eq!(
        analysis.messages(),
        vec!["error: expected `boolean`, found `uint32`"]
    );
}

#[test]
fn distinct_types_keep_the_operations_of_their_base() {
    let analysis = analyze_one(&[
        "distinct type Nanoseconds = uint64",
        "function Nanoseconds Twice(Nanoseconds duration, uint64 raw)",
        "{",
        "    let wrong = duration + raw",
        "    let sum = duration + duration",
        "    return sum * 2",
        "}",
    ]);
    analysis.assert_type("sum * 2", "Nanoseconds");
    assert_eq!(
        analysis.messages(),
        vec!["error: `+` needs both sides of the same type, found `Nanoseconds` and `uint64`"]
    );
}

#[test]
fn equality_works_for_enums_and_structs_without_arrays() {
    assert_eq!(
        analyze_one(&[
            "enum Mode",
            "{",
            "    Idle",
            "    Running",
            "}",
            "struct Point",
            "{",
            "    Array<int32> x",
            "}",
            "function boolean Same(Mode mode, Point first, Point second)",
            "{",
            "    let modeMatches = mode == Mode.Idle",
            "    return first == second",
            "}",
        ])
        .messages(),
        vec!["error: `==` cannot be applied to `Point`"]
    );
}

// ----- Литералы значений и поля -----

const VECTOR: &str = "struct Vector3\n{\n    float32 x\n    float32 y\n    float32 z\n}\nstruct Meters\n{\n    float32 value\n}\ndistinct type Microseconds = uint32";

fn analyze_with_vector(statements: &[&str]) -> Analysis {
    let mut body = vec![
        VECTOR,
        "function void Test(Vector3 vector, Array<Vector3> all, vector3_float32 simd)",
        "{",
    ];
    let indented: Vec<String> = statements
        .iter()
        .map(|statement| format!("    {statement}"))
        .collect();
    body.extend(indented.iter().map(String::as_str));
    body.push("}");
    analyze_one(&body)
}

#[test]
fn value_literals_name_every_field() {
    let analysis = analyze_with_vector(&[
        "let good = Vector3{x: 1.0, y: 2.0, z: 3.0}",
        "let single = Meters{2.5}",
        "let timeout = Microseconds{500}",
        "let missing = Vector3{x: 1.0, y: 2.0}",
        "let unknown = Vector3{x: 1.0, y: 2.0, z: 3.0, w: 4.0}",
        "let twice = Vector3{x: 1.0, x: 2.0, y: 2.0, z: 3.0}",
        "let positional = Vector3{1.0, 2.0, 3.0}",
        "let wrongType = Vector3{x: 1, y: 2.0, z: true}",
    ]);
    analysis.assert_type("Microseconds{500}", "Microseconds");
    analysis.assert_type("500", "uint32");
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: missing field `z` in `Vector3` (help: write every field, or give a field a default: `float32 mass = 1.0`)",
            "error: `Vector3` has no field `w`",
            "error: field `x` is given twice",
            "error: values without field names are only for types with one field \
             (help: `Vector3` has 3 fields; name each of them: `Vector3{x: ...}`)",
            "error: expected `float32`, found `boolean`",
        ]
    );
}

#[test]
fn fields_of_values() {
    let analysis = analyze_with_vector(&[
        "let length = vector.x * vector.x",
        "let wrong = vector.lenght",
        "let count = all.count",
        "let first = simd.z + simd.w",
    ]);
    analysis.assert_type("vector.x * vector.x", "float32");
    analysis.assert_type("all.count", "index");
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `Vector3` has no field `lenght`",
            "error: `vector3_float32` has no field `w`"
        ]
    );
}

#[test]
fn a_method_is_not_a_field() {
    assert_eq!(
        analyze_with_vector(&["vector.Normalize()", "let wide = int64.Widen(1)"]).messages(),
        vec![
            "error: `Vector3` has no method `Normalize`",
            "error: `int64` has no method `Widen`"
        ]
    );
}

// ----- Вызовы -----

const FUNCTIONS: &str =
    "function float32 Scale(float32 value, float32 factor)\n{\n    return value * factor\n}";

#[test]
fn call_arguments_match_parameters() {
    let analysis = analyze_one(&[
        FUNCTIONS,
        "function void Test()",
        "{",
        "    let good = Scale(1.0, factor: 2.0)",
        "    let tooMany = Scale(1.0, 2.0, 3.0)",
        "    let missing = Scale(1.0)",
        "    let wrongType = Scale(1.0, true)",
        "    let unknownName = Scale(1.0, factr: 2.0)",
        "    let twice = Scale(1.0, value: 2.0)",
        "    let order = Scale(value: 1.0, 2.0)",
        "}",
    ]);
    analysis.assert_type("Scale(1.0, factor: 2.0)", "float32");
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: `Scale` takes 2 arguments, but 3 were given",
            "error: missing argument `factor`",
            "error: expected `float32`, found `boolean`",
            "error: missing argument `factor`",
            "error: `Scale` has no parameter `factr` (help: did you mean `factor`?)",
            "error: missing argument `factor`",
            "error: `value` is given twice",
            "error: missing argument `factor`",
            "error: positional arguments must come before named ones",
        ]
    );
}

#[test]
fn generic_type_arguments_are_inferred() {
    let analysis = analyze_one(&[
        "function T Choose<T>(boolean condition, T first, T second)",
        "{",
        "    if (condition)",
        "    {",
        "        return first",
        "    }",
        "    return second",
        "}",
        "function Option<int64> Find()",
        "{",
        "    let byArguments = Choose(true, 1.5, 2.5)",
        "    let explicit = Choose<uint8>(false, 1, 2)",
        "    let some = Option.Some(Text{})",
        "    if (byArguments > 2.0)",
        "    {",
        "        return Option.None",
        "    }",
        "    return Option.Some(7)",
        "}",
    ]);
    analysis.assert_type("Choose(true, 1.5, 2.5)", "float32");
    analysis.assert_type("Choose<uint8>(false, 1, 2)", "uint8");
    analysis.assert_type("Option.None", "Option<int64>");
    analysis.assert_type("Option.Some(7)", "Option<int64>");
    assert_eq!(
        analysis.messages(),
        vec!["error: values of `Text` cannot be created with braces"]
    );
}

#[test]
fn generic_type_arguments_that_cannot_be_inferred() {
    assert_eq!(
        analyze_one(&[
            "function T Make<T>()",
            "{",
            "    return Make()",
            "}",
            "function void Test()",
            "{",
            "    let nothing = Option.None",
            "    let unknown = Make()",
            "    let mismatch = Choose(true, 1, 2.5)",
            "}",
            "function T Choose<T>(boolean condition, T first, T second)",
            "{",
            "    return first",
            "}",
        ])
        .messages(),
        vec![
            "error: the type arguments of `Option` cannot be inferred here",
            "error: cannot infer the type of `T` for `Make`",
            "error: expected `int32`, found `float32`",
        ]
    );
}

#[test]
fn a_type_parameter_needs_a_contract_for_operators() {
    assert_eq!(
        analyze_one(&[
            "function T Max<T>(T first, T second)",
            "{",
            "    if (first > second)",
            "    {",
            "        return first",
            "    }",
            "    return second",
            "}",
            "function boolean Same<T>(T first, T second)",
            "{",
            "    return first == second",
            "}",
            "function T Sum<Comparable T>(T first, T second)",
            "{",
            "    return first + second",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: `>` cannot be applied to `T` (help: declare the type parameter as `<Comparable T>`)",
            "error: `==` cannot be applied to `T` (help: declare the type parameter as `<Equatable T>`)",
            "error: `+` cannot be applied to `T` (help: declare the type parameter as `<Number T>`)",
        ]
    );
}

// ----- Шаг 3: контракты -----

const CONTRACT_FUNCTIONS: &str = "function T Max<Comparable T>(T first, T second)\n{\n    if (first > second)\n    {\n        return first\n    }\n    return second\n}\nfunction T Sum<Number T>(T first, T second)\n{\n    return first + second * second\n}\nfunction boolean Same<Equatable T>(T first, T second)\n{\n    return first == second\n}";

#[test]
fn contracts_allow_operators_and_include_each_other() {
    let analysis = analyze_one(&[
        CONTRACT_FUNCTIONS,
        "function boolean Ordered<Number T>(T first, T second)",
        "{",
        "    return first < second && first != second",
        "}",
    ]);
    analysis.assert_clean();
    analysis.assert_type("first + second * second", "T");
}

#[test]
fn type_arguments_must_satisfy_contracts() {
    let analysis = analyze_one(&[
        CONTRACT_FUNCTIONS,
        "enum Mode",
        "{",
        "    Idle",
        "    Busy",
        "}",
        "struct Point",
        "{",
        "    Array<int32> x",
        "}",
        "distinct type Meters = float32",
        "function void Test(Point a, Point b, Meters near, Meters far)",
        "{",
        "    let biggest = Max(near, far)",
        "    let total = Sum<uint8>(1, 2)",
        "    let same = Same(Mode.Idle, Mode.Busy)",
        "    let words = Same(\"a\", \"b\")",
        "    let wrong = Max(a, b)",
        "    let notNumber = Sum(true, false)",
        "    let notEquatable = Same(a, b)",
        "}",
    ]);
    analysis.assert_type("Max(near, far)", "Meters");
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: `Point` is not `Comparable`, which `T` of `Max` requires \
             (help: `Comparable` types are numbers, `Text` and distinct types over them)",
            "error: `boolean` is not `Number`, which `T` of `Sum` requires \
             (help: `Number` types are numbers and distinct types over numbers)",
            "error: `Point` is not `Equatable`, which `T` of `Same` requires \
             (help: `Equatable` types are numbers, `boolean`, `Text`, distinct types over them, and structs and enums made of such parts)",
        ]
    );
}

#[test]
fn contracts_of_generic_types_are_checked_where_the_type_is_written() {
    assert_eq!(
        analyze_one(&[
            "struct Sorted<Comparable T>",
            "{",
            "    T first",
            "}",
            "struct Point",
            "{",
            "    int32 x",
            "}",
            "function void Test(Point point)",
            "{",
            "    Sorted<Point> declared = Sorted{point}",
            "    let inferred = Sorted{point}",
            "    let fine = Sorted{5}",
            "}",
        ])
        .messages(),
        vec![
            "error: `Point` is not `Comparable`, which `T` of `Sorted` requires",
            "error: `Point` is not `Comparable`, which `T` of `Sorted` requires",
        ]
    );
}

#[test]
fn a_generic_function_passes_its_contract_on() {
    assert_eq!(
        analyze_one(&[
            CONTRACT_FUNCTIONS,
            "function T Largest<Number T>(T first, T second)",
            "{",
            "    return Max(first, second)",
            "}",
            "function T Loose<T>(T first, T second)",
            "{",
            "    return Max(first, second)",
            "}",
        ])
        .messages(),
        vec!["error: `T` is not `Comparable`, which `T` of `Max` requires"]
    );
}

#[test]
fn a_type_parameter_may_have_several_contracts() {
    let analysis = analyze_one(&[
        "contract Named",
        "{",
        "    function uint32 Code(this)",
        "}",
        "contract Sized",
        "{",
        "    function uint32 Size(this)",
        "}",
        "struct Tag",
        "{",
        "    uint32 value",
        "}",
        "extend Tag fulfills Named",
        "{",
        "    function uint32 Code(this)",
        "    {",
        "        return this.value",
        "    }",
        "}",
        "function uint64 Key<Hashable + Named + Sized T>(T value)",
        "{",
        "    return Hash.Of(value) + uint64.From(value.Code() + value.Size())",
        "}",
        "function uint64 Short<Hashable + Named T>(T first, T second)",
        "{",
        "    if (first == second)",
        "    {",
        "        return 0",
        "    }",
        "    return Hash.Of(first) + uint64.From(first.Code())",
        "}",
        "function void Test()",
        "{",
        "    let fine = Short(Tag{1}, Tag{2})",
        "    let notNamed = Short(5, 6)",
        "    let notSized = Key(Tag{1})",
        "}",
        "function T Twice<Number + Number T>(T value)",
        "{",
        "    return value",
        "}",
        "struct Sorted<Comparable + Hashable T>",
        "{",
        "    T first",
        "}",
        "extend Sorted<Hashable + Comparable T>",
        "{",
        "}",
        "extend Sorted<Comparable T>",
        "{",
        "}",
    ]);
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: `int32` is not `Named`, which `T` of `Short` requires \
             (help: add `fulfills Named` to an `extend int32` block and write its methods)",
            "error: `Tag` is not `Sized`, which `T` of `Key` requires \
             (help: add `fulfills Sized` to an `extend Tag` block and write its methods)",
            "error: contract `Number` is written twice (help: write each contract once)",
            "error: the contract of a type parameter is set where `Sorted` is declared \
             (help: `Sorted` declares it as `Comparable + Hashable T`; write that or just `T`)",
        ]
    );
}

#[test]
fn texts_with_values_go_only_where_they_are_written() {
    let analysis = analyze_one(&[
        "struct Point",
        "{",
        "    int32 x",
        "}",
        "may_block function void Show(shared Region frame, int32 score, Point point)",
        "{",
        "    Console.PrintLine($\"Счёт: {score + 1}\")",
        "    let made = frame.TextOf($\"{score} и {true}\")",
        "    let kept = $\"Счёт: {score}\"",
        "    Console.Print($\"{point}\")",
        "    Console.Print($\"{score:2} {1.5:2} {1.5:18}\")",
        "}",
    ]);
    analysis.assert_type(
        "frame.TextOf($\"{score} и {true}\")",
        "Result<Text, MemoryError>",
    );
    assert_eq!(
        analysis.messages(),
        vec![
            "error: a text with values has no memory of its own, so it is written only as an argument",
            "error: a text shows numbers, `boolean`, `Text` and vectors, found `Point`",
            "error: digits after the point are for fractions, but this is `int32`",
            "error: a text shows at most 17 digits after the point",
        ]
    );
}

#[test]
fn small_whole_numbers_become_the_number_parameter() {
    let analysis = analyze_one(&[
        "function T Next<Number T>(T value)",
        "{",
        "    mutable T total = 0",
        "    total = value + 1",
        "    if (total > 127)",
        "    {",
        "        return total",
        "    }",
        "    return total * 2",
        "}",
        "function T Wrong<Number T>(T value)",
        "{",
        "    let big = value + 128",
        "    let negative = value * -1",
        "    return value * 0.5",
        "}",
        "function T Plain<Comparable T>(T value)",
        "{",
        "    return 1",
        "}",
    ]);
    analysis.assert_type("value + 1", "T");
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `128` may not fit in `T`, which can be any number type",
            "error: `-1` may not fit in `T`, which can be any number type",
            "error: `0.5` is a fraction, but `T` can be an integer type",
            "error: expected `T`, found `int32`",
        ]
    );
}

#[test]
fn extend_may_repeat_but_not_change_a_contract() {
    assert_eq!(
        analyze_one(&[
            "struct Sorted<Comparable T>",
            "{",
            "    T first",
            "}",
            "extend Sorted<Comparable T>",
            "{",
            "    function boolean Below(this, T limit)",
            "    {",
            "        return this.first < limit",
            "    }",
            "}",
            "struct Box<T>",
            "{",
            "    T value",
            "}",
            "extend Box<Number T>",
            "{",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: the contract of a type parameter is set where `Box` is declared (help: write just `T`)"
        ]
    );
}

// ----- Result, try, return -----

const ERRORS: &str = "enum LoadError\n{\n    Missing\n}\nenum OtherError\n{\n    Broken\n}\nfunction Result<int32, LoadError> Load()\n{\n    return error(LoadError.Missing)\n}\nfunction Result<int32, OtherError> Other()\n{\n    return ok(1)\n}";

#[test]
fn try_passes_on_errors_of_the_same_type() {
    let analysis = analyze_one(&[
        ERRORS,
        "function Result<int32, LoadError> Good()",
        "{",
        "    let value = try Load()",
        "    return ok(value + 1)",
        "}",
        "function Result<int32, LoadError> WrongError()",
        "{",
        "    let value = try Other()",
        "    return ok(value)",
        "}",
        "function int32 NoResult()",
        "{",
        "    return try Load()",
        "}",
        "function Result<void, LoadError> NotResult()",
        "{",
        "    let value = try NoResult()",
        "    return ok()",
        "}",
    ]);
    analysis.assert_type("try Load()", "int32");
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `try` passes on an error of type `OtherError`, but the function returns errors of type `LoadError`",
            "error: `try` can only be used in a function that returns a `Result`; this one returns `int32`",
            "error: `try` needs a `Result`, found `int32`",
        ]
    );
}

#[test]
fn ok_and_error_take_their_type_from_the_expected_result() {
    assert_eq!(
        analyze_one(&[
            ERRORS,
            "function Result<int32, LoadError> Test()",
            "{",
            "    let floating = ok(1)",
            "    if (true)",
            "    {",
            "        return ok()",
            "    }",
            "    if (false)",
            "    {",
            "        return error(OtherError.Broken)",
            "    }",
            "    return ok(2)",
            "}",
        ])
        .messages(),
        vec![
            "error: the type of `ok(...)` is unknown here",
            "error: `ok()` needs a value of type `int32`",
            "error: expected `LoadError`, found `OtherError`",
        ]
    );
}

#[test]
fn an_ignored_result_is_an_error_and_an_ignored_value_a_warning() {
    assert_eq!(
        analyze_one(&[
            ERRORS,
            "function void Test(int32 count)",
            "{",
            "    Load()",
            "    count + 1",
            "    try Load()",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: the `Result` of this expression is ignored (help: handle the error with `try` or `match`)",
            "warning: the value of this expression (`int32`) is not used",
            "error: `try` can only be used in a function that returns a `Result`; this one returns `void`",
        ]
    );
}

#[test]
fn return_values_match_the_function() {
    assert_eq!(
        analyze_one(&[
            "function int32 NeedsValue()",
            "{",
            "    return",
            "}",
            "function void NoValue()",
            "{",
            "    return 5",
            "}",
            "function float32 WrongValue()",
            "{",
            "    return true",
            "}",
            "function void Tick()",
            "{",
            "    let nothing = Tick()",
            "}",
        ])
        .messages(),
        vec![
            "error: this function must return a value of type `int32`",
            "error: a `void` function cannot return a value",
            "error: expected `float32`, found `boolean`",
            "error: this expression has no value: it is `void`",
        ]
    );
}

// ----- match -----

const SHAPES: &str = "enum Shape\n{\n    Circle(float32 radius)\n    Rectangle(float32 width, float32 height)\n    Empty\n}";

#[test]
fn match_patterns_give_types_to_their_variables() {
    let analysis = analyze_one(&[
        SHAPES,
        "function float32 Area(Shape shape)",
        "{",
        "    return match (shape)",
        "    {",
        "        Circle(radius) => radius * radius * 3.14",
        "        Rectangle(width, height) => width * height",
        "        Empty => 0.0",
        "    }",
        "}",
    ]);
    analysis.assert_clean();
    analysis.assert_type("radius * radius * 3.14", "float32");
    analysis.assert_type("width", "float32");
}

#[test]
fn match_errors() {
    assert_eq!(
        analyze_one(&[
            SHAPES,
            "function float32 Area(Shape shape, int32 number)",
            "{",
            "    let wrongCount = match (shape)",
            "    {",
            "        Circle(radius, extra) => radius",
            "        Empty(value) => 0.0",
            "        Rectangle => 1.0",
            "        Triangle => 2.0",
            "    }",
            "    let mixed = match (shape)",
            "    {",
            "        Circle(radius) => radius",
            "        _ => true",
            "    }",
            "    let notEnum = match (number)",
            "    {",
            "        Circle(radius) => 1",
            "        0 => 2",
            "        _ =>",
            "        {",
            "            let ignored = number",
            "        }",
            "    }",
            "    return wrongCount",
            "}",
        ])
        .messages(),
        vec![
            "error: variant `Circle` has 1 value, but the pattern has 2",
            "error: variant `Empty` has 0 values, but the pattern has 1",
            "error: variant `Rectangle` carries data",
            "error: enum `Shape` has no variant `Triangle`",
            "error: expected `float32`, found `boolean`",
            "error: `Circle` is not a variant of `int32`: only enum values are matched by variants",
            "error: a block in a `match` that gives a value must end with `return`, `break` or `continue`",
        ]
    );
}

#[test]
fn numbers_come_out_of_distinct_types_with_from() {
    let analysis = analyze_one(&[
        "distinct type Nanoseconds = uint64",
        "",
        "function uint64 Raw(Nanoseconds duration)",
        "{",
        "    let small = uint32.From(duration)",
        "    return uint64.From(duration)",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `uint32.From` cannot take `uint64`: not every `uint64` value fits in `uint32`"
        ]
    );
}

#[test]
fn constants_can_be_matched_by_name() {
    assert_eq!(
        analyze_one(&[
            "constant int32 Limit = 10",
            "constant boolean Enabled = true",
            "",
            "function int32 Classify(int32 value)",
            "{",
            "    let wrongType = match (value)",
            "    {",
            "        Enabled => 1",
            "        _ => 2",
            "    }",
            "    return match (value)",
            "    {",
            "        Limit => wrongType",
            "        _ => 0",
            "    }",
            "}",
        ])
        .messages(),
        vec!["error: expected `int32`, found `boolean`"]
    );
}

#[test]
fn statement_match_arms_may_be_blocks_or_void_calls() {
    analyze_one(&[
        SHAPES,
        "function void Draw(Shape shape)",
        "{",
        "    match (shape)",
        "    {",
        "        Circle(radius) => DrawCircle(radius)",
        "        Empty =>",
        "        {",
        "        }",
        "        _ => Draw(Shape.Empty)",
        "    }",
        "}",
        "function void DrawCircle(float32 radius)",
        "{",
        "    DrawCircle(radius)",
        "}",
    ])
    .assert_clean();
}

// ----- Циклы и индексы -----

#[test]
fn for_goes_over_arrays_and_ranges() {
    let analysis = analyze_statements(
        "Array<float32> values, int32 limit",
        &[
            "for (let value in values)",
            "{",
            "}",
            "for (int32 step in 0..limit)",
            "{",
            "}",
            "for (int64 wrong in values)",
            "{",
            "}",
            "for (let character in limit)",
            "{",
            "}",
        ],
    );
    analysis.assert_type("0..limit", "Range<int32>");
    assert_eq!(
        analysis.messages(),
        vec![
            "error: the loop variable is declared as `int64`, but the elements are `float32`",
            "error: `for` goes over an `Array`, a range `first..last`, `text.Characters()` or a cursor (a type with `Next(exclusive this)` giving `Option`), found `int32`",
        ]
    );
}

#[test]
fn arrays_are_indexed_by_index() {
    let analysis = analyze_statements(
        "Array<float32> values, int32 position, index good",
        &[
            "let first = values[0]",
            "let wrong = values[position]",
            "let fine = values[good]",
            "let bad = position[0]",
        ],
    );
    analysis.assert_type("values[0]", "float32");
    analysis.assert_type("0", "index");
    assert_eq!(
        analysis.messages(),
        vec![
            "error: expected `index`, found `int32`",
            "error: `int32` cannot be indexed"
        ]
    );
}

// ----- Объявления типов -----

#[test]
fn type_arguments_are_counted() {
    assert_eq!(
        analyze_one(&[
            "struct Holder",
            "{",
            "    Array items",
            "    int32<float32> number",
            "    Result<int32> outcome",
            "}",
        ])
        .messages(),
        vec![
            "error: `Array` takes 1 type argument, but 0 were given",
            "error: `int32` takes no type arguments",
            "error: `Result` takes 2 type arguments, but 1 was given",
        ]
    );
}

#[test]
fn aliases_are_replaced_by_their_target() {
    let analysis = analyze_one(&[
        "type Grid<T> = Array<Array<T>>",
        "type Cells = Grid<uint8>",
        "function uint8 First(Cells cells)",
        "{",
        "    return cells[0][0]",
        "}",
    ]);
    analysis.assert_clean();
    analysis.assert_type("cells", "Array<Array<uint8>>");
}

#[test]
fn aliases_and_distinct_types_cannot_refer_to_themselves() {
    assert_eq!(
        analyze_one(&[
            "type Loop = Other",
            "type Other = Loop",
            "distinct type Forever = Again",
            "distinct type Again = Forever",
        ])
        .messages(),
        vec![
            "error: type alias `Loop` refers to itself",
            "error: distinct type `Forever` is defined through itself",
        ]
    );
}

#[test]
fn registers_are_unsigned_and_bits_fit_inside() {
    assert_eq!(
        analyze_one(&[
            "registers Device",
            "{",
            "    int32 signed at 0x00",
            "    uint8 narrow at 0x04",
            "    {",
            "        bit fine at 7",
            "        bit outside at 8",
            "        bits backwards at 5..2",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "error: a register must have an unsigned integer type such as `uint32`, found `int32`",
            "error: bit 8 does not exist in the 8-bit register `narrow`",
            "error: bit range `5..2` goes backwards",
        ]
    );
}

// ----- Шаг 2: методы -----

const POINT_METHODS: &str = "struct Point\n{\n    int32 x\n    int32 y\n}\nextend Point\n{\n    function int32 Sum(this)\n    {\n        return this.x + this.y\n    }\n    function void Shift(exclusive this, int32 delta)\n    {\n        this.x = this.x + delta\n    }\n    function Point Origin()\n    {\n        return Point{x: 0, y: 0}\n    }\n}";

fn analyze_with_point(parameters: &str, statements: &[&str]) -> Analysis {
    let header = format!("function void Test({parameters})");
    let mut body = vec![POINT_METHODS, header.as_str(), "{"];
    let indented: Vec<String> = statements
        .iter()
        .map(|statement| format!("    {statement}"))
        .collect();
    body.extend(indented.iter().map(String::as_str));
    body.push("}");
    analyze_one(&body)
}

#[test]
fn methods_are_called_on_values_and_static_methods_on_types() {
    let analysis = analyze_with_point(
        "exclusive Point point",
        &[
            "let total = point.Sum()",
            "let origin = Point.Origin()",
            "point.Shift(2)",
            "let wrongWay = Point.Sum()",
            "let wrongStatic = point.Origin()",
            "let notCalled = point.Sum",
            "let typo = point.Summ()",
            "let field = point.x()",
        ],
    );
    analysis.assert_type("point.Sum()", "int32");
    analysis.assert_type("Point.Origin()", "Point");
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: `Point.Sum` works on a value (help: call it on a value: `value.Sum(...)`)",
            "error: `Origin` does not take `this` (help: call it through the type: `Point.Origin(...)`)",
            "error: `Sum` is a method, not a field (help: call it: `Sum(...)`)",
            "error: `Point` has no method `Summ` (help: did you mean `Sum`?)",
            "error: `x` is a field of `Point`, not a method",
        ]
    );
}

#[test]
fn methods_of_generic_types_know_their_type_arguments() {
    let analysis = analyze_one(&[
        "struct Box<T>",
        "{",
        "    T value",
        "}",
        "extend Box<Item>",
        "{",
        "    function Item Get(this)",
        "    {",
        "        return this.value",
        "    }",
        "    function Box<Item> Wrap(Item value)",
        "    {",
        "        return Box{value}",
        "    }",
        "}",
        "function int32 Test(Box<int32> box)",
        "{",
        "    let wrapped = Box.Wrap(2.5)",
        "    return box.Get()",
        "}",
    ]);
    analysis.assert_clean();
    analysis.assert_type("box.Get()", "int32");
    analysis.assert_type("Box.Wrap(2.5)", "Box<float32>");
}

#[test]
fn extend_names_every_type_parameter() {
    assert_eq!(
        analyze_one(&[
            "struct Box<T>",
            "{",
            "    T value",
            "}",
            "extend Box",
            "{",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: `Box` has 1 type parameter, but this `extend` names 0 \
             (help: name its type parameters: `extend Box<T>`)"
        ]
    );
}

#[test]
fn numbers_are_converted_explicitly() {
    let analysis = analyze_statements(
        "int32 count, int64 large, float32 ratio, uint8 small",
        &[
            "let wide = int64.From(count)",
            "let narrow = int32.From(large)",
            "let maybe = int8.FromChecked(large)",
            "let precise = float64.From(ratio)",
            "let fraction = float32.From(small)",
            "let inexact = float32.From(count)",
            "let literal = float32.From(5)",
            "let wrong = int32.From(true)",
            "let wrapped = count.AddWrapping(1)",
            "let checked = small.AddChecked(small)",
            "let noFloat = ratio.AddWrapping(1.0)",
        ],
    );
    analysis.assert_type("int64.From(count)", "int64");
    analysis.assert_type("int8.FromChecked(large)", "Option<int8>");
    analysis.assert_type("float32.From(5)", "float32");
    analysis.assert_type("count.AddWrapping(1)", "int32");
    analysis.assert_type("small.AddChecked(small)", "Option<uint8>");
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: `int32.From` cannot take `int64`: not every `int64` value fits in `int32` \
             (help: use `int32.FromChecked(value)`, which gives `Option<int32>`)",
            "error: `float32.From` cannot take `int32`: not every `int32` value fits in `float32` \
             (help: use `float32.FromChecked(value)`, which gives `Option<float32>`)",
            "error: `int32.From` converts numbers, found `boolean`",
            "error: `float32` has no method `AddWrapping`",
        ]
    );
}

// ----- Шаг 2: изменяемость -----

#[test]
fn only_changeable_places_can_be_assigned() {
    assert_eq!(
        analyze_with_point(
            "Point readOnly, exclusive Point writable, Array<int32> values",
            &[
                "let fixed = 1",
                "fixed = 2",
                "int32 typed = 1",
                "typed = 2",
                "var changing = 1",
                "changing = 2",
                "mutable int32 typedChanging = 1",
                "typedChanging = 2",
                "readOnly.x = 1",
                "writable.x = 1",
                "values[0] = 1",
                "Point.Origin().x = 1",
            ],
        )
        .messages_with_help(),
        vec![
            "error: cannot change `fixed`: it is declared with `let` (help: declare it with `var` to change it)",
            "error: cannot change `typed`: it is declared without `mutable` \
             (help: declare it as `mutable Type` to change it)",
            "error: cannot change `readOnly`: it is a `shared` parameter \
             (help: declare the parameter as `exclusive` to change it)",
            "error: cannot change `values`: it is a `shared` parameter \
             (help: declare the parameter as `exclusive` to change it)",
            "error: cannot change a temporary value (help: store it in a `var` first)",
        ]
    );
}

#[test]
fn exclusive_methods_and_parameters_need_a_changeable_value() {
    assert_eq!(
        analyze_one(&[
            POINT_METHODS,
            "function void Move(exclusive Point point)",
            "{",
            "    point.Shift(1)",
            "}",
            "function void Test(Point readOnly, exclusive Point writable)",
            "{",
            "    readOnly.Shift(1)",
            "    writable.Shift(1)",
            "    Move(readOnly)",
            "    Move(writable)",
            "    Move(Point.Origin())",
            "}",
        ])
        .messages(),
        vec![
            "error: `Shift` changes its value, but `readOnly` is a `shared` parameter",
            "error: `Move` may change `point` (it is `exclusive`), but `readOnly` is a `shared` parameter",
        ]
    );
}

#[test]
fn this_and_loop_and_pattern_variables_follow_their_declaration() {
    assert_eq!(
        analyze_one(&[
            "struct Counter",
            "{",
            "    int32 value",
            "}",
            "extend Counter",
            "{",
            "    function void Reset(this)",
            "    {",
            "        this.value = 0",
            "    }",
            "}",
            "function void Test(Array<Counter> counters, exclusive Array<Counter> writable, Option<int32> maybe)",
            "{",
            "    for (let counter in writable)",
            "    {",
            "        counter.value = 1",
            "    }",
            "    for (var copy in writable)",
            "    {",
            "        copy.value = 1",
            "    }",
            "    for (exclusive Counter element in writable)",
            "    {",
            "        element.value = 1",
            "    }",
            "    for (exclusive Counter element in counters)",
            "    {",
            "        element.value = 1",
            "    }",
            "    match (maybe)",
            "    {",
            "        Some(number) =>",
            "        {",
            "            number = 2",
            "        }",
            "        None =>",
            "        {",
            "        }",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "error: cannot change `this`: it is `shared` in this method",
            "error: cannot change `counter`: it is a loop variable",
            "error: `for (exclusive ...)` changes the elements, but `counters` is a `shared` parameter",
            "error: cannot change `number`: it is a pattern variable",
        ]
    );
}

#[test]
fn constants_cannot_be_changed() {
    assert_eq!(
        analyze_one(&[
            "constant int32 Limit = 5",
            "function void Test()",
            "{",
            "    Limit = 6",
            "}"
        ])
        .messages(),
        vec!["error: cannot change the constant `Limit`"]
    );
}

// ----- Шаг 2: полнота match и пути выполнения -----

const KEYS: &str = "enum Key\n{\n    Jump\n    Fire\n    Other(uint32 code)\n}";

#[test]
fn match_must_handle_every_value() {
    let analysis = analyze_one(&[
        KEYS,
        "function int32 Test(Key key, int32 number, boolean flag, Option<int32> maybe)",
        "{",
        "    let missing = match (key)",
        "    {",
        "        Jump => 1",
        "        Other(5) => 2",
        "    }",
        "    let complete = match (key)",
        "    {",
        "        Jump => 1",
        "        Fire => 2",
        "        Other(_) => 3",
        "    }",
        "    let numbers = match (number)",
        "    {",
        "        0 => 1",
        "    }",
        "    let flags = match (flag)",
        "    {",
        "        true => 1",
        "        false => 0",
        "    }",
        "    let halfFlags = match (flag)",
        "    {",
        "        true => 1",
        "    }",
        "    let options = match (maybe)",
        "    {",
        "        Some(value) => value",
        "        None => 0",
        "    }",
        "    return missing + complete + numbers + flags + halfFlags + options",
        "}",
    ]);
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: `match` does not handle `Fire` and `Other` \
             (help: add an arm for each of them, or `_ => ...` for all the rest)",
            "error: `match` on `int32` must end with a `_ => ...` arm \
             (help: values of this type cannot all be listed)",
            "error: `match` does not handle `false`",
        ]
    );
}

#[test]
fn unreachable_match_arms_are_warnings() {
    assert_eq!(
        analyze_one(&[
            KEYS,
            "function int32 Test(Key key)",
            "{",
            "    let first = match (key)",
            "    {",
            "        Jump => 1",
            "        Jump => 2",
            "        _ => 3",
            "        Fire => 4",
            "    }",
            "    let second = match (key)",
            "    {",
            "        Jump => 1",
            "        Fire => 2",
            "        Other(code) => 3",
            "        _ => 4",
            "    }",
            "    return first + second",
            "}",
        ])
        .messages_with_help(),
        vec![
            "warning: this arm is never reached (help: `Jump` is already handled above)",
            "warning: this arm is never reached (help: an earlier arm already matches every value)",
            "warning: this arm is never reached (help: every value is already handled above)",
        ]
    );
}

#[test]
fn a_function_returns_a_value_on_every_path() {
    assert_eq!(
        analyze_one(&[
            KEYS,
            "function int32 OnlyIf(boolean flag)",
            "{",
            "    if (flag)",
            "    {",
            "        return 1",
            "    }",
            "}",
            "function int32 BothBranches(boolean flag)",
            "{",
            "    if (flag)",
            "    {",
            "        return 1",
            "    }",
            "    else",
            "    {",
            "        return 2",
            "    }",
            "}",
            "function int32 EndlessLoop()",
            "{",
            "    loop",
            "    {",
            "    }",
            "}",
            "function int32 LoopWithBreak()",
            "{",
            "    loop",
            "    {",
            "        break",
            "    }",
            "}",
            "function int32 EveryArm(Key key)",
            "{",
            "    match (key)",
            "    {",
            "        Jump =>",
            "        {",
            "            return 1",
            "        }",
            "        _ =>",
            "        {",
            "            return 2",
            "        }",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "error: `OnlyIf` does not return a value on every path",
            "error: `LoopWithBreak` does not return a value on every path",
        ]
    );
}

#[test]
fn code_after_return_is_never_reached() {
    assert_eq!(
        analyze_one(&[
            "function int32 Test(Option<int32> maybe)",
            "{",
            "    let value = match (maybe)",
            "    {",
            "        Some(number) => number",
            "        None =>",
            "        {",
            "            if (true)",
            "            {",
            "                return 1",
            "            }",
            "            else",
            "            {",
            "                return 2",
            "            }",
            "        }",
            "    }",
            "    return value",
            "    return 0",
            "}",
        ])
        .messages(),
        vec!["warning: this code is never reached"]
    );
}

// ----- Устойчивость -----

#[test]
fn type_checker_survives_truncated_programs() {
    for (name, text) in EXAMPLE_PROGRAM {
        for (index, _) in text.char_indices().step_by(3) {
            let truncated = &text[..index];
            let result = std::panic::catch_unwind(|| {
                let mut files: Vec<SourceFile> = EXAMPLE_PROGRAM
                    .iter()
                    .filter(|(other, _)| *other != name)
                    .map(|(other, other_text)| SourceFile::new(*other, *other_text))
                    .collect();
                files.push(SourceFile::new(name, truncated));
                let parsed: Vec<parser::ParsedFile> = files.iter().map(parser::parse).collect();
                let program_files: Vec<ProgramFile> = files
                    .iter()
                    .zip(&parsed)
                    .map(|(source_file, parsed_file)| ProgramFile {
                        source_file,
                        tree: &parsed_file.tree,
                    })
                    .collect();
                let program = resolve_names(&program_files);
                let typed = check_types(&program_files, &program);
                render_types(&typed, &program, &program_files)
            });
            assert!(result.is_ok(), "panicked on {name} cut at byte {index}");
        }
    }
}

#[test]
fn types_cannot_contain_themselves() {
    let analysis = analyze_one(&[
        "struct Node",
        "{",
        "    int32 value",
        "    Option<Node> next",
        "}",
        "",
        "enum Shape",
        "{",
        "    Point",
        "    Pair(Shape first, Shape second)",
        "}",
        "",
        "struct Tree",
        "{",
        "    Array<Tree> children",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `Node` contains itself, so its size would be infinite",
            "error: `Shape` contains itself, so its size would be infinite",
        ]
    );
}

#[test]
fn simd_vectors_and_float_math() {
    let analysis = analyze_one(&[
        "function void Swap(exclusive float32 value)",
        "{",
        "    value = 1.0",
        "}",
        "",
        "function float32 Test(vector3_float32 direction, float64 distance)",
        "{",
        "    var position = vector3_float32{x: 1.0, y: 2.0, z: 3.0}",
        "    position.y = 5.0",
        "    let moved = position + direction.Scaled(0.5)",
        "    let length = moved.Length()",
        "    let dot = moved.Dot(direction)",
        "    let filled = vector3_float32.Filled(2.0)",
        "    let rounded = distance.Round().Minimum(10.0)",
        "    let missing = vector3_float32{x: 1.0, y: 2.0}",
        "    let flat = vector2_float32{x: 1.0, y: 2.0}",
        "    let mixed = moved + flat",
        "    let wrong = moved.Dot(1.0)",
        "    let wrongFill = moved.Filled(1.0)",
        "    let remainder = moved % moved",
        "    Swap(position.x)",
        "    direction.x = 1.0",
        "    return length + dot + filled.x",
        "}",
    ]);
    analysis.assert_type("direction.Scaled(0.5)", "vector3_float32");
    analysis.assert_type("moved.Length()", "float32");
    analysis.assert_type("moved.Dot(direction)", "float32");
    analysis.assert_type("distance.Round().Minimum(10.0)", "float64");
    analysis.assert_type("vector3_float32.Filled(2.0)", "vector3_float32");
    assert_eq!(
        analysis.messages(),
        vec![
            "error: missing field `z` in `vector3_float32`",
            "error: `+` needs both sides of the same type, found `vector3_float32` and `vector2_float32`",
            "error: expected `vector3_float32`, found `float32`",
            "error: `Filled` does not take `this`",
            "error: `%` cannot be applied to `vector3_float32`",
            "error: a component of a SIMD vector cannot be passed to be changed",
            "error: cannot change `direction`: it is a `shared` parameter",
        ]
    );
}

#[test]
fn device_registers_are_read_and_written_by_bit_fields() {
    let analysis = analyze_one(&[
        "registers Controller",
        "{",
        "    uint32 configuration at 0x14",
        "    {",
        "        bit enable at 0",
        "        bits queueSize at 16..19",
        "    }",
        "    read_only uint32 status at 0x1C",
        "    {",
        "        bit ready at 0",
        "    }",
        "    write_only uint32 doorbell at 0x1000",
        "    write_one_to_clear uint32 interrupts at 0x20",
        "    {",
        "        bit completed at 0",
        "        bits value at 1..2",
        "    }",
        "}",
        "",
        "function boolean Test(uint64 address, uint32 size)",
        "{",
        "    hardware",
        "    {",
        "        let controller = Controller.At(address)",
        "        controller.configuration.Modify(enable: true, queueSize: 15)",
        "        controller.configuration.Write(queueSize: size)",
        "        controller.doorbell.WriteValue(7)",
        "        controller.interrupts.Write(completed: true)",
        "        let status = controller.status.Read()",
        "        let whole = controller.configuration.Read().value",
        "        controller.configuration.Modify(queueSize: 16)",
        "        controller.status.Write(ready: true)",
        "        let unreadable = controller.doorbell.Read()",
        "        controller.interrupts.Modify(completed: true)",
        "        controller.configuration.Write(enabel: true)",
        "        controller.configuration.Write(true)",
        "        let stored = controller.status",
        "        let missing = controller.stauts.Read()",
        "        return status.ready && status.reddy",
        "    }",
        "}",
        "",
        "function void Outside(uint64 address)",
        "{",
        "    let controller = Controller.At(address)",
        "}",
    ]);
    analysis.assert_type("controller.configuration.Read().value", "uint32");
    analysis.assert_type("status.ready", "boolean");
    analysis.assert_type("Controller.At(address)", "DeviceRegisters<Controller>");
    assert_eq!(
        analysis.messages(),
        vec![
            "error: a bit field cannot be named `value`: it means the whole register",
            "error: 16 does not fit the 4-bit field `queueSize`",
            "error: cannot `Write` the register `status`: it is `read_only`",
            "error: cannot `Read` the register `doorbell`: it is `write_only`",
            "error: cannot `Modify` the register `interrupts`: it is `write_one_to_clear`: reading and writing back would clear every set bit",
            "error: register `configuration` has no bit field `enabel`",
            "error: bit fields are written by name: `.Write(enable: true)`",
            "error: `status` is a device register, not a value",
            "error: `Controller` has no register `stauts`",
            "error: register `status` has no bit field `reddy`",
            "error: device registers, device memory and ports can only be used inside `hardware`",
        ]
    );
}

#[test]
fn nested_patterns_count_toward_exhaustiveness() {
    let analysis = analyze_one(&[
        "enum Part",
        "{",
        "    Dot",
        "    Ring(int32 radius)",
        "}",
        "",
        "function int32 Test(Result<void, WaitError> waited, Option<boolean> flag, Option<Part> part)",
        "{",
        "    let first = match (waited)",
        "    {",
        "        Ok(_) => 1",
        "        Error(TimedOut) => 2",
        "    }",
        "    let second = match (flag)",
        "    {",
        "        Some(true) => 1",
        "        Some(false) => 2",
        "        None => 3",
        "    }",
        "    let third = match (flag)",
        "    {",
        "        Some(true) => 1",
        "        None => 3",
        "    }",
        "    let fourth = match (part)",
        "    {",
        "        Some(Dot) => 1",
        "        Some(Ring(0)) => 2",
        "        None => 3",
        "    }",
        "    let fifth = match (part)",
        "    {",
        "        Some(Dot) => 1",
        "        Some(Ring(0)) => 2",
        "        Some(Ring(radius)) => radius",
        "        None => 3",
        "    }",
        "    return first + second + third + fourth + fifth",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `match` does not handle `Some`",
            "error: `match` does not handle `Some`",
        ]
    );
}

#[test]
fn parallel_blocks_only_call_tasks() {
    let analysis = analyze_one(&[
        "task void Work(exclusive int32 value)",
        "{",
        "    value = value + 1",
        "}",
        "",
        "function int32 Helper()",
        "{",
        "    return 1",
        "}",
        "",
        "task int32 Compute()",
        "{",
        "    return 1",
        "}",
        "",
        "function void Test()",
        "{",
        "    var first = 0",
        "    var second = 0",
        "    parallel",
        "    {",
        "        Work(first)",
        "        Work(second)",
        "    }",
        "    parallel",
        "    {",
        "        Compute()",
        "    }",
        "    parallel",
        "    {",
        "        first = 2",
        "        Helper()",
        "    }",
        "    parallel",
        "    {",
        "    }",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "warning: the value of this expression (`int32`) is not used",
            "error: the task `Compute` returns a value, so it cannot run in `parallel`",
            "error: a `parallel` block may only call tasks",
            "warning: the value of this expression (`int32`) is not used",
            "error: a `parallel` block may only call tasks",
            "error: a `parallel` block needs at least one task call",
        ]
    );
}

#[test]
fn console_prints_values_and_rejects_the_rest() {
    let analysis = analyze_one(&[
        "struct Point",
        "{",
        "    int32 x",
        "}",
        "",
        "may_block function void Test(shared Region frame, Point point, Text name)",
        "{",
        "    Console.PrintLine(name)",
        "    Console.Print(point.x)",
        "    Console.PrintLine()",
        "    Console.PrintLine(point)",
        "    Console.PrintLine(frame)",
        "    Console.Print()",
        "    Console.PrintLine(1, 2)",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `Console.PrintLine` shows numbers, `boolean`, `Text`, vectors, structs, enums and arrays, found `Region`",
            "error: `Console.Print` takes one value",
            "error: `Console.PrintLine` takes one value or none",
        ]
    );
}

#[test]
fn console_prints_composite_values() {
    // Структуры, перечисления, Option и массивы из печатаемых частей — печатаются
    // видом литерала Flick (разложение при переводе).
    let analysis = analyze_one(&[
        "struct Point",
        "{",
        "    int32 x",
        "    int32 y",
        "}",
        "",
        "enum Shape",
        "{",
        "    Circle(float32)",
        "    Rect(Point, Point)",
        "    Empty",
        "}",
        "",
        "may_block function void Test(shared Region frame, Point point, Shape shape)",
        "{",
        "    var values = match (frame.NewArray(3, 0))",
        "    {",
        "        Ok(created) => created",
        "        Error(_) => return",
        "    }",
        "    Console.PrintLine(point)",
        "    Console.PrintLine(shape)",
        "    Console.PrintLine(values)",
        "    Console.PrintLine(Option.Some(42))",
        "    Option<int32> none = Option.None",
        "    Console.PrintLine(none)",
        "}",
    ]);
    assert_eq!(analysis.messages(), Vec::<String>::new());
}

#[test]
fn texts_are_measured_joined_shown_and_parsed() {
    let analysis = analyze_one(&[
        "struct Point",
        "{",
        "    int32 x",
        "}",
        "",
        "function void Test(shared Region frame, Text name, Point point)",
        "{",
        "    index size = name.byteCount",
        "    Result<Text, MemoryError> joined = frame.Concatenate(name, \"!\")",
        "    Result<Text, MemoryError> shown = frame.TextOf(size)",
        "    Option<int32> number = int32.Parse(name)",
        "    Option<float32> real = float32.Parse(name)",
        "    let wrong = frame.Concatenate(name, 1)",
        "    let structure = frame.TextOf(point)",
        "    let truth = boolean.Parse(name)",
        "    let fromNumber = int32.Parse(5)",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: expected `Text`, found `int32`",
            "error: `TextOf` shows numbers, `boolean`, `Text` and vectors, found `Point`",
            "error: `boolean` has no method `Parse`",
            "error: expected `Text`, found `int32`",
        ]
    );
}

#[test]
fn array_literals_and_slices() {
    let analysis = analyze_one(&[
        "constant Array<int32> Primes = [2, 3, 5]",
        "constant Array<float32> Weights = [0.5, 1]",
        "",
        "function int32 Next()",
        "{",
        "    return 1",
        "}",
        "",
        "function void Test(Array<int32> values, int32 seed)",
        "{",
        "    let window = values[1..3]",
        "    let first = window[0]",
        "    let names = [\"a\", \"b\"]",
        "    let empty = []",
        "    Array<int32> none = []",
        "    let mixed = [1, true]",
        "    let computed = [seed, Next()]",
        "    var copy = values",
        "    copy[0..1] = values",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: the element type of `[]` is unknown",
            "error: expected `int32`, found `boolean`",
            "error: an element of `[...]` must be known at compile time",
            "error: an element of `[...]` must be known at compile time",
            "error: a slice cannot be assigned",
        ]
    );
}

#[test]
fn tests_check_expectations_and_are_not_called() {
    let analysis = analyze_one(&[
        "struct Point",
        "{",
        "    int32 x",
        "}",
        "",
        "test Simple",
        "{",
        "    Test.Expect(1 < 2)",
        "    Test.ExpectEqual(\"a\", \"a\")",
        "}",
        "",
        "function void Caller(Point point)",
        "{",
        "    Simple()",
        "    Test.Expect(1)",
        "    Test.ExpectEqual(point, point)",
        "    Test.ExpectEqual(1)",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `Simple` is a test, so it cannot be called",
            "error: expected `boolean`, found `int32`",
            "error: `Test.ExpectEqual` compares numbers, `boolean` and `Text`, found `Point`",
            "error: `Test.ExpectEqual` takes two values: the actual one and the expected one",
        ]
    );
}

#[test]
fn fields_are_private_unless_public() {
    let analysis = analyze(&[
        (
            "shapes.flick",
            &lines(&[
                "module shapes",
                "",
                "public struct Counter",
                "{",
                "    public int32 limit",
                "    int32 value",
                "}",
                "",
                "public struct Point",
                "{",
                "    public int32 x",
                "    public int32 y",
                "}",
                "",
                "extend Counter",
                "{",
                "    public function Counter Create(int32 limit)",
                "    {",
                "        return Counter{limit: limit, value: 0}",
                "    }",
                "",
                "    public function int32 Value(this)",
                "    {",
                "        return this.value",
                "    }",
                "}",
            ]),
        ),
        (
            "game.flick",
            &lines(&[
                "module game",
                "",
                "import shapes.Counter",
                "import shapes.Point",
                "",
                "function int32 Use()",
                "{",
                "    var counter = Counter.Create(10)",
                "    let made = Counter{limit: 1, value: 2}",
                "    counter.value = 5",
                "    let point = Point{x: 1, y: 2}",
                "    return counter.limit + counter.Value() + counter.value + point.x",
                "}",
            ]),
        ),
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `Counter` has fields that are not public, so only module `shapes` can create it with braces",
            "error: field `value` of `Counter` is not public",
            "error: field `value` of `Counter` is not public",
        ]
    );
}

#[test]
fn structs_and_enums_are_equatable_when_their_parts_are() {
    let analysis = analyze_one(&[
        "struct Point",
        "{",
        "    int32 x",
        "}",
        "",
        "struct Bag",
        "{",
        "    Array<int32> items",
        "}",
        "",
        "function boolean Same<Equatable T>(T first, T second)",
        "{",
        "    return first == second",
        "}",
        "",
        "function void Test(Point a, Point b, Bag c, Bag d, Array<int32> e, Option<Point> f)",
        "{",
        "    let points = a == b",
        "    let options = f != Option.Some(a)",
        "    let generic = Same(a, b)",
        "    let bags = c == d",
        "    let arrays = e == e",
        "    let ordered = a < b",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `==` cannot be applied to `Bag`",
            "error: `==` cannot be applied to `Array<int32>`",
            "error: `<` cannot be applied to `Point`",
        ]
    );
}

#[test]
fn contract_methods_may_have_type_parameters() {
    let analysis = analyze_one(&[
        "contract Store",
        "{",
        "    function T Pick<Comparable T>(this, T first, T second)",
        "}",
        "",
        "struct Shelf",
        "{",
        "    int32 items",
        "}",
        "",
        "struct Box",
        "{",
        "    int32 items",
        "}",
        "",
        "extend Shelf fulfills Store",
        "{",
        "    function U Pick<Comparable U>(this, U first, U second)",
        "    {",
        "        return first",
        "    }",
        "}",
        "",
        "extend Box fulfills Store",
        "{",
        "    function T Pick<T>(this, T first, T second)",
        "    {",
        "        return first",
        "    }",
        "}",
        "",
        "function int32 Use<Store S>(S store)",
        "{",
        "    let number = store.Pick(1, 2)",
        "    let flag = store.Pick(true, false)",
        "    return number",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: method `Pick` of `Box` does not match contract `Store`",
            "error: `boolean` is not `Comparable`, which `T` of `Store.Pick` requires",
        ]
    );
    assert!(
        analysis.messages_with_help()[0].ends_with(
            "(help: the contract wants `function T Pick<Comparable T>(this, T first, T second)`)"
        ),
        "{:?}",
        analysis.messages_with_help()
    );
}

#[test]
fn contracts_are_fulfilled_explicitly_and_completely() {
    let analysis = analyze_one(&[
        "contract Shape",
        "{",
        "    function float32 Area(this)",
        "    function void Scale(exclusive this, float32 factor)",
        "}",
        "",
        "struct Circle",
        "{",
        "    float32 radius",
        "}",
        "",
        "struct Square",
        "{",
        "    float32 side",
        "}",
        "",
        "struct Dot",
        "{",
        "    int32 x",
        "}",
        "",
        "extend Circle fulfills Shape",
        "{",
        "    function float32 Area(this)",
        "    {",
        "        return this.radius",
        "    }",
        "",
        "    function void Scale(this, float32 factor)",
        "    {",
        "    }",
        "}",
        "",
        "extend Square fulfills Shape, Equatable",
        "{",
        "    function float32 Area(this)",
        "    {",
        "        return this.side",
        "    }",
        "}",
        "",
        "function float32 Measure<Shape T>(T shape)",
        "{",
        "    let wrong = shape.Perimeter()",
        "    return shape.Area()",
        "}",
        "",
        "function void Use(Circle circle, Dot dot)",
        "{",
        "    let fine = Measure(circle)",
        "    let notShape = Measure(dot)",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: method `Scale` of `Circle` does not match contract `Shape`",
            "error: `Square` fulfills `Shape` but has no method `Scale`",
            "error: `Equatable` is built in: a type satisfies it by what it is, not by `fulfills`",
            "error: `T` has no method `Perimeter`",
            "error: `Dot` is not `Shape`, which `T` of `Measure` requires",
        ]
    );
}

#[test]
fn atomic_cells_hold_integers_and_flags() {
    let analysis = analyze_one(&[
        "function void Test(shared Region frame, Atomic<uint64> counter, Atomic<boolean> flag)",
        "{",
        "    uint64 before = counter.AddWrapping(1)",
        "    counter.SubtractWrapping(2)",
        "    boolean was = flag.Exchange(true)",
        "    let wrong = flag.AddWrapping(true)",
        "    let made = frame.NewAtomic(0)",
        "    let real = frame.NewAtomic(1.5)",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `AddWrapping` needs an integer `Atomic`, not `Atomic<boolean>`",
            "error: `Atomic` holds an integer or `boolean`, not `float32`",
        ]
    );
}

#[test]
fn wrapping_and_nearest_conversions_take_suitable_types() {
    let analysis = analyze_one(&[
        "function void Test(int64 big, float64 real, index count)",
        "{",
        "    uint8 low = uint8.FromWrapping(big)",
        "    float32 position = float32.FromNearest(count)",
        "    float32 narrowed = float32.FromNearest(real)",
        "    let wrong = uint8.FromWrapping(real)",
        "    let notFloat = int32.FromNearest(real)",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `uint8.FromWrapping` converts an integer to an integer",
            "error: `int32.FromNearest` makes a `float32` or `float64`",
        ]
    );
}

#[test]
fn hash_takes_integers_text_and_their_combinations() {
    let analysis = analyze_one(&[
        "struct Key",
        "{",
        "    int32 x",
        "    Text name",
        "}",
        "",
        "struct Spot",
        "{",
        "    float32 x",
        "}",
        "",
        "function uint64 Code<Hashable K>(K key)",
        "{",
        "    if (key == key)",
        "    {",
        "        return Hash.Of(key)",
        "    }",
        "    return 0",
        "}",
        "",
        "function void Test(Key key, Spot spot, float64 real)",
        "{",
        "    uint64 first = Hash.Of(key)",
        "    uint64 second = Code(key)",
        "    let third = Hash.Of(spot)",
        "    let fourth = Code(real)",
        "}",
    ]);
    assert_eq!(
        analysis.messages(),
        vec![
            "error: `Hash.Of` takes integers, `boolean`, `Text` and structs and enums made of them, found `Spot`",
            "error: `float64` is not `Hashable`, which `K` of `Code` requires",
        ]
    );
}

#[test]
fn texts_have_bytes_characters_and_order() {
    let analysis = analyze_one(&[
        "function void Use(Text name, shared Region frame)",
        "{",
        "    let bytes = name.Bytes()",
        "    let characters = name.Characters()",
        "    for (let character in characters)",
        "    {",
        "        let code = character + 1",
        "    }",
        "    var changeable = name.Characters()",
        "    for (exclusive uint32 character in changeable)",
        "    {",
        "    }",
        "    let earlier = name < \"m\"",
        "    let rebuilt = frame.TextFromBytes(bytes)",
        "    let wrong = name.Characters() + 1",
        "}",
        "",
        "function T Smallest<Comparable T>(T first, T second)",
        "{",
        "    if (first < second)",
        "    {",
        "        return first",
        "    }",
        "    return second",
        "}",
        "",
        "function Text First()",
        "{",
        "    return Smallest(\"b\", \"a\")",
        "}",
    ]);
    analysis.assert_type("name.Bytes()", "Array<uint8>");
    analysis.assert_type("name.Characters()", "TextCharacters");
    analysis.assert_type("character + 1", "uint32");
    analysis.assert_type("frame.TextFromBytes(bytes)", "Result<Text, TextError>");
    assert_eq!(
        analysis.messages(),
        vec![
            "error: the characters of a text cannot be changed: a text never changes",
            "error: `+` needs both sides of the same type, found `TextCharacters` and `int32`",
        ]
    );
}

#[test]
fn benchmarks_keep_numbers_and_cannot_be_called() {
    assert_eq!(
        analyze_one(&[
            "benchmark Work",
            "{",
            "    Benchmark.Keep(1.5)",
            "    Benchmark.Keep(\"text\")",
            "}",
            "",
            "function void Use()",
            "{",
            "    Work()",
            "}",
        ])
        .messages(),
        vec![
            "error: `Benchmark.Keep` takes a number or a `boolean`, found `Text`",
            "error: `Work` is a benchmark, so it cannot be called",
        ]
    );
}

#[test]
fn resources_have_one_owner() {
    assert_eq!(
        analyze_one(&[
            "resource struct File",
            "{",
            "    int32 number",
            "}",
            "",
            "",
            "resource struct Pair",
            "{",
            "    File first",
            "    int32 count",
            "}",
            "",
            "extend File",
            "{",
            "    function File Open(int32 number)",
            "    {",
            "        return File{number: number}",
            "    }",
            "",
            "    function int32 Number(this)",
            "    {",
            "        return this.number",
            "    }",
            "",
            "    function void Close(owned this)",
            "    {",
            "    }",
            "}",
            "",
            "function void Keep(owned File file)",
            "{",
            "}",
            "",
            "function void Look(File file)",
            "{",
            "    Keep(file)",
            "}",
            "",
            "function int32 Good()",
            "{",
            "    let file = File.Open(1)",
            "    let number = file.Number()",
            "    let moved = file",
            "    moved.Close()",
            "    var again = File.Open(2)",
            "    Keep(again)",
            "    again = File.Open(3)",
            "    let pair = Pair{first: again, count: 1}",
            "    Look(pair.first)",
            "    return number + pair.count",
            "}",
            "",
            "function int32 Bad(boolean flag)",
            "{",
            "    let file = File.Open(1)",
            "    Keep(file)",
            "    let number = file.Number()",
            "    let other = File.Open(2)",
            "    if (flag)",
            "    {",
            "        Keep(other)",
            "    }",
            "    Keep(other)",
            "    let third = File.Open(3)",
            "    for (let _ in 0..3)",
            "    {",
            "        Keep(third)",
            "    }",
            "    let pair = Pair{first: File.Open(4), count: 1}",
            "    let taken = pair.first",
            "    return number",
            "}",
            "",
            "function Option<File> Maybe()",
            "{",
            "    let file = File.Open(5)",
            "    let maybe = Option.Some(file)",
            "    match (maybe)",
            "    {",
            "        Some(inside) => { Keep(inside) }",
            "        None => { }",
            "    }",
            "    return maybe",
            "}",
            "",
            "function void Lend(Option<File> maybe)",
            "{",
            "    match (maybe)",
            "    {",
            "        Some(inside) => { Keep(inside) }",
            "        None => { }",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "error: `file` is only lent here (a `shared` parameter), so it cannot be given away",
            "error: `file` was given away, so it is empty here",
            "error: `other` may have been given away on some path, so it cannot be used here",
            "error: `third` may have been given away on some path, so it cannot be used here",
            "error: a resource cannot be taken out of a field",
            "error: `maybe` was given away, so it is empty here",
            "error: `inside` is only lent here (a part of a lent value), so it cannot be given away",
        ]
    );
}

#[test]
fn resources_are_declared_and_stay_out_of_generic_code() {
    assert_eq!(
        analyze_one(&[
            "resource struct File",
            "{",
            "    int32 number",
            "}",
            "struct Holder",
            "{",
            "    File file",
            "}",
            "resource enum Slot",
            "{",
            "    Empty",
            "    Full(File)",
            "}",
            "struct Box<T>",
            "{",
            "    T value",
            "}",
            "function void Use(Box<File> boxed, Option<File> maybe, Result<File, int32> opened)",
            "{",
            "}",
        ])
        .messages(),
        vec![
            "error: `Holder` holds `File`, a resource, so it must be a `resource struct` too",
            "error: `File` is a resource, so it cannot be a type argument of `Box`",
        ]
    );
}

#[test]
fn function_values_keep_their_effects() {
    assert_eq!(
        analyze_one(&[
            "function boolean Slow(int32 a, int32 b)",
            "{",
            "    return a < b",
            "}",
            "",
            "may_block function void Wait(int32 a)",
            "{",
            "    Console.PrintLine(a)",
            "}",
            "",
            "struct Point",
            "{",
            "    int32 x",
            "}",
            "",
            "extend Point",
            "{",
            "    function int32 X(this)",
            "    {",
            "        return this.x",
            "    }",
            "}",
            "",
            "realtime function int32 Apply(realtime function int32(int32) step, int32 value)",
            "{",
            "    return step(value)",
            "}",
            "",
            "realtime function int32 Again(int32 value)",
            "{",
            "    realtime function int32(int32) self = Again",
            "    return Apply(self, value)",
            "}",
            "",
            "function T Larger<Comparable T>(T first, T second)",
            "{",
            "    return first",
            "}",
            "",
            "function void Errors()",
            "{",
            "    realtime function boolean(int32, int32) fast = Slow",
            "    function void(int32) wait = Wait",
            "    let pick = Larger",
            "    let method = Point.X",
            "}",
            "",
            "realtime function void CallsBlocking(may_block function void(int32) wait)",
            "{",
            "    wait(1)",
            "}",
        ])
        .messages(),
        vec![
            "error: `Slow` is not `realtime`, but the function value must be",
            "error: `Wait` may block, so the function value must be `may_block`",
            "error: the types of generic function `Larger` are not known here",
            "error: `X` works on a value (`this`), so it cannot be a function value",
        ]
    );
}

#[test]
fn dynamic_values_need_a_contract_their_type_fulfills() {
    assert_eq!(
        analyze_one(&[
            "contract Shape",
            "{",
            "    function float32 Area(this)",
            "}",
            "",
            "struct Circle",
            "{",
            "    float32 radius",
            "}",
            "",
            "struct Plain",
            "{",
            "    int32 value",
            "}",
            "",
            "extend Circle fulfills Shape",
            "{",
            "    function float32 Area(this)",
            "    {",
            "        return this.radius",
            "    }",
            "}",
            "",
            "function Result<int32, MemoryError> Errors()",
            "{",
            "    region frame capacity 1024",
            "    {",
            "        let unknown = try frame.NewDynamic(Circle{radius: 1.0})",
            "        dynamic Shape wrong = try frame.NewDynamic(Plain{value: 1})",
            "        return ok(0)",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "error: the contract of `NewDynamic` is not known here",
            "error: `Plain` does not fulfill `Shape`, so it cannot be a `dynamic Shape`",
        ]
    );
}

#[test]
fn distinct_numbers_have_the_methods_of_their_base() {
    let analysis = analyze_one(&[
        "distinct type Nanoseconds = uint64",
        "distinct type Meters = float32",
        "function void Use(Nanoseconds start, Meters distance)",
        "{",
        "    let later = start.AddWrapping(Nanoseconds{10})",
        "    let checked = start.AddChecked(Nanoseconds{1})",
        "    let size = distance.Absolute()",
        "    let wrong = start.AddWrapping(uint64.From(10))",
        "}",
    ]);
    analysis.assert_type("start.AddWrapping(Nanoseconds{10})", "Nanoseconds");
    analysis.assert_type("start.AddChecked(Nanoseconds{1})", "Option<Nanoseconds>");
    analysis.assert_type("distance.Absolute()", "Meters");
    assert_eq!(
        analysis.messages(),
        vec!["error: expected `Nanoseconds`, found `uint64`"]
    );
}

#[test]
fn device_memory_holds_integers_inside_hardware_blocks() {
    assert_eq!(
        analyze_one(&[
            "touches_hardware function Result<uint64, MemoryError> Bad()",
            "{",
            "    hardware",
            "    {",
            "        let buffer = try RegionDma.Allocate(64)",
            "        let fraction = buffer.Read<float32>(0)",
            "        buffer.Release()",
            "        return ok(uint64.From(buffer.ByteCount()))",
            "    }",
            "}",
            "",
            "function index Outside(RegionDma buffer)",
            "{",
            "    return buffer.ByteCount()",
            "}",
        ])
        .messages(),
        vec![
            "error: device memory holds integers, not `float32`",
            "error: `buffer` was given away, so it is empty here",
            "error: device registers, device memory and ports can only be used inside `hardware`",
        ]
    );
}

#[test]
fn ports_pass_eight_sixteen_or_thirty_two_bits() {
    assert_eq!(
        analyze_one(&[
            "touches_hardware function void Use()",
            "{",
            "    hardware",
            "    {",
            "        Port.Write<uint64>(0x80, 1)",
            "        let signed = Port.Read<int8>(0x80)",
            "    }",
            "    let outside = Port.Read<uint8>(0x80)",
            "}",
        ])
        .messages(),
        vec![
            "error: a port passes `uint8`, `uint16` or `uint32`, not `uint64`",
            "error: a port passes `uint8`, `uint16` or `uint32`, not `int8`",
            "error: device registers, device memory and ports can only be used inside `hardware`",
        ]
    );
}

#[test]
fn interrupt_handlers_take_what_the_processor_gives() {
    assert_eq!(
        analyze_one(&[
            "interrupt_handler function void OnTimer(InterruptFrame frame)",
            "{",
            "    let address = frame.instructionPointer",
            "}",
            "interrupt_handler function void OnFault(InterruptFrame frame, uint64 errorCode)",
            "{",
            "}",
            "interrupt_handler function int32 Bad(int32 value)",
            "{",
            "    return value",
            "}",
            "function void Install(interrupt_handler function void(InterruptFrame) handler)",
            "{",
            "}",
            "function void Setup()",
            "{",
            "    Install(OnTimer)",
            "    function void(InterruptFrame) plain = OnTimer",
            "}",
        ])
        .messages(),
        vec![
            "error: interrupt handler `Bad` cannot return a value",
            "error: interrupt handler `Bad` takes `InterruptFrame frame` and, for some exceptions, `uint64 errorCode`",
            "error: `OnTimer` is an interrupt handler, so the function value must be `interrupt_handler`",
        ]
    );
}

#[test]
fn assembly_names_registers_once_and_writes_changeable_places() {
    assert_eq!(
        analyze_one(&[
            "touches_hardware function uint64 ReadModelSpecificRegister(uint32 index)",
            "{",
            "    mutable uint64 low = 0",
            "    mutable uint64 high = 0",
            "    hardware",
            "    {",
            "        assembly (in rcx = index, out rax = low, out rdx = high)",
            "        {",
            "            \"rdmsr\"",
            "        }",
            "    }",
            "    return (high << 32) | low",
            "}",
            "",
            "touches_hardware function void Bad(uint32 index)",
            "{",
            "    let fixed = 0",
            "    hardware",
            "    {",
            "        assembly (in rsp = index, out rax = fixed, in rcx = 1.5, clobber rcx)",
            "        {",
            "            \"nop\"",
            "        }",
            "        assembly ()",
            "        {",
            "        }",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "error: `rsp` cannot be an operand of `assembly`",
            "error: `out rax` is never written by the commands",
            "error: `assembly` writes the register into it, but `fixed` is declared with `let`",
            "error: a register of `assembly` holds an integer, not `float32`",
            "error: register `rcx` is named twice in `assembly`",
            "error: `assembly` has no commands",
        ]
    );
}

#[test]
fn assembly_commands_touch_only_declared_registers() {
    assert_eq!(
        analyze_one(&[
            "touches_hardware function uint64 Identify(uint32 leaf)",
            "{",
            "    mutable uint64 vendor = 0",
            "    hardware",
            "    {",
            "        assembly (in rax = leaf, out rbx = vendor, clobber rcx, clobber rdx)",
            "        {",
            "            \"xor ecx, ecx\"",
            "            \"cpuid\"",
            "        }",
            "    }",
            "    return vendor",
            "}",
            "",
            "touches_hardware function void Bad(uint64 value)",
            "{",
            "    hardware",
            "    {",
            "        assembly (in rax = value, clobber rdx)",
            "        {",
            "            \"cpuid\"",
            "            \"shl rdx, cl\"",
            "            \"jmp somewhere\"",
            "        }",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "error: `cpuid` reads `rcx`, which has no value here",
            "error: `cpuid` changes `rcx`, which `assembly` does not declare",
            "error: `cpuid` changes `rbx`, which `assembly` does not declare",
            "error: cannot assemble `jmp somewhere`: unknown command `jmp`",
        ]
    );
}

#[test]
fn interrupt_entry_addresses_take_handlers() {
    assert_eq!(
        analyze_one(&[
            "interrupt_handler touches_hardware function void OnTimer(InterruptFrame frame)",
            "{",
            "}",
            "",
            "function void Plain()",
            "{",
            "}",
            "",
            "touches_hardware function uint64 Entries()",
            "{",
            "    let outside = Processor.InterruptEntryAddress(OnTimer)",
            "    mutable uint64 total = 0",
            "    hardware",
            "    {",
            "        total = Processor.InterruptEntryAddress(OnTimer) + Processor.InterruptEntryAddress(Plain)",
            "    }",
            "    return total + outside",
            "}",
        ])
        .messages(),
        vec![
            "error: `Processor.InterruptEntryAddress` can only be used inside `hardware`",
            "error: `Processor.InterruptEntryAddress` takes an interrupt handler, found `function void()`",
        ]
    );
}

#[test]
fn dynamic_resources_need_a_resource_contract_and_have_one_owner() {
    assert_eq!(
        analyze_one(&[
            "resource contract Device",
            "{",
            "    function int32 Number(this)",
            "}",
            "",
            "contract Shape",
            "{",
            "    function int32 Number(this)",
            "}",
            "",
            "resource struct Lamp",
            "{",
            "    int32 id",
            "}",
            "",
            "extend Lamp fulfills Device, Shape",
            "{",
            "    function int32 Number(this)",
            "    {",
            "        return this.id",
            "    }",
            "}",
            "",
            "function int32 Twice(shared Region frame)",
            "{",
            "    match (frame.NewDynamic<dynamic Device>(Lamp{id: 1}))",
            "    {",
            "        Ok(device) =>",
            "        {",
            "            let moved = device",
            "            return device.Number() + moved.Number()",
            "        }",
            "        Error(_) => return 0",
            "    }",
            "}",
            "",
            "function int32 Wrong(shared Region frame)",
            "{",
            "    match (frame.NewDynamic<dynamic Shape>(Lamp{id: 1}))",
            "    {",
            "        Ok(shape) => return shape.Number()",
            "        Error(_) => return 0",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "error: `device` was given away, so it is empty here",
            "error: `Lamp` is a resource, but `Shape` is not a `resource contract`",
        ]
    );
}

#[test]
fn cleanup_methods_and_release_rules() {
    assert_eq!(
        analyze_one(&[
            "resource struct Handle",
            "{",
            "    int32 id",
            "}",
            "",
            "extend Handle",
            "{",
            "    cleanup function void Close(owned this)",
            "    {",
            "    }",
            "",
            "    function int32 Id(this)",
            "    {",
            "        return this.id",
            "    }",
            "}",
            "",
            "struct Plain",
            "{",
            "    int32 x",
            "}",
            "",
            "extend Plain",
            "{",
            "    cleanup function void Gone(owned this)",
            "    {",
            "    }",
            "}",
            "",
            "resource struct Twice",
            "{",
            "    int32 x",
            "}",
            "",
            "extend Twice",
            "{",
            "    cleanup function void First(this)",
            "    {",
            "    }",
            "}",
            "",
            "function Handle Open(int32 id)",
            "{",
            "    return Handle{id: id}",
            "}",
            "",
            "function void Keep(owned Handle handle)",
            "{",
            "}",
            "",
            "function Result<Handle, MemoryError> TryOpen()",
            "{",
            "    return ok(Open(1))",
            "}",
            "",
            "resource struct Pair",
            "{",
            "    Handle first",
            "    Handle second",
            "}",
            "",
            "function void Good(boolean flag)",
            "{",
            "    let kept = Open(1)",
            "    Open(2)",
            "    var changed = Open(3)",
            "    changed = Open(4)",
            "    if (flag)",
            "    {",
            "        Keep(changed)",
            "    }",
            "    else",
            "    {",
            "        changed.Close()",
            "    }",
            "}",
            "",
            "function void OnSomePaths(boolean flag)",
            "{",
            "    let handle = Open(1)",
            "    if (flag)",
            "    {",
            "        Keep(handle)",
            "    }",
            "}",
            "",
            "function int32 Lost()",
            "{",
            "    return Open(1).Id()",
            "}",
            "",
            "function Result<Pair, MemoryError> Build()",
            "{",
            "    let first = Open(1)",
            "    return ok(Pair{first: first, second: try TryOpen()})",
            "}",
        ])
        .messages(),
        vec![
            "error: `Plain` is not a resource, so it has nothing to clean up",
            "error: a `cleanup` method is `function void Name(owned this)`",
            "warning: this `Handle` is not kept, so it is released right away",
            "error: `handle` is given away only on some paths, so it cannot be released when it ends here",
            "error: this resource would be lost: it is only looked at here, and nothing owns it",
            "error: `try` here could leave early after a resource was already given to this value",
        ]
    );
}

#[test]
fn kernels_are_declared_and_started_by_rules() {
    assert_eq!(
        analyze_one(&[
            "kernel(64) function void Copy(GpuThread thread, exclusive GpuArray<float32> target, shared GpuArray<float32> source)",
            "{",
            "    target[thread.index] = source[thread.index]",
            "}",
            "",
            "kernel(32, 64) function int32 TooBig(GpuThread thread, owned GpuArray<float32> numbers)",
            "{",
            "    return 0",
            "}",
            "",
            "kernel(8) function void NoThread(exclusive GpuArray<float32> numbers)",
            "{",
            "}",
            "",
            "function void NotKernel()",
            "{",
            "}",
            "",
            "may_block function Result<void, GpuError> Start()",
            "{",
            "    var numbers = try Gpu.NewArray(16, 1.0)",
            "    try Gpu.Run(Copy, 16, numbers, numbers)",
            "    try Gpu.Run(NotKernel, 16)",
            "    let first = numbers[0]",
            "    return ok()",
            "}",
        ])
        .messages(),
        vec![
            "error: a group of 2048 threads is too large: at most 1024",
            "error: kernel `TooBig` must be a `function void` without type parameters",
            "error: kernel parameter `numbers` can only be `shared` or `exclusive`",
            "error: the first parameter of kernel `NoThread` is `GpuThread thread`",
            "error: `numbers` is passed to `Copy` twice, and the kernel writes into it",
            "error: `Gpu.Run` starts a kernel: its first argument is a function declared `kernel(...)`",
            "error: elements of a `GpuArray` are indexed only inside a kernel or shader",
        ]
    );
}

#[test]
fn shaders_are_declared_by_rules() {
    assert_eq!(
        analyze_one(&[
            "struct Corner",
            "{",
            "    vector3_float32 place",
            "    uint32 layer",
            "}",
            "",
            "struct Painted",
            "{",
            "    vector4_float32 position",
            "    vector3_float32 tint",
            "}",
            "",
            "struct Wide",
            "{",
            "    float64 value",
            "}",
            "",
            "vertex function Painted Place(Corner corner, shared float32 scale)",
            "{",
            "    return Painted{position: vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: scale}, tint: corner.place}",
            "}",
            "",
            "fragment function vector4_float32 Shade(Painted pixel)",
            "{",
            "    return pixel.position",
            "}",
            "",
            "fragment function vector4_float32 Lookup(Painted pixel, shared GpuArray<vector4_float32> colors)",
            "{",
            "    return colors[colors.Count() - 1]",
            "}",
            "",
            "vertex function Corner NoPosition(Wide wide, exclusive GpuArray<float32> numbers)",
            "{",
            "    return Corner{place: vector3_float32{x: 0.0, y: 0.0, z: 0.0}, layer: 0}",
            "}",
            "",
            "fragment function float32 NotColor(Painted pixel)",
            "{",
            "    return 1.0",
            "}",
        ])
        .messages(),
        vec![
            "error: the first parameter of vertex shader `NoPosition` is a struct of 32-bit numbers and vectors: its inputs",
            "error: vertex shader `NoPosition` returns a struct with `vector4_float32 position` (the place on the screen) and the data for pixels",
            "error: shader parameter `numbers` is a value for the whole drawing: a plain or `shared` value (or a `shared GpuTexture` or `GpuArray`), not a resource",
            "error: fragment shader `NotColor` returns the color: `vector4_float32`",
        ]
    );
}

#[test]
fn gpu_atomic_arrays_follow_rules() {
    assert_eq!(
        analyze_one(&[
            "kernel(64) function void Count(GpuThread thread, shared GpuArrayAtomic<uint32> counts, exclusive GpuArrayAtomic<int32> wrong, GpuArrayAtomic<float32> floats)",
            "{",
            "    counts.AddWrapping(thread.index % 4, 1)",
            "    let direct = counts[0]",
            "}",
            "",
            "may_block function Result<void, GpuError> Start()",
            "{",
            "    let counts = try Gpu.NewArrayAtomic(4, uint32.From(0))",
            "    let floats = try Gpu.NewArrayAtomic(4, 1.5)",
            "    counts.Store(0, 5)",
            "    let five = counts.Load(0)",
            "    return ok()",
            "}",
        ])
        .messages(),
        vec![
            "error: kernel parameter `wrong` is a `GpuArrayAtomic`, so it is `shared`",
            "error: `GpuArrayAtomic` holds `int32` or `uint32`, not `float32`",
            "error: elements of a `GpuArrayAtomic` change only through its atomic operations",
            "error: `GpuArrayAtomic` holds `int32` or `uint32`, not `float32`",
        ]
    );
}

#[test]
fn group_sharing_is_reached_by_the_whole_group() {
    assert_eq!(
        analyze_one(&[
            "kernel(64) function void Good(GpuThread thread, shared GpuArray<float32> values, exclusive GpuArray<float32> sums, uint32 rounds)",
            "{",
            "    if (thread.index >= values.Count())",
            "    {",
            "        return",
            "    }",
            "    let all = thread.ShareWithGroup(values[thread.index])",
            "    mutable float32 total = all[0]",
            "    for (let round in 0..rounds)",
            "    {",
            "        let again = thread.ShareWithGroup(total)",
            "        total = again[(thread.localIndex + 1) % again.Count()]",
            "    }",
            "    while (all[0] > 100.0 && rounds > 5)",
            "    {",
            "        let more = thread.ShareWithGroup(1.0)",
            "    }",
            "    sums[thread.index] = total",
            "}",
            "",
            "kernel(64) function void Bad(GpuThread thread, exclusive GpuArray<float32> sums)",
            "{",
            "    if (thread.index > 3)",
            "    {",
            "        let ones = thread.ShareWithGroup(1.0)",
            "    }",
            "    for (let i in 0..thread.index)",
            "    {",
            "        let other = thread.ShareWithGroup(2.0)",
            "        if (i == 2)",
            "        {",
            "            break",
            "        }",
            "    }",
            "    sums[thread.index] = thread.ShareWithGroup(4.0)[0]",
            "    loop",
            "    {",
            "        let inside = thread.ShareWithGroup(3.0)",
            "    }",
            "}",
            "",
            "function float32 Helper(GpuThread thread)",
            "{",
            "    let values = thread.ShareWithGroup(1.0)",
            "    return values[0]",
            "}",
        ])
        .messages(),
        vec![
            "error: the condition of this `if` must be the same for the whole group: there is `ShareWithGroup` inside",
            "error: the condition of this `for` must be the same for the whole group: there is `ShareWithGroup` inside",
            "error: a loop with `ShareWithGroup` inside ends by its condition",
            "error: `ShareWithGroup` makes the whole group wait, so every thread of the group must reach it",
            "error: `ShareWithGroup` makes the whole group wait, so every thread of the group must reach it",
            "error: only a kernel shares values with its group of threads",
        ]
    );
}

#[test]
fn operators_belong_to_math_types() {
    assert_eq!(
        analyze_one(&[
            "struct Complex",
            "{",
            "    float32 real",
            "    float32 imaginary",
            "}",
            "",
            "extend Complex",
            "{",
            "    operator(*) function Complex Multiply(this, Complex other)",
            "    {",
            "        return Complex{real: this.real * other.real - this.imaginary * other.imaginary, imaginary: this.real * other.imaginary + this.imaginary * other.real}",
            "    }",
            "",
            "    operator(*) function Complex Scaled(this, float32 factor)",
            "    {",
            "        return Complex{real: this.real * factor, imaginary: this.imaginary * factor}",
            "    }",
            "",
            "    operator(*) function Complex Again(this, float32 factor)",
            "    {",
            "        return this",
            "    }",
            "",
            "    operator(-) function Complex Negate(this)",
            "    {",
            "        return Complex{real: -this.real, imaginary: -this.imaginary}",
            "    }",
            "",
            "    operator(+) function Complex Wrong(this)",
            "    {",
            "        return this",
            "    }",
            "}",
            "",
            "struct Named",
            "{",
            "    boolean flag",
            "}",
            "",
            "extend Named",
            "{",
            "    operator(+) function Named Add(this, Named other)",
            "    {",
            "        return this",
            "    }",
            "}",
            "",
            "operator(+) function int32 Loose(int32 value)",
            "{",
            "    return value",
            "}",
            "",
            "function float32 Use(Complex a, Complex b)",
            "{",
            "    let c = a * b * 2.0 + -a",
            "    let d = a * 3",
            "    return c.real",
            "}",
        ])
        .messages(),
        vec![
            "error: `Complex` already has `operator(*)` for this kind of value",
            "error: `operator(+)` is a method `(this, other)` that returns the result",
            "error: `Named` is not a math type, so it has no operators",
            "error: only a method of a math type can be an operator",
            "error: `+` cannot be applied to `Complex`",
            "error: `Complex` has no `operator(*)` that takes `int32`",
        ]
    );
}

#[test]
fn textures_are_created_lent_and_shaded_by_rules() {
    assert_eq!(
        analyze_one(&[
            "struct Painted",
            "{",
            "    vector4_float32 position",
            "    vector2_float32 surface",
            "}",
            "",
            "kernel(8, 8) function void Copy(GpuThread thread, exclusive GpuTexture target, shared GpuTexture source)",
            "{",
            "    target.Write(thread.x, thread.y, source.Read(thread.x, thread.y))",
            "}",
            "",
            "kernel(8) function void Keep(GpuThread thread, owned GpuTexture image)",
            "{",
            "}",
            "",
            "fragment function vector4_float32 Shade(Painted pixel, shared GpuTexture albedo)",
            "{",
            "    return albedo.Sample(pixel.surface)",
            "}",
            "",
            "fragment function vector4_float32 Paint(Painted pixel, exclusive GpuTexture canvas)",
            "{",
            "    return pixel.position",
            "}",
            "",
            "may_block function Result<uint32, GpuError> Start()",
            "{",
            "    var image = try Gpu.NewTexture(16, 8, vector4_float32{x: 1.0, y: 0.0, z: 0.0, w: 1.0})",
            "    try Gpu.Run(Copy, 16, 8, image, image)",
            "    image.Write(1, 2, image.Sample(vector2_float32{x: 0.5, y: 0.5}))",
            "    let red = image.Read(1, 2).x",
            "    let wrong = image.Read(1.0, 2)",
            "    return ok(image.Width() * image.Height())",
            "}",
        ])
        .messages(),
        vec![
            "error: kernel parameter `image` can only be `shared` or `exclusive`",
            "error: shader parameter `canvas` is a value for the whole drawing: a plain or `shared` value (or a `shared GpuTexture` or `GpuArray`), not a resource",
            "error: `image` is passed to `Copy` twice, and the kernel writes into it",
            "error: expected `uint32`, found `float32`",
        ]
    );
}

#[test]
fn drawing_names_two_matching_shaders() {
    assert_eq!(
        analyze_one(&[
            "struct Corner",
            "{",
            "    vector4_float32 place",
            "}",
            "",
            "struct Painted",
            "{",
            "    vector4_float32 position",
            "    vector2_float32 surface",
            "}",
            "",
            "struct Other",
            "{",
            "    vector4_float32 position",
            "}",
            "",
            "vertex function Painted Place(Corner corner, float32 scale)",
            "{",
            "    return Painted{position: corner.place, surface: vector2_float32{x: scale, y: 0.0}}",
            "}",
            "",
            "fragment function vector4_float32 Shade(Painted pixel, shared GpuTexture albedo)",
            "{",
            "    return albedo.Sample(pixel.surface)",
            "}",
            "",
            "fragment function vector4_float32 Plain(Other pixel)",
            "{",
            "    return pixel.position",
            "}",
            "",
            "may_block function Result<void, GpuError> Frame()",
            "{",
            "    let black = vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 1.0}",
            "    var frame = try Gpu.NewTexture(64, 64, black)",
            "    let picture = try Gpu.NewTexture(16, 16, black)",
            "    let corners = try Gpu.NewArray(3, Corner{place: black})",
            "    try Gpu.Draw(Place, Shade, corners, frame, 2.0, picture)",
            "    try Gpu.Draw(Shade, Place, corners, frame)",
            "    try Gpu.Draw(Place, Plain, corners, frame, 2.0)",
            "    try Gpu.Draw(Place, Shade, corners, frame, 2.0, frame)",
            "    try Gpu.Draw(Place, Shade, corners, frame, true, picture)",
            "    var depth = try Gpu.NewDepthBuffer(64, 64)",
            "    depth.Clear()",
            "    try Gpu.DrawWithDepth(Place, Shade, corners, frame, depth, 2.0, picture)",
            "    try Gpu.DrawWithDepth(Place, Shade, corners, frame, picture, 2.0, picture)",
            "    let near = depth.Read(1, 2) < 1.0",
            "    return ok()",
            "}",
        ])
        .messages(),
        vec![
            "error: `Gpu.Draw` draws with two shaders: first a `vertex function`, then a `fragment function`",
            "error: `Plain` takes `Other`, but `Place` returns `Painted`",
            "error: `frame` is passed to `Gpu.Draw` twice, and the drawing writes into it",
            "error: expected `float32`, found `boolean`",
            "error: expected `GpuDepthBuffer`, found `GpuTexture`",
            "error: `Gpu.DrawWithDepth(Place, Shade)` may change `depth` (it is `exclusive`), but `picture` is declared with `let`",
        ]
    );
}

#[test]
fn several_values_are_matched_together() {
    let analysis = analyze_one(&[
        KEYS,
        "function int32 Test(Key key, boolean flag, Option<int32> maybe)",
        "{",
        "    let complete = match (key, flag, maybe)",
        "    {",
        "        (Jump, true, Some(count)) => count",
        "        (Jump, _, _) => 1",
        "        (Fire, false, None) => 2",
        "        (Other(code), _, _) => int32.FromWrapping(code)",
        "        (_, _, _) => 3",
        "    }",
        "    let missing = match (key, flag)",
        "    {",
        "        (Jump, _) => 1",
        "        (Fire, true) => 2",
        "        (Other(_), _) => 3",
        "    }",
        "    let counted = match (key, flag)",
        "    {",
        "        (Jump, true, _) => 1",
        "        Jump => 2",
        "        _ => 3",
        "    }",
        "    let nested = match (maybe)",
        "    {",
        "        Some((value, other)) => 1",
        "        _ => 2",
        "    }",
        "    let late = match (flag, flag)",
        "    {",
        "        (true, _) => 1",
        "        (false, _) => 2",
        "        _ => 3",
        "    }",
        "    return complete + missing + counted + nested + late",
        "}",
    ]);
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: `match` does not handle every combination of its values, for example \
             `(Fire, false)` (help: add the missing combinations, or `_ => ...` for all the rest)",
            "error: `match` takes 2 values, but the pattern has 3",
            "error: `match` takes 2 values: write a pattern for each in parentheses \
             (help: for example `(Ok(level), _) => ...`, or `_ => ...` for everything)",
            "error: a set of patterns `(..., ...)` stands only for a whole arm of a `match` \
             with several values (help: `match (first, second)` takes such arms)",
            "warning: this arm is never reached \
             (help: every combination is already handled above)",
        ]
    );
}

#[test]
fn resources_are_matched_on_their_own() {
    let analysis = analyze_one(&[
        "resource struct File",
        "{",
        "    int32 number",
        "}",
        "",
        "extend File",
        "{",
        "    function void Close(owned this)",
        "    {",
        "    }",
        "}",
        "",
        "function int32 Test(owned File file, boolean flag)",
        "{",
        "    let result = match (file, flag)",
        "    {",
        "        _ => 1",
        "    }",
        "    file.Close()",
        "    return result",
        "}",
    ]);
    assert_eq!(
        analysis.messages_with_help(),
        vec![
            "error: a `match` with several values cannot take a resource \
             (help: match the resource on its own: `match (resource) { ... }`)",
        ]
    );
}

#[test]
fn a_counter_used_as_an_index_counts_in_index() {
    let analysis = analyze_statements(
        "Array<int64> values",
        &[
            "mutable int64 total = 0",
            "for (let place in 0..3)",
            "{",
            "    total = total + values[place]",
            "}",
            "for (let start in 1..2)",
            "{",
            "    let part = values[start..3]",
            "}",
            "mutable int32 sum = 0",
            "for (let step in 0..4)",
            "{",
            "    sum = sum + step",
            "}",
            "for (let row in 0..2)",
            "{",
            "    for (let column in 0..2)",
            "    {",
            "        let offset = row * 2 + column",
            "        let place = offset * 2",
            "        total = total + values[place]",
            "    }",
            "}",
            "let first = 0",
            "for (let other in first..4)",
            "{",
            "    sum = sum + other",
            "}",
        ],
    );
    analysis.assert_clean();
    analysis.assert_type("place", "index");
    analysis.assert_type("start", "index");
    // Через переменные, вычисленные из счётчиков.
    analysis.assert_type("row", "index");
    analysis.assert_type("column", "index");
    // Счётчик не номер массива — тип чисел по умолчанию.
    analysis.assert_type("step", "int32");
    // Граница с типом задаёт тип сама.
    analysis.assert_type("other", "int32");
}

#[test]
fn copies_are_drawn_by_their_own_call() {
    assert_eq!(
        analyze_one(&[
            "struct Corner",
            "{",
            "    vector4_float32 place",
            "}",
            "",
            "struct Unit",
            "{",
            "    vector2_float32 offset",
            "}",
            "",
            "struct Painted",
            "{",
            "    vector4_float32 position",
            "}",
            "",
            "vertex(instance: unit) function Painted Stamp(Corner corner, Unit unit, float32 size)",
            "{",
            "    return Painted{position: corner.place.Scaled(size)}",
            "}",
            "",
            "vertex function Painted Place(Corner corner)",
            "{",
            "    return Painted{position: corner.place}",
            "}",
            "",
            "vertex(instance: size) function Painted Wrong(Corner corner, Unit unit, float32 size)",
            "{",
            "    return Painted{position: corner.place}",
            "}",
            "",
            "fragment function vector4_float32 Fill(Painted pixel)",
            "{",
            "    return pixel.position",
            "}",
            "",
            "may_block function Result<void, GpuError> Start()",
            "{",
            "    var frame = try Gpu.NewTexture(4, 4, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 1.0})",
            "    var depth = try Gpu.NewDepthBuffer(4, 4)",
            "    var corners = try Gpu.NewArray(3, Corner{place: vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 1.0}})",
            "    var units = try Gpu.NewArray(2, Unit{offset: vector2_float32{x: 0.0, y: 0.0}})",
            "    try Gpu.DrawInstances(Stamp, Fill, corners, units, frame, 2.0)",
            "    try Gpu.DrawInstancesWithDepth(Stamp, Fill, corners, units, frame, depth, 2.0)",
            "    try Gpu.Draw(Stamp, Fill, corners, frame, 2.0)",
            "    try Gpu.DrawInstances(Place, Fill, corners, units, frame)",
            "    try Gpu.DrawInstances(Stamp, Fill, corners, corners, frame, 2.0)",
            "    return ok()",
            "}",
        ])
        .messages(),
        vec![
            "error: `instance: size` names the second parameter of vertex shader `Wrong`: a struct of 32-bit numbers and vectors, the data of one copy",
            "error: `Stamp` takes the data of a copy, so it draws with `Gpu.DrawInstances`",
            "error: `Gpu.DrawInstances` needs a vertex shader with the data of a copy: `Place` has none",
            "error: expected `GpuArray<Unit>`, found `GpuArray<Corner>`",
        ]
    );
}

#[test]
fn columns_store_the_fields_of_a_struct() {
    assert_eq!(
        analyze_one(&[
            "struct Body",
            "{",
            "    vector3_float32 position",
            "    float32 mass",
            "}",
            "",
            "struct Counted",
            "{",
            "    uint32 count",
            "}",
            "",
            "function Result<float32, MemoryError> Use(shared Region frame, exclusive Columns<Body> bodies, Columns<int32> numbers)",
            "{",
            "    let more = try frame.NewColumns(4, Body{position: vector3_float32{x: 0.0, y: 0.0, z: 0.0}, mass: 1.0})",
            "    let counted = try frame.NewColumns(4, Counted{count: 1})",
            "    let positions = bodies.position",
            "    let total = bodies.count + more.count + positions.count",
            "    bodies[0].mass = 2.0",
            "    bodies[1] = more[0]",
            "    let body = bodies[2]",
            "    for (let one in bodies)",
            "    {",
            "    }",
            "    let part = bodies[0..2]",
            "    let unknown = bodies.speed",
            "    return ok(body.mass + bodies.mass[3] + float32.FromNearest(total))",
            "}",
        ])
        .messages(),
        vec![
            "error: `Columns` stores the fields of a struct, and `int32` is not a struct",
            "error: `Counted` has a field `count`, but `particles.count` of `Columns` is the number of elements",
            "error: a loop over `Columns` goes by number: each element is spread over its columns",
            "error: `Columns` has no slices",
            "error: `Columns<Body>` has no field `speed`",
        ]
    );
}

#[test]
fn arrays_of_resources_lend_and_take_their_elements() {
    assert_eq!(
        analyze_one(&[
            "resource struct Handle",
            "{",
            "    int32 id",
            "}",
            "",
            "extend Handle",
            "{",
            "    cleanup function void Close(owned this)",
            "    {",
            "    }",
            "}",
            "",
            "function int32 Good(Region frame)",
            "{",
            "    match (frame.NewArray<Option<Handle>>(4, Option.None))",
            "    {",
            "        Ok(created) =>",
            "        {",
            "            var slots = created",
            "            slots[0] = Option.Some(Handle{id: 1})",
            "            slots[1] = Option.None",
            "            let taken = slots.Take(0)",
            "            match (slots[1])",
            "            {",
            "                Some(handle) => return handle.id",
            "                None => return 0",
            "            }",
            "        }",
            "        Error(_) => return -1",
            "    }",
            "}",
            "",
            "function void Bad(Region frame, exclusive Array<Option<Handle>> slots)",
            "{",
            "    let copy = slots[0]",
            "    let part = slots[0..2]",
            "    for (let slot in slots)",
            "    {",
            "    }",
            "    let filled = frame.NewArray(2, Option.Some(Handle{id: 1}))",
            "    match (frame.NewArray(2, 5))",
            "    {",
            "        Ok(numbers) =>",
            "        {",
            "            var plain = numbers",
            "            let _ = plain.Take(0)",
            "        }",
            "        Error(_) => {}",
            "    }",
            "}",
            "",
            "realtime function void Drop(owned Array<Option<Handle>> slots)",
            "{",
            "}",
        ])
        .messages()
        .into_iter()
        .filter(|message| message.starts_with("error"))
        .collect::<Vec<_>>(),
        vec![
            "error: a resource cannot be taken out of an array element",
            "error: an array of resources has no slices: its elements would get a second owner",
            "error: a loop over an array of resources would copy each one",
            "error: an array of `Option<Handle>` starts empty: a resource cannot be copied into every element",
            "error: this resource would be lost: it is only looked at here, and nothing owns it",
            "error: `Take` needs an array of `Option`, but the elements are `int32`",
        ]
    );
}

#[test]
fn numbers_are_read_only_from_bytes() {
    assert_eq!(
        analyze_one(&[
            "function uint32 Good(Array<uint8> bytes, exclusive Array<uint8> output)",
            "{",
            "    output.WriteBigEndian16(0, 7)",
            "    return bytes.ReadLittleEndian32(4) + uint32.From(bytes.ReadBigEndian16(0))",
            "}",
            "",
            "function uint64 Bad(Array<int32> numbers, Array<uint8> bytes)",
            "{",
            "    bytes.WriteLittleEndian64(0, 1)",
            "    return numbers.ReadLittleEndian64(0)",
            "}",
        ])
        .messages()
        .into_iter()
        .filter(|message| message.starts_with("error"))
        .collect::<Vec<_>>(),
        vec![
            "error: `WriteLittleEndian64` changes its value, but `bytes` is a `shared` parameter",
            "error: `ReadLittleEndian64` reads bytes, but the elements are `int32`",
        ]
    );
}

#[test]
fn guards_and_alternatives_in_match() {
    assert_eq!(
        analyze_one(&[
            "enum Shape",
            "{",
            "    Circle(float32 radius)",
            "    Point",
            "    Line(float32 length)",
            "}",
            "",
            "function int32 Good(Option<int32> value, Shape shape)",
            "{",
            "    let size = match (shape)",
            "    {",
            "        Circle(_) | Line(_) => 1",
            "        Point => 0",
            "    }",
            "    return match (value)",
            "    {",
            "        Some(x) if x > size => 2",
            "        Some(_) => 1",
            "        None => 0",
            "    }",
            "}",
            "",
            "function int32 OnlyGuarded(Option<int32> value)",
            "{",
            "    return match (value)",
            "    {",
            "        Some(x) if x > 10 => 2",
            "        None => 0",
            "    }",
            "}",
            "",
            "function int32 NotBoolean(Option<int32> value)",
            "{",
            "    return match (value)",
            "    {",
            "        Some(x) if x => 1",
            "        _ => 0",
            "    }",
            "}",
        ])
        .messages()
        .into_iter()
        .filter(|message| message.starts_with("error"))
        .collect::<Vec<_>>(),
        vec![
            "error: `match` does not handle `Some`",
            "error: expected `boolean`, found `int32`",
        ]
    );
}

#[test]
fn a_region_lent_to_an_inner_region_is_not_used() {
    assert_eq!(
        analyze_one(&[
            "function uint64 UsesParent(shared Region frame)",
            "{",
            "    region scratch capacity 1024 in frame",
            "    {",
            "        uint64 zero = 0",
            "        match (frame.NewArray(4, zero))",
            "        {",
            "            Ok(values) => return values[0]",
            "            Error(_) => return 0",
            "        }",
            "    }",
            "}",
            "",
            "function uint64 AfterTheBlock(shared Region frame)",
            "{",
            "    region scratch capacity 1024 in frame",
            "    {",
            "    }",
            "    uint64 zero = 0",
            "    return match (frame.NewArray(4, zero))",
            "    {",
            "        Ok(values) => values[0]",
            "        Error(_) => 0",
            "    }",
            "}",
        ])
        .messages()
        .into_iter()
        .filter(|message| message.starts_with("error"))
        .collect::<Vec<_>>(),
        vec!["error: `frame` is lent to the region `scratch` until the end of its block"]
    );
}

#[test]
fn split_arguments_divide_arrays_between_task_pieces() {
    assert_eq!(
        analyze_one(&[
            "task void Move(exclusive Array<float32> values, shared Array<float32> settings)",
            "{",
            "}",
            "",
            "task void Fill(exclusive Array<float32> values, exclusive Array<float32> total)",
            "{",
            "}",
            "",
            "task void Count(shared Array<float32> values, shared Region frame)",
            "{",
            "}",
            "",
            "task void Scale(exclusive Array<float32> values, float32 factor)",
            "{",
            "}",
            "",
            "function void Use(",
            "    exclusive Array<float32> values,",
            "    exclusive Array<float32> other,",
            "    shared Array<float32> settings,",
            "    shared Region frame,",
            "    float32 factor",
            ")",
            "{",
            "    parallel",
            "    {",
            "        Move(split values, settings)",
            "    }",
            "    parallel",
            "    {",
            "        Fill(split values, other)",
            "    }",
            "    parallel",
            "    {",
            "        Count(split settings, frame)",
            "    }",
            "    parallel",
            "    {",
            "        Scale(split values, split factor)",
            "    }",
            "    Move(split values, settings)",
            "}",
        ])
        .messages()
        .into_iter()
        .filter(|message| message.starts_with("error"))
        .collect::<Vec<_>>(),
        vec![
            "error: every piece of `Fill` would change this at the same time: it is `exclusive` but not split",
            "error: every piece of `Count` would allocate in this region at the same time",
            "error: only an `Array` or `Columns` can be split, not `float32`",
            "error: `split` divides an array between the pieces of a task in `parallel`",
        ]
    );
}

#[test]
fn conditional_expression_checks_condition_and_branch_types() {
    let analysis = analyze(&[(
        "main.flick",
        "module game\n\nfunction int32 F(int32 notAFlag)\n{\n    return notAFlag ? 1 : 2\n}\n\nfunction int32 G(boolean flag)\n{\n    return flag ? 1 : true\n}\n",
    )]);
    let messages = analysis.messages();
    assert_eq!(messages.len(), 2, "{:#?}", analysis.diagnostics);
    assert!(
        messages.iter().any(|message| message.contains("boolean")),
        "условие не boolean: {messages:#?}"
    );
    assert!(
        messages.iter().any(|message| message.contains("int32")),
        "ветви разных типов: {messages:#?}"
    );
}

#[test]
fn compound_assignment_checks_operation_and_place() {
    let analysis = analyze(&[(
        "main.flick",
        "module game\n\nfunction void F()\n{\n    let fixed = 1\n    fixed += 2\n    var number = 1\n    number += int64.From(2)\n    var flag = true\n    flag += 1\n}\n",
    )]);
    let messages = analysis.messages();
    assert_eq!(messages.len(), 3, "{:#?}", analysis.diagnostics);
    assert!(
        messages.iter().any(|message| message.contains("fixed")),
        "неизменяемое место: {messages:#?}"
    );
    assert!(
        messages.iter().any(|message| message.contains("int64")),
        "тип правой части: {messages:#?}"
    );
    assert!(
        messages.iter().any(|message| message.contains("`+`")),
        "операция над boolean: {messages:#?}"
    );
}
