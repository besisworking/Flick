//! Обмен значениями внутри группы потоков ядра (`gpu-v1.md`, «Общая память группы»).
//!
//! `let values = thread.ShareWithGroup(value)` — все потоки группы ждут друг друга, и каждый
//! получает значения всех. Чтобы никто не ждал вечно, обмен — только там, куда приходят все
//! потоки группы: на верхнем уровне ядра или внутри `if`, `for`, `while` с условием, общим
//! для группы. Отсюда план ядра: «остов» (общий для группы ход: такие `if` и циклы, обмены,
//! общие `let`) и «отрезки» между обменами, которые каждый поток выполняет сам.

use diagnostics::codes;
use std::collections::BTreeSet;

use name_resolution::{Location, SymbolId, SymbolKind};
use source_files::Span;
use syntax_tree::{
    BinaryOperator, Block, ElseBranch, Expression, ExpressionKind, FunctionDeclaration,
    MatchArmBody, PassingMode, Statement, StatementKind,
};

use crate::checker::Checker;
use crate::types::Type;

/// План ядра, которое делит значения с группой.
#[derive(Debug, Clone, Default)]
pub struct GroupPlan {
    /// Блоки остова (тело ядра, ветки и тела циклов с обменом внутри) и переменная цикла,
    /// чьё это тело (у цикла `for` остова она общая для группы).
    pub skeleton_blocks: Vec<(Location, Option<SymbolId>)>,
    /// Команды остова: `if`, `for`, `while` с обменом внутри (место команды).
    pub skeleton_statements: BTreeSet<Location>,
    /// Обмены по порядку (место команды `let values = thread.ShareWithGroup(value)`);
    /// номер в списке — номер общей памяти группы.
    pub shares: Vec<Location>,
    /// Выражение значения каждого обмена (по нему — тип общей памяти).
    pub share_values: Vec<Location>,
    /// Обмены внутри циклов остова: перед записью нужен ещё один барьер (кто-то ещё читает
    /// значения прошлого шага).
    pub repeated_shares: BTreeSet<Location>,
    /// `let` уровня остова с общим для группы значением: их считает остов.
    pub uniform_lets: BTreeSet<SymbolId>,
    /// Имена потока, объявленные прямо в блоках остова: живут между отрезками.
    pub thread_locals: Vec<SymbolId>,
}

impl GroupPlan {
    pub fn is_skeleton_block(&self, location: &Location) -> bool {
        self.skeleton_blocks
            .iter()
            .any(|(block, _)| block == location)
    }

    pub fn loop_variable_of(&self, location: &Location) -> Option<SymbolId> {
        self.skeleton_blocks
            .iter()
            .find(|(block, _)| block == location)
            .and_then(|(_, variable)| *variable)
    }

    pub fn share_number(&self, location: &Location) -> Option<usize> {
        self.shares.iter().position(|share| share == location)
    }
}

/// Что известно об именах ядра при разборе.
struct Scope {
    /// Имена с общим для группы значением.
    uniform: BTreeSet<SymbolId>,
    thread: Option<SymbolId>,
    /// Массивы-параметры, которые потоки только читают (`shared GpuArray`).
    readable_arrays: BTreeSet<SymbolId>,
}

