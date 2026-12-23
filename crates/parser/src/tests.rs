use source_files::SourceFile;
use syntax_tree::{ItemKind, StatementKind, render_expression, render_tree};

use crate::{ParsedFile, parse};

// ----- Вспомогательные функции -----

fn parse_text(text: &str) -> ParsedFile {
    parse(&SourceFile::new("test.flick", text))
}

fn messages(parsed: &ParsedFile) -> Vec<String> {
    parsed
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.clone())
        .collect()
}

fn lines(items: &[&str]) -> String {
    items.join("\n")
}

/// Разбирает файл целиком (без сообщений об ошибках) и возвращает его дерево как текст.
fn tree(text: &str) -> String {
    let parsed = parse_text(text);
    assert!(
        parsed.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        messages(&parsed)
    );
    render_tree(&parsed.tree).trim_end().to_string()
}

fn function_with_initializer(expression_text: &str) -> String {
    format!("module test\nfunction void F()\n{{\n    let value = {expression_text}\n}}\n")
}

/// Выражение в полностью скобочной записи: порядок вычисления виден явно.
fn expression(text: &str) -> String {
    let parsed = parse_text(&function_with_initializer(text));
    assert!(
        parsed.diagnostics.is_empty(),
        "{text}: {:?}",
        messages(&parsed)
    );

    let ItemKind::Function(function) = &parsed.tree.items[0].kind else {
        panic!("the first item is not a function");
    };
    let StatementKind::VariableDeclaration(declaration) = &function.body.statements[0].kind else {
        panic!("the first statement is not a declaration");
    };
    render_expression(&declaration.initializer)
}

fn expression_errors(text: &str) -> Vec<String> {
    messages(&parse_text(&function_with_initializer(text)))
}

/// Команды, помещённые в тело функции, в виде дерева без отступа.
fn statements(text: &str) -> String {
    let indented: String = text.lines().map(|line| format!("    {line}\n")).collect();
    let rendered = tree(&format!(
        "module test\nfunction void F()\n{{\n{indented}}}\n"
    ));
    let body: Vec<&str> = rendered
        .lines()
        .skip(2)
        .map(|line| line.strip_prefix("  ").unwrap_or(line))
        .collect();
    body.join("\n")
}

fn statement_errors(text: &str) -> Vec<String> {
    let indented: String = text.lines().map(|line| format!("    {line}\n")).collect();
    messages(&parse_text(&format!(
        "module test\nfunction void F()\n{{\n{indented}}}\n"
    )))
}

// ----- Приоритеты операций -----

#[test]
fn multiplication_binds_tighter_than_addition() {
    assert_eq!(expression("a + b * c"), "(a + (b * c))");
    assert_eq!(expression("a * b + c"), "((a * b) + c)");
}

#[test]
fn binary_operators_are_left_associative() {
    assert_eq!(expression("a - b - c"), "((a - b) - c)");
    assert_eq!(expression("a / b * c"), "((a / b) * c)");
}

#[test]
fn bitwise_operators_bind_tighter_than_comparison() {
    // В C это читалось бы как `flags & (mask == 0)`.
    assert_eq!(expression("flags & mask == 0"), "((flags & mask) == 0)");
    assert_eq!(expression("a | b ^ c & d"), "(a | (b ^ (c & d)))");
}

#[test]
fn shifts_sit_between_additive_and_bitwise_operators() {
    assert_eq!(expression("a << 2 + 1"), "(a << (2 + 1))");
    assert_eq!(expression("a & b << 2"), "(a & (b << 2))");
    assert_eq!(expression("a >> 2"), "(a >> 2)");
}

#[test]
fn adjacent_greater_than_signs_form_a_shift_only_in_expressions() {
    assert_eq!(expression("a > b"), "(a > b)");
    assert_eq!(expression("a >= b"), "(a >= b)");
    assert_eq!(
        expression_errors("a > > 2"),
        vec!["expected an expression, found `>`"]
    );
    assert_eq!(
        tree("module test\nstruct Grid\n{\n    Array<Array<int32>> cells\n}\n"),
        lines(&[
            "module test",
            "struct Grid",
            "  field Array<Array<int32>> cells"
        ])
    );
}

#[test]
fn logical_operators_and_comparison_levels() {
    assert_eq!(expression("a < b && c > d"), "((a < b) && (c > d))");
    assert_eq!(expression("a == b || c != d"), "((a == b) || (c != d))");
    assert_eq!(expression("a && b && c"), "((a && b) && c)");
    assert_eq!(expression("a || b || c"), "((a || b) || c)");
    assert_eq!(expression("!a && b"), "((!a) && b)");
}

#[test]
fn range_is_the_weakest_operator() {
    assert_eq!(expression("0..count + 1"), "(0 .. (count + 1))");
}

#[test]
fn unary_operators_bind_tighter_than_binary_but_looser_than_member_access() {
    assert_eq!(expression("-a * b"), "((-a) * b)");
    assert_eq!(expression("-a.b"), "(-a.b)");
    assert_eq!(expression("~mask & 1"), "((~mask) & 1)");
    assert_eq!(expression("- -a"), "(-(-a))");
    assert_eq!(expression("-1.5e3"), "(-1.5e3)");
}

