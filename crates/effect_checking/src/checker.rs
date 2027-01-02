//! Обход тел функций и графа вызовов.

use std::collections::HashMap;

use diagnostics::{Code, Diagnostic, Fix, codes};
use name_resolution::{
    Location, ModuleId, ProgramFile, Resolution, ResolvedProgram, SymbolId, SymbolKind,
};
use source_files::{FileId, Span};
use syntax_tree::{
    Block, EffectKind, ElseBranch, Expression, ExpressionKind, FunctionDeclaration, IfStatement,
    ItemKind, MatchArmBody, Statement, StatementKind,
};
use type_checking::TypedProgram;

use crate::effects::EffectSet;

mod gpu;

/// Функция, задача или метод программы.
struct FunctionEntry<'a> {
    file: FileId,
    declaration: &'a FunctionDeclaration,
    effects: EffectSet,
    /// `Load` или `Vector3.Length` — для сообщений.
    display_name: String,
}

/// Чей код сейчас проверяется.
#[derive(Clone, Copy)]
enum Context<'a> {
    Function(usize),
    Constant(&'a str),
    /// Тело лямбды: `effects` — эффекты параметра-функции, куда она передаётся (тело должно
    /// укладываться в них), `caller` — функция, в чьём теле написана лямбда (её эффекты
    /// поднимаются к вызывающему: он ждёт вызов). Тело обходится и контекстом вызывающего.
    Lambda {
        caller: usize,
        effects: EffectSet,
    },
}

pub(crate) struct EffectChecker<'a> {
    files: &'a [ProgramFile<'a>],
    program: &'a ResolvedProgram,
    typed: &'a TypedProgram,
    functions: Vec<FunctionEntry<'a>>,
    function_by_symbol: HashMap<SymbolId, usize>,
    /// Есть ли у модуля манифест `hardware_permissions`.
    modules_with_permissions: Vec<ModuleId>,
    /// Разрешения манифеста каждого модуля (`concurrency_primitives` и другие).
    module_permissions: HashMap<ModuleId, Vec<String>>,
    diagnostics: Vec<Vec<Diagnostic>>,
    current_file: FileId,
    /// Вызовы между функциями с ограниченным временем: вызывающая, вызываемая.
    bounded_calls: Vec<(usize, usize)>,
    /// Функции, ставшие значениями (`less = IsLess`): их может вызвать любой вызов
    /// функции-значения.
    taken_as_values: Vec<usize>,
    /// Функции с ограниченным временем, которые вызывают функции-значения.
    bounded_value_callers: Vec<usize>,
}

