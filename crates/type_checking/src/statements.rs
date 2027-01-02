//! Тела функций: команды, `match` и шаблоны.

use diagnostics::codes;
use name_resolution::{Resolution, SymbolId, SymbolKind};
use source_files::{FileId, Span};
use syntax_tree::{
    Block, ElseBranch, Expression, ExpressionKind, FunctionDeclaration, IfStatement, ItemKind,
    MatchArmBody, MatchExpression, Name, PassingMode, Pattern, PatternKind, Statement,
    StatementKind,
};

use crate::checker::{Access, Checker, FieldInfo, ReadOnlyReason};
use crate::flow::{Exit, block_always_exits, statement_always_exits};
use crate::types::{Primitive, Type};

impl Checker<'_> {
    pub(crate) fn check_bodies(&mut self) {
        let files = self.files;
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                match &item.kind {
                    ItemKind::Function(declaration) => self.check_function(declaration),
                    ItemKind::Extend(declaration) => {
                        for method in &declaration.methods {
                            if let ItemKind::Function(function) = &method.kind {
                                self.check_function(function);
                            }
                        }
                    }
                    ItemKind::Constant(declaration) => {
                        let constant_type = self
                            .symbol_at(declaration.name.span)
                            .and_then(|symbol| self.constant_types.get(&symbol).cloned())
                            .unwrap_or(Type::Error);
                        self.current_return_type = Type::void();
                        self.is_in_constant = true;
                        self.check_expression_against(&declaration.value, &constant_type);
                        self.is_in_constant = false;
                    }
                    ItemKind::Registers(declaration) => self.check_registers(declaration),
                    _ => {}
                }
            }
        }
    }

    fn check_function(&mut self, declaration: &FunctionDeclaration) {
        let signature = self
            .symbol_at(declaration.name.span)
            .and_then(|symbol| self.functions.get(&symbol).cloned());
        let Some(signature) = signature else {
            return;
        };
        if let (Some(receiver), Some((passing, receiver_type))) =
            (&declaration.receiver, &signature.receiver)
            && let Some(symbol) = self.symbol_at(receiver.span)
        {
            self.local_types.insert(symbol, receiver_type.clone());
            self.local_access.insert(
                symbol,
                access_for_passing(*passing, ReadOnlyReason::SharedReceiver),
            );
        }
        for (parameter, info) in declaration.parameters.iter().zip(&signature.parameters) {
            if let Some(symbol) = self.symbol_at(parameter.name.span) {
                self.local_types.insert(symbol, info.field_type.clone());
                self.local_access.insert(
                    symbol,
                    access_for_passing(parameter.passing, ReadOnlyReason::SharedParameter),
                );
            }
        }
        self.current_return_type = signature.return_type.clone();
        self.current_is_check = matches!(
            declaration.kind,
            syntax_tree::FunctionKind::Test | syntax_tree::FunctionKind::Benchmark
        );
        if declaration
            .effects
            .iter()
            .any(|effect| effect.kind == syntax_tree::EffectKind::InterruptHandler)
        {
            self.check_interrupt_handler_signature(declaration, &signature);
        }
        self.in_kernel = declaration.kernel.is_some();
        self.in_shader = declaration.shader.is_some();
        self.check_block(&declaration.body);
        if self.in_kernel {
            self.plan_group_sharing(declaration);
        }
        self.in_kernel = false;
        self.in_shader = false;

        let return_type = &signature.return_type;
        if !return_type.is_void()
            && !return_type.is_error()
            && !block_always_exits(&declaration.body, Exit::Function)
        {
            let message = format!(
                "`{}` does not return a value on every path",
                declaration.name.text
            );
            let help = format!(
                "end every path with `return` and a value of type `{}`",
                self.describe(return_type)
            );
            self.error(
                codes::MISSING_RETURN,
                declaration.name.span,
                message,
                Some(help),
            );
        }
    }

    /// Команды блока. После `return`, `break` или `continue` следующие команды не выполнятся.
    /// В `parallel` только вызовы задач (`task`): у задачи способы передачи — `shared` или
    /// `exclusive` — объявлены в подписи, и по ним видно, что задачи не мешают друг другу
    /// (это проверяет проверка памяти).
    fn check_parallel_block(&mut self, block: &Block) {
        if block.statements.is_empty() {
            self.error(
                codes::INVALID_PARALLEL,
                block.span,
                "a `parallel` block needs at least one task call".to_string(),
                None,
            );
        }
        for statement in &block.statements {
            let task = match &statement.kind {
                StatementKind::Expression(expression)
                    if matches!(expression.kind, ExpressionKind::Call { .. }) =>
                {
                    let location = self.location(expression.span);
                    self.call_targets
                        .get(&location)
                        .copied()
                        .filter(|target| self.symbol_kind(*target) == SymbolKind::Task)
                }
                _ => None,
            };
            let is_task_call = task.is_some();
            if let (Some(task), StatementKind::Expression(expression)) = (task, &statement.kind)
                && let ExpressionKind::Call { arguments, .. } = &expression.kind
                && arguments.iter().any(|argument| argument.is_split)
            {
                self.check_split_call(task, arguments);
            }
            // Задача в `parallel` ничего не возвращает: результат некому было бы взять.
            if let Some(task) = task
                && let Some(signature) = self.functions.get(&task)
                && !signature.return_type.is_void()
                && !signature.return_type.is_error()
            {
                let name = self.symbol_name(task).to_string();
                self.error(
                    codes::INVALID_PARALLEL,
                    statement.span,
                    format!("the task `{name}` returns a value, so it cannot run in `parallel`"),
                    Some(
                        "tasks in `parallel` return `void`; pass `exclusive` data to fill instead"
                            .to_string(),
                    ),
                );
            }
            if !is_task_call {
                self.error(
                    codes::INVALID_PARALLEL,
                    statement.span,
                    "a `parallel` block may only call tasks".to_string(),
                    Some("declare the work as `task void Name(...)` and call it here".to_string()),
                );
            }
        }
    }

    /// Задача с `split`: куски массивов идут разным ядрам, остальное — всем кускам сразу.
    /// Поэтому делятся только массивы, а то, что получают все куски, менять нельзя (одно
    /// место меняли бы несколько ядер) и регион не передаётся (сдвигали бы один указатель).
    fn check_split_call(&mut self, task: SymbolId, arguments: &[syntax_tree::Argument]) {
        let Some(signature) = self.functions.get(&task).cloned() else {
            return;
        };
        let ordered = crate::calls::order_arguments_of(arguments, &signature.parameters);
        let task_name = self.symbol_name(task).to_string();
        for (argument, parameter) in ordered.into_iter().zip(&signature.parameters) {
            let Some(argument) = argument else {
                continue;
            };
            let argument_type = self
                .expression_types
                .get(&self.location(argument.value.span))
                .cloned()
                .unwrap_or(Type::Error);
            if argument.is_split {
                if !argument_type.is_error()
                    && self.array_element(&argument_type).is_none()
                    && self.columns_element(&argument_type).is_none()
                {
                    let description = self.describe(&argument_type);
                    self.error(
                        codes::INVALID_PARALLEL,
                        argument.value.span,
                        format!("only an `Array` or `Columns` can be split, not `{description}`"),
                        None,
                    );
                }
                continue;
            }
            if parameter.passing == Some(syntax_tree::PassingMode::Exclusive) {
                self.error(codes::INVALID_PARALLEL,
                    argument.value.span,
                    format!(
                        "every piece of `{task_name}` would change this at the same time: it is `exclusive` but not split"
                    ),
                    Some("split it too (`split values`), or pass it as `shared`".to_string()),
                );
            } else if matches!(self.underlying(&argument_type), Type::Named { symbol, .. } if Some(symbol) == self.library.region)
            {
                self.error(codes::INVALID_PARALLEL,
                    argument.value.span,
                    format!("every piece of `{task_name}` would allocate in this region at the same time"),
                    Some("give the task its results as split `exclusive` arrays instead".to_string()),
                );
            }
        }
    }

    pub(crate) fn check_block(&mut self, block: &Block) {
        let mut has_exited = false;
        let mut reported_unreachable = false;
        for statement in &block.statements {
            if has_exited && !reported_unreachable {
                reported_unreachable = true;
                self.warning(
                    codes::UNREACHABLE_CODE,
                    statement.span,
                    "this code is never reached".to_string(),
                    Some("the command before it always leaves the block".to_string()),
                );
            }
            self.check_statement(statement);
            if statement_always_exits(statement, Exit::AnyJump) {
                has_exited = true;
            }
        }
    }

    fn check_statement(&mut self, statement: &Statement) {
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                let variable_type = match &declaration.declared_type {
                    Some(declared_type) => {
                        let variable_type = self.lower_type(declared_type);
                        self.check_expression_against(&declaration.initializer, &variable_type);
                        variable_type
                    }
                    None => {
                        let variable_type = self.check_expression(&declaration.initializer, None);
                        if variable_type.is_void() {
                            self.error(
                                codes::VOID_VALUE,
                                declaration.initializer.span,
                                "this expression has no value: it is `void`".to_string(),
                                None,
                            );
                            Type::Error
                        } else {
                            variable_type
                        }
                    }
                };
                let access = match (declaration.is_mutable, &declaration.declared_type) {
                    (true, _) => Access::Changeable,
                    (false, None) => Access::ReadOnly(ReadOnlyReason::LetVariable),
                    (false, Some(_)) => Access::ReadOnly(ReadOnlyReason::TypedVariable),
                };
                self.remember_local(&declaration.name, variable_type, access);
            }
            StatementKind::Assignment {
                target,
                operator,
                value,
            } => {
                let target_type = self.check_expression(target, None);
                self.require_changeable(target, None);
                match operator {
                    None => {
                        self.check_expression_against(value, &target_type);
                    }
                    Some(operator) => {
                        self.check_compound_assignment(
                            *operator,
                            &target_type,
                            value,
                            statement.span,
                        );
                    }
                }
            }
            StatementKind::Expression(expression) => self.check_discarded_expression(expression),
            StatementKind::If(if_statement) => self.check_if(if_statement),
            StatementKind::For(for_statement) => {
                // Тип счётчика: объявленный; или `index`, если диапазон из двух чисел без типа,
                // а счётчик в теле стоит номером массива (`values[place]`); иначе — как у чисел.
                let hint = match &for_statement.variable.declared_type {
                    Some(declared) => Some(Type::Range(Box::new(self.lower_type(declared)))),
                    None if is_untyped_range(&for_statement.iterable)
                        && block_uses_as_index(
                            &for_statement.body,
                            &derived_names(&for_statement.body, &for_statement.variable.name.text),
                        ) =>
                    {
                        Some(Type::Range(Box::new(Type::index())))
                    }
                    None => None,
                };
                let iterable_type = self.check_expression(&for_statement.iterable, hint.as_ref());
                let variable = &for_statement.variable;
                let element_type = if iterable_type.is_error() {
                    Type::Error
                } else if self.columns_element(&iterable_type).is_some() {
                    self.error(codes::INVALID_LOOP,
                        for_statement.iterable.span,
                        "a loop over `Columns` goes by number: each element is spread over its columns"
                            .to_string(),
                        Some("write `for (let i in 0..particles.count)` and use `particles[i].position`".to_string()),
                    );
                    Type::Error
                } else if let Some(element) = self.array_element(&iterable_type)
                    && self.is_resource(&element)
                {
                    self.error(codes::INVALID_LOOP,
                        for_statement.iterable.span,
                        "a loop over an array of resources would copy each one".to_string(),
                        Some("go by number and lend each in place: `for (let i in 0..slots.count) { match (slots[i]) { ... } }`".to_string()),
                    );
                    Type::Error
                } else if let Some(element) = self.array_element(&iterable_type) {
                    element
                } else if let Type::Range(bound) = &iterable_type {
                    (**bound).clone()
                } else if matches!(&iterable_type, Type::Named { symbol, .. }
                    if Some(*symbol) == self.library.text_characters)
                {
                    // Символ — код Unicode; байтов у него от одного до четырёх.
                    if variable.passing == Some(PassingMode::Exclusive) {
                        self.error(
                            codes::INVALID_LOOP,
                            for_statement.iterable.span,
                            "the characters of a text cannot be changed: a text never changes"
                                .to_string(),
                            Some("remove `exclusive`".to_string()),
                        );
                    }
                    Type::Primitive(Primitive::UInt32)
                } else if let Some((method, element)) = self.cursor_element(&iterable_type) {
                    // Курсор отдаёт копии элементов: менять через переменную цикла нечего.
                    if variable.passing == Some(PassingMode::Exclusive) {
                        self.error(codes::INVALID_LOOP,
                            for_statement.iterable.span,
                            "a cursor gives copies of its elements, so `exclusive` cannot change them"
                                .to_string(),
                            Some("change the collection through its methods".to_string()),
                        );
                    }
                    let location = self.location(for_statement.iterable.span);
                    self.cursor_methods.insert(location, method);
                    element
                } else {
                    let message = format!(
                        "`for` goes over an `Array`, a range `first..last`, `text.Characters()` or a cursor (a type with `Next(exclusive this)` giving `Option`), found `{}`",
                        self.describe(&iterable_type)
                    );
                    self.error(
                        codes::INVALID_LOOP,
                        for_statement.iterable.span,
                        message,
                        None,
                    );
                    Type::Error
                };

                let variable = &for_statement.variable;
                if let Some(maximum) = &for_statement.maximum_iterations {
                    self.check_expression_against(maximum, &Type::index());
                }
                let variable_type = match &variable.declared_type {
                    Some(declared_type) => {
                        let declared = self.lower_type(declared_type);
                        if !declared.is_compatible_with(&element_type) {
                            let message = format!(
                                "the loop variable is declared as `{}`, but the elements are `{}`",
                                self.describe(&declared),
                                self.describe(&element_type)
                            );
                            self.error(codes::INVALID_LOOP, declared_type.span, message, None);
                        }
                        declared
                    }
                    None => element_type,
                };
                let access = if variable.passing == Some(PassingMode::Exclusive) {
                    self.require_changeable(
                        &for_statement.iterable,
                        Some("`for (exclusive ...)` changes the elements".to_string()),
                    );
                    Access::Changeable
                } else if variable.is_mutable {
                    Access::Changeable
                } else {
                    Access::ReadOnly(ReadOnlyReason::LoopVariable)
                };
                self.remember_local(&variable.name, variable_type, access);
                self.check_block(&for_statement.body);
            }
            StatementKind::While(while_statement) => {
                self.check_expression_against(&while_statement.condition, &Type::boolean());
                if let Some(maximum_iterations) = &while_statement.maximum_iterations {
                    self.check_expression_against(maximum_iterations, &Type::index());
                }
                self.check_block(&while_statement.body);
            }
            StatementKind::Loop(body) => self.check_block(body),
            StatementKind::Parallel(body) => {
                for task_statement in &body.statements {
                    if let StatementKind::Expression(expression) = &task_statement.kind {
                        self.parallel_calls.insert(expression.span);
                    }
                }
                self.check_block(body);
                self.check_parallel_block(body);
            }
            StatementKind::Assembly(assembly) => self.check_assembly(assembly, statement.span),
            StatementKind::Hardware(body) => {
                self.hardware_depth += 1;
                self.check_block(body);
                self.hardware_depth -= 1;
            }
            StatementKind::Region(region) => {
                self.check_expression_against(&region.capacity, &Type::index());
                let region_type = self.region_type();
                // `in frame`: пока блок идёт, `frame` отдан ему — выделение в `frame`
                // пропало бы при возврате куска.
                let lent = region.parent.as_ref().and_then(|parent| {
                    self.check_expression_against(parent, &region_type);
                    match (&parent.kind, self.resolution(parent.span)) {
                        (ExpressionKind::Name(_), Some(Resolution::Reference(symbol))) => {
                            Some(*symbol)
                        }
                        _ => None,
                    }
                });
                if let Some(parent) = lent {
                    self.lent_regions.push((parent, region.name.text.clone()));
                }
                self.remember_local(
                    &region.name,
                    region_type,
                    Access::ReadOnly(ReadOnlyReason::Region),
                );
                self.check_block(&region.body);
                if lent.is_some() {
                    self.lent_regions.pop();
                }
            }
            StatementKind::Return(value) => self.check_return(value.as_ref(), statement.span),
            StatementKind::Break | StatementKind::Continue => {}
        }
    }

    fn check_if(&mut self, if_statement: &IfStatement) {
        self.check_expression_against(&if_statement.condition, &Type::boolean());
        self.check_block(&if_statement.then_block);
        match &if_statement.else_branch {
            Some(ElseBranch::If(else_if)) => self.check_if(else_if),
            Some(ElseBranch::Block(block)) => self.check_block(block),
            None => {}
        }
    }

    fn check_return(&mut self, value: Option<&Expression>, span: Span) {
        let return_type = self.current_return_type.clone();
        match value {
            None if !return_type.is_void() && !return_type.is_error() => {
                let message = format!(
                    "this function must return a value of type `{}`",
                    self.describe(&return_type)
                );
                self.error(codes::INVALID_RETURN, span, message, None);
            }
            None => {}
            Some(value) if return_type.is_void() => {
                self.check_expression(value, None);
                self.error(
                    codes::INVALID_RETURN,
                    value.span,
                    "a `void` function cannot return a value".to_string(),
                    Some("remove the value or declare the type of the result".to_string()),
                );
            }
            Some(value) => {
                self.check_expression_against(value, &return_type);
            }
        }
    }

    /// `counter.AddWrapping(1)`, `counts.AddWrapping(i, 1)`: прежнее значение атомарной
    /// ячейки часто не нужно.
    fn is_atomic_update(&self, expression: &Expression) -> bool {
        let location = self.location(expression.span);
        self.call_targets.get(&location).is_some_and(|target| {
            matches!(self.symbol_kind(*target), SymbolKind::Method { owner }
                if Some(owner) == self.library.atomic || Some(owner) == self.library.gpu_atomic_array)
        })
    }

    /// Выражение, значение которого отбрасывается: `Tick()`, `match` без присваивания.
    /// Потерять ошибку нельзя, поэтому отброшенный `Result` — ошибка компиляции.
    fn check_discarded_expression(&mut self, expression: &Expression) {
        if let ExpressionKind::Match(match_expression) = &expression.kind {
            self.check_match(match_expression, None, true);
            return;
        }
        let value_type = self.check_expression(expression, None);
        if self.result_parts(&value_type).is_some() {
            self.error(
                codes::IGNORED_RESULT,
                expression.span,
                "the `Result` of this expression is ignored".to_string(),
                Some("handle the error with `try` or `match`".to_string()),
            );
        } else if self.needs_cleanup(&value_type) {
            let message = format!(
                "this `{}` is not kept, so it is released right away",
                self.describe(&value_type)
            );
            self.warning(
                codes::UNUSED_VALUE,
                expression.span,
                message,
                Some(
                    "give it a name to keep it until the end of the block: `let value = ...`"
                        .to_string(),
                ),
            );
        } else if !value_type.is_void()
            && !value_type.is_error()
            && !self.is_atomic_update(expression)
        {
            let message = format!(
                "the value of this expression (`{}`) is not used",
                self.describe(&value_type)
            );
            self.warning(codes::UNUSED_VALUE, expression.span, message, None);
        }
    }

    /// Ассемблерная вставка: только в `hardware`; регистры — 64-битные регистры общего
    /// назначения, кроме `rsp` и `rbp` (стек и кадр принадлежат компилятору); каждый
    /// регистр — один раз; входы — целые, выходы — изменяемые места для целых.
    fn check_assembly(&mut self, assembly: &syntax_tree::AssemblyStatement, span: Span) {
        const REGISTERS: [&str; 14] = [
            "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13",
            "r14", "r15",
        ];
        self.require_hardware_block(span);
        let mut seen: Vec<&str> = Vec::new();
        for operand in &assembly.operands {
            let register = operand.register.text.as_str();
            if !REGISTERS.contains(&register) {
                let help = if matches!(register, "rsp" | "rbp") {
                    "the stack and frame pointers belong to the compiler".to_string()
                } else {
                    format!("use a 64-bit general register: {}", REGISTERS.join(", "))
                };
                self.error(
                    codes::ASSEMBLY,
                    operand.register.span,
                    format!("`{register}` cannot be an operand of `assembly`"),
                    Some(help),
                );
            } else if seen.contains(&register) {
                self.error(
                    codes::ASSEMBLY,
                    operand.register.span,
                    format!("register `{register}` is named twice in `assembly`"),
                    Some("for a register that is read and written use `inout`".to_string()),
                );
            } else {
                seen.push(register);
            }
            let Some(value) = &operand.value else {
                continue;
            };
            let value_type = self.check_expression(value, None);
            if !value_type.is_error()
                && !self
                    .underlying_primitive(&value_type)
                    .is_some_and(Primitive::is_integer)
            {
                let message = format!(
                    "a register of `assembly` holds an integer, not `{}`",
                    self.describe(&value_type)
                );
                self.error(codes::ASSEMBLY, value.span, message, None);
            }
            if matches!(
                operand.kind,
                syntax_tree::AssemblyOperandKind::Out | syntax_tree::AssemblyOperandKind::InOut
            ) {
                self.require_changeable(
                    value,
                    Some("`assembly` writes the register into it".to_string()),
                );
            }
        }
        if assembly.instructions.is_empty() {
            self.error(
                codes::ASSEMBLY,
                span,
                "`assembly` has no commands".to_string(),
                Some("write the commands in quotes, one per line".to_string()),
            );
        }
        self.check_assembly_commands(assembly);
    }

    /// Команды вставки: каждая собирается (`x86_assembly`), читает только регистры со
    /// значением (`in`, `inout` или записанные раньше) и пишет только объявленные (любым
    /// словом: вход `in` команды тоже могут менять — после вставки он не нужен) — иначе
    /// вставка испортила бы значения компилятора. Каждый `out` команды обязаны записать.
    fn check_assembly_commands(&mut self, assembly: &syntax_tree::AssemblyStatement) {
        use syntax_tree::AssemblyOperandKind as Kind;
        use x86_assembly::{REGISTER_NAMES, RegisterSet, register_number};
        let declared = |kinds: &[Kind]| {
            let numbers: Vec<u8> = assembly
                .operands
                .iter()
                .filter(|operand| kinds.contains(&operand.kind))
                .filter_map(|operand| register_number(&operand.register.text))
                .collect();
            RegisterSet::of(&numbers)
        };
        let changeable = declared(&[Kind::In, Kind::Out, Kind::InOut, Kind::Clobber]);
        let mut defined = declared(&[Kind::In, Kind::InOut]);
        let mut written = RegisterSet::default();
        let mut is_complete = true;
        for (text, span) in &assembly.instructions {
            let command = match x86_assembly::assemble(text) {
                Ok(command) => command,
                Err(error) => {
                    self.error(
                        codes::ASSEMBLY,
                        *span,
                        format!("cannot assemble `{text}`: {error}"),
                        None,
                    );
                    is_complete = false;
                    continue;
                }
            };
            for register in command.reads.registers() {
                if !defined.contains(register) {
                    let name = REGISTER_NAMES[register as usize];
                    self.error(
                        codes::ASSEMBLY,
                        *span,
                        format!("`{text}` reads `{name}`, which has no value here"),
                        Some(format!(
                            "give it a value with `in {name} = …` or set it in an earlier command"
                        )),
                    );
                }
            }
            for register in command.writes.registers() {
                if !changeable.contains(register) {
                    let name = REGISTER_NAMES[register as usize];
                    self.error(codes::ASSEMBLY,
                        *span,
                        format!("`{text}` changes `{name}`, which `assembly` does not declare"),
                        Some(format!(
                            "declare it with `out {name} = place` or `clobber {name}`: the compiler keeps its own values in registers"
                        )),
                    );
                }
            }
            defined = defined.union(command.writes);
            written = written.union(command.writes);
        }
        if !is_complete {
            return;
        }
        for operand in &assembly.operands {
            if operand.kind == Kind::Out
                && let Some(register) = register_number(&operand.register.text)
                && !written.contains(register)
            {
                self.error(
                    codes::ASSEMBLY,
                    operand.register.span,
                    format!(
                        "`out {}` is never written by the commands",
                        operand.register.text
                    ),
                    Some("use `in` or `inout` for a register the commands only read".to_string()),
                );
            }
        }
    }

    /// Обработчик прерывания получает то, что процессор кладёт в стек: `InterruptFrame`
    /// и, у некоторых исключений, код ошибки (`uint64`). Результата нет: вернуться можно
    /// только туда, где процессор прервал работу.
    fn check_interrupt_handler_signature(
        &mut self,
        declaration: &FunctionDeclaration,
        signature: &crate::checker::Signature,
    ) {
        let frame = self.library.interrupt_frame.map(|symbol| Type::Named {
            symbol,
            arguments: Vec::new(),
        });
        let parameter_types: Vec<&Type> = signature
            .parameters
            .iter()
            .map(|parameter| &parameter.field_type)
            .collect();
        let fits = match parameter_types.as_slice() {
            [first] => Some(*first) == frame.as_ref(),
            [first, second] => {
                Some(*first) == frame.as_ref() && **second == Type::Primitive(Primitive::UInt64)
            }
            _ => false,
        } && signature
            .parameters
            .iter()
            .all(|parameter| matches!(parameter.passing, None | Some(PassingMode::Shared)));
        if !fits || signature.receiver.is_some() {
            self.error(codes::INTERRUPT_HANDLER,
                declaration.name.span,
                format!(
                    "interrupt handler `{}` takes `InterruptFrame frame` and, for some exceptions, `uint64 errorCode`",
                    declaration.name.text
                ),
                Some("these are what the processor puts on the stack".to_string()),
            );
        }
        if !signature.return_type.is_void() && !signature.return_type.is_error() {
            self.error(
                codes::INTERRUPT_HANDLER,
                declaration.return_type.span,
                format!(
                    "interrupt handler `{}` cannot return a value",
                    declaration.name.text
                ),
                Some("return to the interrupted code with `void`".to_string()),
            );
        }
    }

    /// Курсор: у типа есть метод `Next(exclusive this)` без параметров, который даёт
    /// `Option<E>` — следующий элемент или `None` в конце. Возвращает метод и `E`.
    pub(crate) fn cursor_element(&self, value_type: &Type) -> Option<(SymbolId, Type)> {
        let Type::Named { symbol, arguments } = self.underlying(value_type) else {
            return None;
        };
        let owner = self.method_owner(&Type::Named {
            symbol,
            arguments: arguments.clone(),
        })?;
        let method = *self.program.methods.get(&owner)?.get("Next")?;
        let signature = self.method_signature(method, owner)?;
        if !matches!(signature.receiver, Some((Some(PassingMode::Exclusive), _)))
            || !signature.parameters.is_empty()
        {
            return None;
        }
        let returned = signature.return_type.substitute(owner, &arguments);
        match returned {
            Type::Named {
                symbol: option,
                arguments: element,
            } if Some(option) == self.library.option => Some((method, element.first()?.clone())),
            _ => None,
        }
    }

    fn remember_local(&mut self, name: &Name, local_type: Type, access: Access) {
        if let Some(symbol) = self.symbol_at(name.span) {
            self.local_types.insert(symbol, local_type);
            self.local_access.insert(symbol, access);
        }
    }

    // ----- match -----

    /// `match` как значение (`as_statement == false`) или как команда.
    /// Ветки значения должны давать один тип; ветка-блок значения не даёт,
    /// поэтому в `match`-значении она обязана закончиться `return`, `break` или `continue`.
    pub(crate) fn check_match(
        &mut self,
        match_expression: &MatchExpression,
        expected: Option<&Type>,
        as_statement: bool,
    ) -> Type {
        let scrutinee_types: Vec<Type> = match_expression
            .scrutinees
            .iter()
            .map(|scrutinee| self.check_expression(scrutinee, None))
            .collect();
        let mut result_type: Option<Type> = expected.cloned();
        for arm in &match_expression.arms {
            self.check_arm_pattern(&arm.pattern, &scrutinee_types);
            if let Some(guard) = &arm.guard {
                self.check_expression_against(guard, &Type::boolean());
            }
            match &arm.body {
                MatchArmBody::Expression(expression) if as_statement => {
                    self.check_discarded_expression(expression);
                }
                MatchArmBody::Expression(expression) => match &result_type {
                    Some(result) => {
                        let result = result.clone();
                        self.check_expression_against(expression, &result);
                    }
                    None => {
                        let arm_type = self.check_expression(expression, None);
                        if !arm_type.is_error() {
                            result_type = Some(arm_type);
                        }
                    }
                },
                MatchArmBody::Block(block) => {
                    self.check_block(block);
                    if !as_statement && !block_always_exits(block, Exit::AnyJump) {
                        self.error(codes::INVALID_MATCH,
                            block.span,
                            "a block in a `match` that gives a value must end with `return`, `break` or `continue`"
                                .to_string(),
                            Some("a block has no value; to produce a value write the expression after `=>`".to_string()),
                        );
                    }
                }
            }
        }
        self.check_exhaustive(match_expression, &scrutinee_types);
        if as_statement {
            Type::void()
        } else {
            result_type.unwrap_or(Type::Error)
        }
    }

    /// Шаблон ветки: при одном разбираемом значении — обычный шаблон, при нескольких —
    /// набор `(шаблон, шаблон)` по одному на значение или `_` для всех сразу.
    fn check_arm_pattern(&mut self, pattern: &Pattern, scrutinee_types: &[Type]) {
        if let PatternKind::Alternatives(choices) = &pattern.kind {
            for choice in choices {
                self.check_arm_pattern(choice, scrutinee_types);
            }
            return;
        }
        if let [single] = scrutinee_types {
            self.check_pattern(pattern, single);
            return;
        }
        match &pattern.kind {
            PatternKind::Wildcard => {}
            PatternKind::Tuple(parts) if parts.len() == scrutinee_types.len() => {
                for (part, part_type) in parts.iter().zip(scrutinee_types) {
                    self.check_pattern(part, part_type);
                }
            }
            PatternKind::Tuple(parts) => {
                self.error(
                    codes::INVALID_PATTERN,
                    pattern.span,
                    format!(
                        "`match` takes {} values, but the pattern has {}",
                        scrutinee_types.len(),
                        parts.len()
                    ),
                    None,
                );
                for part in parts {
                    self.check_pattern(part, &Type::Error);
                }
            }
            _ => self.error(
                codes::INVALID_PATTERN,
                pattern.span,
                format!(
                    "`match` takes {} values: write a pattern for each in parentheses",
                    scrutinee_types.len()
                ),
                Some(
                    "for example `(Ok(level), _) => ...`, or `_ => ...` for everything".to_string(),
                ),
            ),
        }
    }

    /// Проверяет шаблон против типа разбираемого значения и даёт типы переменным шаблона.
    fn check_pattern(&mut self, pattern: &Pattern, expected: &Type) {
        match &pattern.kind {
            PatternKind::Wildcard => {}
            PatternKind::Alternatives(choices) => {
                self.error(
                    codes::INVALID_PATTERN,
                    pattern.span,
                    "patterns with `|` stand only for a whole arm of a `match`".to_string(),
                    Some("write a separate arm for each choice".to_string()),
                );
                for choice in choices {
                    self.check_pattern(choice, &Type::Error);
                }
            }
            PatternKind::Tuple(parts) => {
                self.error(codes::INVALID_PATTERN,
                    pattern.span,
                    "a set of patterns `(..., ...)` stands only for a whole arm of a `match` with several values"
                        .to_string(),
                    Some("`match (first, second)` takes such arms".to_string()),
                );
                for part in parts {
                    self.check_pattern(part, &Type::Error);
                }
            }
            PatternKind::Literal(expression) => {
                self.check_expression_against(expression, expected);
            }
            PatternKind::Name(path) => {
                let Some(last) = path.segments.last() else {
                    return;
                };
                match self.resolution(last.span) {
                    Some(Resolution::Declaration(binding)) => {
                        self.local_types.insert(*binding, expected.clone());
                        self.local_access
                            .insert(*binding, Access::ReadOnly(ReadOnlyReason::PatternVariable));
                    }
                    Some(Resolution::VariantOfMatchedValue { .. })
                    | Some(Resolution::Reference(_)) => {
                        if let Some(payload) = self.pattern_variant(last, expected, pattern.span)
                            && !payload.is_empty()
                        {
                            self.error(
                                codes::VARIANT_DATA,
                                pattern.span,
                                format!("variant `{}` carries data", last.text),
                                Some(format!(
                                    "match its values: `{}(...)`, or ignore them with `_`",
                                    last.text
                                )),
                            );
                        }
                    }
                    _ => {}
                }
            }
            PatternKind::Constructor { path, arguments } => {
                let payload = path
                    .segments
                    .last()
                    .and_then(|last| self.pattern_variant(last, expected, pattern.span));
                let Some(payload) = payload else {
                    for argument in arguments {
                        self.check_pattern(argument, &Type::Error);
                    }
                    return;
                };
                // `Ok()` у `Result<void, E>`: значения нет — как у `ok()`.
                let empty_void =
                    arguments.is_empty() && payload.len() == 1 && payload[0].field_type.is_void();
                if payload.len() != arguments.len() && !empty_void {
                    let name = path.segments.last().map_or("", |last| last.text.as_str());
                    self.error(
                        codes::VARIANT_DATA,
                        pattern.span,
                        format!(
                            "variant `{name}` has {} value{}, but the pattern has {}",
                            payload.len(),
                            if payload.len() == 1 { "" } else { "s" },
                            arguments.len()
                        ),
                        None,
                    );
                }
                for (index, argument) in arguments.iter().enumerate() {
                    let field_type = payload
                        .get(index)
                        .map_or(Type::Error, |field| field.field_type.clone());
                    self.check_pattern(argument, &field_type);
                }
            }
        }
    }

    /// Вариант перечисления в шаблоне: его данные с подставленными аргументами типа.
    /// `None`, если вариант не подходит (сообщение уже выдано).
    fn pattern_variant(
        &mut self,
        name: &Name,
        expected: &Type,
        span: Span,
    ) -> Option<Vec<FieldInfo>> {
        let expected = self.underlying(expected);
        let (enumeration, arguments) = match &expected {
            Type::Error => return None,
            Type::Named { symbol, arguments } if self.enum_variants.contains_key(symbol) => {
                (*symbol, arguments.clone())
            }
            other => {
                let constant = match self.resolution(name.span) {
                    Some(Resolution::Reference(symbol)) => Some(*symbol),
                    Some(Resolution::VariantOfMatchedValue { constant }) => *constant,
                    _ => None,
                };
                if let Some(symbol) = constant
                    && self.symbol_kind(symbol) == SymbolKind::Constant
                {
                    let constant_type = self
                        .constant_types
                        .get(&symbol)
                        .cloned()
                        .unwrap_or(Type::Error);
                    if !constant_type.is_compatible_with(other) {
                        self.report_type_mismatch(span, other, &constant_type);
                    }
                    return Some(Vec::new());
                }
                let message = format!(
                    "`{}` is not a variant of `{}`: only enum values are matched by variants",
                    name.text,
                    self.describe(other)
                );
                self.error(codes::INVALID_PATTERN, span, message, None);
                return None;
            }
        };

        let variants = self.enum_variants[&enumeration].clone();
        let found = match self.resolution(name.span) {
            Some(Resolution::Reference(symbol)) => {
                variants.iter().find(|variant| variant.symbol == *symbol)
            }
            _ => variants.iter().find(|variant| variant.name == name.text),
        };
        let Some(variant) = found else {
            let enumeration_name = self.symbol_name(enumeration);
            let names: Vec<&str> = variants
                .iter()
                .map(|variant| variant.name.as_str())
                .collect();
            let message = format!("enum `{enumeration_name}` has no variant `{}`", name.text);
            self.error(
                codes::UNKNOWN_VARIANT,
                name.span,
                message,
                Some(format!("its variants are {}", names.join(", "))),
            );
            return None;
        };
        Some(
            variant
                .payload
                .iter()
                .map(|field| {
                    FieldInfo::new(
                        field.name.clone(),
                        field.field_type.substitute(enumeration, &arguments),
                    )
                })
                .collect(),
        )
    }
}

