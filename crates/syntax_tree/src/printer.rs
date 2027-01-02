//! Печать дерева в виде текста. Нужна для тестов парсера и для команды `flick parse`.
//!
//! Объявления и команды печатаются построчно с отступами и в записи, близкой к исходной.
//! Выражения печатаются в одну строку и со всеми скобками, чтобы порядок выполнения
//! операций был виден явно: `a + b * c` превращается в `(a + (b * c))`.

use crate::nodes::*;

pub fn render_tree(tree: &SyntaxTree) -> String {
    let mut printer = Printer::default();
    if let Some(module) = &tree.module {
        printer.line(&format!("module {}", module.path.to_dotted_string()));
    }
    for item in &tree.items {
        printer.item(item);
    }
    printer.output
}

pub fn render_type(type_reference: &TypeReference) -> String {
    if let Some(function) = &type_reference.function {
        let effects: String = function
            .effects
            .iter()
            .map(|effect| format!("{} ", effect.kind.keyword()))
            .collect();
        let parameters: Vec<String> = function
            .parameters
            .iter()
            .map(|(passing, parameter)| match passing {
                Some(passing) => format!("{} {}", passing.keyword(), render_type(parameter)),
                None => render_type(parameter),
            })
            .collect();
        return format!(
            "{effects}function {}({})",
            render_type(&function.return_type),
            parameters.join(", ")
        );
    }
    let path = type_reference.path.to_dotted_string();
    if type_reference.is_dynamic {
        return format!("dynamic {path}");
    }
    if type_reference.arguments.is_empty() {
        return path;
    }
    let arguments: Vec<String> = type_reference.arguments.iter().map(render_type).collect();
    format!("{path}<{}>", arguments.join(", "))
}

/// `<T, Item>` после имени обобщённого объявления; пустая строка у обычного.
fn render_type_parameters(type_parameters: &[TypeParameterDeclaration]) -> String {
    if type_parameters.is_empty() {
        return String::new();
    }
    let names: Vec<String> = type_parameters
        .iter()
        .map(|parameter| {
            let contracts: Vec<&str> = parameter
                .contracts
                .iter()
                .map(|contract| contract.text.as_str())
                .collect();
            match contracts.is_empty() {
                true => parameter.name.text.clone(),
                false => format!("{} {}", contracts.join(" + "), parameter.name.text),
            }
        })
        .collect();
    format!("<{}>", names.join(", "))
}

