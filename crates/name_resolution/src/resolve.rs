//! Второй проход: сигнатуры и тела объявлений, команды, выражения и шаблоны `match`.

use diagnostics::codes;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use source_files::FileId;
use syntax_tree::{
    Block, ElseBranch, Expression, ExpressionKind, FunctionDeclaration, IfStatement, Item,
    ItemKind, MatchArmBody, MatchExpression, Name, Pattern, PatternKind, Statement, StatementKind,
    TypeParameterDeclaration, TypeReference,
};

use crate::Resolution;
use crate::builtins::HARDWARE_PERMISSIONS;
use crate::naming::{NamingStyle, most_similar_name};
use crate::resolver::{PathPosition, Resolver};
use crate::symbols::SymbolKind;

impl Resolver<'_> {
    pub(crate) fn resolve_bodies(&mut self) {
        let files = self.files;
        for (index, file) in files.iter().enumerate() {
            if self.file_modules[index].is_none() {
                continue;
            }
            self.current_file = FileId(index);
            for item in &file.tree.items {
                self.resolve_item(item);
            }
            self.report_unused_imports();
        }
    }

    fn report_unused_imports(&mut self) {
        let unused: Vec<(String, source_files::Span)> = self.imports[self.current_file.0]
            .values()
            .filter(|import| !import.is_used)
            .map(|import| (import.path.clone(), import.span))
            .collect();
        for (path, span) in unused {
            self.warning(
                codes::UNUSED_IMPORT,
                span,
                format!("import `{path}` is never used"),
                Some("remove the import".to_string()),
            );
        }
    }

    // ----- Объявления -----

    fn resolve_item(&mut self, item: &Item) {
        match &item.kind {
            ItemKind::Import(_) => {}
            ItemKind::Struct(declaration) => {
                self.push_scope();
                self.declare_type_parameters(&declaration.type_parameters);
                let mut seen = MemberNames::new("field", &declaration.name.text);
                for field in &declaration.fields {
                    self.resolve_type(&field.type_reference);
                    self.check_naming(&field.name, NamingStyle::CamelCase, "field name");
                    seen.check(self, &field.name);
                    if let Some(default) = &field.default {
                        self.resolve_expression(default);
                    }
                }
                self.pop_scope();
            }
            ItemKind::Enum(declaration) => {
                self.push_scope();
                self.declare_type_parameters(&declaration.type_parameters);
                for variant in &declaration.variants {
                    let mut seen = MemberNames::new("field", &variant.name.text);
                    for field in &variant.payload {
                        self.resolve_type(&field.type_reference);
                        if let Some(name) = &field.name {
                            self.check_naming(name, NamingStyle::CamelCase, "field name");
                            seen.check(self, name);
                        }
                    }
                }
                self.pop_scope();
            }
            ItemKind::TypeAlias(declaration) => {
                self.push_scope();
                self.declare_type_parameters(&declaration.type_parameters);
                self.resolve_type(&declaration.aliased_type);
                self.pop_scope();
            }
            ItemKind::Constant(declaration) => {
                self.resolve_type(&declaration.type_reference);
                self.resolve_expression(&declaration.value);
            }
            ItemKind::Function(declaration) => self.resolve_function(declaration),
            ItemKind::Contract(declaration) => {
                for method in &declaration.methods {
                    self.resolve_contract_method(method);
                }
            }
            ItemKind::Extend(declaration) => {
                for contract in &declaration.contracts {
                    self.resolve_contract(contract);
                }
                // Параметры типа из `extend Box<T>` видны во всех методах блока.
                self.push_scope();
                self.declare_type_parameters(&declaration.type_parameters);
                for method in &declaration.methods {
                    if let ItemKind::Function(function) = &method.kind {
                        self.resolve_function(function);
                    }
                }
                self.pop_scope();
            }
            ItemKind::Registers(declaration) => {
                let mut seen_registers = MemberNames::new("register", &declaration.name.text);
                for register in &declaration.registers {
                    self.resolve_type(&register.type_reference);
                    self.check_naming(&register.name, NamingStyle::CamelCase, "register name");
                    seen_registers.check(self, &register.name);

                    let mut seen_bits = MemberNames::new("bit field", &register.name.text);
                    for field in &register.fields {
                        self.check_naming(&field.name, NamingStyle::CamelCase, "bit field name");
                        seen_bits.check(self, &field.name);
                    }
                }
            }
            ItemKind::HardwarePermissions(permissions) => {
                let mut seen = MemberNames::new("permission", "hardware_permissions");
                for permission in permissions {
                    if HARDWARE_PERMISSIONS.contains(&permission.text.as_str()) {
                        seen.check(self, permission);
                        continue;
                    }
                    let help = most_similar_name(&permission.text, HARDWARE_PERMISSIONS)
                        .map(|similar| format!("did you mean `{similar}`?"))
                        .unwrap_or_else(|| {
                            format!("known permissions: {}", HARDWARE_PERMISSIONS.join(", "))
                        });
                    self.error(
                        codes::UNKNOWN_PERMISSION,
                        permission.span,
                        format!("unknown hardware permission `{}`", permission.text),
                        Some(help),
                    );
                }
            }
        }
    }

    fn resolve_function(&mut self, declaration: &FunctionDeclaration) {
        // Параметры типа видны уже в типе результата: `function T Max<T>(T a, T b)`.
        self.push_scope();
        self.declare_type_parameters(&declaration.type_parameters);
        self.resolve_type(&declaration.return_type);

        self.push_scope();
        if let Some(receiver) = &declaration.receiver {
            let this = Name {
                text: "this".to_string(),
                span: receiver.span,
            };
            self.declare_local(&this, SymbolKind::Receiver, false);
        }
        // Параметры обработчика прерывания задаёт процессор: не нужны — не беда.
        let is_interrupt_handler = declaration
            .effects
            .iter()
            .any(|effect| effect.kind == syntax_tree::EffectKind::InterruptHandler);
        for parameter in &declaration.parameters {
            self.resolve_type(&parameter.type_reference);
            self.declare_local(
                &parameter.name,
                SymbolKind::Parameter,
                !is_interrupt_handler,
            );
        }
        self.loop_depth = 0;
        self.resolve_block(&declaration.body);
        self.pop_scope();
        self.pop_scope();
    }

    /// Подпись метода контракта: тела нет, поэтому параметры не бывают «неиспользованными».
    /// Параметры типа метода (`function T Pick<Comparable T>(this, T a, T b)`) видны в его
    /// подписи.
    fn resolve_contract_method(&mut self, declaration: &FunctionDeclaration) {
        if declaration.receiver.is_none() {
            self.error(
                codes::INVALID_CONTRACT,
                declaration.name.span,
                format!(
                    "method `{}` of a contract must take `this`",
                    declaration.name.text
                ),
                Some(
                    "a contract describes what a value can do: `function float32 Area(this)`"
                        .to_string(),
                ),
            );
        }
        self.push_scope();
        self.declare_type_parameters(&declaration.type_parameters);
        self.resolve_type(&declaration.return_type);
        if let Some(receiver) = &declaration.receiver {
            let this = Name {
                text: "this".to_string(),
                span: receiver.span,
            };
            self.declare_local(&this, SymbolKind::Receiver, false);
        }
        for parameter in &declaration.parameters {
            self.resolve_type(&parameter.type_reference);
            self.declare_local(&parameter.name, SymbolKind::Parameter, false);
        }
        self.pop_scope();
    }

    fn declare_type_parameters(&mut self, type_parameters: &[TypeParameterDeclaration]) {
        for type_parameter in type_parameters {
            for contract in &type_parameter.contracts {
                self.resolve_contract(contract);
            }
            self.declare_local(&type_parameter.name, SymbolKind::TypeParameter, false);
        }
    }

    // ----- Типы -----

    fn resolve_type(&mut self, type_reference: &TypeReference) {
        if let Some(function) = &type_reference.function {
            self.resolve_type(&function.return_type);
            for (_, parameter) in &function.parameters {
                self.resolve_type(parameter);
            }
            return;
        }
        let segments: Vec<&Name> = type_reference.path.segments.iter().collect();
        if let Some((symbol, consumed)) = self.resolve_path(&segments, PathPosition::Type) {
            let kind = self.kind_of(symbol);
            if type_reference.is_dynamic {
                if kind != SymbolKind::Contract {
                    self.error(
                        codes::WRONG_KIND_OF_NAME,
                        type_reference.path.span,
                        format!(
                            "`dynamic` needs a contract, but `{}` is {} {}",
                            type_reference.path.to_dotted_string(),
                            article(kind.description()),
                            kind.description()
                        ),
                        Some("write `dynamic Shape`, where `Shape` is a `contract`".to_string()),
                    );
                }
            } else if !kind.is_type() {
                self.error(
                    codes::WRONG_KIND_OF_NAME,
                    type_reference.path.span,
                    format!(
                        "`{}` is {} {}, not a type",
                        type_reference.path.to_dotted_string(),
                        article(kind.description()),
                        kind.description()
                    ),
                    None,
                );
            } else if let Some(extra) = segments.get(consumed) {
                self.error(
                    codes::UNKNOWN_TYPE,
                    extra.span,
                    format!(
                        "`{}` has no nested type `{}`",
                        self.symbol(symbol).name,
                        extra.text
                    ),
                    None,
                );
            }
        }
        for argument in &type_reference.arguments {
            self.resolve_type(argument);
        }
    }

    // ----- Команды -----

    fn resolve_block(&mut self, block: &Block) {
        self.push_scope();
        for statement in &block.statements {
            self.resolve_statement(statement);
        }
        self.pop_scope();
    }

    fn resolve_statement(&mut self, statement: &Statement) {
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                if let Some(declared_type) = &declaration.declared_type {
                    self.resolve_type(declared_type);
                }
                // Значение разбирается до объявления: в `let count = count + 1` справа
                // может стоять только другое, уже объявленное имя.
                self.resolve_expression(&declaration.initializer);
                // `let _ = try frame.NewArray(64, padding)`: значение вычисляется, но имени
                // ему не нужно.
                if declaration.name.text == "_" && !declaration.is_mutable {
                    return;
                }
                self.declare_local(
                    &declaration.name,
                    SymbolKind::Variable {
                        is_mutable: declaration.is_mutable,
                    },
                    true,
                );
            }
            StatementKind::Assignment { target, value, .. } => {
                self.resolve_expression(target);
                self.resolve_expression(value);
            }
            StatementKind::Expression(expression) => self.resolve_expression(expression),
            StatementKind::If(if_statement) => self.resolve_if(if_statement),
            StatementKind::For(for_statement) => {
                self.resolve_expression(&for_statement.iterable);
                if let Some(maximum) = &for_statement.maximum_iterations {
                    self.resolve_expression(maximum);
                }
                self.push_scope();
                if let Some(declared_type) = &for_statement.variable.declared_type {
                    self.resolve_type(declared_type);
                }
                // `for (let _ in 0..times)`: номер шага не нужен, имени нет.
                if for_statement.variable.name.text != "_" {
                    self.declare_local(
                        &for_statement.variable.name,
                        SymbolKind::LoopVariable,
                        true,
                    );
                }
                self.resolve_loop_body(&for_statement.body);
                self.pop_scope();
            }
            StatementKind::While(while_statement) => {
                self.resolve_expression(&while_statement.condition);
                if let Some(maximum_iterations) = &while_statement.maximum_iterations {
                    self.resolve_expression(maximum_iterations);
                }
                self.resolve_loop_body(&while_statement.body);
            }
            StatementKind::Loop(body) => self.resolve_loop_body(body),
            StatementKind::Return(value) => {
                if let Some(value) = value {
                    self.resolve_expression(value);
                }
            }
            StatementKind::Break | StatementKind::Continue => {
                if self.loop_depth == 0 {
                    let keyword = if statement.kind == StatementKind::Break {
                        "break"
                    } else {
                        "continue"
                    };
                    self.error(
                        codes::OUTSIDE_LOOP,
                        statement.span,
                        format!("`{keyword}` outside of a loop"),
                        None,
                    );
                }
            }
            StatementKind::Hardware(body) | StatementKind::Parallel(body) => {
                self.resolve_block(body)
            }
            StatementKind::Assembly(assembly) => {
                for operand in &assembly.operands {
                    if let Some(value) = &operand.value {
                        self.resolve_expression(value);
                    }
                }
            }
            StatementKind::Region(region) => {
                // Ёмкость считается до появления региона: в ней имя региона ещё не видно.
                self.resolve_expression(&region.capacity);
                if let Some(parent) = &region.parent {
                    self.resolve_expression(parent);
                }
                self.push_scope();
                self.declare_local(&region.name, SymbolKind::Region, true);
                self.resolve_block(&region.body);
                self.pop_scope();
            }
        }
    }

    fn resolve_loop_body(&mut self, body: &Block) {
        self.loop_depth += 1;
        self.resolve_block(body);
        self.loop_depth -= 1;
    }

    fn resolve_if(&mut self, if_statement: &IfStatement) {
        self.resolve_expression(&if_statement.condition);
        self.resolve_block(&if_statement.then_block);
        match &if_statement.else_branch {
            Some(ElseBranch::If(else_if)) => self.resolve_if(else_if),
            Some(ElseBranch::Block(block)) => self.resolve_block(block),
            None => {}
        }
    }

    // ----- Выражения -----

    fn resolve_expression(&mut self, expression: &Expression) {
        match &expression.kind {
            ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_) => {}
            ExpressionKind::Name(_) | ExpressionKind::Member { .. } => {
                self.resolve_member_chain(expression);
            }
            ExpressionKind::Call {
                callee,
                type_arguments,
                arguments,
            } => {
                if let Some(segments) = name_chain(callee) {
                    let resolved = self.resolve_path(&segments, PathPosition::Value);
                    if let Some((symbol, consumed)) = resolved
                        && consumed == segments.len()
                        && self.kind_of(symbol).is_type()
                    {
                        let name = self.symbol(symbol).name.clone();
                        self.error(
                            codes::NOT_CALLABLE,
                            callee.span,
                            format!("`{name}` is a type, so it cannot be called"),
                            Some(format!(
                                "values of a type are created with braces: `{name}{{...}}`"
                            )),
                        );
                    }
                } else {
                    self.resolve_expression(callee);
                }
                for type_argument in type_arguments {
                    self.resolve_type(type_argument);
                }
                for argument in arguments {
                    self.resolve_expression(&argument.value);
                }
            }
            ExpressionKind::Index { object, index } => {
                self.resolve_expression(object);
                self.resolve_expression(index);
            }
            ExpressionKind::Unary { operand, .. } => self.resolve_expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.resolve_expression(left);
                self.resolve_expression(right);
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.resolve_expression(condition);
                self.resolve_expression(when_true);
                self.resolve_expression(when_false);
            }
            ExpressionKind::Try(inner) | ExpressionKind::Parenthesized(inner) => {
                self.resolve_expression(inner);
            }
            ExpressionKind::ValueLiteral {
                type_reference,
                fields,
            } => {
                self.resolve_type(type_reference);
                for field in fields {
                    self.resolve_expression(&field.value);
                }
            }
            ExpressionKind::Success(value) => {
                if let Some(value) = value {
                    self.resolve_expression(value);
                }
            }
            ExpressionKind::Failure(value) => self.resolve_expression(value),
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.resolve_expression(element);
                }
            }
            ExpressionKind::TextTemplate(parts) => {
                for value in ExpressionKind::template_values(parts) {
                    self.resolve_expression(value);
                }
            }
            ExpressionKind::Match(match_expression) => self.resolve_match(match_expression),
            ExpressionKind::Lambda { parameters, body } => {
                // Параметры лямбды — новая область; свободные имена тела видят внешние
                // локальные (захват). Типы параметров задаст проверка типов.
                self.push_scope();
                for parameter in parameters {
                    self.declare_local(parameter, SymbolKind::Parameter, true);
                }
                match body.as_ref() {
                    syntax_tree::LambdaBody::Expression(expression) => {
                        self.resolve_expression(expression);
                    }
                    syntax_tree::LambdaBody::Block(block) => self.resolve_block(block),
                }
                self.pop_scope();
            }
            ExpressionKind::This => self.resolve_this(expression.span),
        }
    }

    /// `count`, `state.buttons`, `InputEvent.WindowLostFocus`, `engine.math.Pi`.
    /// Если цепочка начинается не с имени (`Load().header`), разбирается её начало.
    fn resolve_member_chain(&mut self, expression: &Expression) {
        match name_chain(expression) {
            Some(segments) => {
                self.resolve_path(&segments, PathPosition::Value);
            }
            None => {
                if let ExpressionKind::Member { object, .. } = &expression.kind {
                    self.resolve_expression(object);
                }
            }
        }
    }

    // ----- match -----

    fn resolve_match(&mut self, match_expression: &MatchExpression) {
        for scrutinee in &match_expression.scrutinees {
            self.resolve_expression(scrutinee);
        }
        for arm in &match_expression.arms {
            // Переменные шаблона видны только в своей ветке.
            self.push_scope();
            self.resolve_pattern(&arm.pattern);
            if let Some(guard) = &arm.guard {
                self.resolve_expression(guard);
            }
            match &arm.body {
                MatchArmBody::Expression(expression) => self.resolve_expression(expression),
                MatchArmBody::Block(block) => self.resolve_block(block),
            }
            self.pop_scope();
        }
    }

    /// В шаблоне имя со строчной буквы — новая переменная (`keyCode`), с заглавной — вариант
    /// перечисления (`WindowLostFocus`) или константа (`MaximumSpeed`). Что именно, решит
    /// проверка типов: только она знает тип разбираемого значения.
    fn resolve_pattern(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Wildcard => {}
            PatternKind::Literal(expression) => self.resolve_expression(expression),
            PatternKind::Name(path) => {
                if let [name] = path.segments.as_slice() {
                    if starts_with_lowercase(&name.text) {
                        self.declare_local(name, SymbolKind::PatternBinding, true);
                    } else {
                        let constant = self.find_constant(&name.text);
                        self.record(name.span, Resolution::VariantOfMatchedValue { constant });
                    }
                } else {
                    let segments: Vec<&Name> = path.segments.iter().collect();
                    self.resolve_path(&segments, PathPosition::Value);
                }
            }
            PatternKind::Constructor { path, arguments } => {
                if let [name] = path.segments.as_slice() {
                    self.record(
                        name.span,
                        Resolution::VariantOfMatchedValue { constant: None },
                    );
                } else {
                    let segments: Vec<&Name> = path.segments.iter().collect();
                    self.resolve_path(&segments, PathPosition::Value);
                }
                for argument in arguments {
                    self.resolve_pattern(argument);
                }
            }
            PatternKind::Tuple(parts) => {
                for part in parts {
                    self.resolve_pattern(part);
                }
            }
            PatternKind::Alternatives(choices) => {
                for choice in choices {
                    if let Some(name) = first_binding(choice) {
                        self.error(
                            codes::INVALID_PATTERN,
                            name.span,
                            format!(
                                "a pattern with `|` cannot name values, but `{}` is a new name",
                                name.text
                            ),
                            Some(
                                "use `_` here, or write a separate arm for each pattern"
                                    .to_string(),
                            ),
                        );
                    }
                    self.resolve_pattern(choice);
                }
            }
        }
    }
}

