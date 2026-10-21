//! Проверка ресурсов: у значения `resource`-типа один владелец.
//!
//! Владеют ресурсом переменные (`let`, `var`), параметры `owned`, `owned this` и
//! переменные шаблонов, которые разбирают принадлежащее значение. Владелец может **отдать**
//! ресурс: объявить им другую переменную, передать в параметр `owned`, вернуть, положить
//! в поле нового значения или в `ok(...)`. После этого имя пустое — пользоваться им
//! нельзя, пока ему не присвоят новый ресурс. Параметры `shared` и `exclusive` ресурс
//! **одалживают**: пользоваться можно, отдать нельзя. Достать ресурс из поля (`x.sender`)
//! тоже нельзя — его одалживают на месте: `Send(x.sender)`.
//!
//! Проверка идёт по путям выполнения: ресурс, отданный в одной ветке `if`, после `if`
//! может быть отдан; отданный в цикле — отдан к следующему шагу цикла.

use std::collections::{BTreeSet, HashMap};

use name_resolution::{Resolution, SymbolId, SymbolKind};
use source_files::{FileId, Span};
use syntax_tree::{
    Argument, Block, ElseBranch, Expression, ExpressionKind, FunctionDeclaration, ItemKind,
    MatchArmBody, MatchExpression, PassingMode, Pattern, PatternKind, Statement, StatementKind,
};

use crate::checker::Checker;

/// Что стало с ресурсом владельца.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Given {
    /// Отдан на всех путях (место, где отдан).
    Surely(Span),
    /// Отдан на некоторых путях.
    Maybe(Span),
}

/// Отданные ресурсы в точке программы. `None` — точка недостижима (после `return`).
type State = Option<HashMap<SymbolId, Given>>;

fn merge(first: &State, second: &State) -> State {
    match (first, second) {
        (None, other) | (other, None) => other.clone(),
        (Some(first), Some(second)) => {
            let mut merged = HashMap::new();
            for (symbol, given) in first {
                let combined = match (given, second.get(symbol)) {
                    (Given::Surely(span), Some(Given::Surely(_))) => Given::Surely(*span),
                    (Given::Surely(span) | Given::Maybe(span), _) => Given::Maybe(*span),
                };
                merged.insert(*symbol, combined);
            }
            for (symbol, given) in second {
                if !first.contains_key(symbol) {
                    let (Given::Surely(span) | Given::Maybe(span)) = given;
                    merged.insert(*symbol, Given::Maybe(*span));
                }
            }
            Some(merged)
        }
    }
}

/// Куда идут `break` и `continue` текущего цикла.
#[derive(Default)]
struct LoopExits {
    breaks: Vec<State>,
    continues: Vec<State>,
}

struct Walk {
    state: State,
    /// Ресурсы, которые только одолжены: параметры `shared`/`exclusive`, `this` и
    /// переменные шаблонов, разбирающих одолженное.
    borrowed: HashMap<SymbolId, &'static str>,
    loops: Vec<LoopExits>,
    /// Сообщения функции без повторов (тело цикла проходится дважды).
    errors: BTreeSet<(usize, usize, String, String)>,
}