pub fn render_expression(expression: &Expression) -> String {
    match &expression.kind {
        ExpressionKind::IntegerLiteral(text)
        | ExpressionKind::FloatLiteral(text)
        | ExpressionKind::StringLiteral(text) => text.clone(),
        ExpressionKind::BooleanLiteral(value) => value.to_string(),
        ExpressionKind::This => "this".to_string(),
        ExpressionKind::Name(name) => name.text.clone(),
        ExpressionKind::Member { object, member } => {
            format!("{}.{}", render_expression(object), member.text)
        }
        ExpressionKind::Call {
            callee,
            type_arguments,
            arguments,
        } => {
            let generic_part = if type_arguments.is_empty() {
                String::new()
            } else {
                let rendered: Vec<String> = type_arguments.iter().map(render_type).collect();
                format!("<{}>", rendered.join(", "))
            };
            format!(
                "{}{}({})",
                render_expression(callee),
                generic_part,
                render_arguments(arguments)
            )
        }
        ExpressionKind::Index { object, index } => {
            format!("{}[{}]", render_expression(object), render_top_level(index))
        }
        ExpressionKind::Unary { operator, operand } => {
            format!("({}{})", operator.symbol(), render_expression(operand))
        }
        ExpressionKind::Conditional {
            condition,
            when_true,
            when_false,
        } => {
            format!(
                "({} ? {} : {})",
                render_expression(condition),
                render_expression(when_true),
                render_expression(when_false)
            )
        }
        ExpressionKind::Binary {
            operator,
            left,
            right,
        } => {
            format!(
                "({} {} {})",
                render_expression(left),
                operator.symbol(),
                render_expression(right)
            )
        }
        ExpressionKind::Try(operand) => format!("(try {})", render_expression(operand)),
        // Скобки уже видны по порядку вычисления, поэтому узел печатается прозрачно.
        ExpressionKind::Parenthesized(inner) => render_expression(inner),
        ExpressionKind::ValueLiteral {
            type_reference,
            fields,
        } => {
            format!(
                "{}{{{}}}",
                render_type(type_reference),
                render_arguments(fields)
            )
        }
        ExpressionKind::Success(None) => "ok()".to_string(),
        ExpressionKind::Success(Some(value)) => format!("ok({})", render_top_level(value)),
        ExpressionKind::Failure(value) => format!("error({})", render_top_level(value)),
        ExpressionKind::Match(match_expression) => render_match_inline(match_expression),
        ExpressionKind::ArrayLiteral(elements) => {
            let rendered: Vec<String> = elements.iter().map(render_top_level).collect();
            format!("[{}]", rendered.join(", "))
        }
        ExpressionKind::TextTemplate(parts) => {
            let mut rendered = String::from("$\"");
            for part in parts {
                match part {
                    TemplatePart::Text(text) => {
                        rendered.push_str(&text.replace('{', "{{").replace('}', "}}"));
                    }
                    TemplatePart::Value {
                        value,
                        fraction_digits,
                    } => {
                        rendered.push('{');
                        rendered.push_str(&render_top_level(value));
                        if let Some(digits) = fraction_digits {
                            rendered.push(':');
                            rendered.push_str(&digits.text);
                        }
                        rendered.push('}');
                    }
                }
            }
            rendered.push('"');
            rendered
        }
        ExpressionKind::Lambda { parameters, body } => {
            let names: Vec<&str> = parameters.iter().map(|name| name.text.as_str()).collect();
            let body = match body.as_ref() {
                LambdaBody::Expression(expression) => render_top_level(expression),
                LambdaBody::Block(_) => "{...}".to_string(),
            };
            format!("({}) => {}", names.join(", "), body)
        }
    }
}

/// Печатает выражение без внешних скобок. Они нужны, только когда выражение вложено
/// в другое, а на уровне команды, аргумента или условия лишь загромождают вывод.
fn render_top_level(expression: &Expression) -> String {
    let text = render_expression(expression);
    if is_wrapped_in_parentheses(expression) {
        text[1..text.len() - 1].to_string()
    } else {
        text
    }
}

/// Бинарные и префиксные операции, а также `try` печатаются целиком в скобках.
fn is_wrapped_in_parentheses(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Binary { .. }
        | ExpressionKind::Unary { .. }
        | ExpressionKind::Try(_)
        | ExpressionKind::Conditional { .. } => true,
        ExpressionKind::Parenthesized(inner) => is_wrapped_in_parentheses(inner),
        _ => false,
    }
}

fn render_arguments(arguments: &[Argument]) -> String {
    let rendered: Vec<String> = arguments
        .iter()
        .map(|argument| {
            let split = if argument.is_split { "split " } else { "" };
            match &argument.name {
                Some(name) => format!(
                    "{}: {split}{}",
                    name.text,
                    render_top_level(&argument.value)
                ),
                None => format!("{split}{}", render_top_level(&argument.value)),
            }
        })
        .collect();
    rendered.join(", ")
}