impl<'a> EffectChecker<'a> {
    pub(crate) fn new(
        files: &'a [ProgramFile<'a>],
        program: &'a ResolvedProgram,
        typed: &'a TypedProgram,
    ) -> Self {
        EffectChecker {
            files,
            program,
            typed,
            functions: Vec::new(),
            function_by_symbol: HashMap::new(),
            modules_with_permissions: Vec::new(),
            module_permissions: HashMap::new(),
            diagnostics: files.iter().map(|_| Vec::new()).collect(),
            current_file: FileId(0),
            bounded_calls: Vec::new(),
            taken_as_values: Vec::new(),
            bounded_value_callers: Vec::new(),
        }
    }

    pub(crate) fn finish(mut self) -> Vec<Vec<Diagnostic>> {
        for file_diagnostics in &mut self.diagnostics {
            file_diagnostics.sort_by_key(|diagnostic| {
                (
                    diagnostic.span.start,
                    diagnostic.span.end,
                    diagnostic.code.name(),
                    diagnostic.message.clone(),
                )
            });
            // Тело лямбды обходится дважды (контекстом вызывающего и параметра): одинаковые
            // сообщения — одно.
            file_diagnostics
                .dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);
        }
        self.diagnostics
    }

    fn error(&mut self, code: Code, span: Span, message: String, help: Option<String>) {
        self.error_with_fix(code, span, message, help, None);
    }

    fn error_with_fix(
        &mut self,
        code: Code,
        span: Span,
        message: String,
        help: Option<String>,
        fix: Option<Fix>,
    ) {
        let mut diagnostic = Diagnostic::error(code, message, span);
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        if let Some(fix) = fix {
            diagnostic = diagnostic.with_fix(fix);
        }
        self.diagnostics[self.current_file.0].push(diagnostic);
    }

    /// Готовая правка «дописать эффект объявлению»: после последнего эффекта, а без
    /// эффектов — перед словом `function`/`task` (оно стоит прямо перед типом результата).
    /// Эффекты поднимаются по цепочке вызовов: каждый круг `flick fix` добавляет один.
    fn effect_fix(&self, function_index: usize, kind: EffectKind, keyword: &str) -> Option<Fix> {
        let entry = &self.functions[function_index];
        let declaration = entry.declaration;
        if declaration.effects.iter().any(|effect| effect.kind == kind) {
            return None;
        }
        let description = format!("add `{keyword}` to `{}`", entry.display_name);
        if let Some(last) = declaration.effects.last() {
            return Some(Fix::replace(
                description,
                Span::new(last.span.end, last.span.end),
                format!(" {keyword}"),
            ));
        }
        let text = self.files[entry.file.0].source_file.text();
        let before = text[..declaration.return_type.span.start].trim_end();
        let keyword_start = ["function", "task"].iter().find_map(|word| {
            let start = before.strip_suffix(word).map(str::len)?;
            // Перед словом должна быть граница имени, а не часть другого слова.
            if before[..start]
                .chars()
                .next_back()
                .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_')
            {
                return None;
            }
            Some(start)
        })?;
        Some(Fix::replace(
            description,
            Span::new(keyword_start, keyword_start),
            format!("{keyword} "),
        ))
    }

    fn declared_symbol(&self, file: FileId, span: Span) -> Option<SymbolId> {
        match self.program.resolutions.get(&Location { file, span })? {
            Resolution::Declaration(symbol) => Some(*symbol),
            _ => None,
        }
    }

    fn module_of_file(&self, file: FileId) -> Option<ModuleId> {
        self.program
            .modules
            .iter()
            .position(|module| module.files.contains(&file))
            .map(ModuleId)
    }

    // ----- Сбор функций -----

    pub(crate) fn collect_functions(&mut self) {
        let files = self.files;
        for (index, file) in files.iter().enumerate() {
            let file_id = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                match &item.kind {
                    ItemKind::Function(declaration) => {
                        let name = declaration.name.text.clone();
                        self.add_function(file_id, declaration, name);
                    }
                    ItemKind::Extend(extend) => {
                        for method in &extend.methods {
                            if let ItemKind::Function(declaration) = &method.kind {
                                let name =
                                    format!("{}.{}", extend.type_name.text, declaration.name.text);
                                self.add_function(file_id, declaration, name);
                            }
                        }
                    }
                    // Методы контракта: тела нет, но эффекты объявлены — по ним проверяются
                    // вызовы через контракт и методы типов, которые его выполняют.
                    ItemKind::Contract(contract) => {
                        for declaration in &contract.methods {
                            let name = format!("{}.{}", contract.name.text, declaration.name.text);
                            self.add_function(file_id, declaration, name);
                        }
                    }
                    ItemKind::HardwarePermissions(permissions) => {
                        if let Some(module) = self.module_of_file(file_id) {
                            self.modules_with_permissions.push(module);
                            self.module_permissions.entry(module).or_default().extend(
                                permissions.iter().map(|permission| permission.text.clone()),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn add_function(
        &mut self,
        file: FileId,
        declaration: &'a FunctionDeclaration,
        display_name: String,
    ) {
        let index = self.functions.len();
        if let Some(symbol) = self.declared_symbol(file, declaration.name.span) {
            self.function_by_symbol.insert(symbol, index);
        }
        let mut effects = EffectSet::from_declaration(&declaration.effects);
        // Ядро видеокарты — `realtime`-код: ограниченное время, без ожидания и рекурсии.
        if declaration.kernel.is_some() || declaration.shader.is_some() {
            effects.realtime = true;
        }
        // Проверка может готовить данные как угодно, в том числе ждать (вывод, файлы).
        // Проверки и замеры могут ждать и изображать железо (порты, прерывания).
        if matches!(
            declaration.kind,
            syntax_tree::FunctionKind::Test | syntax_tree::FunctionKind::Benchmark
        ) {
            effects.may_block = true;
            effects.touches_hardware = true;
        }
        self.functions.push(FunctionEntry {
            file,
            declaration,
            effects,
            display_name,
        });
    }

    // ----- Контракты -----

    /// Метод типа, выполняющего контракт, обещает не больше, чем метод контракта: код,
    /// вызывающий через контракт, полагается только на эффекты контракта.
    pub(crate) fn check_contract_implementations(&mut self) {
        let mut pairs: Vec<(SymbolId, SymbolId)> = self
            .typed
            .contract_implementations
            .iter()
            .flat_map(|(contract, implementations)| {
                implementations
                    .iter()
                    .map(move |implementation| (*contract, *implementation))
            })
            .collect();
        pairs.sort();
        for (contract_method, implementation) in pairs {
            let (Some(&wanted), Some(&written)) = (
                self.function_by_symbol.get(&contract_method),
                self.function_by_symbol.get(&implementation),
            ) else {
                continue;
            };
            let promised = self.functions[wanted].effects;
            let actual = self.functions[written].effects;
            let contract_name = self.functions[wanted].display_name.clone();
            let name = self.functions[written].display_name.clone();
            let span = self.functions[written].declaration.name.span;
            self.current_file = self.functions[written].file;
            let problems = [
                (
                    promised.realtime && !actual.realtime,
                    "`realtime`, so it must be `realtime` too",
                ),
                (
                    promised.compile_time && !actual.compile_time,
                    "`compile_time`, so it must be `compile_time` too",
                ),
                (
                    actual.may_block && !promised.may_block,
                    "not `may_block`, so it must not block",
                ),
                (
                    actual.touches_hardware && !promised.touches_hardware,
                    "not `touches_hardware`, so it must not touch hardware",
                ),
            ];
            for (is_problem, what) in problems {
                if is_problem {
                    self.error(
                        codes::CONTRACT_EFFECTS,
                        span,
                        format!("`{name}` fulfills `{contract_name}`, which is {what}"),
                        Some(
                            "code that calls through the contract relies on the contract's effects"
                                .to_string(),
                        ),
                    );
                }
            }
        }
    }

    // ----- Несовместимые эффекты -----

    /// Эффекты, которые не могут стоять вместе: `realtime` не ждёт, `compile_time` не трогает мир.
    pub(crate) fn check_declared_effects(&mut self) {
        let conflicts = [
            (
                EffectKind::Realtime,
                EffectKind::MayBlock,
                "`realtime` code must never wait",
            ),
            (
                EffectKind::InterruptHandler,
                EffectKind::MayBlock,
                "an interrupt handler must never wait",
            ),
            (
                EffectKind::CompileTime,
                EffectKind::MayBlock,
                "the compiler cannot wait while it runs a function",
            ),
            (
                EffectKind::CompileTime,
                EffectKind::TouchesHardware,
                "the compiler has no access to the hardware of the target machine",
            ),
            (
                EffectKind::CompileTime,
                EffectKind::InterruptHandler,
                "an interrupt handler runs on the target machine, not in the compiler",
            ),
        ];
        for index in 0..self.functions.len() {
            let entry = &self.functions[index];
            self.current_file = entry.file;
            let effects = &entry.declaration.effects;
            let mut found = Vec::new();
            for (first, second, reason) in conflicts {
                let first_effect = effects.iter().find(|effect| effect.kind == first);
                let second_effect = effects.iter().find(|effect| effect.kind == second);
                if let (Some(_), Some(second_effect)) = (first_effect, second_effect) {
                    found.push((first, second, second_effect.span, reason));
                }
            }
            for (first, second, span, reason) in found {
                self.error(
                    codes::CONFLICTING_EFFECTS,
                    span,
                    format!(
                        "a function cannot be both `{}` and `{}`",
                        first.keyword(),
                        second.keyword()
                    ),
                    Some(reason.to_string()),
                );
            }
        }
    }

    // ----- Тела функций -----

    pub(crate) fn check_bodies(&mut self) {
        for index in 0..self.functions.len() {
            self.current_file = self.functions[index].file;
            let body = &self.functions[index].declaration.body;
            self.walk_block(body, Context::Function(index));
            self.check_automatic_cleanups(index);
        }
    }

    /// Освобождения, которые добавил компилятор (методы `cleanup`), — такие же вызовы:
    /// `realtime`-функция не может закрыть ресурс, закрытие которого ждёт систему.
    fn check_automatic_cleanups(&mut self, index: usize) {
        let file = self.functions[index].file;
        let body = self.functions[index].declaration.body.span;
        let text = self.files[file.0].source_file.text();
        let sites: Vec<(Span, Vec<SymbolId>)> = self
            .typed
            .cleanups
            .calls
            .iter()
            .filter(|(location, _)| {
                location.file == file
                    && location.span.start >= body.start
                    && location.span.end <= body.end
            })
            .map(|(location, methods)| (location.span, methods.clone()))
            .collect();
        for (span, methods) in sites {
            // Конец блока показывается его закрывающей скобкой.
            let shown = if span.end > span.start && text[..span.end].ends_with('}') {
                Span::new(span.end - 1, span.end)
            } else {
                span
            };
            for method in methods {
                let callee_index = self.function_by_symbol.get(&method).copied();
                let callee = callee_index.map_or_else(
                    || self.builtin_effects(method),
                    |callee| self.functions[callee].effects,
                );
                let name = self.callee_name(method);
                let before = self.diagnostics[file.0].len();
                self.check_call_effects(
                    shown,
                    callee,
                    callee_index,
                    name,
                    Context::Function(index),
                );
                // Вызов не написан в коде: сообщение говорит, откуда он.
                for diagnostic in &mut self.diagnostics[file.0][before..] {
                    diagnostic.message.push_str(
                        " (the compiler calls it here to release a resource whose owner ends)",
                    );
                }
            }
        }
    }

    pub(crate) fn check_constants(&mut self) {
        let files = self.files;
        for (index, file) in files.iter().enumerate() {
            if file.tree.module.is_none() {
                continue;
            }
            self.current_file = FileId(index);
            for item in &file.tree.items {
                if let ItemKind::Constant(constant) = &item.kind {
                    self.walk_expression(&constant.value, Context::Constant(&constant.name.text));
                }
                // Значения полей по умолчанию — константы, как и `constant`.
                if let ItemKind::Struct(declaration) = &item.kind {
                    for field in &declaration.fields {
                        if let Some(default) = &field.default {
                            self.walk_expression(default, Context::Constant(&field.name.text));
                        }
                    }
                }
            }
        }
    }

    fn walk_block(&mut self, block: &Block, context: Context) {
        for statement in &block.statements {
            self.walk_statement(statement, context);
        }
    }

    fn walk_statement(&mut self, statement: &Statement, context: Context) {
        let effects = self.effects_of(context);
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                self.walk_expression(&declaration.initializer, context);
            }
            StatementKind::Assignment {
                target,
                operator,
                value,
            } => {
                self.walk_expression(target, context);
                self.walk_expression(value, context);
                // Составное присваивание с методом-знаком (`m *= other`) — вызов метода.
                if operator.is_some() {
                    self.check_operator_call(statement.span, context);
                }
            }
            StatementKind::Expression(expression) => self.walk_expression(expression, context),
            StatementKind::If(if_statement) => self.walk_if(if_statement, context),
            StatementKind::For(for_statement) => {
                self.walk_expression(&for_statement.iterable, context);
                let location = Location {
                    file: self.current_file,
                    span: for_statement.iterable.span,
                };
                // Цикл по курсору вызывает его `Next` на каждом шаге; сколько шагов —
                // компилятор не знает.
                if let Some(&next) = self.typed.cursor_methods.get(&location) {
                    self.check_call(for_statement.iterable.span, next, context);
                    if effects.is_bounded() && for_statement.maximum_iterations.is_none() {
                        let word = self.bounded_word(context);
                        self.error(codes::UNBOUNDED_LOOP,
                            statement.span,
                            format!("a loop over a cursor in `{word}` code needs `maximum_iterations`"),
                            Some(
                                "bound the loop: `for (let item in cursor) maximum_iterations 1000`"
                                    .to_string(),
                            ),
                        );
                    }
                }
                if let Some(maximum_iterations) = &for_statement.maximum_iterations {
                    self.walk_expression(maximum_iterations, context);
                }
                self.walk_block(&for_statement.body, context);
            }
            StatementKind::While(while_statement) => {
                if effects.is_bounded() && while_statement.maximum_iterations.is_none() {
                    let word = self.bounded_word(context);
                    self.error(
                        codes::UNBOUNDED_LOOP,
                        statement.span,
                        format!("`while` in `{word}` code needs `maximum_iterations`"),
                        Some(
                            "bound the loop: `while (condition) maximum_iterations 1000`"
                                .to_string(),
                        ),
                    );
                }
                self.walk_expression(&while_statement.condition, context);
                if let Some(maximum_iterations) = &while_statement.maximum_iterations {
                    self.walk_expression(maximum_iterations, context);
                }
                self.walk_block(&while_statement.body, context);
            }
            StatementKind::Loop(body) => {
                if effects.is_bounded() {
                    let word = self.bounded_word(context);
                    self.error(
                        codes::UNBOUNDED_LOOP,
                        statement.span,
                        format!("an endless `loop` is not allowed in `{word}` code"),
                        Some("use `while (condition) maximum_iterations N`".to_string()),
                    );
                }
                self.walk_block(body, context);
            }
            StatementKind::Return(value) => {
                if let Some(value) = value {
                    self.walk_expression(value, context);
                }
            }
            StatementKind::Break | StatementKind::Continue => {}
            StatementKind::Hardware(body) => {
                self.check_hardware_block(statement.span, context);
                self.walk_block(body, context);
            }
            // Задачи в `parallel` проверяются как обычные вызовы: их эффекты входят в эффекты
            // вызывающего. Сам блок разрешён и в `realtime`: задачи раздаются уже
            // арендованным ядрам, без запросов к системе.
            StatementKind::Parallel(body) => self.walk_block(body, context),
            StatementKind::Assembly(assembly) => {
                self.require_permission(statement.span, "inline_assembly", "`assembly`");
                for operand in &assembly.operands {
                    if let Some(value) = &operand.value {
                        self.walk_expression(value, context);
                    }
                }
            }
            StatementKind::Region(region) => {
                // Правило G: создание региона — запрос памяти у системы, его время не ограничено.
                // Выделение внутри уже созданного региона — сдвиг указателя, оно разрешено.
                // Кусок другого региона (`in frame`) — сдвиг указателя: можно везде.
                if effects.is_bounded() && region.parent.is_none() {
                    let word = self.bounded_word(context);
                    self.error(codes::REALTIME_VIOLATION,
                        statement.span,
                        format!("a region cannot be created in `{word}` code"),
                        Some(
                            "take a piece of a region passed in: `region scratch capacity 65536 in frame { ... }`"
                                .to_string(),
                        ),
                    );
                }
                self.walk_expression(&region.capacity, context);
                if let Some(parent) = &region.parent {
                    self.walk_expression(parent, context);
                }
                self.walk_block(&region.body, context);
            }
        }
    }

    fn walk_if(&mut self, if_statement: &IfStatement, context: Context) {
        self.walk_expression(&if_statement.condition, context);
        self.walk_block(&if_statement.then_block, context);
        match &if_statement.else_branch {
            Some(ElseBranch::If(else_if)) => self.walk_if(else_if, context),
            Some(ElseBranch::Block(block)) => self.walk_block(block, context),
            None => {}
        }
    }

    fn walk_expression(&mut self, expression: &Expression, context: Context) {
        match &expression.kind {
            ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_)
            | ExpressionKind::This => {}
            ExpressionKind::TextTemplate(parts) => {
                for value in ExpressionKind::template_values(parts) {
                    self.walk_expression(value, context);
                }
            }
            ExpressionKind::Name(name) => self.note_function_value(name.span),
            ExpressionKind::Member { object, member } => {
                self.note_function_value(member.span);
                self.walk_expression(object, context);
            }
            ExpressionKind::Call {
                callee, arguments, ..
            } => {
                let location = Location {
                    file: self.current_file,
                    span: expression.span,
                };
                if let Some(&target) = self.typed.call_targets.get(&location) {
                    self.check_call(expression.span, target, context);
                    // Имя вызываемой функции — не функция-значение.
                    if let ExpressionKind::Member { object, .. } = &callee.kind {
                        self.walk_expression(object, context);
                    }
                } else {
                    let callee_location = Location {
                        file: self.current_file,
                        span: callee.span,
                    };
                    if let Some(type_checking::Type::Function(function)) =
                        self.typed.expression_types.get(&callee_location)
                    {
                        let effects = EffectSet {
                            realtime: function.effects.realtime,
                            may_block: function.effects.may_block,
                            touches_hardware: function.effects.touches_hardware,
                            interrupt_handler: function.effects.interrupt_handler,
                            ..EffectSet::default()
                        };
                        let value_name = match &callee.kind {
                            ExpressionKind::Name(name) => name.text.clone(),
                            ExpressionKind::Member { member, .. } => member.text.clone(),
                            _ => "this function value".to_string(),
                        };
                        // Значение-обработчик — вход для процессора (`iretq` в конце): его
                        // нельзя вызвать даже в проверке, только сам обработчик по имени
                        // (вне проверок об этом скажет `check_call_effects`).
                        let caller_index = match context {
                            Context::Function(caller) | Context::Lambda { caller, .. } => {
                                Some(caller)
                            }
                            Context::Constant(_) => None,
                        };
                        let in_test = caller_index.is_some_and(|caller| {
                            self.functions[caller].declaration.kind
                                == syntax_tree::FunctionKind::Test
                        });
                        if function.effects.interrupt_handler && in_test {
                            self.error(codes::INTERRUPT_HANDLER,
                                expression.span,
                                format!(
                                    "`{value_name}` is the processor's entry of an interrupt handler and cannot be called"
                                ),
                                Some("a `test` may call the handler itself by its name".to_string()),
                            );
                        }
                        self.check_call_effects(
                            expression.span,
                            effects,
                            None,
                            value_name,
                            context,
                        );
                        if let Some(caller) = caller_index {
                            let bounded = match context {
                                Context::Lambda { effects, .. } => effects.is_bounded(),
                                _ => self.functions[caller].effects.is_bounded(),
                            };
                            if bounded {
                                self.bounded_value_callers.push(caller);
                            }
                        }
                    }
                    self.walk_expression(callee, context);
                }
                // `Gpu.Run(Scale, ...)`: ядро называется, но не становится функцией-значением.
                let skip = if self.typed.gpu_draws.contains_key(&location) {
                    2
                } else {
                    usize::from(self.typed.gpu_runs.contains_key(&location))
                };
                for argument in arguments.iter().skip(skip) {
                    self.walk_expression(&argument.value, context);
                }
            }
            ExpressionKind::Index { object, index } => {
                self.walk_expression(object, context);
                self.walk_expression(index, context);
            }
            ExpressionKind::Unary { operand, .. } => {
                self.check_operator_call(expression.span, context);
                self.walk_expression(operand, context);
            }
            ExpressionKind::Binary { left, right, .. } => {
                self.check_operator_call(expression.span, context);
                self.walk_expression(left, context);
                self.walk_expression(right, context);
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.walk_expression(condition, context);
                self.walk_expression(when_true, context);
                self.walk_expression(when_false, context);
            }
            ExpressionKind::Try(inner) | ExpressionKind::Parenthesized(inner) => {
                self.walk_expression(inner, context);
            }
            ExpressionKind::ValueLiteral { fields, .. } => {
                for field in fields {
                    self.walk_expression(&field.value, context);
                }
            }
            ExpressionKind::Success(value) => {
                if let Some(value) = value {
                    self.walk_expression(value, context);
                }
            }
            ExpressionKind::Failure(value) => self.walk_expression(value, context),
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.walk_expression(element, context);
                }
            }
            ExpressionKind::Match(match_expression) => {
                for scrutinee in &match_expression.scrutinees {
                    self.walk_expression(scrutinee, context);
                }
                for arm in &match_expression.arms {
                    if let Some(guard) = &arm.guard {
                        self.walk_expression(guard, context);
                    }
                    match &arm.body {
                        MatchArmBody::Expression(expression) => {
                            self.walk_expression(expression, context);
                        }
                        MatchArmBody::Block(block) => self.walk_block(block, context),
                    }
                }
            }
            ExpressionKind::Lambda { body, .. } => {
                // Эффекты лямбды выводятся по телу: проход контекстом вызывающего поднимает
                // эффекты к нему (он ждёт вызов), проход контекстом лямбды проверяет, что тело
                // укладывается в эффекты параметра-функции. Одинаковые сообщения убираются.
                let location = Location {
                    file: self.current_file,
                    span: expression.span,
                };
                let parameter = match self.typed.expression_types.get(&location) {
                    Some(type_checking::Type::Function(function)) => EffectSet {
                        realtime: function.effects.realtime,
                        may_block: function.effects.may_block,
                        touches_hardware: function.effects.touches_hardware,
                        interrupt_handler: function.effects.interrupt_handler,
                        ..EffectSet::default()
                    },
                    _ => EffectSet::default(),
                };
                let inner = match context {
                    Context::Function(caller) | Context::Lambda { caller, .. } => Context::Lambda {
                        caller,
                        effects: parameter,
                    },
                    Context::Constant(_) => context,
                };
                match body.as_ref() {
                    syntax_tree::LambdaBody::Expression(expression) => {
                        self.walk_expression(expression, context);
                        if !matches!(context, Context::Constant(_)) {
                            self.walk_expression(expression, inner);
                        }
                    }
                    syntax_tree::LambdaBody::Block(block) => {
                        self.walk_block(block, context);
                        if !matches!(context, Context::Constant(_)) {
                            self.walk_block(block, inner);
                        }
                    }
                }
            }
        }
    }

    // ----- Правила -----

    fn effects_of(&self, context: Context) -> EffectSet {
        match context {
            Context::Function(index) => self.functions[index].effects,
            Context::Lambda { effects, .. } => effects,
            // Константу вычисляет компилятор: для неё действуют правила `compile_time`.
            Context::Constant(_) => EffectSet {
                compile_time: true,
                ..EffectSet::default()
            },
        }
    }

    /// `realtime` или `interrupt_handler` — смотря что объявлено.
    fn bounded_word(&self, context: Context) -> &'static str {
        if self.effects_of(context).realtime {
            "realtime"
        } else {
            "interrupt_handler"
        }
    }

    fn callee_name(&self, target: SymbolId) -> String {
        if let Some(&index) = self.function_by_symbol.get(&target) {
            return self.functions[index].display_name.clone();
        }
        let symbol = self.program.symbol(target);
        match symbol.kind {
            SymbolKind::Method { owner } => {
                format!("{}.{}", self.program.symbol(owner).name, symbol.name)
            }
            _ => symbol.name.clone(),
        }
    }

    /// Эффекты встроенного метода. Вывод (`Console`) может ждать — терминал или файл, —
    /// поэтому он `may_block`; остальные встроенные методы короткие.
    fn builtin_effects(&self, target: SymbolId) -> EffectSet {
        let symbol = self.program.symbol(target);
        if let SymbolKind::Method { owner } = symbol.kind {
            let owner = self.program.symbol(owner);
            if owner.location.is_none() && owner.name == "Console" {
                return EffectSet {
                    may_block: true,
                    ..EffectSet::default()
                };
            }
            // Файлы и сон — ожидание системы.
            if owner.location.is_none()
                && (owner.name == "File"
                    || (owner.name == "Clock"
                        && matches!(symbol.name.as_str(), "Sleep" | "LocalOffsetSeconds"))
                    || (owner.name == "Region"
                        && matches!(
                            symbol.name.as_str(),
                            "ReadFile" | "ReadFileText" | "ReadFolder"
                        )))
            {
                return EffectSet {
                    may_block: true,
                    ..EffectSet::default()
                };
            }
            // Экран: открыть, показать кадр (ждёт обновления экрана) и закрыть — ожидание
            // системы; вопросы о клавишах и мыши — чтение готового состояния.
            if owner.location.is_none()
                && ((owner.name == "Screen"
                    && matches!(symbol.name.as_str(), "Open" | "Show" | "Close"))
                    || (owner.name == "AudioOutput"
                        && matches!(symbol.name.as_str(), "Open" | "Close")))
            {
                return EffectSet {
                    may_block: true,
                    ..EffectSet::default()
                };
            }
            // Сеть: поиск имени ждёт ответа DNS; сокет создаёт и закрывает система (не
            // `realtime`); отправка и приём не ждут.
            if owner.location.is_none() && owner.name == "Network" {
                return match symbol.name.as_str() {
                    "Resolve" => EffectSet {
                        may_block: true,
                        ..EffectSet::default()
                    },
                    "UdpOpen" | "UdpClose" => EffectSet::default(),
                    _ => EffectSet::builtin(),
                };
            }
            // Запуск ядра ждёт видеокарту; память видеокарты выдаёт система.
            if owner.location.is_none() && owner.name == "Gpu" {
                return EffectSet {
                    may_block: symbol.name == "Run" || symbol.name.starts_with("Draw"),
                    ..EffectSet::default()
                };
            }
            if owner.location.is_none()
                && matches!(
                    owner.name.as_str(),
                    "GpuArray"
                        | "GpuArrayAtomic"
                        | "GpuTexture"
                        | "GpuTextureFloat"
                        | "GpuDepthBuffer"
                )
                && symbol.name == "Release"
            {
                return EffectSet::default();
            }
            // Память устройства выдаёт система: как создание региона, это не `realtime`.
            if owner.location.is_none()
                && owner.name == "RegionDma"
                && matches!(symbol.name.as_str(), "Allocate" | "Release")
            {
                return EffectSet::default();
            }
        }
        EffectSet::builtin()
    }

    /// `IsLess` без вызова: функция становится значением.
    fn note_function_value(&mut self, span: Span) {
        let location = Location {
            file: self.current_file,
            span,
        };
        if let Some(Resolution::Reference(symbol)) = self.program.resolutions.get(&location)
            && let Some(&index) = self.function_by_symbol.get(symbol)
        {
            if self.functions[index].declaration.kernel.is_some() {
                let name = self.functions[index].display_name.clone();
                self.error(
                    codes::INVALID_FUNCTION_VALUE,
                    span,
                    format!("kernel `{name}` cannot be a function value"),
                    Some(format!("start it with `Gpu.Run({name}, ...)`")),
                );
                return;
            }
            if !self.taken_as_values.contains(&index) {
                self.taken_as_values.push(index);
            }
        }
    }

    /// `a * b` у математического типа — вызов его метода-знака.
    fn check_operator_call(&mut self, span: Span, context: Context) {
        let location = Location {
            file: self.current_file,
            span,
        };
        if let Some(&target) = self.typed.call_targets.get(&location) {
            self.check_call(span, target, context);
        }
    }

    fn check_call(&mut self, span: Span, target: SymbolId, context: Context) {
        self.check_memory_ordering_permission(span, target);
        if let SymbolKind::Method { owner } = self.program.symbol(target).kind
            && self.program.symbol(owner).kind == SymbolKind::Registers
        {
            self.require_permission(span, "map_device_registers", "device registers");
        }
        if let SymbolKind::Method { owner } = self.program.symbol(target).kind
            && self.program.symbol(owner).location.is_none()
        {
            match self.program.symbol(owner).name.as_str() {
                "RegionDma" => self.require_permission(span, "dma_memory", "device memory"),
                "Port" => self.require_permission(span, "port_io", "an I/O port"),
                "Processor" if self.program.symbol(target).name == "InterruptEntryAddress" => self
                    .require_permission(
                        span,
                        "cpu_special_registers",
                        "the entry address of an interrupt handler",
                    ),
                _ => {}
            }
        }
        let callee_index = self.function_by_symbol.get(&target).copied();
        if let Some(index) = callee_index
            && self.functions[index].declaration.kernel.is_some()
        {
            let name = self.functions[index].display_name.clone();
            self.error(
                codes::GPU_FUNCTION_CALLED,
                span,
                format!("`{name}` is a kernel: it runs on the GPU, so it is started, not called"),
                Some(format!("start it with `Gpu.Run({name}, threads, ...)`")),
            );
            return;
        }
        if let Some(index) = callee_index
            && let Some(shader) = &self.functions[index].declaration.shader
        {
            let name = self.functions[index].display_name.clone();
            let stage = shader.stage.keyword();
            self.error(codes::GPU_FUNCTION_CALLED,
                span,
                format!(
                    "`{name}` is a {stage} shader: the GPU runs it while drawing, so it is not called"
                ),
                Some(
                    "move the shared part into a `realtime` function that both can call".to_string(),
                ),
            );
            return;
        }
        let callee = callee_index.map_or_else(
            || self.builtin_effects(target),
            |index| self.functions[index].effects,
        );
        let callee_name = self.callee_name(target);
        self.check_call_effects(span, callee, callee_index, callee_name, context);
    }

    fn check_call_effects(
        &mut self,
        span: Span,
        callee: EffectSet,
        callee_index: Option<usize>,
        callee_name: String,
        context: Context,
    ) {
        // Тело лямбды против эффектов параметра-функции: обещание ограниченного времени
        // должно сдерживаться. Подъём эффектов к вызывающему делает проход его контекстом.
        if let Context::Lambda { caller, effects } = context {
            if effects.is_bounded() {
                let word = if effects.realtime {
                    "realtime"
                } else {
                    "interrupt_handler"
                };
                if callee.may_block {
                    self.error(
                        codes::REALTIME_VIOLATION,
                        span,
                        format!(
                            "a lambda for a `{word}` parameter cannot call `{callee_name}`: it may block"
                        ),
                        Some(
                            "the parameter's type promises bounded time; move the waiting out of the lambda"
                                .to_string(),
                        ),
                    );
                } else if !callee.is_bounded() {
                    self.error(
                        codes::REALTIME_VIOLATION,
                        span,
                        format!(
                            "a lambda for a `{word}` parameter cannot call `{callee_name}`, which is not `{word}`"
                        ),
                        Some(format!(
                            "mark `{callee_name}` as `realtime` if it always finishes in bounded time"
                        )),
                    );
                } else if let Some(callee_index) = callee_index {
                    self.bounded_calls.push((caller, callee_index));
                }
            }
            return;
        }
        let Context::Function(caller_index) = context else {
            if let Context::Constant(constant_name) = context
                && !callee.compile_time
            {
                self.error(codes::COMPILE_TIME_VIOLATION,
                    span,
                    format!(
                        "constant `{constant_name}` can only call `compile_time` functions; `{callee_name}` is not one"
                    ),
                    Some(format!(
                        "mark `{callee_name}` as `compile_time` if the compiler can run it"
                    )),
                );
            }
            return;
        };
        let caller = self.functions[caller_index].effects;
        let caller_name = self.functions[caller_index].display_name.clone();
        // Обработчик прерывания вызывает процессор; проверка может вызвать его сама —
        // так она изображает прерывание.
        let caller_is_test =
            self.functions[caller_index].declaration.kind == syntax_tree::FunctionKind::Test;
        if callee.interrupt_handler && !caller_is_test {
            self.error(codes::INTERRUPT_HANDLER,
                span,
                format!("`{callee_name}` is an interrupt handler: only the processor calls it"),
                Some(
                    "give it to the kernel's interrupt table; a `test` may call it to simulate an interrupt"
                        .to_string(),
                ),
            );
        }

        if caller.compile_time && !callee.compile_time {
            self.error(codes::COMPILE_TIME_VIOLATION,
                span,
                format!(
                    "`compile_time` function `{caller_name}` can only call `compile_time` functions; `{callee_name}` is not one"
                ),
                None,
            );
        }

        if caller.is_bounded() {
            let word = self.bounded_word(context);
            if callee.may_block {
                self.error(
                    codes::REALTIME_VIOLATION,
                    span,
                    format!("`{word}` code cannot call `{callee_name}`: it may block"),
                    Some("pass the work to non-realtime code through a queue".to_string()),
                );
            } else if !callee.is_bounded() {
                self.error(
                    codes::REALTIME_VIOLATION,
                    span,
                    format!(
                        "`{caller_name}` is `{word}`, but it calls `{callee_name}`, which is not"
                    ),
                    Some(format!(
                        "mark `{callee_name}` as `realtime` if it always finishes in bounded time"
                    )),
                );
            } else if let Some(callee_index) = callee_index {
                self.bounded_calls.push((caller_index, callee_index));
            }
        } else if callee.may_block && !caller.may_block {
            let fix = self.effect_fix(caller_index, EffectKind::MayBlock, "may_block");
            self.error_with_fix(
                codes::MISSING_EFFECT,
                span,
                format!("`{callee_name}` may block, so `{caller_name}` must be marked `may_block`"),
                Some(
                    "add `may_block` before `function`: waiting must be visible in the code"
                        .to_string(),
                ),
                fix,
            );
        }

        if callee.touches_hardware && !caller.touches_hardware {
            let fix = self.effect_fix(
                caller_index,
                EffectKind::TouchesHardware,
                "touches_hardware",
            );
            self.error_with_fix(codes::MISSING_EFFECT,
                span,
                format!(
                    "`{callee_name}` touches hardware, so `{caller_name}` must be marked `touches_hardware`"
                ),
                Some("add `touches_hardware` before `function`".to_string()),
                fix,
            );
        }
    }

    /// Блок `hardware` — только в функции `touches_hardware` и в модуле с манифестом разрешений.
    fn check_hardware_block(&mut self, span: Span, context: Context) {
        // В теле лямбды — против эффектов параметра; манифест и подъём к вызывающему
        // проверяет проход контекстом функции.
        if let Context::Lambda { effects, .. } = context {
            if !effects.touches_hardware {
                self.error(
                    codes::MISSING_EFFECT,
                    span,
                    "the lambda uses `hardware`, but its parameter's type does not promise `touches_hardware`"
                        .to_string(),
                    Some(
                        "use a parameter typed `touches_hardware function ...`, or move the hardware work out of the lambda"
                            .to_string(),
                    ),
                );
            }
            return;
        }
        let Context::Function(index) = context else {
            return;
        };
        let effects = self.functions[index].effects;
        let file = self.functions[index].file;
        let name = self.functions[index].display_name.clone();
        if effects.compile_time {
            self.error(
                codes::COMPILE_TIME_VIOLATION,
                span,
                format!("`compile_time` function `{name}` cannot use `hardware`"),
                None,
            );
        } else if !effects.touches_hardware {
            let fix = self.effect_fix(index, EffectKind::TouchesHardware, "touches_hardware");
            self.error_with_fix(
                codes::MISSING_EFFECT,
                span,
                format!("`{name}` uses `hardware`, so it must be marked `touches_hardware`"),
                Some("add `touches_hardware` before `function`".to_string()),
                fix,
            );
        }
        let module = self.module_of_file(file);
        if let Some(module) = module
            && !self.modules_with_permissions.contains(&module)
        {
            let module_path = self.program.modules[module.0].path.clone();
            self.error(
                codes::MISSING_PERMISSION,
                span,
                format!("module `{module_path}` uses `hardware` but has no `hardware_permissions`"),
                Some(
                    "list what the module may do: `hardware_permissions { map_device_registers }`"
                        .to_string(),
                ),
            );
        }
    }

    /// Операция железа, которую модуль должен перечислить в `hardware_permissions`.
    fn require_permission(&mut self, span: Span, permission: &str, what: &str) {
        let module = self.module_of_file(self.current_file);
        let permitted = module
            .and_then(|module| self.module_permissions.get(&module))
            .is_some_and(|permissions| permissions.iter().any(|listed| listed == permission));
        if !permitted {
            let module_path = module.map_or(String::new(), |module| {
                self.program.modules[module.0].path.clone()
            });
            self.error(codes::MISSING_PERMISSION,
                span,
                format!(
                    "using {what} needs the permission `{permission}`, but module `{module_path}` does not list it"
                ),
                Some(format!("add `hardware_permissions {{ {permission} }}` to the module")),
            );
        }
    }

    /// Атомарные операции с ручным порядком памяти (`LoadAcquire`, `StoreRelease`,
    /// `…Relaxed`) — зона аудита: модуль перечисляет `concurrency_primitives` в манифесте.
    fn check_memory_ordering_permission(&mut self, span: Span, target: SymbolId) {
        let symbol = self.program.symbol(target);
        let SymbolKind::Method { owner } = symbol.kind else {
            return;
        };
        let owner = self.program.symbol(owner);
        let has_manual_order = ["Acquire", "Release", "Relaxed"]
            .iter()
            .any(|suffix| symbol.name.ends_with(suffix));
        if owner.location.is_some() || owner.name != "Atomic" || !has_manual_order {
            return;
        }
        let module = self.module_of_file(self.current_file);
        let permitted = module
            .and_then(|module| self.module_permissions.get(&module))
            .is_some_and(|permissions| {
                permissions
                    .iter()
                    .any(|permission| permission == "concurrency_primitives")
            });
        if !permitted {
            let module_path = module.map_or(String::new(), |module| {
                self.program.modules[module.0].path.clone()
            });
            self.error(codes::MISSING_PERMISSION,
                span,
                format!(
                    "`{}` sets the memory order by hand, but module `{module_path}` does not list `concurrency_primitives`",
                    symbol.name
                ),
                Some(
                    "use the plain operation (`Load`, `Store`, `AddWrapping`), or add `hardware_permissions { concurrency_primitives }`"
                        .to_string(),
                ),
            );
        }
    }

    // ----- Рекурсия в realtime -----

    /// У `realtime`-кода глубина вызовов ограничена, поэтому рекурсия (даже через другие
    /// функции) запрещена. Ищем циклы в графе вызовов (алгоритм Тарьяна).
    pub(crate) fn check_realtime_recursion(&mut self) {
        let count = self.functions.len();
        // Вызов функции-значения может прийти в любую функцию, ставшую значением.
        for &caller in &self.bounded_value_callers {
            for &callee in &self.taken_as_values {
                if self.functions[callee].effects.is_bounded() {
                    self.bounded_calls.push((caller, callee));
                }
            }
        }
        let mut successors: Vec<Vec<usize>> = vec![Vec::new(); count];
        let mut calls_itself = vec![false; count];
        for &(caller, callee) in &self.bounded_calls {
            if caller == callee {
                calls_itself[caller] = true;
            }
            if !successors[caller].contains(&callee) {
                successors[caller].push(callee);
            }
        }

        let components = strongly_connected_components(&successors);
        for component in components {
            let is_cycle = component.len() > 1 || calls_itself[component[0]];
            if !is_cycle {
                continue;
            }
            let first = *component.iter().min().expect("компонента не бывает пустой");
            let entry = &self.functions[first];
            self.current_file = entry.file;
            let span = entry.declaration.name.span;
            let message = if component.len() == 1 {
                format!("`{}` is `realtime` and calls itself", entry.display_name)
            } else {
                let mut names: Vec<String> = component
                    .iter()
                    .map(|index| format!("`{}`", self.functions[*index].display_name))
                    .collect();
                names.sort();
                format!(
                    "`realtime` functions {} call each other in a cycle",
                    names.join(", ")
                )
            };
            self.error(codes::UNBOUNDED_RECURSION,
                span,
                message,
                Some(
                    "recursion depth is not bounded; rewrite it as a loop with `maximum_iterations`"
                        .to_string(),
                ),
            );
        }
    }
}

