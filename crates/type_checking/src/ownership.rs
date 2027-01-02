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
//!
//! Здесь же решается, где компилятор сам освобождает ресурсы с методом `cleanup` (модель
//! памяти: владеемое значение освобождается, когда кончается владелец): в конце блока,
//! при `return`, `break`, `continue`, на пути ошибки `try`, при перезаписи и для
//! выброшенных значений. Владелец, отданный только на части путей, в конце своей области —
//! ошибка: скрытых флагов «отдан ли» во время работы нет.

use diagnostics::codes;
use std::collections::{BTreeSet, HashMap};

use name_resolution::{Resolution, SymbolId, SymbolKind};
use source_files::{FileId, Span};
use syntax_tree::{
    Argument, Block, ElseBranch, Expression, ExpressionKind, FunctionDeclaration, ItemKind,
    MatchArmBody, MatchExpression, PassingMode, Pattern, PatternKind, Statement, StatementKind,
};

use crate::checker::Checker;
use crate::types::Type;

/// Куда записать освобождение.
#[derive(Clone, Copy)]
enum CleanupPlace {
    BlockEnd,
    Exit,
    ArmEnd,
}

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
    /// Сколько областей было открыто до цикла: `break` и `continue` закрывают остальные.
    scope_depth: usize,
}