fn render_pattern(pattern: &Pattern) -> String {
    match &pattern.kind {
        PatternKind::Wildcard => "_".to_string(),
        PatternKind::Literal(literal) => render_top_level(literal),
        PatternKind::Name(path) => path.to_dotted_string(),
        PatternKind::Constructor { path, arguments } => {
            let rendered: Vec<String> = arguments.iter().map(render_pattern).collect();
            format!("{}({})", path.to_dotted_string(), rendered.join(", "))
        }
        PatternKind::Tuple(parts) => {
            let rendered: Vec<String> = parts.iter().map(render_pattern).collect();
            format!("({})", rendered.join(", "))
        }
        PatternKind::Alternatives(choices) => {
            let rendered: Vec<String> = choices.iter().map(render_pattern).collect();
            rendered.join(" | ")
        }
    }
}

/// Шаблон ветки с условием: `Some(speed) if speed > limit`.
fn render_arm_pattern(arm: &MatchArm) -> String {
    match &arm.guard {
        Some(guard) => format!(
            "{} if {}",
            render_pattern(&arm.pattern),
            render_top_level(guard)
        ),
        None => render_pattern(&arm.pattern),
    }
}

/// Краткая запись `match` внутри другого выражения. Целиком (по строкам)
/// `match` печатается только как отдельная команда или значение переменной.
fn render_match_inline(match_expression: &MatchExpression) -> String {
    let arms: Vec<String> = match_expression
        .arms
        .iter()
        .map(|arm| {
            let body = match &arm.body {
                MatchArmBody::Expression(expression) => render_top_level(expression),
                MatchArmBody::Block(_) => "{...}".to_string(),
            };
            format!("{} => {}", render_arm_pattern(arm), body)
        })
        .collect();
    format!(
        "match ({}) {{ {} }}",
        render_scrutinees(match_expression),
        arms.join("; ")
    )
}

/// Разбираемые значения через запятую.
fn render_scrutinees(match_expression: &MatchExpression) -> String {
    let rendered: Vec<String> = match_expression
        .scrutinees
        .iter()
        .map(render_top_level)
        .collect();
    rendered.join(", ")
}

#[derive(Default)]
struct Printer {
    output: String,
    depth: usize,
}

impl Printer {
    fn line(&mut self, text: &str) {
        for _ in 0..self.depth {
            self.output.push_str("  ");
        }
        self.output.push_str(text);
        self.output.push('\n');
    }

    fn indented(&mut self, body: impl FnOnce(&mut Self)) {
        self.depth += 1;
        body(self);
        self.depth -= 1;
    }

    // ----- Объявления -----

