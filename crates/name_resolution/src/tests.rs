use source_files::SourceFile;

use crate::{ProgramFile, render_resolutions, resolve_names};

// ----- Вспомогательные функции -----

/// Результат анализа нескольких файлов в удобном для проверки виде.
struct Analysis {
    /// `main.flick:3:5 error: unknown name `x``, а при наличии подсказки — ` (help: ...)`.
    diagnostics: Vec<String>,
    /// Вывод `render_resolutions`.
    names: String,
}

impl Analysis {
    /// Сообщения без места и без подсказки: `error: unknown name `x``.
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

    fn assert_names_contain(&self, expected: &str) {
        assert!(
            self.names.lines().any(|line| line.contains(expected)),
            "no line contains `{expected}`:\n{}",
            self.names
        );
    }

    fn assert_clean(&self) {
        assert!(self.diagnostics.is_empty(), "{:#?}", self.diagnostics);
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
    let mut diagnostics = Vec::new();
    for (source_file, file_diagnostics) in source_files.iter().zip(&program.diagnostics) {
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
            diagnostics.push(format!(
                "{}:{}:{} {severity}: {}{help}",
                source_file.name(),
                position.line,
                position.column,
                diagnostic.message
            ));
        }
    }
    Analysis {
        diagnostics,
        names: render_resolutions(&program, &program_files),
    }
}

fn lines(items: &[&str]) -> String {
    items.join("\n") + "\n"
}