#[test]
fn try_applies_only_to_the_following_call_chain() {
    assert_eq!(expression("try Read() + 1"), "((try Read()) + 1)");
    assert_eq!(expression("try a.b.Run(c)"), "(try a.b.Run(c))");
}

#[test]
fn parentheses_override_priorities() {
    assert_eq!(expression("(a + b) * c"), "((a + b) * c)");
    assert_eq!(expression("((a))"), "a");
    assert_eq!(expression("(a && b) || c"), "((a && b) || c)");
}

#[test]
fn mixing_logical_and_with_logical_or_requires_parentheses() {
    let expected = vec!["`&&` and `||` cannot be mixed without parentheses"];
    assert_eq!(expression_errors("a && b || c"), expected);
    assert_eq!(expression_errors("a || b && c"), expected);
}

#[test]
fn comparisons_and_ranges_cannot_be_chained() {
    assert_eq!(
        expression_errors("a < b < c"),
        vec!["comparison operators cannot be chained"]
    );
    assert_eq!(
        expression_errors("a == b != c"),
        vec!["comparison operators cannot be chained"]
    );
    assert_eq!(
        expression_errors("a < b == c"),
        vec!["comparison operators cannot be chained"]
    );
    assert_eq!(
        expression_errors("a..b..c"),
        vec!["range operators cannot be chained"]
    );
}

// ----- Простые выражения -----