impl Checker<'_> {
    pub(crate) fn check_ownership(&mut self) {
        if self.resource_types.is_empty() {
            return;
        }
        let files = self.files;
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                match &item.kind {
                    ItemKind::Function(declaration) => self.check_function_ownership(declaration),
                    ItemKind::Extend(declaration) => {
                        for method in &declaration.methods {
                            if let ItemKind::Function(function) = &method.kind {
                                self.check_function_ownership(function);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn check_function_ownership(&mut self, declaration: &FunctionDeclaration) {
        let mut walk = Walk {
            state: Some(HashMap::new()),
            borrowed: HashMap::new(),
            loops: Vec::new(),
            errors: BTreeSet::new(),
        };
        if let Some(receiver) = &declaration.receiver
            && receiver.passing != Some(PassingMode::Owned)
            && let Some(symbol) = self.symbol_at(receiver.span)
        {
            walk.borrowed.insert(symbol, passing_word(receiver.passing));
        }
        for parameter in &declaration.parameters {
            if parameter.passing != Some(PassingMode::Owned)
                && let Some(symbol) = self.symbol_at(parameter.name.span)
            {
                walk.borrowed
                    .insert(symbol, passing_word(parameter.passing));
            }
        }
        self.walk_block(&mut walk, &declaration.body);
        for (start, end, message, help) in walk.errors {
            self.error(Span::new(start, end), message, Some(help));
        }
    }

    fn type_at(&self, expression: &Expression) -> Option<crate::types::Type> {
        self.expression_types
            .get(&self.location(expression.span))
            .cloned()
    }

    fn holds_resource(&self, expression: &Expression) -> bool {
        self.type_at(expression)
            .is_some_and(|value_type| self.is_resource(&value_type))
    }

    fn walk_block(&mut self, walk: &mut Walk, block: &Block) {
        for statement in &block.statements {
            self.walk_statement(walk, statement);
        }
    }

    fn walk_statement(&mut self, walk: &mut Walk, statement: &Statement) {
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                self.walk_expression(walk, &declaration.initializer, true);
                if let Some(symbol) = self.symbol_at(declaration.name.span) {
                    give_back(walk, symbol);
                }
            }
            StatementKind::Assignment { target, value } => {
                self.walk_expression(walk, value, true);
                // Имени присваивают новый ресурс: оно снова владеет.
                if let ExpressionKind::Name(name) = &target.kind
                    && let Some(symbol) = self.symbol_at(name.span)
                {
                    give_back(walk, symbol);
                } else {
                    self.walk_expression(walk, target, false);
                }
            }
            StatementKind::Expression(expression) => {
                self.walk_expression(walk, expression, false);
            }
            StatementKind::If(if_statement) => {
                self.walk_expression(walk, &if_statement.condition, false);
                let before = walk.state.clone();
                self.walk_block(walk, &if_statement.then_block);
                let after_then = std::mem::replace(&mut walk.state, before);
                match &if_statement.else_branch {
                    Some(ElseBranch::If(else_if)) => {
                        let nested = Statement {
                            kind: StatementKind::If((**else_if).clone()),
                            span: statement.span,
                        };
                        self.walk_statement(walk, &nested);
                    }
                    Some(ElseBranch::Block(block)) => self.walk_block(walk, block),
                    None => {}
                }
                walk.state = merge(&after_then, &walk.state);
            }
            StatementKind::For(for_statement) => {
                self.walk_expression(walk, &for_statement.iterable, false);
                if let Some(maximum) = &for_statement.maximum_iterations {
                    self.walk_expression(walk, maximum, false);
                }
                self.walk_loop(walk, &for_statement.body, None, true);
            }
            StatementKind::While(while_statement) => {
                self.walk_expression(walk, &while_statement.condition, false);
                self.walk_loop(
                    walk,
                    &while_statement.body,
                    Some(&while_statement.condition),
                    true,
                );
            }
            StatementKind::Loop(body) => self.walk_loop(walk, body, None, false),
            StatementKind::Return(value) => {
                if let Some(value) = value {
                    self.walk_expression(walk, value, true);
                }
                walk.state = None;
            }
            StatementKind::Break => {
                let state = walk.state.take();
                if let Some(exits) = walk.loops.last_mut() {
                    exits.breaks.push(state);
                }
            }
            StatementKind::Continue => {
                let state = walk.state.take();
                if let Some(exits) = walk.loops.last_mut() {
                    exits.continues.push(state);
                }
            }
            StatementKind::Hardware(body) | StatementKind::Parallel(body) => {
                self.walk_block(walk, body);
            }
            StatementKind::Assembly(assembly) => {
                for operand in &assembly.operands {
                    if let Some(value) = &operand.value {
                        self.walk_expression(walk, value, false);
                    }
                }
            }
            StatementKind::Region(region) => {
                self.walk_expression(walk, &region.capacity, false);
                self.walk_block(walk, &region.body);
            }
        }
    }

    /// Тело цикла проходится дважды: второй проход начинается с того, что отдано в конце
    /// первого, — так видно, что ресурс, отданный на одном шаге, нужен на следующем.
    fn walk_loop(
        &mut self,
        walk: &mut Walk,
        body: &Block,
        condition: Option<&Expression>,
        may_skip: bool,
    ) {
        let entry = walk.state.clone();
        let mut header = entry.clone();
        let mut exits = LoopExits::default();
        for _ in 0..2 {
            walk.loops.push(LoopExits::default());
            walk.state = header.clone();
            self.walk_block(walk, body);
            if let Some(condition) = condition {
                self.walk_expression(walk, condition, false);
            }
            exits = walk.loops.pop().unwrap_or_default();
            let mut next = merge(&entry, &walk.state);
            for continued in &exits.continues {
                next = merge(&next, continued);
            }
            header = next;
        }
        let mut after = if may_skip { header } else { None };
        for broken in &exits.breaks {
            after = merge(&after, broken);
        }
        walk.state = after;
    }

    /// `takes`: значение уходит новому владельцу (иначе — только читается или одалживается).
    fn walk_expression(&mut self, walk: &mut Walk, expression: &Expression, takes: bool) {
        let takes = takes && self.holds_resource(expression);
        match &expression.kind {
            ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_) => {}
            ExpressionKind::Name(name) => {
                if let Some(symbol) = self.symbol_at(name.span)
                    && self.symbol_kind(symbol).is_local()
                {
                    self.use_owner(walk, symbol, &name.text, expression.span, takes);
                }
            }
            ExpressionKind::This => {
                if let Some(Resolution::Reference(symbol)) = self.resolution(expression.span) {
                    self.use_owner(walk, *symbol, "this", expression.span, takes);
                }
            }
            ExpressionKind::Member { object, .. } => {
                if takes && is_place(object) {
                    record(
                        walk,
                        expression.span,
                        "a resource cannot be taken out of a field".to_string(),
                        "lend it where it lies: pass `x.field` to a `shared` or `exclusive` parameter".to_string(),
                    );
                }
                // `Type.Method` и `module.Type`: не значение.
                if self.referenced_type(object).is_none() {
                    self.walk_expression(walk, object, false);
                }
            }
            ExpressionKind::Index { object, index } => {
                self.walk_expression(walk, object, false);
                self.walk_expression(walk, index, false);
            }
            ExpressionKind::Unary { operand, .. } => self.walk_expression(walk, operand, false),
            ExpressionKind::Binary { left, right, .. } => {
                self.walk_expression(walk, left, false);
                self.walk_expression(walk, right, false);
            }
            ExpressionKind::Try(inner) => self.walk_expression(walk, inner, true),
            ExpressionKind::Parenthesized(inner) => self.walk_expression(walk, inner, takes),
            ExpressionKind::ValueLiteral { fields, .. } => {
                for field in fields {
                    self.walk_expression(walk, &field.value, true);
                }
            }
            ExpressionKind::Success(value) => {
                if let Some(value) = value {
                    self.walk_expression(walk, value, true);
                }
            }
            ExpressionKind::Failure(value) => self.walk_expression(walk, value, true),
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.walk_expression(walk, element, true);
                }
            }
            ExpressionKind::Call {
                callee, arguments, ..
            } => self.walk_call(walk, expression, callee, arguments),
            ExpressionKind::Match(match_expression) => self.walk_match(walk, match_expression),
        }
    }

    fn walk_call(
        &mut self,
        walk: &mut Walk,
        call: &Expression,
        callee: &Expression,
        arguments: &[Argument],
    ) {
        let target = self.call_targets.get(&self.location(call.span)).copied();
        // Свои функции — из `functions`, встроенные методы (`buffer.Release()`) — по владельцу.
        let signature = target.and_then(|target| {
            self.functions
                .get(&target)
                .cloned()
                .or_else(|| match self.symbol_kind(target) {
                    SymbolKind::Method { owner } => self.method_signature(target, owner),
                    _ => None,
                })
        });
        // Получатель метода: `owned this` забирает значение.
        if let ExpressionKind::Member { object, .. } = &callee.kind
            && self.referenced_type(object).is_none()
            && target
                .is_some_and(|target| matches!(self.symbol_kind(target), SymbolKind::Method { .. }))
        {
            let takes = signature
                .as_ref()
                .and_then(|signature| signature.receiver.as_ref())
                .is_some_and(|(passing, _)| *passing == Some(PassingMode::Owned));
            self.walk_expression(walk, object, takes);
        }
        for (position, argument) in arguments.iter().enumerate() {
            let passing = signature.as_ref().map(|signature| {
                let parameter = match &argument.name {
                    Some(name) => signature
                        .parameters
                        .iter()
                        .find(|parameter| parameter.name.as_deref() == Some(name.text.as_str())),
                    None => signature.parameters.get(position),
                };
                parameter.and_then(|parameter| parameter.passing)
            });
            // Встроенные функции и варианты (`Option.Some(x)`) забирают значение.
            let takes = match passing {
                Some(passing) => passing == Some(PassingMode::Owned),
                None => true,
            };
            self.walk_expression(walk, &argument.value, takes);
        }
    }

    /// Разбор принадлежащего значения забирает его (переменные шаблона становятся
    /// владельцами); разбор одолженного — одалживает (переменные шаблона тоже одолжены).
    fn walk_match(&mut self, walk: &mut Walk, match_expression: &MatchExpression) {
        let scrutinee = &match_expression.scrutinee;
        let lends = self.holds_resource(scrutinee) && self.is_lent_place(walk, scrutinee);
        let takes = !lends
            && match_expression
                .arms
                .iter()
                .any(|arm| binds_names(&arm.pattern));
        self.walk_expression(walk, scrutinee, takes);
        let start = walk.state.clone();
        let mut after: State = None;
        for arm in &match_expression.arms {
            walk.state = start.clone();
            self.bind_pattern(walk, &arm.pattern, lends);
            match &arm.body {
                MatchArmBody::Expression(value) => self.walk_expression(walk, value, true),
                MatchArmBody::Block(block) => self.walk_block(walk, block),
            }
            after = merge(&after, &walk.state);
        }
        walk.state = after;
    }

    /// Место, которое не принадлежит этой функции целиком: поле, одолженное имя.
    fn is_lent_place(&self, walk: &Walk, expression: &Expression) -> bool {
        match &expression.kind {
            ExpressionKind::Parenthesized(inner) => self.is_lent_place(walk, inner),
            ExpressionKind::Member { .. } | ExpressionKind::Index { .. } => is_place(expression),
            ExpressionKind::Name(name) => self
                .symbol_at(name.span)
                .is_some_and(|symbol| walk.borrowed.contains_key(&symbol)),
            ExpressionKind::This => matches!(
                self.resolution(expression.span),
                Some(Resolution::Reference(symbol)) if walk.borrowed.contains_key(symbol)
            ),
            _ => false,
        }
    }

    fn bind_pattern(&mut self, walk: &mut Walk, pattern: &Pattern, lends: bool) {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Literal(_) => {}
            PatternKind::Name(path) => {
                if let Some(last) = path.segments.last()
                    && let Some(Resolution::Declaration(symbol)) = self.resolution(last.span)
                {
                    give_back(walk, *symbol);
                    if lends {
                        walk.borrowed.insert(*symbol, "a part of a lent value");
                    }
                }
            }
            PatternKind::Constructor { arguments, .. } => {
                for argument in arguments {
                    self.bind_pattern(walk, argument, lends);
                }
            }
        }
    }

    /// Имя-владелец в выражении: пользоваться можно, только если ресурс ещё у него.
    fn use_owner(
        &mut self,
        walk: &mut Walk,
        symbol: SymbolId,
        name: &str,
        span: Span,
        takes: bool,
    ) {
        let Some(state) = &mut walk.state else {
            return;
        };
        if let Some(given) = state.get(&symbol).copied() {
            let (message, at) = match given {
                Given::Surely(at) => (format!("`{name}` was given away, so it is empty here"), at),
                Given::Maybe(at) => (
                    format!(
                        "`{name}` may have been given away on some path, so it cannot be used here"
                    ),
                    at,
                ),
            };
            let line_hint = if at.start >= span.start {
                "it is given away later in the loop, on the previous step".to_string()
            } else {
                "a resource has one owner; give `name` a new value first, or lend it instead (`shared`, `exclusive`)".replace("name", name)
            };
            record(walk, span, message, line_hint);
            return;
        }
        if !takes {
            return;
        }
        if let Some(how) = walk.borrowed.get(&symbol) {
            record(
                walk,
                span,
                format!("`{name}` is only lent here ({how}), so it cannot be given away"),
                "take it as `owned` to give it away".to_string(),
            );
            return;
        }
        if let Some(state) = &mut walk.state {
            state.insert(symbol, Given::Surely(span));
        }
    }
}

