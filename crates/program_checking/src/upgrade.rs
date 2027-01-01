//! Канонические кодмоды (пакет 2.8): `flick fix --upgrade` приводит код к канону синтаксиса
//! 1.2. Пока — `x = x + y` → `x += y`: только когда левая часть значения — то же простое
//! место (без вызовов и `try`), что и цель, иначе однократное вычисление места изменило бы
//! смысл. Правки применяются только по `--upgrade`, новых предупреждений по умолчанию нет.

use diagnostics::TextEdit;
use parser::ParsedFile;
use source_files::SourceFile;
use syntax_tree::{
    BinaryOperator, Block, ElseBranch, Expression, ExpressionKind, ItemKind, MatchArmBody,
    Statement, StatementKind,
};

/// Правки канонизации по файлам: `(номер файла, замена)`.
pub fn canonical_upgrades(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
) -> Vec<(usize, TextEdit)> {
    let mut edits = Vec::new();
    for (index, (source, file)) in source_files.iter().zip(parsed).enumerate() {
        for item in &file.tree.items {
            match &item.kind {
                ItemKind::Function(function) => {
                    walk_block(source, index, &function.body, &mut edits);
                }
                ItemKind::Extend(extend) => {
                    for method in &extend.methods {
                        if let ItemKind::Function(function) = &method.kind {
                            walk_block(source, index, &function.body, &mut edits);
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
    block: &Block,
    edits: &mut Vec<(usize, TextEdit)>,
) {
    for statement in &block.statements {
        upgrade_assignment(source, index, statement, edits);
        match &statement.kind {
            StatementKind::If(if_statement) => {
                walk_block(source, index, &if_statement.then_block, edits);
                match &if_statement.else_branch {
                    Some(ElseBranch::Block(block)) => walk_block(source, index, block, edits),
                    Some(ElseBranch::If(inner)) => {
                        walk_block(source, index, &inner.then_block, edits);
                        if let Some(ElseBranch::Block(block)) = &inner.else_branch {
                            walk_block(source, index, block, edits);
                        }
                    }
                    None => {}
                }
                walk_expression(source, index, &if_statement.condition, edits);
            }
            StatementKind::For(for_statement) => {
                walk_block(source, index, &for_statement.body, edits);
            }
            StatementKind::While(while_statement) => {
                walk_block(source, index, &while_statement.body, edits);
                walk_expression(source, index, &while_statement.condition, edits);
            }
            StatementKind::Loop(block)
            | StatementKind::Hardware(block)
            | StatementKind::Parallel(block) => walk_block(source, index, block, edits),
            StatementKind::Region(region) => walk_block(source, index, &region.body, edits),
            StatementKind::Expression(expression) => {
                walk_expression(source, index, expression, edits);
            }
            StatementKind::Assignment { value, .. } => {
                walk_expression(source, index, value, edits);
            }
            StatementKind::VariableDeclaration(declaration) => {
                walk_expression(source, index, &declaration.initializer, edits);
            }
            StatementKind::Return(Some(expression)) => {
                walk_expression(source, index, expression, edits);
            }
            _ => {}
        }
    }
}

/// В выражениях ищем `match` с блоками-ветвями (в них тоже бывают присваивания).
fn walk_expression(
    source: &SourceFile,
    index: usize,
    expression: &Expression,
    edits: &mut Vec<(usize, TextEdit)>,
) {
    match &expression.kind {
        ExpressionKind::Match(match_expression) => {
            for arm in &match_expression.arms {
                if let MatchArmBody::Block(block) = &arm.body {
                    walk_block(source, index, block, edits);
                }
            }
        }
        ExpressionKind::Binary { left, right, .. } => {
            walk_expression(source, index, left, edits);
            walk_expression(source, index, right, edits);
        }
        ExpressionKind::Parenthesized(inner) | ExpressionKind::Try(inner) => {
            walk_expression(source, index, inner, edits);
        }
        _ => {}
    }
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