#[test]
fn literals() {
    assert_eq!(expression("1_000"), "1_000");
    assert_eq!(expression("2.5"), "2.5");
    assert_eq!(
        expression(r#""text with \"quotes\"""#),
        r#""text with \"quotes\"""#
    );
    assert_eq!(expression("true && false"), "(true && false)");
}

#[test]
fn member_access_calls_and_indexing() {
    assert_eq!(
        expression("controller.controllerStatus.Read().ready"),
        "controller.controllerStatus.Read().ready"
    );
    assert_eq!(expression("grid[row][column]"), "grid[row][column]");
    assert_eq!(expression("values[i + 1]"), "values[i + 1]");
    assert_eq!(expression("f(a)(b)"), "f(a)(b)");
}

#[test]
fn named_and_positional_arguments() {
    assert_eq!(
        expression("Modify(enable: true, level: 3)"),
        "Modify(enable: true, level: 3)"
    );
    assert_eq!(expression("Length(a + b, scale)"), "Length(a + b, scale)");
    assert_eq!(expression("Nothing()"), "Nothing()");
}

#[test]
fn result_constructors() {
    assert_eq!(expression("ok()"), "ok()");
    assert_eq!(expression("ok(a + b)"), "ok(a + b)");
    assert_eq!(
        expression("error(LoadError.Bad(1))"),
        "error(LoadError.Bad(1))"
    );
}

#[test]
fn less_than_is_not_mistaken_for_type_arguments() {
    assert_eq!(expression("a < b"), "(a < b)");
    assert_eq!(expression("index < count"), "(index < count)");
}

#[test]
fn generic_calls_are_recognized_by_the_call_that_follows() {
    assert_eq!(
        expression("file.ReadValue<LevelHeader>()"),
        "file.ReadValue<LevelHeader>()"
    );
    assert_eq!(
        expression("Make<int32, Array<float32>>()"),
        "Make<int32, Array<float32>>()"
    );
    assert_eq!(expression("Count<int32>(x) + 1"), "(Count<int32>(x) + 1)");
}

// ----- Литералы значений -----

#[test]
fn value_literals_have_the_brace_attached_to_the_type_name() {
    assert_eq!(expression("Microseconds{500}"), "Microseconds{500}");
    assert_eq!(
        expression("Projectile{position: origin, velocity: direction}"),
        "Projectile{position: origin, velocity: direction}"
    );
    assert_eq!(expression("Box<int32>{5}"), "Box<int32>{5}");
    assert_eq!(expression("Empty{}"), "Empty{}");
    assert_eq!(expression("Timeout{ 500 }"), "Timeout{500}");
}

#[test]
fn value_literal_fields_are_all_named_or_all_positional() {
    assert_eq!(
        expression_errors("Point{x: 1, 2}"),
        vec!["value fields must be either all named or all positional"]
    );
}

#[test]
fn block_brace_after_a_condition_is_not_a_value_literal() {
    let text = lines(&["if (ready)", "{", "    Start()", "}"]);
    assert_eq!(statements(&text), lines(&["if (ready)", "  Start()"]));
}

// ----- Переводы строк -----

#[test]
fn trailing_operator_continues_the_line() {
    assert_eq!(expression("a +\n        b"), "(a + b)");
    assert_eq!(expression("a &&\n        b"), "(a && b)");
    assert_eq!(expression("file.\n        Read()"), "file.Read()");
}

#[test]
fn newlines_inside_brackets_are_ignored() {
    assert_eq!(
        expression("Length(\n        a,\n        b\n    )"),
        "Length(a, b)"
    );
    assert_eq!(expression("values[\n        0\n    ]"), "values[0]");
    assert_eq!(
        expression("Projectile{\n        position: origin,\n        velocity: direction\n    }"),
        "Projectile{position: origin, velocity: direction}"
    );
    assert_eq!(expression("(\n        a + b\n    ) * c"), "((a + b) * c)");
}

#[test]
fn a_line_starting_with_an_operator_is_a_new_statement() {
    assert_eq!(
        expression_errors("a\n        + b"),
        vec!["expected an expression, found `+`"]
    );
}

#[test]
fn two_statements_on_one_line_are_an_error() {
    assert_eq!(
        statement_errors("let a = 1 let b = 2"),
        vec!["expected end of line, found keyword `let`"]
    );
}

#[test]
fn comments_and_blank_lines_between_statements_are_ignored() {
    let text = lines(&[
        "// leading comment",
        "let a = 1   // trailing comment",
        "",
        "",
        "/// a documentation comment on a statement is just a comment",
        "let b = 2",
    ]);
    assert_eq!(statements(&text), lines(&["let a = 1", "let b = 2"]));
}

#[test]
fn trailing_commas_are_not_allowed() {
    assert_eq!(
        expression_errors("f(a, )"),
        vec!["trailing commas are not allowed"]
    );
    assert_eq!(
        expression_errors("T{a: 1,}"),
        vec!["trailing commas are not allowed"]
    );
}

// ----- Команды -----

#[test]
fn four_forms_of_variable_declaration() {
    let text = lines(&[
        "let a = 1",
        "var b = 2",
        "int32 c = 3",
        "mutable int32 d = 4",
        "Array<Array<int32>> grid = MakeGrid()",
    ]);
    assert_eq!(statements(&text), text);
}

#[test]
fn assignments_and_expression_statements() {
    let text = lines(&[
        "spent = spent + 1",
        "state.buttons = 0",
        "values[index] = Compute(index)",
        "Tick()",
        "try Save(data)",
    ]);
    assert_eq!(statements(&text), text);
}

#[test]
fn statement_starting_with_a_name_is_a_declaration_only_if_two_names_follow() {
    // `a < b` не принимается за объявление `a<b> ...`
    let text = lines(&["Check(a < b)", "bool ready = a < b"]);
    assert_eq!(statements(&text), text);
}

#[test]
fn if_else_if_else_chain() {
    let text = lines(&[
        "if (a < b)",
        "{",
        "    Tick()",
        "}",
        "else if (a == b)",
        "{",
        "    Tock()",
        "}",
        "else",
        "{",
        "    Done()",
        "}",
    ]);
    assert_eq!(
        statements(&text),
        lines(&[
            "if (a < b)",
            "  Tick()",
            "else if (a == b)",
            "  Tock()",
            "else",
            "  Done()"
        ])
    );
}

#[test]
fn statement_after_an_if_without_else_is_not_swallowed() {
    let text = lines(&["if (a)", "{", "    Tick()", "}", "Tock()"]);
    assert_eq!(statements(&text), lines(&["if (a)", "  Tick()", "Tock()"]));
}

#[test]
fn for_loop_forms() {
    let text = lines(&[
        "for (let x in values)",
        "{",
        "}",
        "for (var y in values)",
        "{",
        "}",
        "for (exclusive Projectile projectile in projectiles)",
        "{",
        "}",
        "for (int32 i in 0..10)",
        "{",
        "}",
    ]);
    assert_eq!(
        statements(&text),
        lines(&[
            "for (let x in values)",
            "for (var y in values)",
            "for (exclusive Projectile projectile in projectiles)",
            "for (int32 i in 0 .. 10)",
        ])
    );
}

#[test]
fn while_with_and_without_a_bound() {
    let text = lines(&[
        "while (running)",
        "{",
        "}",
        "while (queue.count > 0) maximum_iterations 4096",
        "{",
        "    Pop()",
        "}",
    ]);
    assert_eq!(
        statements(&text),
        lines(&[
            "while (running)",
            "while (queue.count > 0) maximum_iterations 4096",
            "  Pop()",
        ])
    );
}

#[test]
fn loop_break_continue_return_and_hardware() {
    let text = lines(&[
        "loop",
        "{",
        "    if (done)",
        "    {",
        "        break",
        "    }",
        "    continue",
        "}",
        "hardware",
        "{",
        "    controller.Reset()",
        "}",
        "return value + 1",
    ]);
    assert_eq!(
        statements(&text),
        lines(&[
            "loop",
            "  if (done)",
            "    break",
            "  continue",
            "hardware",
            "  controller.Reset()",
            "return value + 1",
        ])
    );
}

#[test]
fn bare_return_before_a_closing_brace() {
    assert_eq!(statements("return"), "return");
}

#[test]
fn match_statement_with_expression_and_block_arms() {
    let text = lines(&[
        "match (event)",
        "{",
        "    KeyPressed(keyCode) => Press(keyCode)",
        "    MouseMoved(deltaX, deltaY) =>",
        "    {",
        "        Move(deltaX, deltaY)",
        "        Redraw()",
        "    }",
        "    InputEvent.Quit => Quit()",
        "    WindowLostFocus => Pause()",
        "    _ => Ignore()",
        "}",
    ]);
    assert_eq!(
        statements(&text),
        lines(&[
            "match (event)",
            "  KeyPressed(keyCode) => Press(keyCode)",
            "  MouseMoved(deltaX, deltaY) =>",
            "    Move(deltaX, deltaY)",
            "    Redraw()",
            "  InputEvent.Quit => Quit()",
            "  WindowLostFocus => Pause()",
            "  _ => Ignore()",
        ])
    );
}

#[test]
fn match_patterns_include_literals_and_nested_constructors() {
    let text = lines(&[
        "match (value)",
        "{",
        "    0 => Zero()",
        "    -1 => Negative()",
        r#"    "text" => Text()"#,
        "    true => Yes()",
        "    Pair(First(1), _) => Nested()",
        "}",
    ]);
    assert_eq!(
        statements(&text),
        lines(&[
            "match (value)",
            "  0 => Zero()",
            "  -1 => Negative()",
            r#"  "text" => Text()"#,
            "  true => Yes()",
            "  Pair(First(1), _) => Nested()",
        ])
    );
}

#[test]
fn match_can_be_the_value_of_a_variable() {
    let text = lines(&[
        "let name = match (kind)",
        "{",
        r#"    Square => "square""#,
        r#"    _ => "other""#,
        "}",
        "Use(name)",
    ]);
    assert_eq!(
        statements(&text),
        lines(&[
            "let name = match (kind)",
            r#"  Square => "square""#,
            r#"  _ => "other""#,
            "Use(name)",
        ])
    );
}

// ----- Ошибки в командах -----

#[test]
fn error_messages_for_common_mistakes() {
    assert_eq!(
        statement_errors("if x\n{\n}"),
        vec!["expected `(` after `if`, found identifier `x`"]
    );
    assert_eq!(
        statement_errors("int32 x"),
        vec!["expected `=` (a variable must have an initial value), found end of line"]
    );
    assert_eq!(
        statement_errors("let = 5"),
        vec!["expected a name, found `=`"]
    );
    assert_eq!(
        statement_errors("Foo() = 5"),
        vec!["cannot assign to this expression"]
    );
    assert_eq!(
        statement_errors("else"),
        vec!["expected an expression, found keyword `else`"]
    );
    assert_eq!(statement_errors("Foo(a"), vec!["expected `)`, found `}`"]);
}

#[test]
fn error_in_a_statement_does_not_hide_the_following_ones() {
    let text = lines(&["let a = )", "let b = 2", "let c = (1", "let d = 4"]);
    let parsed = parse_text(&format!(
        "module test\nfunction void F()\n{{\n{}\n}}\n",
        text
    ));
    assert_eq!(
        messages(&parsed),
        vec![
            "expected an expression, found `)`",
            "expected `)`, found keyword `let`"
        ]
    );
    let rendered = render_tree(&parsed.tree);
    assert!(rendered.contains("let b = 2"), "{rendered}");
    assert!(rendered.contains("let d = 4"), "{rendered}");
}

#[test]
fn broken_if_header_skips_its_block_without_a_cascade() {
    let text = lines(&["if x", "{", "    let inner = 1", "}", "let after = 2"]);
    let parsed = parse_text(&format!(
        "module test\nfunction void F()\n{{\n{}\n}}\n",
        text
    ));
    assert_eq!(messages(&parsed).len(), 1, "{:?}", messages(&parsed));
    let rendered = render_tree(&parsed.tree);
    assert!(rendered.contains("let after = 2"), "{rendered}");
}

#[test]
fn semicolon_is_reported_once_and_the_statement_is_kept() {
    let parsed = parse_text("module test\nfunction void F()\n{\n    let a = 5;\n}\n");
    assert_eq!(messages(&parsed), vec!["Flick does not use semicolons"]);
    assert!(render_tree(&parsed.tree).contains("let a = 5"));
}

#[test]
fn unclosed_block_is_reported_at_end_of_file_and_keeps_what_was_parsed() {
    let parsed = parse_text("module test\nfunction void F()\n{\n    let a = 1\n");
    assert_eq!(
        messages(&parsed),
        vec!["expected `}` to close the block, found end of file"]
    );
    assert!(render_tree(&parsed.tree).contains("let a = 1"));
}

// ----- Объявления -----

#[test]
fn registers_with_and_without_fields() {
    let text = lines(&[
        "module test",
        "registers Device",
        "{",
        "    uint32 plainRegister at 0x00",
        "    write_one_to_clear uint32 flags at 0x04",
        "    {",
        "        bit done at 3",
        "    }",
        "    write_only uint32 command at 0x08",
        "}",
        "",
    ]);
    assert_eq!(
        tree(&text),
        lines(&[
            "module test",
            "registers Device",
            "  register uint32 plainRegister at 0x00",
            "  register write_one_to_clear uint32 flags at 0x04",
            "    bit done at 3",
            "  register write_only uint32 command at 0x08",
        ])
    );
}

#[test]
fn public_documentation_and_ordinary_comments() {
    let text = lines(&[
        "module test",
        "",
        "/// first line",
        "/// second line",
        "public struct Point",
        "{",
        "    int32 x",
        "    int32 y",
        "}",
        "",
        "// an ordinary comment",
        "struct Hidden",
        "{",
        "}",
        "",
    ]);
    assert_eq!(
        tree(&text),
        lines(&[
            "module test",
            "public struct Point [documented]",
            "  field int32 x",
            "  field int32 y",
            "struct Hidden",
        ])
    );

    let file = SourceFile::new("test.flick", text);
    let parsed = parse(&file);
    let documentation = parsed.tree.items[0].documentation.expect("documentation");
    let documentation_text = file.slice(documentation);
    assert!(documentation_text.contains("first line"));
    assert!(documentation_text.contains("second line"));
    assert!(parsed.tree.items[1].documentation.is_none());
}

#[test]
fn function_effects_and_kinds() {
    let text = lines(&[
        "module test",
        "realtime may_block function void A()",
        "{",
        "}",
        "interrupt_handler function void B()",
        "{",
        "}",
        "compile_time function int32 C()",
        "{",
        "    return 1",
        "}",
        "realtime task void D(exclusive Array<Body> bodies, shared Array<Collider> colliders)",
        "{",
        "}",
        "",
    ]);
    assert_eq!(
        tree(&text),
        lines(&[
            "module test",
            "realtime may_block function void A()",
            "interrupt_handler function void B()",
            "compile_time function int32 C()",
            "  return 1",
            "realtime task void D(exclusive Array<Body> bodies, shared Array<Collider> colliders)",
        ])
    );
}

#[test]
fn duplicate_effect_is_reported_but_the_function_is_kept() {
    let parsed = parse_text("module test\nrealtime realtime function void A()\n{\n}\n");
    assert_eq!(messages(&parsed), vec!["duplicate `realtime`"]);
    assert_eq!(parsed.tree.items.len(), 1);
}

#[test]
fn enum_variants_with_and_without_data() {
    let text = lines(&[
        "module test",
        "enum InputEvent",
        "{",
        "    KeyPressed(KeyCode)",
        "    MouseMoved(int32 deltaX, int32 deltaY)",
        "    WindowLostFocus",
        "}",
        "",
    ]);
    assert_eq!(
        tree(&text),
        lines(&[
            "module test",
            "enum InputEvent",
            "  variant KeyPressed(KeyCode)",
            "  variant MouseMoved(int32 deltaX, int32 deltaY)",
            "  variant WindowLostFocus",
        ])
    );
}

#[test]
fn module_declaration_is_required_and_unique() {
    let parsed = parse_text("function void F()\n{\n}\n");
    assert_eq!(
        messages(&parsed),
        vec!["a Flick file must begin with a `module` declaration"]
    );
    assert!(parsed.tree.module.is_none());
    assert_eq!(parsed.tree.items.len(), 1);

    let parsed = parse_text("module a\nmodule b\n");
    assert_eq!(
        messages(&parsed),
        vec!["a file can only have one `module` declaration"]
    );
}

#[test]
fn public_on_an_import_is_reported() {
    let parsed = parse_text("module test\npublic import a.b\n");
    assert_eq!(
        messages(&parsed),
        vec!["`public` cannot be applied to this declaration"]
    );
}

#[test]
fn generic_declarations_list_type_parameters_after_the_name() {
    let text = lines(&[
        "module test",
        "struct Pair<First, Second>",
        "{",
        "    First first",
        "    Second second",
        "}",
        "enum Option<T>",
        "{",
        "    Some(T)",
        "    None",
        "}",
        "type Grid<T> = Array<Array<T>>",
        "function T Max<T>(T a, T b)",
        "{",
        "    return a",
        "}",
        "realtime task void Update<Item>(exclusive Array<Item> items)",
        "{",
        "}",
        "",
    ]);
    assert_eq!(
        tree(&text),
        lines(&[
            "module test",
            "struct Pair<First, Second>",
            "  field First first",
            "  field Second second",
            "enum Option<T>",
            "  variant Some(T)",
            "  variant None",
            "type Grid<T> = Array<Array<T>>",
            "function T Max<T>(T a, T b)",
            "  return a",
            "realtime task void Update<Item>(exclusive Array<Item> items)",
        ])
    );
}

#[test]
fn generic_declaration_errors() {
    let parsed = parse_text("module test\nstruct Box<>\n{\n}\n");
    assert_eq!(
        messages(&parsed),
        vec!["a list of type parameters cannot be empty"]
    );
    assert_eq!(parsed.tree.items.len(), 1);

    let parsed = parse_text("module test\nstruct Box<T,>\n{\n}\n");
    assert_eq!(messages(&parsed), vec!["trailing commas are not allowed"]);

    let parsed = parse_text("module test\nstruct Box<Comparable T Extra>\n{\n}\n");
    assert_eq!(
        messages(&parsed),
        vec!["expected `>`, found identifier `Extra`"]
    );
}

#[test]
fn types_may_be_written_as_paths_to_other_modules() {
    let text = lines(&[
        "module test",
        "struct Body",
        "{",
        "    engine.math.Vector3 position",
        "    engine.collections.Array<physics.Collider> colliders",
        "}",
        "function engine.math.Vector3 Center(shared engine.collections.Array<Body> bodies)",
        "{",
        "    engine.math.Vector3 sum = engine.math.Vector3{0.0, 0.0, 0.0}",
        "    let empty = engine.collections.Array<Body>{}",
        "    return sum",
        "}",
        "",
    ]);
    assert_eq!(
        tree(&text),
        lines(&[
            "module test",
            "struct Body",
            "  field engine.math.Vector3 position",
            "  field engine.collections.Array<physics.Collider> colliders",
            "function engine.math.Vector3 Center(shared engine.collections.Array<Body> bodies)",
            "  engine.math.Vector3 sum = engine.math.Vector3{0.0, 0.0, 0.0}",
            "  let empty = engine.collections.Array<Body>{}",
            "  return sum",
        ])
    );
}

#[test]
fn member_access_statements_are_not_mistaken_for_qualified_types() {
    let text = lines(&[
        "state.buttons = 0",
        "state.Reset()",
        "controller.flags.done = true",
    ]);
    assert_eq!(statements(&text), text);
}

#[test]
fn return_can_carry_a_match_value() {
    let text = lines(&[
        "return match (event)",
        "{",
        r#"    WindowLostFocus => "focus lost""#,
        r#"    _ => "other""#,
        "}",
    ]);
    assert_eq!(
        statements(&text),
        lines(&[
            "return match (event)",
            r#"  WindowLostFocus => "focus lost""#,
            r#"  _ => "other""#,
        ])
    );
}

// ----- Восстановление на верхнем уровне -----

#[test]
fn garbage_between_declarations_is_skipped() {
    let parsed = parse_text("module test\ngarbage tokens here\nfunction void Good()\n{\n}\n");
    assert_eq!(
        messages(&parsed),
        vec!["expected a declaration, found identifier `garbage`"]
    );
    assert!(render_tree(&parsed.tree).contains("function void Good()"));
}

#[test]
fn stray_closing_brace_is_skipped() {
    let parsed = parse_text("module test\n}\nfunction void Good()\n{\n}\n");
    assert_eq!(messages(&parsed), vec!["expected a declaration, found `}`"]);
    assert!(render_tree(&parsed.tree).contains("function void Good()"));
}

#[test]
fn broken_function_header_does_not_swallow_the_next_function() {
    let text = lines(&[
        "module test",
        "function void Broken(int32 )",
        "{",
        "    let a = 1",
        "}",
        "",
        "function void Good()",
        "{",
        "}",
        "",
    ]);
    let parsed = parse_text(&text);
    assert_eq!(messages(&parsed), vec!["expected a name, found `)`"]);
    let rendered = render_tree(&parsed.tree);
    assert!(rendered.contains("function void Good()"), "{rendered}");
    assert!(!rendered.contains("Broken"), "{rendered}");
}

#[test]
fn lexer_errors_are_not_repeated_by_the_parser() {
    let parsed = parse_text("module test\nfunction void F()\n{\n    let имя = 1\n}\n");
    assert_eq!(
        messages(&parsed),
        vec!["identifiers can only contain ASCII letters, digits and `_`"]
    );
}

// ----- Примеры из документов -----

const EXAMPLES: [&str; 4] = [
    include_str!("../../../examples/projectiles.flick"),
    include_str!("../../../examples/load_level.flick"),
    include_str!("../../../examples/nvme_registers.flick"),
    include_str!("../../../examples/input_events.flick"),
];

#[test]
fn all_examples_parse_without_diagnostics() {
    for text in EXAMPLES {
        let parsed = parse_text(text);
        assert!(parsed.diagnostics.is_empty(), "{:?}", messages(&parsed));
        assert!(parsed.tree.module.is_some());
        assert!(!parsed.tree.items.is_empty());
    }
}

#[test]
fn nvme_example_tree() {
    assert_eq!(
        tree(EXAMPLES[2]),
        lines(&[
            "module drivers.nvme",
            "hardware_permissions map_device_registers, dma_memory",
            "registers NvmeControllerRegisters",
            "  register uint32 controllerConfiguration at 0x14",
            "    bit enable at 0",
            "    bits ioSubmissionEntrySize at 16..19",
            "    bits ioCompletionEntrySize at 20..23",
            "  register read_only uint32 controllerStatus at 0x1C",
            "    bit ready at 0",
            "    bit fatalError at 1",
            "touches_hardware function Result<void, WaitError> EnableController(exclusive DeviceRegisters<NvmeControllerRegisters> controller)",
            "  hardware",
            "    controller.controllerConfiguration.Modify(enable: true)",
            "    try Processor.WaitUntil(controller.controllerStatus.Read().ready, timeoutMicroseconds: 500)",
            "  return ok()",
        ])
    );
}

#[test]
fn level_loading_example_uses_try_generic_calls_and_error_constructors() {
    let rendered = tree(EXAMPLES[1]);
    for expected in [
        "  let file = try OpenFile(path)",
        "  let header = try file.ReadValue<LevelHeader>()",
        "  if (header.formatVersion != SupportedFormatVersion)",
        "    return error(LoadError.UnsupportedVersion(header.formatVersion))",
        "  return ok(level)",
        "    WindowLostFocus => \"focus lost\"",
        "distinct type Nanoseconds = uint64",
    ] {
        assert!(
            rendered.contains(expected),
            "missing `{expected}` in:\n{rendered}"
        );
    }
}

// ----- Методы: extend и this -----

#[test]
fn extend_blocks_hold_methods_with_this() {
    let text = lines(&[
        "module test",
        "extend Box<T>",
        "{",
        "    /// documented method",
        "    public function T Get(this)",
        "    {",
        "        return this.value",
        "    }",
        "",
        "    realtime function void Set(exclusive this, T value)",
        "    {",
        "        this.value = value",
        "    }",
        "",
        "    function Box<T> Wrap(T value)",
        "    {",
        "        return Box{value}",
        "    }",
        "}",
        "",
    ]);
    assert_eq!(
        tree(&text),
        lines(&[
            "module test",
            "extend Box<T>",
            "  public function T Get(this) [documented]",
            "    return this.value",
            "  realtime function void Set(exclusive this, T value)",
            "    this.value = value",
            "  function Box<T> Wrap(T value)",
            "    return Box{value}",
        ])
        .trim_end()
    );
}

#[test]
fn this_is_only_a_first_parameter_of_a_method() {
    let parsed = parse_text("module test\nfunction void F(shared this)\n{\n}\n");
    assert_eq!(
        messages(&parsed),
        vec!["`this` can only be a parameter of a method inside `extend`"]
    );
    let parsed = parse_text(
        "module test\nextend Point\n{\n    function void F(int32 a, this)\n    {\n    }\n}\n",
    );
    assert_eq!(
        messages(&parsed),
        vec!["`this` must be the first parameter"]
    );
}

#[test]
fn extend_holds_only_functions_and_is_not_public() {
    let parsed = parse_text(
        "module test\npublic extend Point\n{\n    struct Inner\n    {\n    }\n    extend Other\n    {\n    }\n}\n",
    );
    assert_eq!(
        messages(&parsed),
        vec![
            "`public` cannot be applied to this declaration",
            "only functions can be declared inside `extend`",
            "`extend` cannot be nested",
            "only functions can be declared inside `extend`",
        ]
    );
}

#[test]
fn broken_method_does_not_swallow_the_next_one() {
    let text = lines(&[
        "module test",
        "extend Point",
        "{",
        "    function void Broken(int32 )",
        "    {",
        "    }",
        "    function void Good(this)",
        "    {",
        "    }",
        "}",
        "function void After()",
        "{",
        "}",
        "",
    ]);
    let parsed = parse_text(&text);
    assert_eq!(messages(&parsed), vec!["expected a name, found `)`"]);
    let rendered = render_tree(&parsed.tree);
    assert!(rendered.contains("function void Good(this)"), "{rendered}");
    assert!(rendered.contains("function void After()"), "{rendered}");
}

#[test]
fn texts_hold_values() {
    let text = lines(&[
        "module test",
        "function void Show()",
        "{",
        "    Console.PrintLine($\"Счёт: {score + Bonus(1, \"x\")} из {total}, {time:2}, {{скобки}}\\n\")",
        "}",
        "",
    ]);
    let parsed = parse(&SourceFile::new("test.flick", &text));
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let rendered = render_tree(&parsed.tree);
    assert!(
        rendered.contains(
            "Console.PrintLine($\"Счёт: {score + Bonus(1, \"x\")} из {total}, {time:2}, {{скобки}}\\n\")"
        ),
        "{rendered}"
    );
    // Незакрытое значение — ошибка, а не падение.
    let broken = parse(&SourceFile::new(
        "broken.flick",
        "module test\nfunction void Show()\n{\n    Console.PrintLine($\"a {1 + \")\n}\n",
    ));
    assert!(!broken.diagnostics.is_empty());
}

#[test]
fn type_parameters_may_have_a_contract() {
    let text = lines(&[
        "module test",
        "function T Max<Comparable T, U>(T first, U second)",
        "{",
        "}",
        "function T Key<Comparable + Hashable + Shape T>(T value)",
        "{",
        "}",
        "",
    ]);
    assert_eq!(
        tree(&text),
        lines(&[
            "module test",
            "function T Max<Comparable T, U>(T first, U second)",
            "function T Key<Comparable + Hashable + Shape T>(T value)"
        ])
        .trim_end()
    );
}

// ----- Устойчивость к мусору -----

fn parse_without_panic(text: &str) {
    let result = std::panic::catch_unwind(|| parse(&SourceFile::new("mutated.flick", text)));
    assert!(result.is_ok(), "the parser panicked on this input:\n{text}");
}

#[test]
fn parser_survives_truncated_files() {
    for text in EXAMPLES {
        for (index, _) in text.char_indices() {
            parse_without_panic(&text[..index]);
        }
    }
}

#[test]
fn parser_survives_a_missing_line() {
    for text in EXAMPLES {
        let source_lines: Vec<&str> = text.lines().collect();
        for skipped in 0..source_lines.len() {
            let mutated: String = source_lines
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != skipped)
                .map(|(_, line)| format!("{line}\n"))
                .collect();
            parse_without_panic(&mutated);
        }
    }
}