/// `exclusive` и `owned` значения можно менять, `shared` (по умолчанию) — нельзя.
pub(crate) fn access_for_passing(passing: Option<PassingMode>, reason: ReadOnlyReason) -> Access {
    match passing {
        Some(PassingMode::Exclusive | PassingMode::Owned) => Access::Changeable,
        Some(PassingMode::Shared) | None => Access::ReadOnly(reason),
    }
}

// ----- Тип счётчика цикла по числовому диапазону -----

/// Число без типа: `5`, `-1`, `(3)`.
fn is_untyped_number(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::IntegerLiteral(_) => true,
        ExpressionKind::Parenthesized(inner) => is_untyped_number(inner),
        ExpressionKind::Unary {
            operator: syntax_tree::UnaryOperator::Negate,
            operand,
        } => is_untyped_number(operand),
        _ => false,
    }
}

/// `0..5`: обе границы — числа без типа.
fn is_untyped_range(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Binary {
            operator: syntax_tree::BinaryOperator::Range,
            left,
            right,
        } => is_untyped_number(left) && is_untyped_number(right),
        ExpressionKind::Parenthesized(inner) => is_untyped_range(inner),
        _ => false,
    }
}

/// Счётчик и переменные без типа, вычисленные из него арифметикой
/// (`let place = (row * width + column) * 4`) — и из них, сколько бы ни было шагов.
fn derived_names(body: &Block, counter: &str) -> Vec<String> {
    let mut names = vec![counter.to_string()];
    let mut declarations = Vec::new();
    collect_untyped_declarations(body, &mut declarations);
    loop {
        let before = names.len();
        for (name, initializer) in &declarations {
            if !names.contains(name) && mentions_in_arithmetic(initializer, &names) {
                names.push(name.clone());
            }
        }
        if names.len() == before {
            return names;
        }
    }
}