/// Первая новая переменная шаблона (имя со строчной буквы).
fn first_binding(pattern: &Pattern) -> Option<&Name> {
    match &pattern.kind {
        PatternKind::Name(path) => match path.segments.as_slice() {
            [name] if starts_with_lowercase(&name.text) => Some(name),
            _ => None,
        },
        PatternKind::Constructor { arguments, .. }
        | PatternKind::Tuple(arguments)
        | PatternKind::Alternatives(arguments) => arguments.iter().find_map(first_binding),
        PatternKind::Wildcard | PatternKind::Literal(_) => None,
    }
}

/// Проверка, что поля, регистры или разрешения внутри одного объявления не повторяются.
struct MemberNames<'a> {
    what: &'static str,
    owner: &'a str,
    first_declarations: HashMap<String, source_files::Span>,
}

impl<'a> MemberNames<'a> {
    fn new(what: &'static str, owner: &'a str) -> Self {
        MemberNames {
            what,
            owner,
            first_declarations: HashMap::new(),
        }
    }

    fn check(&mut self, resolver: &mut Resolver, name: &Name) {
        match self.first_declarations.entry(name.text.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(name.span);
            }
            Entry::Occupied(entry) => {
                let first = resolver.describe_location(resolver.location(*entry.get()));
                resolver.error(
                    codes::DUPLICATE_DECLARATION,
                    name.span,
                    format!(
                        "{} `{}` is declared twice in `{}`",
                        self.what, name.text, self.owner
                    ),
                    Some(format!("the first declaration is at {first}")),
                );
            }
        }
    }
}

/// Имена через точку, если выражение состоит только из них: `engine.math.Pi` → [engine, math, Pi].
fn name_chain(expression: &Expression) -> Option<Vec<&Name>> {
    match &expression.kind {
        ExpressionKind::Name(name) => Some(vec![name]),
        ExpressionKind::Member { object, member } => {
            let mut chain = name_chain(object)?;
            chain.push(member);
            Some(chain)
        }
        _ => None,
    }
}

fn starts_with_lowercase(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|character| character.is_ascii_lowercase())
}

/// «a function», «an enum variant».
fn article(description: &str) -> &'static str {
    if description.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    }
}