#[test]
fn parser_survives_junk_inserted_into_any_line() {
    const JUNK: [&str; 18] = [
        "}", "{", "(", ")", "<", ">", "=>", "match", "\"", ";", "0x", "/*", "else", "..", "try",
        "ok(", "[", "]",
    ];
    for text in EXAMPLES {
        let source_lines: Vec<&str> = text.lines().collect();
        for changed in 0..source_lines.len() {
            for junk in JUNK {
                let mutated: String = source_lines
                    .iter()
                    .enumerate()
                    .map(|(index, line)| {
                        if index == changed {
                            format!("{junk} {line}\n")
                        } else {
                            format!("{line}\n")
                        }
                    })
                    .collect();
                parse_without_panic(&mutated);
            }
        }
    }
}

#[test]
fn fragment_shaders_take_drawing_settings() {
    let text = lines(&[
        "module game",
        "fragment(blend: alpha, faces: front) function vector4_float32 Glass(Pixel pixel)",
        "{",
        "    return pixel.tint",
        "}",
        "fragment(blend: replace) function vector4_float32 Plain(Pixel pixel)",
        "{",
        "    return pixel.tint",
        "}",
        "vertex(instance: unit) function Pixel Stamp(Corner corner, Unit unit)",
        "{",
        "    return Pixel{}",
        "}",
    ]);
    let rendered = tree(&text);
    assert!(
        rendered.contains("vertex(instance: unit) function Pixel Stamp"),
        "{rendered}"
    );
    assert!(
        rendered.contains("fragment(blend: alpha, faces: front) function"),
        "{rendered}"
    );
    // Значение по умолчанию не показывается.
    assert!(
        rendered.contains("fragment function vector4_float32 Plain"),
        "{rendered}"
    );

    let wrong = parse_text(&lines(&[
        "module game",
        "fragment(blend: alfa, faces: front, faces: both, depth: less) function vector4_float32 A(Pixel pixel)",
        "{",
        "}",
        "vertex(faces: front) function Pixel B(Corner corner)",
        "{",
        "}",
    ]));
    assert_eq!(
        messages(&wrong),
        vec![
            "unknown blending `alfa`",
            "`faces` is set twice",
            "unknown drawing setting `depth`",
            "a vertex shader has no setting `faces`",
        ]
    );
}