/// Имя снова владеет ресурсом (новое объявление или присваивание).
fn give_back(walk: &mut Walk, symbol: SymbolId) {
    if let Some(state) = &mut walk.state {
        state.remove(&symbol);
    }
    walk.borrowed.remove(&symbol);
}

fn record(walk: &mut Walk, span: Span, message: String, help: String) {
    walk.errors.insert((span.start, span.end, message, help));
}

/// Место в памяти (имя, поле, элемент), а не временное значение.
fn is_place(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Name(_) | ExpressionKind::This => true,
        ExpressionKind::Member { object, .. } | ExpressionKind::Index { object, .. } => {
            is_place(object)
        }
        ExpressionKind::Parenthesized(inner) => is_place(inner),
        _ => false,
    }
}

fn binds_names(pattern: &Pattern) -> bool {
    match &pattern.kind {
        PatternKind::Name(path) => {
            path.segments.len() == 1
                && path.segments[0]
                    .text
                    .starts_with(|first: char| first.is_lowercase())
        }
        PatternKind::Constructor { arguments, .. } => arguments.iter().any(|argument| {
            matches!(&argument.kind, PatternKind::Name(path) if path.segments.len() == 1
                && path.segments[0].text.starts_with(|first: char| first.is_lowercase()))
                || binds_names(argument)
        }),
        _ => false,
    }
}

fn passing_word(passing: Option<PassingMode>) -> &'static str {
    match passing {
        Some(PassingMode::Exclusive) => "an `exclusive` parameter",
        _ => "a `shared` parameter",
    }
}