/// Один файл `main.flick` модуля `game`. Код начинается с третьей строки файла.
fn analyze_one(body: &[&str]) -> Analysis {
    let text = format!("module game\n\n{}", lines(body));
    analyze(&[("main.flick", &text)])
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
fn example_program_has_no_diagnostics() {
    let analysis = analyze(&EXAMPLE_PROGRAM);
    analysis.assert_clean();
    analysis.assert_names_contain(
        "game/simulation.flick:3:20 Vector3 -> refers to struct engine.math.Vector3 declared at engine/math.flick:4:15",
    );
    analysis.assert_names_contain("Some -> refers to enum variant Option.Some");
    analysis.assert_names_contain("KeyPressed -> variant of the matched value");
}

// ----- Порядок и области видимости -----

#[test]
fn declarations_may_come_after_their_use() {
    let analysis = analyze_one(&[
        "function Counter Start()",
        "{",
        "    return Make()",
        "}",
        "function Counter Make()",
        "{",
        "    return Counter{0}",
        "}",
        "struct Counter",
        "{",
        "    int32 value",
        "}",
    ]);
    analysis.assert_clean();
    analysis.assert_names_contain("main.flick:7:18 Make -> declares function game.Make");
    analysis.assert_names_contain(
        "main.flick:3:10 Counter -> refers to struct game.Counter declared at main.flick:11:8",
    );
}

#[test]
fn a_name_refers_to_its_declaration() {
    let analysis = analyze_one(&[
        "function int32 Double(int32 value)",
        "{",
        "    let result = value + value",
        "    return result",
        "}",
    ]);
    analysis.assert_clean();
    analysis.assert_names_contain("main.flick:5:9 result -> declares variable result");
    analysis.assert_names_contain(
        "main.flick:6:12 result -> refers to variable result declared at main.flick:5:9",
    );
    analysis.assert_names_contain("main.flick:3:23 int32 -> refers to built-in type int32");
}

#[test]
fn a_variable_is_visible_only_after_its_declaration() {
    assert_eq!(
        analyze_one(&[
            "function int32 F()",
            "{",
            "    let first = second",
            "    let second = 1",
            "    let count = count + 1",
            "    return first + count",
            "}",
        ])
        .messages(),
        vec![
            "error: unknown name `second`",
            "warning: variable `second` is never used",
            "error: unknown name `count`",
        ]
    );
}

#[test]
fn a_variable_is_visible_only_inside_its_block() {
    assert_eq!(
        analyze_one(&[
            "function int32 F(boolean ready)",
            "{",
            "    if (ready)",
            "    {",
            "        let inner = 1",
            "        return inner",
            "    }",
            "    return inner",
            "}",
        ])
        .messages(),
        vec!["error: unknown name `inner`"]
    );
}

#[test]
fn one_local_name_cannot_hide_another() {
    assert_eq!(
        analyze_one(&[
            "function int32 F(int32 count, Array<int32> values)",
            "{",
            "    for (let value in values)",
            "    {",
            "        let count = value",
            "        return count",
            "    }",
            "    return count",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: `count` is already declared (help: the first declaration is at main.flick:3:24; \
             Flick does not let one name hide another, so choose a different name)"
        ]
    );
}

#[test]
fn sibling_blocks_may_reuse_a_name() {
    analyze_one(&[
        "function int32 F(boolean ready)",
        "{",
        "    if (ready)",
        "    {",
        "        let result = 1",
        "        return result",
        "    }",
        "    else",
        "    {",
        "        let result = 2",
        "        return result",
        "    }",
        "}",
    ])
    .assert_clean();
}

#[test]
fn a_local_name_cannot_repeat_a_module_name() {
    assert_eq!(
        analyze_one(&[
            "function int32 F()",
            "{",
            "    let game = 1",
            "    return game",
            "}"
        ])
        .messages(),
        vec!["error: `game` is already the name of a module"]
    );
}

/// Имя модуля программы не мешает локальным именам стандартной библиотеки: она о модулях
/// программы не знает (программа `module speed` и параметр `speed` в библиотеке).
#[test]
fn program_module_names_do_not_constrain_the_standard_library() {
    analyze(&[
        (
            "<standard>/audio/voice.flick",
            "module standard.audio\n\npublic function float32 Faster(float32 speed)\n{\n    return speed * 2.0\n}\n",
        ),
        (
            "speed.flick",
            "module speed\n\nfunction float32 Go()\n{\n    return standard.audio.Faster(1.0)\n}\n",
        ),
    ])
    .assert_clean();
    // В самой программе правило остаётся.
    assert_eq!(
        analyze(&[(
            "speed.flick",
            "module speed\n\nfunction float32 Go(float32 speed)\n{\n    return speed\n}\n",
        )])
        .messages(),
        vec!["error: `speed` is already the name of a module"]
    );
}

// ----- Неизвестные имена и подсказки -----

#[test]
fn unknown_names_get_a_suggestion_when_one_is_close() {
    assert_eq!(
        analyze_one(&[
            "function void RegisterKey()",
            "{",
            "}",
            "function void F(Projectle projectile)",
            "{",
            "    RegisterKye()",
            "    Unrelated()",
            "    Use(projectile)",
            "}",
            "function void Use(Projectile value)",
            "{",
            "    Use(value)",
            "}",
            "struct Projectile",
            "{",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: unknown type `Projectle` (help: did you mean `Projectile`?)",
            "error: unknown name `RegisterKye` (help: did you mean `RegisterKey`?)",
            "error: unknown name `Unrelated`",
        ]
    );
}

#[test]
fn a_variant_must_be_written_with_its_enum_outside_of_patterns() {
    assert_eq!(
        analyze_one(&[
            "enum InputEvent",
            "{",
            "    MouseMoved(int32 deltaX, int32 deltaY)",
            "    WindowLostFocus",
            "}",
            "function void F()",
            "{",
            "    let first = MouseMoved(1, 2)",
            "    let second = InputEvent.MouseMoved(1, 2)",
            "    let third = InputEvent.Jump",
            "    Use(first, second, third)",
            "}",
            "function void Use(InputEvent a, InputEvent b, InputEvent c)",
            "{",
            "    Use(a, b, c)",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: unknown name `MouseMoved` (help: `MouseMoved` is a variant of `InputEvent`; \
             outside of `match` patterns write `InputEvent.MouseMoved`)",
            "error: enum `InputEvent` has no variant `Jump`",
        ]
    );
}

// ----- Стиль имён -----

#[test]
fn naming_rules_are_errors_with_a_suggested_name() {
    assert_eq!(
        analyze_one(&[
            "struct projectile",
            "{",
            "    float32 remaining_lifetime",
            "}",
            "enum Event",
            "{",
            "    window_lost_focus",
            "}",
            "constant int32 MAX_SPEED = 10",
            "function void advanceProjectiles<item>(int32 ElapsedTime)",
            "{",
            "    let Count = ElapsedTime",
            "    Use(Count)",
            "}",
            "function void Use(int32 value)",
            "{",
            "    Use(value)",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: type name `projectile` must be in PascalCase (help: rename it to `Projectile`)",
            "error: field name `remaining_lifetime` must be in camelCase (help: rename it to `remainingLifetime`)",
            "error: variant name `window_lost_focus` must be in PascalCase (help: rename it to `WindowLostFocus`)",
            "error: constant name `MAX_SPEED` must be in PascalCase (help: rename it to `MaxSpeed`)",
            "error: function name `advanceProjectiles` must be in PascalCase (help: rename it to `AdvanceProjectiles`)",
            "error: type parameter name `item` must be in PascalCase (help: rename it to `Item`)",
            "error: parameter name `ElapsedTime` must be in camelCase (help: rename it to `elapsedTime`)",
            "error: variable name `Count` must be in camelCase (help: rename it to `count`)",
        ]
    );
}

#[test]
fn module_names_are_lowercase() {
    assert_eq!(
        analyze(&[("main.flick", "module Game.Input\n")]).messages(),
        vec![
            "error: module name `Game` must be in lowercase",
            "error: module name `Input` must be in lowercase",
        ]
    );
}

// ----- Повторные объявления -----

#[test]
fn a_module_may_span_several_files_but_names_stay_unique() {
    let first = lines(&[
        "module game",
        "struct Player",
        "{",
        "}",
        "function void Tick()",
        "{",
        "    Helper()",
        "}",
    ]);
    let second = lines(&[
        "module game",
        "function void Helper()",
        "{",
        "}",
        "struct Player",
        "{",
        "}",
    ]);
    assert_eq!(
        analyze(&[("first.flick", &first), ("second.flick", &second)]).diagnostics,
        vec![
            "second.flick:5:8 error: `Player` is declared twice in module `game` \
             (help: the first declaration is at first.flick:2:8)"
        ]
    );
}

#[test]
fn members_of_one_declaration_must_be_unique() {
    assert_eq!(
        analyze_one(&[
            "struct Point",
            "{",
            "    int32 x",
            "    int32 x",
            "}",
            "enum Shape",
            "{",
            "    Circle",
            "    Circle",
            "    Pair(int32 first, int32 first)",
            "}",
            "registers Device",
            "{",
            "    uint32 status at 0x00",
            "    {",
            "        bit ready at 0",
            "        bit ready at 1",
            "    }",
            "    uint32 status at 0x04",
            "}",
            "function void F<T, T>(int32 a, int32 a)",
            "{",
            "    Use(a)",
            "}",
            "function void Use(int32 value)",
            "{",
            "    Use(value)",
            "}",
        ])
        .messages(),
        vec![
            "error: field `x` is declared twice in `Point`",
            "error: variant `Circle` is declared twice in `Shape`",
            "error: field `first` is declared twice in `Pair`",
            "error: bit field `ready` is declared twice in `status`",
            "error: register `status` is declared twice in `Device`",
            "error: type parameter `T` is declared twice",
            "error: `a` is already declared",
        ]
    );
}

// ----- Шаблоны match -----

#[test]
fn pattern_names_bind_variables_or_refer_to_variants() {
    let analysis = analyze_one(&[
        "enum Shape",
        "{",
        "    Circle(float32 radius)",
        "    Empty",
        "}",
        "function float32 Size(Shape shape)",
        "{",
        "    return match (shape)",
        "    {",
        "        Circle(radius) => radius",
        "        Shape.Empty => 0.0",
        "        other => Size(other)",
        "    }",
        "}",
    ]);
    analysis.assert_clean();
    analysis.assert_names_contain("main.flick:12:9 Circle -> variant of the matched value");
    analysis.assert_names_contain("main.flick:12:16 radius -> declares pattern variable radius");
    analysis.assert_names_contain(
        "main.flick:12:27 radius -> refers to pattern variable radius declared at main.flick:12:16",
    );
    analysis
        .assert_names_contain("main.flick:13:15 Empty -> refers to enum variant game.Shape.Empty");
    analysis.assert_names_contain("main.flick:14:9 other -> declares pattern variable other");
}

#[test]
fn pattern_variables_live_only_in_their_arm() {
    assert_eq!(
        analyze_one(&[
            "function int32 F(Option<int32> value)",
            "{",
            "    return match (value)",
            "    {",
            "        Some(number) => number",
            "        None => number",
            "    }",
            "}",
            "function int32 G(Option<int32> value)",
            "{",
            "    return match (value)",
            "    {",
            "        Some(unused) => 0",
            "        _ => 1",
            "    }",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: unknown name `number`",
            "warning: pattern variable `unused` is never used (help: write `_` instead to ignore this value)",
        ]
    );
}

#[test]
fn a_pattern_cannot_bind_one_name_twice() {
    assert_eq!(
        analyze_one(&[
            "enum Pair",
            "{",
            "    Both(int32 first, int32 second)",
            "}",
            "function int32 Sum(Pair pair)",
            "{",
            "    return match (pair)",
            "    {",
            "        Both(value, value) => value",
            "    }",
            "}",
        ])
        .messages(),
        vec!["error: `value` is already declared"]
    );
}

// ----- Импорты, модули и закрытость -----

fn geometry() -> String {
    lines(&[
        "module engine.geometry",
        "public struct Vector3",
        "{",
        "}",
        "struct Secret",
        "{",
        "}",
        "public function Vector3 Zero()",
        "{",
        "    return Vector3{}",
        "}",
    ])
}

#[test]
fn imports_and_full_paths_reach_public_declarations_of_other_modules() {
    let main = lines(&[
        "module game",
        "import engine.geometry.Vector3",
        "function Vector3 F()",
        "{",
        "    let zero = engine.geometry.Zero()",
        "    engine.geometry.Vector3 copy = zero",
        "    return copy",
        "}",
    ]);
    let analysis = analyze(&[("geometry.flick", &geometry()), ("main.flick", &main)]);
    analysis.assert_clean();
    analysis.assert_names_contain("main.flick:2:8 engine -> module path engine");
    analysis.assert_names_contain("main.flick:2:15 geometry -> module path engine.geometry");
    analysis.assert_names_contain(
        "main.flick:3:10 Vector3 -> refers to struct engine.geometry.Vector3 declared at geometry.flick:2:15",
    );
    analysis
        .assert_names_contain("main.flick:5:32 Zero -> refers to function engine.geometry.Zero");
}

#[test]
fn import_errors() {
    let main = lines(&[
        "module game",
        "import engine.geometri.Vector3",
        "import engine.geometry",
        "import engine.geometry.Vectr",
        "import engine.geometry.Secret",
        "import engine.geometry.Zero",
        "import engine.geometry.Zero",
        "import game.Player",
        "import Player",
        "struct Player",
        "{",
        "}",
    ]);
    assert_eq!(
        analyze(&[("geometry.flick", &geometry()), ("main.flick", &main)]).messages(),
        vec![
            "error: unknown module `engine.geometri`",
            "error: `engine.geometry` is a module; `import` brings in one declaration of it",
            "error: module `engine.geometry` has no declaration `Vectr`",
            "warning: import `engine.geometry.Secret` is never used",
            "error: `Secret` is not public",
            "warning: import `engine.geometry.Zero` is never used",
            "error: `Zero` is imported twice",
            "warning: unnecessary import: `Player` is declared in this module",
            "error: `import Player` does not name a module",
        ]
    );
}

#[test]
fn an_import_cannot_clash_with_a_declaration_of_the_module() {
    let main = lines(&[
        "module game",
        "import engine.geometry.Vector3",
        "struct Vector3",
        "{",
        "}",
    ]);
    assert_eq!(
        analyze(&[("geometry.flick", &geometry()), ("main.flick", &main)]).messages(),
        vec!["error: `Vector3` is already declared in this module"]
    );
}

#[test]
fn private_declarations_are_visible_only_inside_their_module() {
    let main = lines(&[
        "module game",
        "function void F()",
        "{",
        "    let hidden = engine.geometry.Secret{}",
        "    Use(hidden)",
        "}",
        "function void Use(int32 value)",
        "{",
        "    Use(value)",
        "}",
    ]);
    assert_eq!(
        analyze(&[("geometry.flick", &geometry()), ("main.flick", &main)]).diagnostics,
        vec![
            "main.flick:4:34 error: `Secret` is not public \
             (help: add `public` to its declaration in module `engine.geometry`)"
        ]
    );
}

#[test]
fn errors_in_paths_to_modules() {
    let main = lines(&[
        "module game",
        "function void F()",
        "{",
        "    let first = engine.Vector3",
        "    let second = engine.geometry",
        "    let third = engine.geometry.Nothing",
        "    Use(first, second, third)",
        "}",
        "function void Use(int32 a, int32 b, int32 c)",
        "{",
        "    Use(a, b, c)",
        "}",
    ]);
    assert_eq!(
        analyze(&[("geometry.flick", &geometry()), ("main.flick", &main)]).messages(),
        vec![
            "error: unknown module `engine.Vector3`",
            "error: `engine.geometry` is a module, not a value",
            "error: module `engine.geometry` has no declaration `Nothing`",
        ]
    );
}

#[test]
fn an_import_replaces_a_built_in_library_type() {
    let collections = lines(&[
        "module engine.collections",
        "public struct Array<T>",
        "{",
        "    T first",
        "}",
    ]);
    let main = lines(&[
        "module game",
        "import engine.collections.Array",
        "struct Bag",
        "{",
        "    Array<int32> items",
        "}",
    ]);
    let analysis = analyze(&[("collections.flick", &collections), ("main.flick", &main)]);
    analysis.assert_clean();
    analysis
        .assert_names_contain("main.flick:5:5 Array -> refers to struct engine.collections.Array");
}

// ----- Типы и значения -----

#[test]
fn only_types_can_stand_where_a_type_is_expected() {
    assert_eq!(
        analyze_one(&[
            "enum Shape",
            "{",
            "    Empty",
            "}",
            "function void Make()",
            "{",
            "}",
            "struct Holder",
            "{",
            "    Make first",
            "    Shape.Empty second",
            "    int32.Inner third",
            "}",
        ])
        .messages(),
        vec![
            "error: `Make` is a function, not a type",
            "error: `Shape.Empty` is an enum variant, not a type",
            "error: `int32` has no nested type `Inner`",
        ]
    );
}

#[test]
fn a_type_cannot_be_called_like_a_function() {
    assert_eq!(
        analyze_one(&[
            "struct Point",
            "{",
            "    int32 x",
            "}",
            "function Point F()",
            "{",
            "    return Point(1)",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: `Point` is a type, so it cannot be called \
             (help: values of a type are created with braces: `Point{...}`)"
        ]
    );
}

#[test]
fn members_after_a_dot_are_left_for_type_checking() {
    analyze_one(&[
        "struct State",
        "{",
        "    int32 buttons",
        "}",
        "function int64 F(exclusive State state)",
        "{",
        "    state.buttons = state.anything.Whatever(1)",
        "    return int64.From(state.buttons)",
        "}",
    ])
    .assert_clean();
}

#[test]
fn generic_type_parameters_are_visible_in_their_declaration_only() {
    assert_eq!(
        analyze_one(&[
            "struct Box<T>",
            "{",
            "    T value",
            "}",
            "function T Unbox<T>(Box<T> box)",
            "{",
            "    T value = box.value",
            "    return value",
            "}",
            "function T Broken()",
            "{",
            "}",
        ])
        .messages(),
        vec!["error: unknown type `T`"]
    );
}

// ----- Циклы и неиспользуемые имена -----

#[test]
fn break_and_continue_need_a_loop() {
    assert_eq!(
        analyze_one(&[
            "function void F(Array<int32> values, Option<int32> value)",
            "{",
            "    break",
            "    for (let item in values)",
            "    {",
            "        match (value)",
            "        {",
            "            Some(number) =>",
            "            {",
            "                Use(item + number)",
            "                continue",
            "            }",
            "            _ => Use(0)",
            "        }",
            "        break",
            "    }",
            "    continue",
            "}",
            "function void Use(int32 number)",
            "{",
            "    Use(number)",
            "}",
        ])
        .messages(),
        vec![
            "error: `break` outside of a loop",
            "error: `continue` outside of a loop"
        ]
    );
}

#[test]
fn unused_names_are_warnings() {
    assert_eq!(
        analyze_one(&[
            "function void F(int32 unusedParameter, Array<int32> values)",
            "{",
            "    let unusedVariable = 1",
            "    for (let unusedItem in values)",
            "    {",
            "    }",
            "}",
        ])
        .messages(),
        vec![
            "warning: parameter `unusedParameter` is never used",
            "warning: variable `unusedVariable` is never used",
            "warning: loop variable `unusedItem` is never used",
        ]
    );
}

#[test]
fn hardware_permissions_must_be_known() {
    assert_eq!(
        analyze_one(&[
            "hardware_permissions",
            "{",
            "    dma_memory",
            "    port_io",
            "    dma_memory",
            "    port_ios",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: permission `dma_memory` is declared twice in `hardware_permissions` \
             (help: the first declaration is at main.flick:5:5)",
            "error: unknown hardware permission `port_ios` (help: did you mean `port_io`?)",
        ]
    );
}

// ----- Методы -----

#[test]
fn methods_are_found_through_their_type() {
    let analysis = analyze_one(&[
        "struct Vector3",
        "{",
        "    float32 x",
        "}",
        "extend Vector3",
        "{",
        "    function float32 Length(this)",
        "    {",
        "        return this.x",
        "    }",
        "    function Vector3 Zero()",
        "    {",
        "        return Vector3{x: 0.0}",
        "    }",
        "}",
        "function float32 Use()",
        "{",
        "    let zero = Vector3.Zero()",
        "    let wide = int64.From(1)",
        "    return zero.Length() + wide",
        "}",
    ]);
    analysis.assert_clean();
    analysis.assert_names_contain("main.flick:9:29 this -> declares receiver this");
    analysis.assert_names_contain(
        "main.flick:11:16 this -> refers to receiver this declared at main.flick:9:29",
    );
    analysis.assert_names_contain("main.flick:20:24 Zero -> refers to method game.Vector3.Zero");
    analysis.assert_names_contain("main.flick:21:22 From -> refers to method int64.From");
}

#[test]
fn method_declaration_errors() {
    assert_eq!(
        analyze_one(&[
            "enum Key",
            "{",
            "    Jump",
            "}",
            "function void Helper()",
            "{",
            "}",
            "extend Key",
            "{",
            "    function void Jump()",
            "    {",
            "    }",
            "    function void Press(this)",
            "    {",
            "    }",
            "    function void Press(this)",
            "    {",
            "    }",
            "    function void lowercase()",
            "    {",
            "    }",
            "}",
            "extend Helper",
            "{",
            "}",
            "extend Missing",
            "{",
            "}",
        ])
        .messages(),
        vec![
            "error: `Jump` is already a variant of `Key`",
            "error: method `Press` is declared twice for `Key`",
            "error: method name `lowercase` must be in PascalCase",
            "error: methods can only be added to a struct, an enum or a distinct type; `Helper` is a function",
            "error: there is no type `Missing` in this module",
        ]
    );
}

#[test]
fn methods_are_added_only_in_the_module_of_the_type() {
    let main = lines(&[
        "module game",
        "import engine.geometry.Vector3",
        "extend Vector3",
        "{",
        "}",
    ]);
    assert_eq!(
        analyze(&[("geometry.flick", &geometry()), ("main.flick", &main)]).messages(),
        vec![
            "warning: import `engine.geometry.Vector3` is never used",
            "error: there is no type `Vector3` in this module",
        ]
    );
}

#[test]
fn this_only_exists_in_methods_that_take_it() {
    assert_eq!(
        analyze_one(&[
            "struct Point",
            "{",
            "    int32 x",
            "}",
            "extend Point",
            "{",
            "    function int32 Origin()",
            "    {",
            "        return this.x",
            "    }",
            "}",
            "function int32 Free()",
            "{",
            "    return this.x",
            "}",
        ])
        .messages(),
        vec![
            "error: `this` can only be used in a method that takes `this`",
            "error: `this` can only be used in a method that takes `this`",
        ]
    );
}

#[test]
fn private_methods_are_not_reachable_through_the_type_from_other_modules() {
    let shapes = lines(&[
        "module engine.shapes",
        "public struct Circle",
        "{",
        "    float32 radius",
        "}",
        "extend Circle",
        "{",
        "    function Circle Unit()",
        "    {",
        "        return Circle{radius: 1.0}",
        "    }",
        "    public function Circle Empty()",
        "    {",
        "        return Circle{radius: 0.0}",
        "    }",
        "}",
    ]);
    let main = lines(&[
        "module game",
        "import engine.shapes.Circle",
        "function Circle Make()",
        "{",
        "    let empty = Circle.Empty()",
        "    return Choose(empty, Circle.Unit())",
        "}",
        "function Circle Choose(Circle first, Circle second)",
        "{",
        "    return Choose(second, first)",
        "}",
    ]);
    assert_eq!(
        analyze(&[("shapes.flick", &shapes), ("main.flick", &main)]).messages(),
        vec!["error: `Unit` is not public"]
    );
}

#[test]
fn contracts_are_names_of_their_own_kind() {
    assert_eq!(
        analyze_one(&[
            "struct Point",
            "{",
            "    int32 x",
            "}",
            "function void Test<Comparabel T, Point U, Number V>(Comparable value, V number)",
            "{",
            "    Test<int32, int32, int32>(value, number)",
            "}",
        ])
        .messages_with_help(),
        vec![
            "error: unknown contract `Comparabel` (help: did you mean `Comparable`?)",
            "error: `Point` is a struct, not a contract \
             (help: the built-in contracts are Equatable, Comparable, Number, Hashable)",
            "error: `Comparable` is a contract, not a type",
        ]
    );
}

// ----- Устойчивость -----

/// Анализ имён не должен паниковать даже на дереве, построенном из испорченного текста.
#[test]
fn resolver_survives_truncated_programs() {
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
                render_resolutions(&program, &program_files)
            });
            assert!(result.is_ok(), "panicked on {name} cut at byte {index}");
        }
    }
}

#[test]
fn alternatives_in_patterns_name_no_values() {
    let main = lines(&[
        "module game",
        "function int32 Named(Option<int32> value)",
        "{",
        "    return match (value)",
        "    {",
        "        Some(x) | None => 1",
        "    }",
        "}",
    ]);
    assert_eq!(
        analyze(&[("main.flick", &main)]).messages(),
        vec![
            "error: a pattern with `|` cannot name values, but `x` is a new name",
            "warning: pattern variable `x` is never used",
        ]
    );
}