#[test]
fn register_words_are_ordinary_names_elsewhere() {
    let parsed = parse_text(&lines(&[
        "module device",
        "",
        "registers Status",
        "{",
        "    read_only uint32 state at 0x04",
        "    {",
        "        bit ready at 0",
        "        bits mode at 1..3",
        "    }",
        "}",
        "",
        "function uint32 Count(uint32 bits, uint32 at)",
        "{",
        "    let bit = bits >> at",
        "    return bit & 1",
        "}",
    ]));
    assert!(messages(&parsed).is_empty(), "{:?}", messages(&parsed));
    // На своём месте слово обязательно.
    let broken = parse_text(&lines(&[
        "module device",
        "",
        "registers Status",
        "{",
        "    uint32 state 0x04",
        "}",
    ]));
    assert_eq!(
        messages(&broken),
        vec!["expected `at` and the register offset, found number `0x04`".to_string()]
    );
}

#[test]
fn match_takes_several_values_and_sets_of_patterns() {
    let printed = tree(&function_with_initializer(
        "match (level, player)\n    {\n        (Ok(map), Some(_)) => 1\n        (_, None) => 2\n        _ => 3\n    }",
    ));
    assert!(printed.contains("match (level, player)"), "{printed}");
    assert!(printed.contains("(Ok(map), Some(_)) => 1"), "{printed}");
    assert!(printed.contains("(_, None) => 2"), "{printed}");
}