    fn item(&mut self, item: &Item) {
        let public = if item.is_public { "public " } else { "" };
        let documented = if item.documentation.is_some() {
            " [documented]"
        } else {
            ""
        };

        match &item.kind {
            ItemKind::Import(path) => {
                self.line(&format!(
                    "{public}import {}{documented}",
                    path.to_dotted_string()
                ));
            }
            ItemKind::Struct(declaration) => {
                self.line(&format!(
                    "{public}{}struct {}{}{documented}",
                    if declaration.is_resource {
                        "resource "
                    } else {
                        ""
                    },
                    declaration.name.text,
                    render_type_parameters(&declaration.type_parameters)
                ));
                self.indented(|printer| {
                    for field in &declaration.fields {
                        printer.line(&format!(
                            "{}field {} {}{}",
                            if field.is_public { "public " } else { "" },
                            render_type(&field.type_reference),
                            field.name.text,
                            field
                                .default
                                .as_ref()
                                .map(|default| format!(" = {}", render_expression(default)))
                                .unwrap_or_default()
                        ));
                    }
                });
            }
            ItemKind::Enum(declaration) => {
                self.line(&format!(
                    "{public}{}enum {}{}{documented}",
                    if declaration.is_resource {
                        "resource "
                    } else {
                        ""
                    },
                    declaration.name.text,
                    render_type_parameters(&declaration.type_parameters)
                ));
                self.indented(|printer| {
                    for variant in &declaration.variants {
                        printer.line(&render_variant(variant));
                    }
                });
            }
            ItemKind::TypeAlias(declaration) => {
                let distinct = if declaration.is_distinct {
                    "distinct "
                } else {
                    ""
                };
                self.line(&format!(
                    "{public}{distinct}type {}{} = {}{documented}",
                    declaration.name.text,
                    render_type_parameters(&declaration.type_parameters),
                    render_type(&declaration.aliased_type)
                ));
            }
            ItemKind::Constant(declaration) => {
                self.line(&format!(
                    "{public}constant {} {} = {}{documented}",
                    render_type(&declaration.type_reference),
                    declaration.name.text,
                    render_top_level(&declaration.value)
                ));
            }
            ItemKind::Function(declaration) => {
                self.line(&format!(
                    "{public}{}{documented}",
                    render_function_signature(declaration)
                ));
                self.indented(|printer| printer.block(&declaration.body));
            }
            ItemKind::Registers(declaration) => {
                self.line(&format!(
                    "{public}registers {}{documented}",
                    declaration.name.text
                ));
                self.indented(|printer| {
                    for register in &declaration.registers {
                        printer.register(register);
                    }
                });
            }
            ItemKind::HardwarePermissions(permissions) => {
                let names: Vec<&str> = permissions
                    .iter()
                    .map(|permission| permission.text.as_str())
                    .collect();
                self.line(&format!("hardware_permissions {}", names.join(", ")));
            }
            ItemKind::Extend(declaration) => {
                let contracts = if declaration.contracts.is_empty() {
                    String::new()
                } else {
                    let names: Vec<&str> = declaration
                        .contracts
                        .iter()
                        .map(|name| name.text.as_str())
                        .collect();
                    format!(" fulfills {}", names.join(", "))
                };
                self.line(&format!(
                    "extend {}{}{contracts}",
                    declaration.type_name.text,
                    render_type_parameters(&declaration.type_parameters)
                ));
                self.indented(|printer| {
                    for method in &declaration.methods {
                        printer.item(method);
                    }
                });
            }
            ItemKind::Contract(declaration) => {
                self.line(&format!(
                    "{public}{}contract {}{documented}",
                    if declaration.is_resource {
                        "resource "
                    } else {
                        ""
                    },
                    declaration.name.text
                ));
                self.indented(|printer| {
                    for method in &declaration.methods {
                        printer.line(&render_function_signature(method));
                    }
                });
            }
        }
    }

    fn register(&mut self, register: &RegisterDeclaration) {
        let access = register
            .access
            .map_or(String::new(), |access| format!("{} ", access.keyword()));
        self.line(&format!(
            "register {access}{} {} at {}",
            render_type(&register.type_reference),
            register.name.text,
            register.offset.text
        ));
        self.indented(|printer| {
            for field in &register.fields {
                let text = match &field.position {
                    BitPosition::Single(bit) => format!("bit {} at {}", field.name.text, bit.text),
                    BitPosition::Range { first, last } => {
                        format!("bits {} at {}..{}", field.name.text, first.text, last.text)
                    }
                };
                printer.line(&text);
            }
        });
    }

    // ----- Команды -----

