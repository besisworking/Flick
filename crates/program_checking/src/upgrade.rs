//! Канонические кодмоды: `flick fix --upgrade` приводит код к канону синтаксиса 1.2
//! (`x = x + y` → `x += y`, `match` → тернарник, лишний `T.From`) и сокращает код волны 3
//! (именованная функция-значение → лямбда прямо в вызове). Правки применяются только
//! по `--upgrade`, новых предупреждений по умолчанию нет.

use std::collections::{HashMap, HashSet};

use diagnostics::TextEdit;
use name_resolution::{Location, Resolution, ResolvedProgram, SymbolId};
use parser::ParsedFile;
use source_files::{FileId, SourceFile, Span};
use syntax_tree::{
    BinaryOperator, Block, ElseBranch, Expression, ExpressionKind, FunctionKind, ItemKind,
    MatchArmBody, MatchExpression, PatternKind, Statement, StatementKind,
};
use type_checking::{Type, TypedProgram};

/// Правки канонизации по файлам: `(номер файла, замена)`.
pub fn canonical_upgrades(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    program: &ResolvedProgram,
    typed: &TypedProgram,
) -> Vec<(usize, TextEdit)> {
    let mut edits = Vec::new();
    for (index, (source, file)) in source_files.iter().zip(parsed).enumerate() {
        for item in &file.tree.items {
            match &item.kind {
                ItemKind::Function(function) => {
                    walk_block(source, index, typed, &function.body, &mut edits);
                }
                ItemKind::Extend(extend) => {
                    for method in &extend.methods {
                        if let ItemKind::Function(function) = &method.kind {
                            walk_block(source, index, typed, &function.body, &mut edits);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    upgrade_function_values(source_files, parsed, program, &mut edits);
    edits
}

fn walk_block(
    source: &SourceFile,
    index: usize,
    typed: &TypedProgram,
    block: &Block,
    edits: &mut Vec<(usize, TextEdit)>,
) {
    for statement in &block.statements {
        upgrade_assignment(source, index, statement, edits);
        match &statement.kind {
            StatementKind::If(if_statement) => {
                walk_block(source, index, typed, &if_statement.then_block, edits);
                match &if_statement.else_branch {
                    Some(ElseBranch::Block(block)) => {
                        walk_block(source, index, typed, block, edits)
                    }
                    Some(ElseBranch::If(inner)) => {
                        walk_block(source, index, typed, &inner.then_block, edits);
                        if let Some(ElseBranch::Block(block)) = &inner.else_branch {
                            walk_block(source, index, typed, block, edits);
                        }
                    }
                    None => {}
                }
                walk_expression(source, index, typed, &if_statement.condition, edits);
            }
            StatementKind::For(for_statement) => {
                walk_block(source, index, typed, &for_statement.body, edits);
            }
            StatementKind::While(while_statement) => {
                walk_block(source, index, typed, &while_statement.body, edits);
                walk_expression(source, index, typed, &while_statement.condition, edits);
            }
            StatementKind::Loop(block)
            | StatementKind::Hardware(block)
            | StatementKind::Parallel(block) => walk_block(source, index, typed, block, edits),
            StatementKind::Region(region) => walk_block(source, index, typed, &region.body, edits),
            StatementKind::Expression(expression) => {
                walk_expression(source, index, typed, expression, edits);
            }
            StatementKind::Assignment {
                operator: None,
                value,
                ..
            } => {
                // Тип места фиксирован его объявлением: лишний `T.From` справа не нужен.
                // Только обычное присваивание: у составного (`+=`) правая часть пока не
                // расширяется неявно, поэтому `T.From` там ещё нужен.
                upgrade_from(source, index, typed, value, edits);
                walk_expression(source, index, typed, value, edits);
            }
            StatementKind::Assignment { value, .. } => {
                walk_expression(source, index, typed, value, edits);
            }
            StatementKind::VariableDeclaration(declaration) => {
                // Только с явным типом: без него `T.From` задаёт вывод типа переменной.
                if declaration.declared_type.is_some() {
                    upgrade_from(source, index, typed, &declaration.initializer, edits);
                }
                walk_expression(source, index, typed, &declaration.initializer, edits);
            }
            StatementKind::Return(Some(expression)) => {
                // Тип результата функции фиксирован подписью: лишний `T.From` не нужен.
                upgrade_from(source, index, typed, expression, edits);
                walk_expression(source, index, typed, expression, edits);
            }
            _ => {}
        }
    }
}

/// В выражениях ищем `match` с блоками-ветвями (в них тоже бывают присваивания).
fn walk_expression(
    source: &SourceFile,
    index: usize,
    typed: &TypedProgram,
    expression: &Expression,
    edits: &mut Vec<(usize, TextEdit)>,
) {
    match &expression.kind {
        ExpressionKind::Match(match_expression) => {
            upgrade_match(source, index, expression, match_expression, edits);
            for arm in &match_expression.arms {
                if let MatchArmBody::Block(block) = &arm.body {
                    walk_block(source, index, typed, block, edits);
                }
            }
        }
        ExpressionKind::Binary { left, right, .. } => {
            walk_expression(source, index, typed, left, edits);
            walk_expression(source, index, typed, right, edits);
        }
        ExpressionKind::Parenthesized(inner) | ExpressionKind::Try(inner) => {
            walk_expression(source, index, typed, inner, edits);
        }
        _ => {}
    }
}

/// Лишний `T.From(x)` в позиции с фиксированным типом (присваивание месту типа `T`, `return`
/// функции типа `T`, объявление с явным типом `T`): после неявного расширения (2.6) не нужен.
/// Удаляем, только если `x` расширяется до `T` без потерь и аргумент простой (без изменения
/// приоритета). Позиции с выводом типа (`let y = T.From(x)`, обобщённый аргумент) не трогаем.
fn upgrade_from(
    source: &SourceFile,
    index: usize,
    typed: &TypedProgram,
    expression: &Expression,
    edits: &mut Vec<(usize, TextEdit)>,
) {
    let ExpressionKind::Call {
        callee, arguments, ..
    } = &expression.kind
    else {
        return;
    };
    let ExpressionKind::Member { member, .. } = &callee.kind else {
        return;
    };
    if member.text != "From" || arguments.len() != 1 {
        return;
    }
    let file = FileId(index);
    let call_location = Location {
        file,
        span: expression.span,
    };
    let Some(Type::Primitive(target)) = typed.expression_types.get(&call_location) else {
        return;
    };
    let argument = &arguments[0].value;
    let argument_location = Location {
        file,
        span: argument.span,
    };
    let Some(Type::Primitive(source_primitive)) = typed.expression_types.get(&argument_location)
    else {
        return;
    };
    if !source_primitive.converts_losslessly_to(*target) || !is_simple_argument(argument) {
        return;
    }
    edits.push((
        index,
        TextEdit {
            span: expression.span,
            replacement: source.slice(argument.span).to_string(),
            file: None,
        },
    ));
}

/// Аргумент без риска изменить приоритет при подстановке вместо `T.From(...)`: имя, поле,
/// элемент, вызов, литерал, скобки. Двоичные/условные/унарные выражения не трогаем.
fn is_simple_argument(expression: &Expression) -> bool {
    matches!(
        expression.kind,
        ExpressionKind::Name(_)
            | ExpressionKind::This
            | ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::BooleanLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::Member { .. }
            | ExpressionKind::Index { .. }
            | ExpressionKind::Call { .. }
            | ExpressionKind::Parenthesized(_)
    )
}

fn upgrade_assignment(
    source: &SourceFile,
    index: usize,
    statement: &Statement,
    edits: &mut Vec<(usize, TextEdit)>,
) {
    let StatementKind::Assignment {
        target,
        operator: None,
        value,
    } = &statement.kind
    else {
        return;
    };
    let ExpressionKind::Binary {
        operator,
        left,
        right,
    } = &value.kind
    else {
        return;
    };
    if !is_compound_operator(*operator)
        || source.slice(target.span) != source.slice(left.span)
        || !is_simple_place(target)
    {
        return;
    }
    let replacement = format!(
        "{} {}= {}",
        source.slice(target.span),
        operator.symbol(),
        source.slice(right.span)
    );
    edits.push((
        index,
        TextEdit {
            span: statement.span,
            replacement,
            file: None,
        },
    ));
}

/// `match (b) { true => a  false => c }` → `b ? a : c`: один разбираемый `boolean`, две ветви
/// без стражей с телами-выражениями (не вложенными тернарниками).
fn upgrade_match(
    source: &SourceFile,
    index: usize,
    expression: &Expression,
    match_expression: &MatchExpression,
    edits: &mut Vec<(usize, TextEdit)>,
) {
    if match_expression.scrutinees.len() != 1 || match_expression.arms.len() != 2 {
        return;
    }
    let scrutinee = &match_expression.scrutinees[0];
    let mut when_true = None;
    let mut when_false = None;
    for arm in &match_expression.arms {
        if arm.guard.is_some() {
            return;
        }
        let MatchArmBody::Expression(body) = &arm.body else {
            return;
        };
        if matches!(body.kind, ExpressionKind::Conditional { .. }) {
            return;
        }
        let PatternKind::Literal(literal) = &arm.pattern.kind else {
            return;
        };
        match literal.kind {
            ExpressionKind::BooleanLiteral(true) => when_true = Some(body),
            ExpressionKind::BooleanLiteral(false) => when_false = Some(body),
            _ => return,
        }
    }
    let (Some(true_body), Some(false_body)) = (when_true, when_false) else {
        return;
    };
    let replacement = format!(
        "{} ? {} : {}",
        source.slice(scrutinee.span),
        source.slice(true_body.span),
        source.slice(false_body.span)
    );
    edits.push((
        index,
        TextEdit {
            span: expression.span,
            replacement,
            file: None,
        },
    ));
}

fn is_compound_operator(operator: BinaryOperator) -> bool {
    matches!(
        operator,
        BinaryOperator::Add
            | BinaryOperator::Subtract
            | BinaryOperator::Multiply
            | BinaryOperator::Divide
            | BinaryOperator::Remainder
            | BinaryOperator::BitwiseAnd
            | BinaryOperator::BitwiseOr
            | BinaryOperator::BitwiseXor
            | BinaryOperator::ShiftLeft
            | BinaryOperator::ShiftRight
    )
}

/// Простое место: имя, поле или элемент без вызовов и `try` внутри (иначе однократное
/// вычисление места в составном присваивании изменило бы число вызовов).
fn is_simple_place(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Name(_) => true,
        ExpressionKind::Member { object, .. } => is_simple_place(object),
        ExpressionKind::Index { object, index } => {
            is_simple_place(object) && !has_side_effects(index)
        }
        _ => false,
    }
}

fn has_side_effects(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Call { .. } | ExpressionKind::Try(_) => true,
        ExpressionKind::Member { object, .. } => has_side_effects(object),
        ExpressionKind::Index { object, index } => {
            has_side_effects(object) || has_side_effects(index)
        }
        ExpressionKind::Binary { left, right, .. } => {
            has_side_effects(left) || has_side_effects(right)
        }
        ExpressionKind::Parenthesized(inner) => has_side_effects(inner),
        _ => false,
    }
}

/// Кодмод волны 3: именованная функция, которая используется только как значение-аргумент
/// вызова (`SortBy(values, Closer)`), а её тело — один `return` выражения над параметрами,
/// заменяется лямбдой прямо в вызове: `(first, second) => first.depth < second.depth`;
/// объявление удаляется. Условия безопасности: обычная функция без получателя, параметров
/// типа и документирующего комментария; все параметры `shared`; тело — один `return`
/// простого выражения, имена в нём — только параметры (без захватов, вызовов и `try`).
fn upgrade_function_values(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    program: &ResolvedProgram,
    edits: &mut Vec<(usize, TextEdit)>,
) {
    // Кандидаты: (символ, файл объявления, диапазон объявления, имена параметров, тело).
    let mut candidates: Vec<(SymbolId, usize, Span, Vec<String>, Span)> = Vec::new();
    for (index, file) in parsed.iter().enumerate() {
        for item in &file.tree.items {
            let ItemKind::Function(function) = &item.kind else {
                continue;
            };
            if item.documentation.is_some()
                || function.kind != FunctionKind::Function
                || function.receiver.is_some()
                || !function.type_parameters.is_empty()
                || function.kernel.is_some()
                || function.shader.is_some()
                || function.operator.is_some()
                || function.is_cleanup
                || function.expects_stop
                || function
                    .parameters
                    .iter()
                    .any(|parameter| parameter.passing.is_some())
            {
                continue;
            }
            let [statement] = function.body.statements.as_slice() else {
                continue;
            };
            let StatementKind::Return(Some(expression)) = &statement.kind else {
                continue;
            };
            let Some(symbol) = declared_symbol(program, FileId(index), function.name.span) else {
                continue;
            };
            let mut parameter_symbols = HashSet::new();
            let mut names = Vec::new();
            for parameter in &function.parameters {
                if let Some(param_symbol) =
                    declared_symbol(program, FileId(index), parameter.name.span)
                {
                    parameter_symbols.insert(param_symbol);
                    names.push(parameter.name.text.clone());
                }
            }
            if !only_parameters(expression, program, FileId(index), &parameter_symbols) {
                continue;
            }
            candidates.push((symbol, index, item.span, names, expression.span));
        }
    }
    if candidates.is_empty() {
        return;
    }
    // Перепись упоминаний: всего и отдельно — аргументами вызова (имя прямо в аргументе).
    let mut total: HashMap<SymbolId, usize> = HashMap::new();
    for resolution in program.resolutions.values() {
        if let Resolution::Reference(symbol) = resolution {
            *total.entry(*symbol).or_default() += 1;
        }
    }
    let mut uses: HashMap<SymbolId, Vec<(usize, Span)>> = HashMap::new();
    for (index, file) in parsed.iter().enumerate() {
        let mut record = |expression: &Expression| {
            let ExpressionKind::Call { arguments, .. } = &expression.kind else {
                return;
            };
            for argument in arguments {
                let ExpressionKind::Name(name) = &argument.value.kind else {
                    continue;
                };
                if let Some(Resolution::Reference(symbol)) = program.resolutions.get(&Location {
                    file: FileId(index),
                    span: name.span,
                }) {
                    uses.entry(*symbol).or_default().push((index, name.span));
                }
            }
        };
        for item in &file.tree.items {
            match &item.kind {
                ItemKind::Function(function) => visit_block(&function.body, &mut record),
                ItemKind::Extend(extend) => {
                    for method in &extend.methods {
                        if let ItemKind::Function(function) = &method.kind {
                            visit_block(&function.body, &mut record);
                        }
                    }
                }
                ItemKind::Constant(constant) => visit_expression(&constant.value, &mut record),
                ItemKind::Struct(declaration) => {
                    for field in &declaration.fields {
                        if let Some(default) = &field.default {
                            visit_expression(default, &mut record);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for (symbol, file, declaration_span, names, body_span) in candidates {
        let Some(use_sites) = uses.get(&symbol) else {
            continue;
        };
        // Только если каждое упоминание — аргумент вызова: ни прямых вызовов, ни сохранений.
        if use_sites.is_empty() || total.get(&symbol).copied().unwrap_or(0) != use_sites.len() {
            continue;
        }
        let lambda = format!(
            "({}) => {}",
            names.join(", "),
            source_files[file].slice(body_span)
        );
        for (use_file, use_span) in use_sites {
            edits.push((
                *use_file,
                TextEdit {
                    span: *use_span,
                    replacement: lambda.clone(),
                    file: None,
                },
            ));
        }
        edits.push((
            file,
            TextEdit {
                span: declaration_span,
                replacement: String::new(),
                file: None,
            },
        ));
    }
}

fn declared_symbol(program: &ResolvedProgram, file: FileId, span: Span) -> Option<SymbolId> {
    match program.resolutions.get(&Location { file, span }) {
        Some(Resolution::Declaration(symbol)) => Some(*symbol),
        _ => None,
    }
}

/// Выражение над одними параметрами: имена — только они, без вызовов, `try` и захватов.
fn only_parameters(
    expression: &Expression,
    program: &ResolvedProgram,
    file: FileId,
    parameters: &HashSet<SymbolId>,
) -> bool {
    match &expression.kind {
        ExpressionKind::Name(name) => matches!(
            program.resolutions.get(&Location { file, span: name.span }),
            Some(Resolution::Reference(symbol)) if parameters.contains(symbol)
        ),
        ExpressionKind::Member { object, .. } => only_parameters(object, program, file, parameters),
        ExpressionKind::Index { object, index } => {
            only_parameters(object, program, file, parameters)
                && only_parameters(index, program, file, parameters)
        }
        ExpressionKind::Binary { left, right, .. } => {
            only_parameters(left, program, file, parameters)
                && only_parameters(right, program, file, parameters)
        }
        ExpressionKind::Unary { operand, .. } => {
            only_parameters(operand, program, file, parameters)
        }
        ExpressionKind::Parenthesized(inner) => only_parameters(inner, program, file, parameters),
        ExpressionKind::Conditional {
            condition,
            when_true,
            when_false,
        } => {
            only_parameters(condition, program, file, parameters)
                && only_parameters(when_true, program, file, parameters)
                && only_parameters(when_false, program, file, parameters)
        }
        ExpressionKind::IntegerLiteral(_)
        | ExpressionKind::FloatLiteral(_)
        | ExpressionKind::BooleanLiteral(_)
        | ExpressionKind::StringLiteral(_) => true,
        _ => false,
    }
}

/// Обход всех выражений блока (для переписи аргументов вызова).
fn visit_block(block: &Block, visit: &mut impl FnMut(&Expression)) {
    for statement in &block.statements {
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                visit_expression(&declaration.initializer, visit)
            }
            StatementKind::Assignment { target, value, .. } => {
                visit_expression(target, visit);
                visit_expression(value, visit);
            }
            StatementKind::Expression(expression) => visit_expression(expression, visit),
            StatementKind::If(if_statement) => {
                visit_expression(&if_statement.condition, visit);
                visit_block(&if_statement.then_block, visit);
                match &if_statement.else_branch {
                    Some(ElseBranch::Block(block)) => visit_block(block, visit),
                    Some(ElseBranch::If(inner)) => {
                        visit_expression(&inner.condition, visit);
                        visit_block(&inner.then_block, visit);
                        if let Some(ElseBranch::Block(block)) = &inner.else_branch {
                            visit_block(block, visit);
                        }
                    }
                    None => {}
                }
            }
            StatementKind::For(for_statement) => {
                visit_expression(&for_statement.iterable, visit);
                if let Some(maximum) = &for_statement.maximum_iterations {
                    visit_expression(maximum, visit);
                }
                visit_block(&for_statement.body, visit);
            }
            StatementKind::While(while_statement) => {
                visit_expression(&while_statement.condition, visit);
                if let Some(maximum) = &while_statement.maximum_iterations {
                    visit_expression(maximum, visit);
                }
                visit_block(&while_statement.body, visit);
            }
            StatementKind::Loop(block)
            | StatementKind::Hardware(block)
            | StatementKind::Parallel(block) => visit_block(block, visit),
            StatementKind::Region(region) => {
                visit_expression(&region.capacity, visit);
                if let Some(parent) = &region.parent {
                    visit_expression(parent, visit);
                }
                visit_block(&region.body, visit);
            }
            StatementKind::Return(Some(expression)) => visit_expression(expression, visit),
            StatementKind::Assembly(assembly) => {
                for operand in &assembly.operands {
                    if let Some(value) = &operand.value {
                        visit_expression(value, visit);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Обход выражения со всеми вложенными (включая ветви `match` и тела лямбд).
fn visit_expression(expression: &Expression, visit: &mut impl FnMut(&Expression)) {
    visit(expression);
    match &expression.kind {
        ExpressionKind::Call {
            callee, arguments, ..
        } => {
            visit_expression(callee, visit);
            for argument in arguments {
                visit_expression(&argument.value, visit);
            }
        }
        ExpressionKind::Binary { left, right, .. } => {
            visit_expression(left, visit);
            visit_expression(right, visit);
        }
        ExpressionKind::Unary { operand, .. } => visit_expression(operand, visit),
        ExpressionKind::Conditional {
            condition,
            when_true,
            when_false,
        } => {
            visit_expression(condition, visit);
            visit_expression(when_true, visit);
            visit_expression(when_false, visit);
        }
        ExpressionKind::Parenthesized(inner) | ExpressionKind::Try(inner) => {
            visit_expression(inner, visit)
        }
        ExpressionKind::Member { object, .. } => visit_expression(object, visit),
        ExpressionKind::Index { object, index } => {
            visit_expression(object, visit);
            visit_expression(index, visit);
        }
        ExpressionKind::ValueLiteral { fields, .. } => {
            for field in fields {
                visit_expression(&field.value, visit);
            }
        }
        ExpressionKind::Success(Some(value)) => visit_expression(value, visit),
        ExpressionKind::Failure(value) => visit_expression(value, visit),
        ExpressionKind::ArrayLiteral(elements) => {
            for element in elements {
                visit_expression(element, visit);
            }
        }
        ExpressionKind::TextTemplate(parts) => {
            for value in ExpressionKind::template_values(parts) {
                visit_expression(value, visit);
            }
        }
        ExpressionKind::Match(match_expression) => {
            for scrutinee in &match_expression.scrutinees {
                visit_expression(scrutinee, visit);
            }
            for arm in &match_expression.arms {
                if let Some(guard) = &arm.guard {
                    visit_expression(guard, visit);
                }
                match &arm.body {
                    MatchArmBody::Expression(expression) => visit_expression(expression, visit),
                    MatchArmBody::Block(block) => visit_block(block, visit),
                }
            }
        }
        ExpressionKind::Lambda { body, .. } => match body.as_ref() {
            syntax_tree::LambdaBody::Expression(expression) => visit_expression(expression, visit),
            syntax_tree::LambdaBody::Block(block) => visit_block(block, visit),
        },
        _ => {}
    }
}