/// Сильно связные компоненты графа (алгоритм Тарьяна, без рекурсии).
fn strongly_connected_components(successors: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let count = successors.len();
    let mut order = vec![usize::MAX; count];
    let mut lowest = vec![0; count];
    let mut on_stack = vec![false; count];
    let mut stack: Vec<usize> = Vec::new();
    let mut components = Vec::new();
    let mut next_order = 0;

    for start in 0..count {
        if order[start] != usize::MAX {
            continue;
        }
        // Явный стек обхода: вершина и номер следующего соседа.
        let mut work: Vec<(usize, usize)> = vec![(start, 0)];
        order[start] = next_order;
        lowest[start] = next_order;
        next_order += 1;
        stack.push(start);
        on_stack[start] = true;

        while let Some(&mut (vertex, ref mut next_successor)) = work.last_mut() {
            if let Some(&successor) = successors[vertex].get(*next_successor) {
                *next_successor += 1;
                if order[successor] == usize::MAX {
                    order[successor] = next_order;
                    lowest[successor] = next_order;
                    next_order += 1;
                    stack.push(successor);
                    on_stack[successor] = true;
                    work.push((successor, 0));
                } else if on_stack[successor] {
                    lowest[vertex] = lowest[vertex].min(order[successor]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                lowest[parent] = lowest[parent].min(lowest[vertex]);
            }
            if lowest[vertex] == order[vertex] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component.push(member);
                    if member == vertex {
                        break;
                    }
                }
                components.push(component);
            }
        }
    }
    components
}