fn collect_untyped_declarations<'a>(block: &'a Block, found: &mut Vec<(String, &'a Expression)>) {
    for statement in &block.statements {
        if let StatementKind::VariableDeclaration(declaration) = &statement.kind
            && declaration.declared_type.is_none()
        {
            found.push((declaration.name.text.clone(), &declaration.initializer));
        }
        for inner in crate::group_sharing::statement_blocks(statement) {
            collect_untyped_declarations(inner, found);
        }
    }
}

/// Встречается ли имя в арифметике выражения (без вызовов): `name`, `start + name`,
/// `(name * 2) % count`.
fn mentions_in_arithmetic(expression: &Expression, names: &[String]) -> bool {
    match &expression.kind {
        ExpressionKind::Name(found) => names.contains(&found.text),
        ExpressionKind::Parenthesized(inner) | ExpressionKind::Unary { operand: inner, .. } => {
            mentions_in_arithmetic(inner, names)
        }
        ExpressionKind::Binary { left, right, .. } => {
            mentions_in_arithmetic(left, names) || mentions_in_arithmetic(right, names)
        }
        ExpressionKind::Conditional {
            condition,
            when_true,
            when_false,
        } => {
            mentions_in_arithmetic(condition, names)
                || mentions_in_arithmetic(when_true, names)
                || mentions_in_arithmetic(when_false, names)
        }
        _ => false,
    }
}

