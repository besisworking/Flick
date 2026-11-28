//! Поток выполнения: полнота `match`, `return` на всех путях и недостижимый код.

use diagnostics::codes;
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
        StatementKind::Hardware(body) | StatementKind::Parallel(body) => {
            block_always_exits(body, exit)
        }
        StatementKind::Region(region) => block_always_exits(&region.body, exit),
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
            StatementKind::Hardware(body) | StatementKind::Parallel(body) => contains_break(body),
            StatementKind::Region(region) => contains_break(&region.body),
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
        scrutinee_types: &[Type],
    ) {
        // Для полноты: ветка `A | B` — это ветки `A` и `B`; ветка с условием (`if`) не
        // покрывает ничего — условие может оказаться ложным.
        let mut expanded = match_expression.clone();
        expanded.arms = match_expression
            .arms
            .iter()
            .filter(|arm| arm.guard.is_none())
            .flat_map(|arm| match &arm.pattern.kind {
                PatternKind::Alternatives(choices) => choices
                    .iter()
                    .map(|choice| syntax_tree::MatchArm {
                        pattern: choice.clone(),
                        ..arm.clone()
                    })
                    .collect::<Vec<_>>(),
                _ => vec![arm.clone()],
            })
            .collect();
        match scrutinee_types {
            [single] => self.check_exhaustive_single(&expanded, single),
            several => self.check_exhaustive_several(&expanded, several),
        }
    }

    /// Несколько значений: строки матрицы — наборы шаблонов веток (`_` — «любое» во всех
    /// столбцах), полнота — те же `rows_cover`, что и для данных вариантов.
    fn check_exhaustive_several(&mut self, match_expression: &MatchExpression, types: &[Type]) {
        if types.iter().any(Type::is_error) {
            return;
        }
        let mut rows: Vec<Vec<Option<&Pattern>>> = Vec::new();
        let mut has_catch_all = false;
        for arm in &match_expression.arms {
            if has_catch_all {
                self.warning(
                    codes::UNREACHABLE_ARM,
                    arm.pattern.span,
                    "this arm is never reached".to_string(),
                    Some("an earlier arm already matches every value".to_string()),
                );
                continue;
            }
            let row: Vec<Option<&Pattern>> = match &arm.pattern.kind {
                PatternKind::Tuple(parts) if parts.len() == types.len() => {
                    parts.iter().map(Some).collect()
                }
                PatternKind::Wildcard => vec![None; types.len()],
                // Неверный шаблон уже отмечен при проверке типов.
                _ => return,
            };
            let is_catch_all = row
                .iter()
                .all(|part| part.is_none_or(|pattern| self.is_irrefutable(pattern)));
            if is_catch_all && !rows.is_empty() && self.rows_cover(rows.clone(), types, 0) {
                self.warning(
                    codes::UNREACHABLE_ARM,
                    arm.pattern.span,
                    "this arm is never reached".to_string(),
                    Some("every combination is already handled above".to_string()),
                );
            }
            has_catch_all |= is_catch_all;
            rows.push(row);
        }
        if !has_catch_all && let Some(example) = self.missing_example(rows, types, 0) {
            let first = match_expression.scrutinees.first().map(|value| value.span);
            let last = match_expression.scrutinees.last().map(|value| value.span);
            if let (Some(first), Some(last)) = (first, last) {
                self.error(codes::NON_EXHAUSTIVE_MATCH,
                    first.join(last),
                    format!(
                        "`match` does not handle every combination of its values, for example `({})`",
                        example.join(", ")
                    ),
                    Some("add the missing combinations, or `_ => ...` for all the rest".to_string()),
                );
            }
        }
    }

    /// Пример набора значений, который строки не покрывают (по шаблону на столбец), или
    /// `None`, если покрыто всё. Тот же разбор, что у `rows_cover`.
    fn missing_example(
        &self,
        rows: Vec<Vec<Option<&Pattern>>>,
        types: &[Type],
        depth: usize,
    ) -> Option<Vec<String>> {
        if rows.is_empty() {
            return Some(vec!["_".to_string(); types.len()]);
        }
        let (first_type, rest) = types.split_first()?;
        if depth > 64 {
            return None;
        }
        let underlying = self.underlying(first_type);
        if let Type::Named { symbol, arguments } = &underlying
            && let Some(variants) = self.enum_variants.get(symbol).cloned()
        {
            for variant in &variants {
                let (specialized, mut field_types) =
                    self.specialize_for_variant(&rows, *symbol, arguments, variant, &variants);
                let count = field_types.len();
                field_types.extend(rest.iter().cloned());
                if let Some(example) = self.missing_example(specialized, &field_types, depth + 1) {
                    let (fields, others) = example.split_at(count);
                    let head = if count == 0 {
                        variant.name.clone()
                    } else {
                        format!("{}({})", variant.name, fields.join(", "))
                    };
                    let mut result = vec![head];
                    result.extend(others.iter().cloned());
                    return Some(result);
                }
            }
            return None;
        }
        if underlying == Type::Primitive(Primitive::Boolean) {
            for value in [true, false] {
                let specialized: Vec<Vec<Option<&Pattern>>> = rows
                    .iter()
                    .filter(|row| match row[0] {
                        None => true,
                        Some(pattern) if self.is_irrefutable(pattern) => true,
                        Some(pattern) => matches!(
                            &pattern.kind,
                            PatternKind::Literal(literal)
                                if literal.kind == ExpressionKind::BooleanLiteral(value)
                        ),
                    })
                    .map(|row| row[1..].to_vec())
                    .collect();
                if let Some(example) = self.missing_example(specialized, rest, depth + 1) {
                    let mut result = vec![value.to_string()];
                    result.extend(example);
                    return Some(result);
                }
            }
            return None;
        }
        let specialized: Vec<Vec<Option<&Pattern>>> = rows
            .iter()
            .filter(|row| row[0].is_none_or(|pattern| self.is_irrefutable(pattern)))
            .map(|row| row[1..].to_vec())
            .collect();
        let example = self.missing_example(specialized, rest, depth + 1)?;
        let mut result = vec!["_".to_string()];
        result.extend(example);
        Some(result)
    }

    fn check_exhaustive_single(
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
                    codes::UNREACHABLE_ARM,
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
                        codes::UNREACHABLE_ARM,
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
                        codes::UNREACHABLE_ARM,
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

        let Some(span) = match_expression.scrutinees.first().map(|value| value.span) else {
            return;
        };
        if let Some(variants) = variants {
            // Вариант обработан, если ветки покрывают все его значения — с учётом вложенных
            // шаблонов: `Error(TimedOut)` покрывает `Error`, если у `WaitError` один вариант.
            let rows: Vec<Vec<Option<&Pattern>>> = match_expression
                .arms
                .iter()
                .map(|arm| vec![Some(&arm.pattern)])
                .collect();
            let Type::Named { symbol, arguments } = &underlying else {
                return;
            };
            let missing: Vec<String> = variants
                .iter()
                .filter(|variant| {
                    let (specialized, field_types) =
                        self.specialize_for_variant(&rows, *symbol, arguments, variant, &variants);
                    !self.rows_cover(specialized, &field_types, 0)
                })
                .map(|variant| variant.name.clone())
                .collect();
            if !missing.is_empty() {
                self.error(
                    codes::NON_EXHAUSTIVE_MATCH,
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
                self.error(
                    codes::NON_EXHAUSTIVE_MATCH,
                    span,
                    format!("`match` does not handle `{missing}`"),
                    None,
                );
            }
        } else {
            let message = format!(
                "`match` on `{}` must end with a `_ => ...` arm",
                self.describe(scrutinee_type)
            );
            self.error(
                codes::NON_EXHAUSTIVE_MATCH,
                span,
                message,
                Some("values of this type cannot all be listed".to_string()),
            );
        }
    }

    /// Покрывают ли строки шаблонов все значения кортежа типов `types`. `None` в строке —
    /// место, где подходит любое значение. Разбор идёт по первому столбцу: для перечисления —
    /// по каждому варианту, для `boolean` — по `true` и `false`, для остальных типов значения
    /// перечислить нельзя, и учитываются только строки с «любым значением» в этом столбце.
    fn rows_cover(&self, rows: Vec<Vec<Option<&Pattern>>>, types: &[Type], depth: usize) -> bool {
        if rows.is_empty() {
            return false;
        }
        let Some((first_type, rest)) = types.split_first() else {
            return true;
        };
        // Типы не содержат сами себя (проверено), так что глубина конечна; это лишь страховка.
        if depth > 64 {
            return true;
        }
        let underlying = self.underlying(first_type);
        if let Type::Named { symbol, arguments } = &underlying
            && let Some(variants) = self.enum_variants.get(symbol).cloned()
        {
            for variant in &variants {
                let (specialized, mut field_types) =
                    self.specialize_for_variant(&rows, *symbol, arguments, variant, &variants);
                field_types.extend(rest.iter().cloned());
                if !self.rows_cover(specialized, &field_types, depth + 1) {
                    return false;
                }
            }
            return true;
        }
        if underlying == Type::Primitive(Primitive::Boolean) {
            for value in [true, false] {
                let specialized: Vec<Vec<Option<&Pattern>>> = rows
                    .iter()
                    .filter(|row| match row[0] {
                        None => true,
                        Some(pattern) if self.is_irrefutable(pattern) => true,
                        Some(pattern) => matches!(
                            &pattern.kind,
                            PatternKind::Literal(literal)
                                if literal.kind == ExpressionKind::BooleanLiteral(value)
                        ),
                    })
                    .map(|row| row[1..].to_vec())
                    .collect();
                if !self.rows_cover(specialized, rest, depth + 1) {
                    return false;
                }
            }
            return true;
        }
        let specialized: Vec<Vec<Option<&Pattern>>> = rows
            .iter()
            .filter(|row| row[0].is_none_or(|pattern| self.is_irrefutable(pattern)))
            .map(|row| row[1..].to_vec())
            .collect();
        self.rows_cover(specialized, rest, depth + 1)
    }

    /// Строки, подходящие варианту `variant` (по первому столбцу): поля варианта вместо
    /// первого столбца, затем остальные столбцы. Второе — типы полей варианта.
    fn specialize_for_variant<'p>(
        &self,
        rows: &[Vec<Option<&'p Pattern>>],
        enumeration: SymbolId,
        arguments: &[Type],
        variant: &VariantInfo,
        variants: &[VariantInfo],
    ) -> (Vec<Vec<Option<&'p Pattern>>>, Vec<Type>) {
        let field_types: Vec<Type> = variant
            .payload
            .iter()
            .map(|field| field.field_type.substitute(enumeration, arguments))
            .collect();
        let count = field_types.len();
        let specialized = rows
            .iter()
            .filter_map(|row| {
                let mut fields = self.variant_fields(row[0], variant, variants, count)?;
                fields.extend(row[1..].iter().copied());
                Some(fields)
            })
            .collect();
        (specialized, field_types)
    }

    /// Поля варианта, которые разбирает шаблон, если он подходит варианту; иначе `None`.
    /// «Любое значение» подходит всем вариантам и даёт «любое значение» в каждом поле.
    fn variant_fields<'p>(
        &self,
        pattern: Option<&'p Pattern>,
        variant: &VariantInfo,
        variants: &[VariantInfo],
        count: usize,
    ) -> Option<Vec<Option<&'p Pattern>>> {
        let Some(pattern) = pattern else {
            return Some(vec![None; count]);
        };
        if self.is_irrefutable(pattern) {
            return Some(vec![None; count]);
        }
        let (path, arguments) = match &pattern.kind {
            PatternKind::Name(path) => (path, [].as_slice()),
            PatternKind::Constructor { path, arguments } => (path, arguments.as_slice()),
            _ => return None,
        };
        let last = path.segments.last()?;
        let symbol = match self.resolution(last.span) {
            Some(Resolution::Reference(symbol)) => *symbol,
            // Имя константы в шаблоне — сравнение с её значением, а не вариант.
            Some(Resolution::VariantOfMatchedValue { constant: None }) => {
                variants
                    .iter()
                    .find(|candidate| candidate.name == last.text)?
                    .symbol
            }
            _ => return None,
        };
        if symbol != variant.symbol {
            return None;
        }
        if arguments.len() == count {
            Some(arguments.iter().map(Some).collect())
        } else {
            Some(vec![None; count])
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