struct Walk {
    state: State,
    /// Ресурсы, которые только одолжены: параметры `shared`/`exclusive`, `this` и
    /// переменные шаблонов, разбирающих одолженное.
    borrowed: HashMap<SymbolId, &'static str>,
    loops: Vec<LoopExits>,
    /// Сообщения функции без повторов (тело цикла проходится дважды).
    errors: BTreeSet<(usize, usize, String, String)>,
    /// Владельцы, которых нужно освобождать, по открытым областям (снаружи внутрь).
    scopes: Vec<Vec<SymbolId>>,
    /// `this` метода `cleanup`: в его конце освобождаются только поля.
    cleanup_this: Option<SymbolId>,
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
            scopes: vec![Vec::new()],
            cleanup_this: None,
        };
        if let Some(receiver) = &declaration.receiver
            && let Some(symbol) = self.symbol_at(receiver.span)
        {
            if receiver.passing == Some(PassingMode::Owned) {
                self.add_owner(&mut walk, symbol);
                if declaration.is_cleanup {
                    walk.cleanup_this = Some(symbol);
                }
            } else {
                walk.borrowed.insert(symbol, passing_word(receiver.passing));
            }
        }
        for parameter in &declaration.parameters {
            let Some(symbol) = self.symbol_at(parameter.name.span) else {
                continue;
            };
            if parameter.passing == Some(PassingMode::Owned) {
                self.add_owner(&mut walk, symbol);
            } else {
                walk.borrowed
                    .insert(symbol, passing_word(parameter.passing));
            }
        }
        self.walk_block(&mut walk, &declaration.body);
        // Параметры `owned` кончаются вместе с телом: их освобождение — после переменных тела.
        let parameters = self.owners_to_clean(&mut walk, 0, declaration.body.span);
        if walk.state.is_some() && !parameters.is_empty() {
            let location = self.location(declaration.body.span);
            self.record_calls(&walk, location, &parameters);
            self.cleanups
                .at_block_end
                .entry(location)
                .or_default()
                .extend(parameters);
        }
        for (start, end, message, help) in walk.errors {
            self.error(
                codes::RESOURCE_OWNERSHIP,
                Span::new(start, end),
                message,
                Some(help),
            );
        }
    }

    /// Владелец ресурса, который нужно освобождать: попадает в текущую область.
    fn add_owner(&mut self, walk: &mut Walk, symbol: SymbolId) {
        let needs = self
            .local_types
            .get(&symbol)
            .is_some_and(|value_type| self.needs_cleanup(value_type));
        if needs && let Some(scope) = walk.scopes.last_mut() {
            scope.push(symbol);
            if let Some(location) = self.program.symbol(symbol).location {
                self.cleanups.owner_declarations.insert(location);
            }
        }
    }

    /// Кого освободить при выходе из областей с номерами от `from_depth` (изнутри наружу,
    /// в каждой — с последнего объявленного). Владелец, отданный лишь на части путей, —
    /// ошибка: во время работы не хранится, отдан ли он.
    fn owners_to_clean(&self, walk: &mut Walk, from_depth: usize, at: Span) -> Vec<SymbolId> {
        let Some(state) = &walk.state else {
            return Vec::new();
        };
        let mut owners = Vec::new();
        let mut problems = Vec::new();
        for scope in walk.scopes[from_depth.min(walk.scopes.len())..]
            .iter()
            .rev()
        {
            for &symbol in scope.iter().rev() {
                match state.get(&symbol) {
                    Some(Given::Surely(_)) => {}
                    Some(Given::Maybe(given_at)) => problems.push((symbol, *given_at)),
                    None => owners.push(symbol),
                }
            }
        }
        // Конец блока показывается его закрывающей скобкой.
        let text = self.files[self.current_file.0].source_file.text();
        let at = if at.end > at.start && text[..at.end.min(text.len())].ends_with('}') {
            Span::new(at.end - 1, at.end)
        } else {
            at
        };
        for (symbol, given_at) in problems {
            let name = self.program.symbol(symbol).name.clone();
            let line = self.line_of(given_at);
            record(
                walk,
                at,
                format!(
                    "`{name}` is given away only on some paths, so it cannot be released when it ends here"
                ),
                format!(
                    "it is given away on line {line}; give it away on every path or on none — the compiler releases what is still owned"
                ),
            );
        }
        owners
    }

    /// Номер строки места в текущем файле (с 1).
    fn line_of(&self, span: Span) -> usize {
        let text = self.files[self.current_file.0].source_file.text();
        text[..span.start.min(text.len())].matches('\n').count() + 1
    }

    /// Методы `cleanup`, которые вызовет освобождение владельцев, — для проверки эффектов.
    fn record_calls(
        &mut self,
        walk: &Walk,
        location: name_resolution::Location,
        owners: &[SymbolId],
    ) {
        let mut methods = Vec::new();
        for &owner in owners {
            let Some(value_type) = self.local_types.get(&owner).cloned() else {
                continue;
            };
            if walk.cleanup_this == Some(owner) {
                self.collect_part_cleanup_methods(&value_type, &mut methods, 0);
            } else {
                self.collect_cleanup_methods(&value_type, &mut methods, 0);
            }
        }
        if !methods.is_empty() {
            let calls = self.cleanups.calls.entry(location).or_default();
            for method in methods {
                if !calls.contains(&method) {
                    calls.push(method);
                }
            }
        }
    }

    fn collect_cleanup_methods(
        &self,
        value_type: &Type,
        methods: &mut Vec<SymbolId>,
        depth: usize,
    ) {
        if depth > 64 {
            return;
        }
        let value_type = self.underlying(value_type);
        if let Type::Named { symbol, .. } = &value_type
            && let Some(&method) = self.cleanups.methods.get(symbol)
        {
            methods.push(method);
            return;
        }
        // `dynamic` ресурсного контракта: освобождение любого типа, который его выполняет.
        if let Type::Dynamic(contract) = &value_type {
            let mut implementations: Vec<SymbolId> = self
                .fulfillments
                .iter()
                .filter(|(_, fulfilled)| fulfilled == contract)
                .filter_map(|(owner, _)| self.cleanups.methods.get(owner).copied())
                .collect();
            implementations.sort();
            implementations.dedup();
            methods.extend(implementations);
            return;
        }
        self.collect_part_cleanup_methods(&value_type, methods, depth);
    }

    /// Методы освобождения частей значения (полей, данных вариантов).
    fn collect_part_cleanup_methods(
        &self,
        value_type: &Type,
        methods: &mut Vec<SymbolId>,
        depth: usize,
    ) {
        let Type::Named { symbol, arguments } = self.underlying(value_type) else {
            return;
        };
        // Массив ресурсов освобождает каждый элемент.
        if Some(symbol) == self.library.array {
            if let Some(element) = arguments.first()
                && self.needs_cleanup(element)
            {
                self.collect_cleanup_methods(element, methods, depth + 1);
            }
            return;
        }
        let parts: Vec<Type> = match (
            self.struct_fields.get(&symbol),
            self.enum_variants.get(&symbol),
        ) {
            (Some(fields), _) => fields
                .iter()
                .map(|field| field.field_type.clone())
                .collect(),
            (None, Some(variants)) => variants
                .iter()
                .flat_map(|variant| variant.payload.iter().map(|field| field.field_type.clone()))
                .collect(),
            (None, None) => return,
        };
        for part in parts {
            let part = part.substitute_parameters(symbol, &arguments);
            if self.needs_cleanup(&part) {
                self.collect_cleanup_methods(&part, methods, depth + 1);
            }
        }
    }

    /// Освобождение в этом месте: владельцы и методы для проверки эффектов.
    fn record_cleanup(
        &mut self,
        walk: &Walk,
        kind: CleanupPlace,
        span: Span,
        owners: Vec<SymbolId>,
    ) {
        let location = self.location(span);
        self.record_calls(walk, location, &owners);
        let map = match kind {
            CleanupPlace::BlockEnd => &mut self.cleanups.at_block_end,
            CleanupPlace::Exit => &mut self.cleanups.at_exit,
            CleanupPlace::ArmEnd => &mut self.cleanups.at_arm_end,
        };
        if owners.is_empty() {
            map.remove(&location);
        } else {
            map.insert(location, owners);
        }
    }

    /// Значение выражения нужно освободить сразу (оно выброшено или перезаписано).
    fn record_value_cleanup(
        &mut self,
        walk: &Walk,
        span: Span,
        value_type: &Type,
        overwritten: bool,
    ) {
        let location = self.location(span);
        let mut methods = Vec::new();
        self.collect_cleanup_methods(value_type, &mut methods, 0);
        let _ = walk;
        if !methods.is_empty() {
            let calls = self.cleanups.calls.entry(location).or_default();
            for method in methods {
                if !calls.contains(&method) {
                    calls.push(method);
                }
            }
        }
        if overwritten {
            self.cleanups.overwritten.insert(location);
        } else {
            self.cleanups.discarded.insert(location);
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

    fn needs_cleanup_at(&self, expression: &Expression) -> bool {
        self.type_at(expression)
            .is_some_and(|value_type| self.needs_cleanup(&value_type))
    }

    fn walk_block(&mut self, walk: &mut Walk, block: &Block) {
        walk.scopes.push(Vec::new());
        for statement in &block.statements {
            self.walk_statement(walk, statement);
        }
        let depth = walk.scopes.len() - 1;
        let owners = self.owners_to_clean(walk, depth, block.span);
        if walk.state.is_some() {
            self.record_cleanup(walk, CleanupPlace::BlockEnd, block.span, owners);
        }
        walk.scopes.pop();
    }

    fn walk_statement(&mut self, walk: &mut Walk, statement: &Statement) {
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                self.walk_expression(walk, &declaration.initializer, true);
                if let Some(symbol) = self.symbol_at(declaration.name.span) {
                    give_back(walk, symbol);
                    self.add_owner(walk, symbol);
                } else if let Some(value_type) = self.type_at(&declaration.initializer)
                    && self.needs_cleanup(&value_type)
                {
                    // `let _ = value`: значение выброшено — освобождается сразу.
                    self.record_value_cleanup(
                        walk,
                        declaration.initializer.span,
                        &value_type,
                        false,
                    );
                }
            }
            StatementKind::Assignment { target, value, .. } => {
                self.walk_expression(walk, value, true);
                let target_type = self.type_at(target);
                let needs_cleanup = target_type
                    .as_ref()
                    .is_some_and(|value_type| self.needs_cleanup(value_type));
                // Имени присваивают новый ресурс: оно снова владеет.
                if let ExpressionKind::Name(name) = &target.kind
                    && let Some(symbol) = self.symbol_at(name.span)
                {
                    let given = walk
                        .state
                        .as_ref()
                        .and_then(|state| state.get(&symbol).copied());
                    match given {
                        Some(Given::Surely(_)) => {}
                        Some(Given::Maybe(_)) if needs_cleanup => record(
                            walk,
                            target.span,
                            format!(
                                "`{}` is given away only on some paths, so its old value cannot be released here",
                                name.text
                            ),
                            "give it away on every path before giving it a new value".to_string(),
                        ),
                        _ if needs_cleanup => {
                            if let Some(target_type) = &target_type {
                                self.record_value_cleanup(walk, statement.span, target_type, true);
                            }
                        }
                        _ => {}
                    }
                    // Имя снова владеет; одолженное (`exclusive`) остаётся одолженным.
                    if let Some(state) = &mut walk.state {
                        state.remove(&symbol);
                    }
                } else {
                    self.walk_expression(walk, target, false);
                    // Старое значение поля или элемента освобождается перед записью.
                    if needs_cleanup && let Some(target_type) = &target_type {
                        self.record_value_cleanup(walk, statement.span, target_type, true);
                    }
                }
            }
            StatementKind::Expression(expression) => {
                let discarded = self.needs_cleanup_at(expression)
                    && !is_place(expression)
                    && !matches!(expression.kind, ExpressionKind::Match(_));
                self.walk_expression(walk, expression, discarded);
                if discarded && let Some(value_type) = self.type_at(expression) {
                    self.record_value_cleanup(walk, expression.span, &value_type, false);
                }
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
                if let Some(symbol) = self.symbol_at(for_statement.variable.name.span)
                    && self
                        .local_types
                        .get(&symbol)
                        .is_some_and(|value_type| self.needs_cleanup(value_type))
                {
                    record(
                        walk,
                        for_statement.variable.name.span,
                        "a `for` loop cannot hand out resources that must be released".to_string(),
                        "take them one by one: `loop { match (cursor.Next()) { ... } }`"
                            .to_string(),
                    );
                }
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
                let owners = self.owners_to_clean(walk, 0, statement.span);
                self.record_cleanup(walk, CleanupPlace::Exit, statement.span, owners);
                walk.state = None;
            }
            StatementKind::Break | StatementKind::Continue => {
                let depth = walk.loops.last().map_or(0, |exits| exits.scope_depth);
                let owners = self.owners_to_clean(walk, depth, statement.span);
                self.record_cleanup(walk, CleanupPlace::Exit, statement.span, owners);
                let state = walk.state.take();
                if let Some(exits) = walk.loops.last_mut() {
                    if matches!(statement.kind, StatementKind::Break) {
                        exits.breaks.push(state);
                    } else {
                        exits.continues.push(state);
                    }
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
                if let Some(parent) = &region.parent {
                    self.walk_expression(walk, parent, false);
                }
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
            walk.loops.push(LoopExits {
                scope_depth: walk.scopes.len(),
                ..LoopExits::default()
            });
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
        if !takes && is_temporary(expression) && self.needs_cleanup_at(expression) {
            record(
                walk,
                expression.span,
                "this resource would be lost: it is only looked at here, and nothing owns it".to_string(),
                "give it a name first: `let value = ...`; the compiler releases it when the name ends".to_string(),
            );
        }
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
                // `Option.None` — вариант, а не поле.
                if takes && is_place(object) && self.referenced_type(object).is_none() {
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
                if takes && is_place(object) {
                    record(
                        walk,
                        expression.span,
                        "a resource cannot be taken out of an array element".to_string(),
                        "take it with `slots.Take(i)` (it leaves `Option.None`), or lend it where it lies: `match (slots[i]) { ... }`".to_string(),
                    );
                }
                self.walk_expression(walk, object, false);
                self.walk_expression(walk, index, false);
            }
            ExpressionKind::Unary { operand, .. } => self.walk_expression(walk, operand, false),
            ExpressionKind::Binary { left, right, .. } => {
                self.walk_expression(walk, left, false);
                self.walk_expression(walk, right, false);
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.walk_expression(walk, condition, false);
                // Ресурс может прийти из любой ветви: разбираются обе как возможные.
                self.walk_expression(walk, when_true, false);
                self.walk_expression(walk, when_false, false);
            }
            ExpressionKind::Try(inner) => {
                self.walk_expression(walk, inner, true);
                // Путь ошибки уходит из функции: всё, чем она ещё владеет, освобождается.
                let owners = self.owners_to_clean(walk, 0, expression.span);
                self.record_cleanup(walk, CleanupPlace::Exit, expression.span, owners);
            }
            ExpressionKind::Parenthesized(inner) => self.walk_expression(walk, inner, takes),
            ExpressionKind::Lambda { body, .. } => match body.as_ref() {
                syntax_tree::LambdaBody::Expression(expression) => {
                    self.walk_expression(walk, expression, false);
                }
                syntax_tree::LambdaBody::Block(block) => self.walk_block(walk, block),
            },
            ExpressionKind::ValueLiteral { fields, .. } => {
                let mut given: Option<Span> = None;
                for field in fields {
                    self.check_try_after_given(walk, given, &field.value);
                    self.walk_expression(walk, &field.value, true);
                    if self.needs_cleanup_at(&field.value) {
                        given = Some(field.value.span);
                    }
                }
            }
            ExpressionKind::Success(value) => {
                if let Some(value) = value {
                    self.walk_expression(walk, value, true);
                }
            }
            ExpressionKind::Failure(value) => self.walk_expression(walk, value, true),
            ExpressionKind::TextTemplate(parts) => {
                for value in ExpressionKind::template_values(parts) {
                    self.walk_expression(walk, value, false);
                }
            }
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.walk_expression(walk, element, true);
                }
            }
            ExpressionKind::Call {
                callee, arguments, ..
            } => self.walk_call(walk, expression, callee, arguments),
            ExpressionKind::Match(match_expression) => {
                self.walk_match(walk, match_expression, expression.span);
            }
        }
    }

    /// `Pair{first: buffer, second: try Load()}`: если `try` уйдёт по ошибке, ресурс уже
    /// отдан недособранному значению и потерялся бы. Проще вычислить `try` строкой выше.
    fn check_try_after_given(&mut self, walk: &mut Walk, given: Option<Span>, value: &Expression) {
        if given.is_some() && contains_try(value) {
            record(
                walk,
                value.span,
                "`try` here could leave early after a resource was already given to this value"
                    .to_string(),
                "compute it on its own line first: `let part = try ...`".to_string(),
            );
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
        // Ресурс, уже отданный этому вызову (для проверки `try` в следующих аргументах).
        let mut given: Option<Span> = None;
        let is_gpu_run = target.is_some_and(|target| {
            (self.symbol_name(target) == "Run"
                || crate::calls::DrawKind::of(self.symbol_name(target)).is_some())
                && matches!(self.symbol_kind(target), SymbolKind::Method { owner }
                    if Some(owner) == self.library.gpu)
        });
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
            if takes && self.needs_cleanup_at(object) {
                given = Some(object.span);
            }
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
            // Встроенные функции и варианты (`Option.Some(x)`) забирают значение; запуск ядра
            // (`Gpu.Run`) массивы только одалживает.
            let takes = match passing {
                Some(passing) => passing == Some(PassingMode::Owned),
                None => !is_gpu_run,
            };
            self.check_try_after_given(walk, given, &argument.value);
            self.walk_expression(walk, &argument.value, takes);
            if takes && self.needs_cleanup_at(&argument.value) {
                given = Some(argument.value.span);
            }
        }
    }

    /// Разбор принадлежащего значения забирает его (переменные шаблона становятся
    /// владельцами); разбор одолженного — одалживает (переменные шаблона тоже одолжены).
    /// Временное значение (`match (Load())`) разбор забирает всегда.
    fn walk_match(&mut self, walk: &mut Walk, match_expression: &MatchExpression, span: Span) {
        let [scrutinee] = match_expression.scrutinees.as_slice() else {
            self.walk_match_of_several(walk, match_expression);
            return;
        };
        let lends = self.holds_resource(scrutinee) && self.is_lent_place(walk, scrutinee);
        let takes = !lends
            && (!is_place(scrutinee)
                || match_expression
                    .arms
                    .iter()
                    .any(|arm| binds_names(&arm.pattern)));
        self.walk_expression(walk, scrutinee, takes);
        if takes
            && let Some(value_type) = self.type_at(scrutinee)
            && self.needs_cleanup(&value_type)
        {
            // Части под `_` (и всё значение под `_`) освобождаются в начале своей ветки.
            let location = self.location(span);
            self.cleanups.consuming_matches.insert(location);
            let mut methods = Vec::new();
            self.collect_cleanup_methods(&value_type, &mut methods, 0);
            let calls = self.cleanups.calls.entry(location).or_default();
            for method in methods {
                if !calls.contains(&method) {
                    calls.push(method);
                }
            }
        }
        let start = walk.state.clone();
        let mut after: State = None;
        for arm in &match_expression.arms {
            walk.state = start.clone();
            walk.scopes.push(Vec::new());
            self.bind_pattern(walk, &arm.pattern, lends);
            if let Some(guard) = &arm.guard {
                self.walk_expression(walk, guard, false);
            }
            let body_span = match &arm.body {
                MatchArmBody::Expression(value) => {
                    self.walk_expression(walk, value, true);
                    value.span
                }
                MatchArmBody::Block(block) => {
                    self.walk_block(walk, block);
                    block.span
                }
            };
            let depth = walk.scopes.len() - 1;
            let owners = self.owners_to_clean(walk, depth, body_span);
            if walk.state.is_some() {
                self.record_cleanup(walk, CleanupPlace::ArmEnd, body_span, owners);
            }
            walk.scopes.pop();
            after = merge(&after, &walk.state);
        }
        walk.state = after;
    }

    /// `match (first, second)`: значения только читаются. Ресурс разбирается своим `match`
    /// (его части под `_` освобождаются по правилам одного значения).
    fn walk_match_of_several(&mut self, walk: &mut Walk, match_expression: &MatchExpression) {
        for scrutinee in &match_expression.scrutinees {
            if self.holds_resource(scrutinee) {
                self.error(
                    codes::RESOURCE_OWNERSHIP,
                    scrutinee.span,
                    "a `match` with several values cannot take a resource".to_string(),
                    Some("match the resource on its own: `match (resource) { ... }`".to_string()),
                );
            }
            self.walk_expression(walk, scrutinee, false);
        }
        let start = walk.state.clone();
        let mut after: State = None;
        for arm in &match_expression.arms {
            walk.state = start.clone();
            walk.scopes.push(Vec::new());
            self.bind_pattern(walk, &arm.pattern, false);
            if let Some(guard) = &arm.guard {
                self.walk_expression(walk, guard, false);
            }
            let body_span = match &arm.body {
                MatchArmBody::Expression(value) => {
                    self.walk_expression(walk, value, true);
                    value.span
                }
                MatchArmBody::Block(block) => {
                    self.walk_block(walk, block);
                    block.span
                }
            };
            let depth = walk.scopes.len() - 1;
            let owners = self.owners_to_clean(walk, depth, body_span);
            if walk.state.is_some() {
                self.record_cleanup(walk, CleanupPlace::ArmEnd, body_span, owners);
            }
            walk.scopes.pop();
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
                    } else {
                        self.add_owner(walk, *symbol);
                    }
                }
            }
            PatternKind::Constructor { arguments, .. }
            | PatternKind::Tuple(arguments)
            | PatternKind::Alternatives(arguments) => {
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

/// Новое значение, которого ещё никто не держит: результат вызова, `match`, сборка.
fn is_temporary(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Call { .. }
        | ExpressionKind::Match(_)
        | ExpressionKind::ValueLiteral { .. }
        | ExpressionKind::Success(_)
        | ExpressionKind::Failure(_)
        | ExpressionKind::Try(_) => true,
        ExpressionKind::Parenthesized(inner) => is_temporary(inner),
        _ => false,
    }
}

/// Есть ли в выражении `try` (вне вложенных `match`-веток это ранний выход).
fn contains_try(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Try(_) => true,
        ExpressionKind::Parenthesized(inner) | ExpressionKind::Unary { operand: inner, .. } => {
            contains_try(inner)
        }
        ExpressionKind::Failure(inner) => contains_try(inner),
        ExpressionKind::Success(inner) => inner.as_deref().is_some_and(contains_try),
        ExpressionKind::Binary { left, right, .. } => contains_try(left) || contains_try(right),
        ExpressionKind::Conditional {
            condition,
            when_true,
            when_false,
        } => contains_try(condition) || contains_try(when_true) || contains_try(when_false),
        ExpressionKind::Member { object, .. } => contains_try(object),
        ExpressionKind::Index { object, index } => contains_try(object) || contains_try(index),
        ExpressionKind::Call {
            callee, arguments, ..
        } => {
            contains_try(callee)
                || arguments
                    .iter()
                    .any(|argument| contains_try(&argument.value))
        }
        ExpressionKind::ValueLiteral { fields, .. } => {
            fields.iter().any(|field| contains_try(&field.value))
        }
        ExpressionKind::ArrayLiteral(elements) => elements.iter().any(contains_try),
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