/// Стоит ли имя `name` в номере массива где-то в блоке: `values[name]`, `values[start + name]`
/// или граница среза `values[name..end]`.
fn block_uses_as_index(block: &Block, names: &[String]) -> bool {
    block.statements.iter().any(|statement| {
        crate::group_sharing::statement_blocks(statement)
            .iter()
            .any(|inner| block_uses_as_index(inner, names))
            || crate::group_sharing::statement_expressions(statement)
                .iter()
                .any(|expression| expression_uses_as_index(expression, names))
    })
}

fn expression_uses_as_index(expression: &Expression, names: &[String]) -> bool {
    match &expression.kind {
        ExpressionKind::Index { object, index } => {
            let direct = match &index.kind {
                ExpressionKind::Binary {
                    operator: syntax_tree::BinaryOperator::Range,
                    left,
                    right,
                } => mentions_in_arithmetic(left, names) || mentions_in_arithmetic(right, names),
                _ => mentions_in_arithmetic(index, names),
            };
            direct
                || expression_uses_as_index(object, names)
                || expression_uses_as_index(index, names)
        }
        ExpressionKind::Member { object, .. } => expression_uses_as_index(object, names),
        ExpressionKind::Call {
            callee, arguments, ..
        } => {
            expression_uses_as_index(callee, names)
                || arguments
                    .iter()
                    .any(|argument| expression_uses_as_index(&argument.value, names))
        }
        ExpressionKind::Unary { operand, .. } => expression_uses_as_index(operand, names),
        ExpressionKind::Binary { left, right, .. } => {
            expression_uses_as_index(left, names) || expression_uses_as_index(right, names)
        }
        ExpressionKind::Conditional {
            condition,
            when_true,
            when_false,
        } => {
            expression_uses_as_index(condition, names)
                || expression_uses_as_index(when_true, names)
                || expression_uses_as_index(when_false, names)
        }
        ExpressionKind::Try(inner)
        | ExpressionKind::Parenthesized(inner)
        | ExpressionKind::Failure(inner) => expression_uses_as_index(inner, names),
        ExpressionKind::Success(inner) => inner
            .as_ref()
            .is_some_and(|inner| expression_uses_as_index(inner, names)),
        ExpressionKind::ValueLiteral { fields, .. } => fields
            .iter()
            .any(|field| expression_uses_as_index(&field.value, names)),
        ExpressionKind::ArrayLiteral(elements) => elements
            .iter()
            .any(|element| expression_uses_as_index(element, names)),
        ExpressionKind::Match(match_expression) => {
            match_expression
                .scrutinees
                .iter()
                .any(|scrutinee| expression_uses_as_index(scrutinee, names))
                || match_expression.arms.iter().any(|arm| match &arm.body {
                    MatchArmBody::Expression(value) => expression_uses_as_index(value, names),
                    MatchArmBody::Block(block) => block_uses_as_index(block, names),
                })
        }
        _ => false,
    }
}