impl Checker<'_> {
    /// После проверки тела ядра: если оно обменивается значениями с группой — его план и
    /// правила обмена.
    pub(crate) fn plan_group_sharing(&mut self, declaration: &FunctionDeclaration) {
        if !self.contains_share_in_block(&declaration.body) {
            return;
        }
        let Some(kernel) = self.symbol_at(declaration.name.span) else {
            return;
        };
        let mut scope = Scope {
            uniform: BTreeSet::new(),
            thread: None,
            readable_arrays: BTreeSet::new(),
        };
        for (position, parameter) in declaration.parameters.iter().enumerate() {
            let Some(symbol) = self.symbol_at(parameter.name.span) else {
                continue;
            };
            let parameter_type = self
                .local_types
                .get(&symbol)
                .cloned()
                .unwrap_or(Type::Error);
            if position == 0 {
                scope.thread = Some(symbol);
            } else if self.gpu_array_element(&parameter_type).is_some() {
                if parameter.passing != Some(PassingMode::Exclusive) {
                    scope.readable_arrays.insert(symbol);
                }
            } else if self.gpu_atomic_array_element(&parameter_type).is_none() {
                scope.uniform.insert(symbol);
            }
        }
        let mut plan = GroupPlan::default();
        let body = self.location(declaration.body.span);
        plan.skeleton_blocks.push((body, None));
        self.plan_skeleton_block(&declaration.body, &mut scope, &mut plan, false);
        self.group_plans.insert(kernel, plan);
    }

    fn plan_skeleton_block(
        &mut self,
        block: &Block,
        scope: &mut Scope,
        plan: &mut GroupPlan,
        in_loop: bool,
    ) {
        for statement in &block.statements {
            if let Some((name, value)) = self.share_statement(statement) {
                let location = self.location(statement.span);
                plan.shares.push(location);
                plan.share_values.push(self.location(value.span));
                if in_loop {
                    plan.repeated_shares.insert(location);
                }
                if self.contains_share_in_expression(value) {
                    self.nested_share_error(value.span);
                }
                if let Some(symbol) = self.symbol_at(name) {
                    scope.uniform.insert(symbol);
                }
                continue;
            }
            if !self.contains_share_in_statement(statement) {
                if in_loop {
                    match &statement.kind {
                        StatementKind::Break | StatementKind::Continue => {
                            self.loop_exit_error(statement.span);
                        }
                        StatementKind::For(_)
                        | StatementKind::While(_)
                        | StatementKind::Loop(_) => {}
                        _ => self.check_loop_exits(&statement_blocks(statement)),
                    }
                }
                if let StatementKind::VariableDeclaration(variable) = &statement.kind
                    && let Some(symbol) = self.symbol_at(variable.name.span)
                {
                    if !variable.is_mutable && self.is_uniform(&variable.initializer, scope) {
                        scope.uniform.insert(symbol);
                        plan.uniform_lets.insert(symbol);
                    } else {
                        plan.thread_locals.push(symbol);
                    }
                }
                continue;
            }
            match &statement.kind {
                StatementKind::If(if_statement) => {
                    plan.skeleton_statements
                        .insert(self.location(statement.span));
                    let mut current = Some(if_statement);
                    while let Some(branch) = current {
                        self.require_uniform(&branch.condition, scope, "if");
                        plan.skeleton_blocks
                            .push((self.location(branch.then_block.span), None));
                        self.plan_skeleton_block(&branch.then_block, scope, plan, in_loop);
                        current = match &branch.else_branch {
                            Some(ElseBranch::If(next)) => Some(next),
                            Some(ElseBranch::Block(block)) => {
                                plan.skeleton_blocks.push((self.location(block.span), None));
                                self.plan_skeleton_block(block, scope, plan, in_loop);
                                None
                            }
                            None => None,
                        };
                    }
                }
                StatementKind::For(for_statement) => {
                    plan.skeleton_statements
                        .insert(self.location(statement.span));
                    let is_range = matches!(
                        &for_statement.iterable.kind,
                        ExpressionKind::Binary {
                            operator: BinaryOperator::Range,
                            ..
                        }
                    );
                    if !is_range
                        || for_statement.variable.is_mutable
                        || for_statement.variable.passing.is_some()
                    {
                        self.error(codes::GROUP_SHARING,
                            for_statement.iterable.span,
                            "a loop with `ShareWithGroup` inside goes over a range: `for (let step in 0..count)`"
                                .to_string(),
                            None,
                        );
                    } else {
                        self.require_uniform(&for_statement.iterable, scope, "for");
                    }
                    let variable = self.symbol_at(for_statement.variable.name.span);
                    if let Some(variable) = variable {
                        scope.uniform.insert(variable);
                    }
                    plan.skeleton_blocks
                        .push((self.location(for_statement.body.span), variable));
                    self.plan_skeleton_block(&for_statement.body, scope, plan, true);
                }
                StatementKind::While(while_statement) => {
                    plan.skeleton_statements
                        .insert(self.location(statement.span));
                    self.require_uniform(&while_statement.condition, scope, "while");
                    plan.skeleton_blocks
                        .push((self.location(while_statement.body.span), None));
                    self.plan_skeleton_block(&while_statement.body, scope, plan, true);
                }
                _ => self.nested_share_error(statement.span),
            }
        }
    }

    /// `let values = thread.ShareWithGroup(value)`: место имени и выражение значения.
    fn share_statement<'s>(&self, statement: &'s Statement) -> Option<(Span, &'s Expression)> {
        let StatementKind::VariableDeclaration(variable) = &statement.kind else {
            return None;
        };
        if variable.is_mutable {
            return None;
        }
        let value = self.share_call_value(&variable.initializer)?;
        Some((variable.name.span, value))
    }

    /// Значение вызова `thread.ShareWithGroup(value)`.
    fn share_call_value<'e>(&self, expression: &'e Expression) -> Option<&'e Expression> {
        let ExpressionKind::Call { arguments, .. } = &expression.kind else {
            return None;
        };
        let target = self.call_targets.get(&self.location(expression.span))?;
        let is_share = matches!(self.symbol_kind(*target), SymbolKind::Method { owner }
            if Some(owner) == self.library.gpu_thread)
            && self.symbol_name(*target) == "ShareWithGroup";
        if !is_share {
            return None;
        }
        arguments.first().map(|argument| &argument.value)
    }

    fn nested_share_error(&mut self, span: Span) {
        self.error(codes::GROUP_SHARING,
            span,
            "`ShareWithGroup` makes the whole group wait, so every thread of the group must reach it"
                .to_string(),
            Some(
                "write it as `let values = thread.ShareWithGroup(value)` at the top of the kernel or inside `if`, `for` and `while` whose condition is the same for the whole group"
                    .to_string(),
            ),
        );
    }

    fn loop_exit_error(&mut self, span: Span) {
        self.error(
            codes::GROUP_SHARING,
            span,
            "a loop with `ShareWithGroup` inside ends by its condition".to_string(),
            Some(
                "`break` and `continue` would leave the other threads of the group waiting"
                    .to_string(),
            ),
        );
    }

    /// `break` и `continue` в блоках команды, которые вышли бы из цикла остова (не из
    /// своего вложенного цикла).
    fn check_loop_exits(&mut self, blocks: &[&Block]) {
        for block in blocks {
            for statement in &block.statements {
                match &statement.kind {
                    StatementKind::Break | StatementKind::Continue => {
                        self.loop_exit_error(statement.span);
                    }
                    // Внутри своего цикла `break` выходит из него, а не из цикла остова.
                    StatementKind::For(_) | StatementKind::While(_) | StatementKind::Loop(_) => {}
                    _ => self.check_loop_exits(&statement_blocks(statement)),
                }
            }
        }
    }

    fn require_uniform(&mut self, expression: &Expression, scope: &Scope, word: &str) {
        if !self.is_uniform(expression, scope) {
            self.error(codes::GROUP_SHARING,
                expression.span,
                format!(
                    "the condition of this `{word}` must be the same for the whole group: there is `ShareWithGroup` inside"
                ),
                Some(
                    "use kernel values, array counts, constants, `thread.groupIndex` and values shared with the group, not the thread's own data"
                        .to_string(),
                ),
            );
        }
    }

    /// Одинаково ли значение у всех потоков группы.
    fn is_uniform(&self, expression: &Expression, scope: &Scope) -> bool {
        match &expression.kind {
            ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::BooleanLiteral(_)
            | ExpressionKind::StringLiteral(_) => true,
            ExpressionKind::TextTemplate(parts) => {
                ExpressionKind::template_values(parts).all(|value| self.is_uniform(value, scope))
            }
            ExpressionKind::Name(name) => match self.symbol_at(name.span) {
                Some(symbol) => {
                    scope.uniform.contains(&symbol)
                        || matches!(
                            self.symbol_kind(symbol),
                            SymbolKind::Constant | SymbolKind::EnumVariant { .. }
                        )
                }
                None => false,
            },
            ExpressionKind::Member { object, member } => {
                if let ExpressionKind::Name(name) = &object.kind
                    && scope.thread.is_some()
                    && self.symbol_at(name.span) == scope.thread
                {
                    // Номер группы — общий для группы; остальные поля у каждого потока свои.
                    return member.text == "groupIndex";
                }
                // `Option.None`, `Color.Red`: путь к варианту.
                if self.referenced_type(object).is_some() {
                    return true;
                }
                self.is_uniform(object, scope)
            }
            ExpressionKind::Index { object, index } => {
                let readable = match &object.kind {
                    ExpressionKind::Name(name) => self.symbol_at(name.span).is_some_and(|symbol| {
                        scope.readable_arrays.contains(&symbol) || scope.uniform.contains(&symbol)
                    }),
                    _ => false,
                };
                readable && self.is_uniform(index, scope)
            }
            ExpressionKind::Call {
                callee, arguments, ..
            } => {
                let Some(target) = self.call_targets.get(&self.location(expression.span)) else {
                    return false;
                };
                let name = self.symbol_name(*target);
                if let SymbolKind::Method { owner } = self.symbol_kind(*target) {
                    // Счётчики меняются по ходу ядра; обмен — не значение.
                    if Some(owner) == self.library.gpu_atomic_array {
                        return name == "Count";
                    }
                    if Some(owner) == self.library.gpu_thread {
                        return false;
                    }
                    if (Some(owner) == self.library.gpu_array
                        || Some(owner) == self.library.group_values)
                        && name == "Count"
                    {
                        return true;
                    }
                }
                let receiver_uniform = match &callee.kind {
                    ExpressionKind::Member { object, .. } => {
                        self.referenced_type(object).is_some() || self.is_uniform(object, scope)
                    }
                    _ => true,
                };
                receiver_uniform
                    && arguments
                        .iter()
                        .all(|argument| self.is_uniform(&argument.value, scope))
            }
            ExpressionKind::Unary { operand, .. } => self.is_uniform(operand, scope),
            ExpressionKind::Binary { left, right, .. } => {
                self.is_uniform(left, scope) && self.is_uniform(right, scope)
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.is_uniform(condition, scope)
                    && self.is_uniform(when_true, scope)
                    && self.is_uniform(when_false, scope)
            }
            ExpressionKind::Parenthesized(inner) => self.is_uniform(inner, scope),
            ExpressionKind::ValueLiteral { fields, .. } => fields
                .iter()
                .all(|field| self.is_uniform(&field.value, scope)),
            ExpressionKind::This
            | ExpressionKind::Try(_)
            | ExpressionKind::Success(_)
            | ExpressionKind::Failure(_)
            | ExpressionKind::Match(_)
            | ExpressionKind::Lambda { .. }
            | ExpressionKind::ArrayLiteral(_) => false,
        }
    }

    fn contains_share_in_block(&self, block: &Block) -> bool {
        block
            .statements
            .iter()
            .any(|statement| self.contains_share_in_statement(statement))
    }

    fn contains_share_in_statement(&self, statement: &Statement) -> bool {
        let in_blocks = statement_blocks(statement)
            .iter()
            .any(|block| self.contains_share_in_block(block));
        in_blocks
            || statement_expressions(statement)
                .iter()
                .any(|expression| self.contains_share_in_expression(expression))
    }

    fn contains_share_in_expression(&self, expression: &Expression) -> bool {
        if self.share_call_value(expression).is_some() {
            return true;
        }
        match &expression.kind {
            ExpressionKind::Member { object, .. } => self.contains_share_in_expression(object),
            ExpressionKind::Call {
                callee, arguments, ..
            } => {
                self.contains_share_in_expression(callee)
                    || arguments
                        .iter()
                        .any(|argument| self.contains_share_in_expression(&argument.value))
            }
            ExpressionKind::Index { object, index } => {
                self.contains_share_in_expression(object)
                    || self.contains_share_in_expression(index)
            }
            ExpressionKind::Unary { operand, .. } => self.contains_share_in_expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.contains_share_in_expression(left) || self.contains_share_in_expression(right)
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.contains_share_in_expression(condition)
                    || self.contains_share_in_expression(when_true)
                    || self.contains_share_in_expression(when_false)
            }
            ExpressionKind::Parenthesized(inner) | ExpressionKind::Try(inner) => {
                self.contains_share_in_expression(inner)
            }
            ExpressionKind::Failure(inner) => self.contains_share_in_expression(inner),
            ExpressionKind::Success(inner) => inner
                .as_ref()
                .is_some_and(|inner| self.contains_share_in_expression(inner)),
            ExpressionKind::ValueLiteral { fields, .. } => fields
                .iter()
                .any(|field| self.contains_share_in_expression(&field.value)),
            ExpressionKind::ArrayLiteral(elements) => elements
                .iter()
                .any(|element| self.contains_share_in_expression(element)),
            ExpressionKind::Match(match_expression) => {
                match_expression
                    .scrutinees
                    .iter()
                    .any(|scrutinee| self.contains_share_in_expression(scrutinee))
                    || match_expression.arms.iter().any(|arm| {
                        arm.guard
                            .as_ref()
                            .is_some_and(|guard| self.contains_share_in_expression(guard))
                            || match &arm.body {
                                MatchArmBody::Expression(value) => {
                                    self.contains_share_in_expression(value)
                                }
                                MatchArmBody::Block(block) => self.contains_share_in_block(block),
                            }
                    })
            }
            _ => false,
        }
    }
}

