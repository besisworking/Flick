//! Поток выполнения: полнота `match`, `return` на всех путях и недостижимый код.

use name_resolution::{Resolution, SymbolId};
use syntax_tree::{
    Block, ElseBranch, ExpressionKind, IfStatement, MatchArmBody, MatchExpression, Pattern,
    PatternKind, Statement, StatementKind,
};

use crate::checker::{Checker, VariantInfo};
use crate::expressions::quote_list;
use crate::types::{Primitive, Type};

/// Какой выход из блока считается.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Exit {
    /// Только `return`: функция возвращает значение на этом пути.
    Function,
    /// `return`, `break` или `continue`: следующая команда не выполнится.
    AnyJump,
}

/// Всегда ли блок уходит, не доходя до своего конца.
pub(crate) fn block_always_exits(block: &Block, exit: Exit) -> bool {
    block
        .statements
        .iter()
        .any(|statement| statement_always_exits(statement, exit))
}

pub(crate) fn statement_always_exits(statement: &Statement, exit: Exit) -> bool {
    match &statement.kind {
        StatementKind::Return(_) => true,
        StatementKind::Break | StatementKind::Continue => exit == Exit::AnyJump,
        StatementKind::If(if_statement) => if_always_exits(if_statement, exit),
        // Бесконечный цикл без `break` никогда не заканчивается обычным путём.
        StatementKind::Loop(body) => !contains_break(body),
        StatementKind::Hardware(body) => block_always_exits(body, exit),
        StatementKind::Expression(expression) => match &expression.kind {
            ExpressionKind::Match(match_expression) => {
                !match_expression.arms.is_empty()
                    && match_expression.arms.iter().all(|arm| match &arm.body {
                        MatchArmBody::Block(block) => block_always_exits(block, exit),
                        MatchArmBody::Expression(_) => false,
                    })
            }
            _ => false,
        },
        _ => false,
    }
}

fn if_always_exits(if_statement: &IfStatement, exit: Exit) -> bool {
    let then_exits = block_always_exits(&if_statement.then_block, exit);
    match &if_statement.else_branch {
        None => false,
        Some(ElseBranch::If(else_if)) => then_exits && if_always_exits(else_if, exit),
        Some(ElseBranch::Block(block)) => then_exits && block_always_exits(block, exit),
    }
}

/// Есть ли в блоке `break`, относящийся к этому циклу (вложенные циклы не считаются).
fn contains_break(block: &Block) -> bool {
    block
        .statements
        .iter()
        .any(|statement| match &statement.kind {
            StatementKind::Break => true,
            StatementKind::If(if_statement) => if_contains_break(if_statement),
            StatementKind::Hardware(body) => contains_break(body),
            StatementKind::Expression(expression) => match &expression.kind {
                ExpressionKind::Match(match_expression) => {
                    match_expression.arms.iter().any(|arm| match &arm.body {
                        MatchArmBody::Block(block) => contains_break(block),
                        MatchArmBody::Expression(_) => false,
                    })
                }
                _ => false,
            },
            _ => false,
        })
}

fn if_contains_break(if_statement: &IfStatement) -> bool {
    contains_break(&if_statement.then_block)
        || match &if_statement.else_branch {
            None => false,
            Some(ElseBranch::If(else_if)) => if_contains_break(else_if),
            Some(ElseBranch::Block(block)) => contains_break(block),
        }
}