    fn block(&mut self, block: &Block) {
        for statement in &block.statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &Statement) {
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                let head = match (&declaration.declared_type, declaration.is_mutable) {
                    (None, false) => format!("let {}", declaration.name.text),
                    (None, true) => format!("var {}", declaration.name.text),
                    (Some(declared), false) => {
                        format!("{} {}", render_type(declared), declaration.name.text)
                    }
                    (Some(declared), true) => {
                        format!(
                            "mutable {} {}",
                            render_type(declared),
                            declaration.name.text
                        )
                    }
                };
                self.expression_lines(&format!("{head} = "), &declaration.initializer);
            }
            StatementKind::Assignment {
                target,
                operator,
                value,
            } => {
                let sign = match operator {
                    Some(operator) => format!("{}=", operator.symbol()),
                    None => "=".to_string(),
                };
                self.expression_lines(&format!("{} {sign} ", render_expression(target)), value);
            }
            StatementKind::Expression(expression) => self.expression_lines("", expression),
            StatementKind::If(if_statement) => self.if_statement(if_statement, "if"),
            StatementKind::For(for_statement) => {
                let variable = &for_statement.variable;
                let passing = variable
                    .passing
                    .map_or(String::new(), |mode| format!("{} ", mode.keyword()));
                let binding = match (&variable.declared_type, variable.is_mutable) {
                    (None, false) => format!("let {}", variable.name.text),
                    (None, true) => format!("var {}", variable.name.text),
                    (Some(declared), _) => {
                        format!("{} {}", render_type(declared), variable.name.text)
                    }
                };
                let limit = for_statement
                    .maximum_iterations
                    .as_ref()
                    .map_or(String::new(), |limit| {
                        format!(" maximum_iterations {}", render_top_level(limit))
                    });
                self.line(&format!(
                    "for ({passing}{binding} in {}){limit}",
                    render_top_level(&for_statement.iterable)
                ));
                self.indented(|printer| printer.block(&for_statement.body));
            }
            StatementKind::While(while_statement) => {
                let limit = while_statement
                    .maximum_iterations
                    .as_ref()
                    .map_or(String::new(), |limit| {
                        format!(" maximum_iterations {}", render_top_level(limit))
                    });
                self.line(&format!(
                    "while ({}){limit}",
                    render_top_level(&while_statement.condition)
                ));
                self.indented(|printer| printer.block(&while_statement.body));
            }
            StatementKind::Loop(body) => {
                self.line("loop");
                self.indented(|printer| printer.block(body));
            }
            StatementKind::Return(None) => self.line("return"),
            StatementKind::Return(Some(value)) => self.expression_lines("return ", value),
            StatementKind::Break => self.line("break"),
            StatementKind::Continue => self.line("continue"),
            StatementKind::Hardware(body) => {
                self.line("hardware");
                self.indented(|printer| printer.block(body));
            }
            StatementKind::Parallel(body) => {
                self.line("parallel");
                self.indented(|printer| printer.block(body));
            }
            StatementKind::Assembly(assembly) => {
                let operands: Vec<String> = assembly
                    .operands
                    .iter()
                    .map(|operand| match &operand.value {
                        Some(value) => format!(
                            "{} {} = {}",
                            operand.kind.keyword(),
                            operand.register.text,
                            render_top_level(value)
                        ),
                        None => format!("{} {}", operand.kind.keyword(), operand.register.text),
                    })
                    .collect();
                self.line(&format!("assembly ({})", operands.join(", ")));
                self.indented(|printer| {
                    for (instruction, _) in &assembly.instructions {
                        printer.line(&format!("{instruction:?}"));
                    }
                });
            }
            StatementKind::Region(region) => {
                let parent = region
                    .parent
                    .as_ref()
                    .map(|parent| format!(" in {}", render_top_level(parent)))
                    .unwrap_or_default();
                self.line(&format!(
                    "region {} capacity {}{parent}",
                    region.name.text,
                    render_top_level(&region.capacity)
                ));
                self.indented(|printer| printer.block(&region.body));
            }
        }
    }

    fn if_statement(&mut self, if_statement: &IfStatement, keyword: &str) {
        self.line(&format!(
            "{keyword} ({})",
            render_top_level(&if_statement.condition)
        ));
        self.indented(|printer| printer.block(&if_statement.then_block));
        match &if_statement.else_branch {
            None => {}
            Some(ElseBranch::If(nested)) => self.if_statement(nested, "else if"),
            Some(ElseBranch::Block(block)) => {
                self.line("else");
                self.indented(|printer| printer.block(block));
            }
        }
    }

    /// Печатает выражение после `prefix`. Только `match` занимает несколько строк.
    fn expression_lines(&mut self, prefix: &str, expression: &Expression) {
        let ExpressionKind::Match(match_expression) = &expression.kind else {
            self.line(&format!("{prefix}{}", render_top_level(expression)));
            return;
        };

        self.line(&format!(
            "{prefix}match ({})",
            render_scrutinees(match_expression)
        ));
        self.indented(|printer| {
            for arm in &match_expression.arms {
                let pattern = render_arm_pattern(arm);
                match &arm.body {
                    MatchArmBody::Expression(body) => {
                        printer.expression_lines(&format!("{pattern} => "), body);
                    }
                    MatchArmBody::Block(block) => {
                        printer.line(&format!("{pattern} =>"));
                        printer.indented(|inner| inner.block(block));
                    }
                }
            }
        });
    }
}