#[test]
fn pattern_in_condition_desugars_to_match() {
    // `if (… is …)` и `let … else` разбираются в `match` — весь механизм шаблонов общий.
    let printed = statements("if (Find() is Some(value))\n{\n    return value\n}\nreturn 0");
    assert!(printed.contains("match (Find())"), "{printed}");
    assert!(printed.contains("Some(value) =>"), "{printed}");
    let printed = statements("let Some(value) = Find() else { return 0 }\nreturn value");
    assert!(printed.contains("match (Find())"), "{printed}");
    assert!(printed.contains("Some(value) =>"), "{printed}");
}

#[test]
fn let_else_requires_the_else_block_to_leave() {
    let errors = statement_errors("let Some(value) = Find() else { value = 0 }\nreturn value");
    assert!(
        errors.iter().any(|message| message.contains("must leave")),
        "{errors:?}"
    );
}

#[test]
fn conditional_expression_is_weaker_than_binary_operations() {
    assert_eq!(expression("a + 1 > b ? x : y"), "(((a + 1) > b) ? x : y)");
    assert_eq!(
        expression("flag ? 1 : (other ? 2 : 3)"),
        "(flag ? 1 : (other ? 2 : 3))"
    );
    assert_eq!(
        expression_errors("a ? b : c ? d : e"),
        vec!["a nested conditional expression needs parentheses".to_string()]
    );
}

#[test]
fn compound_assignment_is_a_statement() {
    assert_eq!(
        statements("x += 1\ny >>= 2\nz <<= 3\nvalues[i] *= 2\nposition.x += 0.5\nflags &= mask"),
        lines(&[
            "x += 1",
            "y >>= 2",
            "z <<= 3",
            "values[i] *= 2",
            "position.x += 0.5",
            "flags &= mask",
        ])
    );
    assert_eq!(
        statement_errors("1 += 2"),
        vec!["cannot assign to this expression".to_string()]
    );
    // Знак с пробелом перед `=` — не составное присваивание, а ошибка выражения.
    assert!(!statement_errors("x + = 1").is_empty());
}