/// Вложенные блоки команды.
pub(crate) fn statement_blocks(statement: &Statement) -> Vec<&Block> {
    match &statement.kind {
        StatementKind::If(if_statement) => {
            let mut blocks = Vec::new();
            let mut current = Some(if_statement);
            while let Some(branch) = current {
                blocks.push(&branch.then_block);
                current = match &branch.else_branch {
                    Some(ElseBranch::If(next)) => Some(next),
                    Some(ElseBranch::Block(block)) => {
                        blocks.push(block);
                        None
                    }
                    None => None,
                };
            }
            blocks
        }
        StatementKind::For(for_statement) => vec![&for_statement.body],
        StatementKind::While(while_statement) => vec![&while_statement.body],
        StatementKind::Loop(body)
        | StatementKind::Hardware(body)
        | StatementKind::Parallel(body) => {
            vec![body]
        }
        StatementKind::Region(region) => vec![&region.body],
        _ => Vec::new(),
    }
}

/// Выражения самой команды (без вложенных блоков).
pub(crate) fn statement_expressions(statement: &Statement) -> Vec<&Expression> {
    match &statement.kind {
        StatementKind::VariableDeclaration(variable) => vec![&variable.initializer],
        StatementKind::Assignment { target, value, .. } => vec![target, value],
        StatementKind::Expression(expression) => vec![expression],
        StatementKind::If(if_statement) => {
            let mut expressions = Vec::new();
            let mut current = Some(if_statement);
            while let Some(branch) = current {
                expressions.push(&branch.condition);
                current = match &branch.else_branch {
                    Some(ElseBranch::If(next)) => Some(next),
                    _ => None,
                };
            }
            expressions
        }
        StatementKind::For(for_statement) => {
            let mut expressions = vec![&for_statement.iterable];
            expressions.extend(&for_statement.maximum_iterations);
            expressions
        }
        StatementKind::While(while_statement) => {
            let mut expressions = vec![&while_statement.condition];
            expressions.extend(&while_statement.maximum_iterations);
            expressions
        }
        StatementKind::Return(Some(value)) => vec![value],
        _ => Vec::new(),
    }
}