fn render_variant(variant: &EnumVariant) -> String {
    if variant.payload.is_empty() {
        return format!("variant {}", variant.name.text);
    }
    let fields: Vec<String> = variant
        .payload
        .iter()
        .map(|field| match &field.name {
            Some(name) => format!("{} {}", render_type(&field.type_reference), name.text),
            None => render_type(&field.type_reference),
        })
        .collect();
    format!("variant {}({})", variant.name.text, fields.join(", "))
}

fn render_function_signature(declaration: &FunctionDeclaration) -> String {
    let cleanup = if declaration.is_cleanup {
        "cleanup "
    } else {
        ""
    };
    let kernel = declaration.kernel.as_ref().map_or(String::new(), |kernel| {
        let sizes: Vec<String> = kernel.group_size.iter().map(u32::to_string).collect();
        format!("kernel({}) ", sizes.join(", "))
    });
    let shader = declaration.shader.as_ref().map_or(String::new(), |shader| {
        let mut settings = Vec::new();
        if let Some(instance) = &shader.instance {
            settings.push(format!("instance: {}", instance.text));
        }
        if shader.blending != Blending::default() {
            settings.push(format!("blend: {}", shader.blending.keyword()));
        }
        if shader.faces != Faces::default() {
            settings.push(format!("faces: {}", shader.faces.keyword()));
        }
        if settings.is_empty() {
            format!("{} ", shader.stage.keyword())
        } else {
            format!("{}({}) ", shader.stage.keyword(), settings.join(", "))
        }
    });
    let operator = declaration.operator.map_or(String::new(), |operator| {
        format!("operator({}) ", operator.operator.symbol())
    });
    let effects: String = std::iter::once(kernel)
        .chain(std::iter::once(shader))
        .chain(std::iter::once(operator))
        .chain(std::iter::once(cleanup.to_string()))
        .chain(
            declaration
                .effects
                .iter()
                .map(|effect| format!("{} ", effect.kind.keyword())),
        )
        .collect();
    let kind = match declaration.kind {
        FunctionKind::Function => "function",
        FunctionKind::Task => "task",
        FunctionKind::Test => {
            let stops = if declaration.expects_stop {
                " stops"
            } else {
                ""
            };
            return format!("test {}{stops}", declaration.name.text);
        }
        FunctionKind::Benchmark => return format!("benchmark {}", declaration.name.text),
    };
    let receiver = declaration.receiver.map(|receiver| {
        let passing = receiver
            .passing
            .map_or(String::new(), |mode| format!("{} ", mode.keyword()));
        format!("{passing}this")
    });
    let parameters: Vec<String> = receiver
        .into_iter()
        .chain(declaration.parameters.iter().map(|parameter| {
            let passing = parameter
                .passing
                .map_or(String::new(), |mode| format!("{} ", mode.keyword()));
            format!(
                "{passing}{} {}",
                render_type(&parameter.type_reference),
                parameter.name.text
            )
        }))
        .collect();
    format!(
        "{effects}{kind} {} {}{}({})",
        render_type(&declaration.return_type),
        declaration.name.text,
        render_type_parameters(&declaration.type_parameters),
        parameters.join(", ")
    )
}