impl Checker<'_> {
    /// `match` должен разобрать все значения: все варианты перечисления, оба значения `boolean`,
    /// а для остальных типов — закончиться веткой `_`.
    pub(crate) fn check_exhaustive(
        &mut self,
        match_expression: &MatchExpression,
        scrutinee_type: &Type,
    ) {
        if scrutinee_type.is_error() {
            return;
        }
        let underlying = self.underlying(scrutinee_type);
        let variants: Option<Vec<VariantInfo>> = match &underlying {
            Type::Named { symbol, .. } => self.enum_variants.get(symbol).cloned(),
            _ => None,
        };
        let is_boolean = underlying == Type::Primitive(Primitive::Boolean);

        let mut covered_variants: Vec<SymbolId> = Vec::new();
        let mut covered_booleans: Vec<bool> = Vec::new();
        let mut has_catch_all = false;
        for arm in &match_expression.arms {
            if has_catch_all {
                self.warning(
                    arm.pattern.span,
                    "this arm is never reached".to_string(),
                    Some("an earlier arm already matches every value".to_string()),
                );
                continue;
            }
            if self.is_irrefutable(&arm.pattern) {
                let everything_handled = match &variants {
                    Some(variants) => {
                        !variants.is_empty()
                            && variants
                                .iter()
                                .all(|variant| covered_variants.contains(&variant.symbol))
                    }
                    None => is_boolean && covered_booleans.len() == 2,
                };
                if everything_handled {
                    self.warning(
                        arm.pattern.span,
                        "this arm is never reached".to_string(),
                        Some("every value is already handled above".to_string()),
                    );
                }
                has_catch_all = true;
                continue;
            }
            if let Some(variants) = &variants
                && let Some((variant, name)) = self.fully_covered_variant(&arm.pattern, variants)
            {
                if covered_variants.contains(&variant) {
                    self.warning(
                        arm.pattern.span,
                        "this arm is never reached".to_string(),
                        Some(format!("`{name}` is already handled above")),
                    );
                } else {
                    covered_variants.push(variant);
                }
            }
            if let PatternKind::Literal(literal) = &arm.pattern.kind
                && let ExpressionKind::BooleanLiteral(value) = literal.kind
                && !covered_booleans.contains(&value)
            {
                covered_booleans.push(value);
            }
        }
        if has_catch_all {
            return;
        }

        let span = match_expression.scrutinee.span;
        if let Some(variants) = variants {
            let missing: Vec<String> = variants
                .iter()
                .filter(|variant| !covered_variants.contains(&variant.symbol))
                .map(|variant| variant.name.clone())
                .collect();
            if !missing.is_empty() {
                self.error(
                    span,
                    format!("`match` does not handle {}", quote_list(&missing)),
                    Some("add an arm for each of them, or `_ => ...` for all the rest".to_string()),
                );
            }
        } else if is_boolean {
            if covered_booleans.len() < 2 {
                let missing = if covered_booleans.contains(&true) {
                    "false"
                } else {
                    "true"
                };
                self.error(span, format!("`match` does not handle `{missing}`"), None);
            }
        } else {
            let message = format!(
                "`match` on `{}` must end with a `_ => ...` arm",
                self.describe(scrutinee_type)
            );
            self.error(
                span,
                message,
                Some("values of this type cannot all be listed".to_string()),
            );
        }
    }

    /// Шаблон, которому подходит любое значение: `_` или новая переменная.
    fn is_irrefutable(&self, pattern: &Pattern) -> bool {
        match &pattern.kind {
            PatternKind::Wildcard => true,
            PatternKind::Name(path) => {
                path.segments.len() == 1
                    && matches!(
                        self.resolution(path.segments[0].span),
                        Some(Resolution::Declaration(_))
                    )
            }
            _ => false,
        }
    }

    /// Вариант, который шаблон разбирает целиком (все его значения — `_` или переменные).
    fn fully_covered_variant(
        &self,
        pattern: &Pattern,
        variants: &[VariantInfo],
    ) -> Option<(SymbolId, String)> {
        let (path, arguments) = match &pattern.kind {
            PatternKind::Name(path) => (path, [].as_slice()),
            PatternKind::Constructor { path, arguments } => (path, arguments.as_slice()),
            _ => return None,
        };
        if !arguments
            .iter()
            .all(|argument| self.is_irrefutable(argument))
        {
            return None;
        }
        let last = path.segments.last()?;
        let variant = match self.resolution(last.span) {
            Some(Resolution::Reference(symbol)) => {
                variants.iter().find(|variant| variant.symbol == *symbol)
            }
            Some(Resolution::VariantOfMatchedValue { .. }) => {
                variants.iter().find(|variant| variant.name == last.text)
            }
            _ => None,
        }?;
        Some((variant.symbol, variant.name.clone()))
    }
}
