//! Канонические кодмоды (пакет 2.8): `flick fix --upgrade` приводит код к канону синтаксиса
//! 1.2. Пока — `x = x + y` → `x += y`: только когда левая часть значения — то же простое
//! место (без вызовов и `try`), что и цель, иначе однократное вычисление места изменило бы
//! смысл. Правки применяются только по `--upgrade`, новых предупреждений по умолчанию нет.

use diagnostics::TextEdit;
use name_resolution::Location;
use parser::ParsedFile;
use source_files::{FileId, SourceFile};
use syntax_tree::{
    BinaryOperator, Block, ElseBranch, Expression, ExpressionKind, ItemKind, MatchArmBody,
    MatchExpression, PatternKind, Statement, StatementKind,
};
use type_checking::{Type, TypedProgram};

/// Правки канонизации по файлам: `(номер файла, замена)`.
pub fn canonical_upgrades(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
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
