//! Перевод команд: переменные, присваивания, ветвления и циклы.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, IntegerType, IrType,
    Operation, Terminator, TrapCode, ValueId,
};
use name_resolution::SymbolKind;
use source_files::Span;
use syntax_tree::{
    BinaryOperator as SourceBinaryOperator, Block, ElseBranch, Expression, ExpressionKind,
    ForStatement, IfStatement, PassingMode, Statement, StatementKind, WhileStatement,
};

use crate::lowerer::{
    FunctionState, Local, Lowerer, LoweringResult, OpenRegion, substitute, unsupported,
};

impl Lowerer<'_> {
    pub(crate) fn lower_block(
        &mut self,
        state: &mut FunctionState,
        block: &Block,
    ) -> LoweringResult<()> {
        // Блок остова ядра с обменом: отрезки потоков и обмены (`group.rs`).
        if let Some(group) = &state.group {
            let typed = self.typed;
            let location = name_resolution::Location {
                file: state.file,
                span: block.span,
            };
            if let Some(plan) = typed.group_plans.get(&group.kernel)
                && plan.is_skeleton_block(&location)
            {
                return self.lower_skeleton_block(state, block, plan);
            }
        }
        for statement in &block.statements {
            self.lower_statement(state, statement)?;
        }
        self.clean_block_end(state, block.span)
    }

    pub(crate) fn lower_statement(
        &mut self,
        state: &mut FunctionState,
        statement: &Statement,
    ) -> LoweringResult<()> {
        let outer = state.builder.position;
        state.builder.position = Some(crate::expressions::source_position(
            state.file,
            statement.span.start,
        ));
        let result = self.lower_statement_here(state, statement);
        state.builder.position = outer;
        result
    }

    fn lower_statement_here(
        &mut self,
        state: &mut FunctionState,
        statement: &Statement,
    ) -> LoweringResult<()> {
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                let value = self.lower_expression(state, &declaration.initializer)?;
                let Some(symbol) = self.symbol_at(state.file, declaration.name.span) else {
                    // `let _ = value`.
                    let value_type = self.expression_type(state, &declaration.initializer);
                    return self.clean_if_discarded(
                        state,
                        declaration.initializer.span,
                        value,
                        &value_type,
                    );
                };
                // Имя потока ядра с обменом живёт в его контексте.
                if state.context_locals.contains(&symbol)
                    && let Some(Local::Pointer(pointer)) = state.locals.get(&symbol).copied()
                {
                    state
                        .builder
                        .append(Operation::Store { pointer, value }, IrType::Unit);
                    return Ok(());
                }
                let is_mutable = matches!(
                    self.program.symbol(symbol).kind,
                    SymbolKind::Variable { is_mutable: true }
                );
                let local = if is_mutable {
                    self.store_in_new_slot(state, value)
                } else {
                    Local::Value(value)
                };
                state.locals.insert(symbol, local);
            }
            StatementKind::Assignment {
                target,
                operator,
                value,
            } => {
                // `particles[i] = value` у `Columns<T>`: каждое поле — в свой столбец.
                if let Some((columns, index)) = self.columns_element_access(state, target)? {
                    let value = match operator {
                        None => self.lower_expression(state, value)?,
                        Some(operator) => {
                            let IrType::Struct(element) = self.expression_ir_type(state, target)?
                            else {
                                return unsupported(
                                    statement.span,
                                    "an element of `Columns` that is not a struct",
                                );
                            };
                            let old = self.gather_columns_element(state, columns, index, element);
                            self.lower_compound_value(
                                state,
                                *operator,
                                old,
                                value,
                                target,
                                statement.span,
                            )?
                        }
                    };
                    self.scatter_columns_element(state, columns, index, value);
                    return Ok(());
                }
                // `position.x = 1.0`: компонент вектора живёт внутри регистра, поэтому
                // вектор читается, в нём заменяется одно число, и он записывается обратно.
                if let ExpressionKind::Member { object, member } = &target.kind {
                    let object_type = self.expression_type(state, object);
                    if let Some(lane) = self.vector_lane(&object_type, &member.text) {
                        let pointer = self.lower_place(state, object)?;
                        let vector_type = state
                            .builder
                            .value_type(pointer)
                            .pointee()
                            .cloned()
                            .unwrap_or(IrType::Unit);
                        let vector = state
                            .builder
                            .append(Operation::Load { pointer }, vector_type.clone());
                        let value = match operator {
                            None => self.lower_expression(state, value)?,
                            Some(operator) => {
                                let lane_type = self.expression_ir_type(state, target)?;
                                let old = state
                                    .builder
                                    .append(Operation::VectorLane { vector, lane }, lane_type);
                                self.lower_compound_value(
                                    state,
                                    *operator,
                                    old,
                                    value,
                                    target,
                                    statement.span,
                                )?
                            }
                        };
                        let replaced = state.builder.append(
                            Operation::ReplaceVectorLane {
                                vector,
                                lane,
                                value,
                            },
                            vector_type,
                        );
                        state.builder.append(
                            Operation::Store {
                                pointer,
                                value: replaced,
                            },
                            IrType::Unit,
                        );
                        return Ok(());
                    }
                }
                let pointer = self.lower_place(state, target)?;
                let value = match operator {
                    None => self.lower_expression(state, value)?,
                    Some(operator) => {
                        // Место вычислено один раз: старое значение читается из него же.
                        let target_type = self.expression_type(state, target);
                        let ir_type = self.lower_type(&target_type, target.span)?;
                        let old = state.builder.append(Operation::Load { pointer }, ir_type);
                        self.lower_compound_value(
                            state,
                            *operator,
                            old,
                            value,
                            target,
                            statement.span,
                        )?
                    }
                };
                if self.is_overwrite_cleaned(state, statement.span) {
                    // Старый ресурс места освобождается до записи нового.
                    let target_type = self.expression_type(state, target);
                    let ir_type = self.lower_type(&target_type, target.span)?;
                    let old = state.builder.append(Operation::Load { pointer }, ir_type);
                    self.clean_value(state, old, &target_type, statement.span)?;
                }
                state
                    .builder
                    .append(Operation::Store { pointer, value }, IrType::Unit);
            }
            StatementKind::Expression(expression) => {
                if let ExpressionKind::Match(match_expression) = &expression.kind {
                    self.lower_match(state, match_expression, expression.span, true)?;
                } else {
                    let value = self.lower_expression(state, expression)?;
                    let value_type = self.expression_type(state, expression);
                    self.clean_if_discarded(state, expression.span, value, &value_type)?;
                }
            }
            StatementKind::If(if_statement) => self.lower_if(state, if_statement)?,
            StatementKind::For(for_statement) => self.lower_for(state, for_statement)?,
            StatementKind::While(while_statement) => self.lower_while(state, while_statement)?,
            StatementKind::Loop(body) => {
                let (header, step, exit) = self.begin_loop(state);
                state.loops.push((step, exit, state.regions.len()));
                self.lower_block(state, body)?;
                state.loops.pop();
                self.end_loop(state, header, step, exit);
            }
            // Отрезок ядра с обменом: поток закончил, но группу дальше ждёт.
            StatementKind::Return(_) if state.in_segment => {
                let no = self.constant(state, Constant::Boolean(false), IrType::Boolean);
                state.builder.terminate(Terminator::Return(Some(no)));
            }
            StatementKind::Return(value) => {
                let value = match value {
                    Some(value) => {
                        let lowered = self.lower_expression(state, value)?;
                        if *state.builder.return_type() == IrType::Unit {
                            None
                        } else {
                            Some(lowered)
                        }
                    }
                    None => None,
                };
                self.clean_on_exit(state, statement.span)?;
                self.release_regions(state, 0);
                state.builder.terminate(Terminator::Return(value));
            }
            StatementKind::Break => {
                let Some(&(_, exit, regions_before)) = state.loops.last() else {
                    return unsupported(statement.span, "`break` outside of a loop");
                };
                self.clean_on_exit(state, statement.span)?;
                self.release_regions(state, regions_before);
                state.builder.jump(exit, Vec::new());
            }
            StatementKind::Continue => {
                let Some(&(next, _, regions_before)) = state.loops.last() else {
                    return unsupported(statement.span, "`continue` outside of a loop");
                };
                self.clean_on_exit(state, statement.span)?;
                self.release_regions(state, regions_before);
                state.builder.jump(next, Vec::new());
            }
            StatementKind::Hardware(body) => self.lower_block(state, body)?,
            // Аргументы всех задач вычисляются по порядку записи, затем одна команда
            // `parallel` запускает задачи одновременно (проверка памяти гарантирует, что
            // они не мешают друг другу).
            // Команды процессора как есть выполняет только свой генератор кода; Cranelift и
            // интерпретатор сообщают об этом, дойдя до вставки.
            StatementKind::Assembly(assembly) => self.lower_assembly(state, assembly)?,
            StatementKind::Parallel(body) => self.lower_parallel(state, body)?,
            StatementKind::Region(region) => {
                let capacity = self.lower_expression(state, &region.capacity)?;
                let (handle, open) = match &region.parent {
                    None => {
                        let handle = state.builder.append(
                            Operation::RegionCreate {
                                capacity,
                                for_gpu: false,
                            },
                            IrType::Region,
                        );
                        (handle, OpenRegion::Own(handle))
                    }
                    Some(parent) => {
                        let parent = self.lower_expression(state, parent)?;
                        let handle = self.lower_inner_region(state, parent, capacity, statement)?;
                        let mark = handle.1;
                        (handle.0, OpenRegion::Inside { parent, mark })
                    }
                };
                if let Some(symbol) = self.symbol_at(state.file, region.name.span) {
                    state.locals.insert(symbol, Local::Value(handle));
                }
                state.regions.push(open);
                self.lower_block(state, &region.body)?;
                state.regions.pop();
                // Обычный выход из блока; выходы через `return`, `break` и `try` освобождают
                // регион сами.
                if !state.builder.is_current_terminated() {
                    close_region(state, open);
                }
            }
        }
        Ok(())
    }

    /// Освобождает регионы, открытые после первых `keep` (от внутреннего к внешнему):
    /// так выход из блока региона любым путём возвращает его память.
    pub(crate) fn release_regions(&mut self, state: &mut FunctionState, keep: usize) {
        if state.builder.is_current_terminated() {
            return;
        }
        if keep == 0
            && let Some(mark) = state.temporary_mark
        {
            state
                .builder
                .append(Operation::TextTemporaryRelease { mark }, IrType::Unit);
        }
        let to_release: Vec<OpenRegion> = state.regions[keep..].iter().rev().copied().collect();
        for region in to_release {
            close_region(state, region);
        }
    }

    /// `region scratch capacity N in frame`: отметка `frame`, затем раздел `frame` на `N`
    /// байт (не поместился — остановка). Ответ — регион и отметка.
    fn lower_inner_region(
        &mut self,
        state: &mut FunctionState,
        parent: ValueId,
        capacity: ValueId,
        statement: &Statement,
    ) -> LoweringResult<(ValueId, ValueId)> {
        let mark = state.builder.append(
            Operation::RegionMark { region: parent },
            IrType::Integer(intermediate_representation::IntegerType::INDEX),
        );
        let (Some(result), Some(memory_error), Some(region)) = (
            self.result_symbol,
            self.memory_error_symbol,
            self.region_symbol,
        ) else {
            return unsupported(statement.span, "an inner region without `Result`");
        };
        let result_type = type_checking::Type::Named {
            symbol: result,
            arguments: vec![
                type_checking::Type::Named {
                    symbol: region,
                    arguments: Vec::new(),
                },
                type_checking::Type::Named {
                    symbol: memory_error,
                    arguments: Vec::new(),
                },
            ],
        };
        let layout = self.enum_layout(&result_type, statement.span)?;
        let made = state.builder.append(
            Operation::RegionPartition {
                region: parent,
                capacity,
                result: layout,
            },
            IrType::Enum(layout),
        );
        let ok = self.result_variant(layout, "Ok");
        let tag = state.builder.append(
            Operation::VariantTag { value: made },
            IrType::Integer(intermediate_representation::IntegerType::TAG),
        );
        let expected = state.builder.append(
            Operation::Constant(Constant::Integer(ok as i128)),
            IrType::Integer(intermediate_representation::IntegerType::TAG),
        );
        let fits = state.builder.append(
            Operation::Compare {
                comparison: Comparison::Equal,
                left: tag,
                right: expected,
            },
            IrType::Boolean,
        );
        let inside = state.builder.create_block();
        let full = state.builder.create_block();
        state.builder.branch(fits, inside, full, inside);
        state.builder.switch_to(full);
        state.builder.terminate(Terminator::Trap(
            intermediate_representation::TrapCode::RegionFull,
        ));
        state.builder.switch_to(inside);
        let handle = state.builder.append(
            Operation::ExtractVariantField {
                value: made,
                variant: ok,
                field: 0,
            },
            IrType::Region,
        );
        Ok((handle, mark))
    }

    /// Кладёт значение в новое место памяти: так живут изменяемые переменные.
    /// Новое значение составного присваивания: операция над старым значением места
    /// (уже прочитанным — место вычислено один раз) и правой частью. У математического
    /// типа — вызов его метода-знака, иначе — проверяемая операция, как у `x = x op y`.
    fn lower_compound_value(
        &mut self,
        state: &mut FunctionState,
        operator: SourceBinaryOperator,
        old: ValueId,
        right: &Expression,
        target: &Expression,
        span: Span,
    ) -> LoweringResult<ValueId> {
        let location = name_resolution::Location {
            file: state.file,
            span,
        };
        if let Some(&method) = self.typed.call_targets.get(&location) {
            let right = self.lower_expression(state, right)?;
            let function = self.request_function(method, &crate::lowerer::Substitution::new());
            let value_type = self.expression_ir_type(state, target)?;
            return Ok(self.append(
                state,
                Operation::Call {
                    function,
                    arguments: vec![old, right],
                },
                value_type,
            ));
        }
        let right = self.lower_expression(state, right)?;
        let operator = match operator {
            SourceBinaryOperator::Add => BinaryOperator::Add,
            SourceBinaryOperator::Subtract => BinaryOperator::Subtract,
            SourceBinaryOperator::Multiply => BinaryOperator::Multiply,
            SourceBinaryOperator::Divide => BinaryOperator::Divide,
            SourceBinaryOperator::Remainder => BinaryOperator::Remainder,
            SourceBinaryOperator::BitwiseAnd => BinaryOperator::BitwiseAnd,
            SourceBinaryOperator::BitwiseOr => BinaryOperator::BitwiseOr,
            SourceBinaryOperator::BitwiseXor => BinaryOperator::BitwiseXor,
            SourceBinaryOperator::ShiftLeft => BinaryOperator::ShiftLeft,
            SourceBinaryOperator::ShiftRight => BinaryOperator::ShiftRight,
            _ => return unsupported(span, "this compound assignment"),
        };
        let value_type = state.builder.value_type(old).clone();
        Ok(self.append(
            state,
            Operation::Binary {
                operator,
                mode: ArithmeticMode::Checked,
                left: old,
                right,
            },
            value_type,
        ))
    }

    pub(crate) fn store_in_new_slot(
        &mut self,
        state: &mut FunctionState,
        value: intermediate_representation::ValueId,
    ) -> Local {
        let value_type = state.builder.value_type(value).clone();
        let slot = state.builder.append(
            Operation::StackSlot {
                slot_type: value_type.clone(),
            },
            IrType::pointer_to(value_type),
        );
        state.builder.append(
            Operation::Store {
                pointer: slot,
                value,
            },
            IrType::Unit,
        );
        Local::Pointer(slot)
    }

    /// `assembly (...) { ... }`: входы (`in`, `inout`) вычисляются по порядку записи, выходы
    /// (`out`, `inout`) — адреса мест, куда генератор кода запишет регистры после команд.
    fn lower_assembly(
        &mut self,
        state: &mut FunctionState,
        assembly: &syntax_tree::AssemblyStatement,
    ) -> LoweringResult<()> {
        use syntax_tree::AssemblyOperandKind as Kind;
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        let mut clobbers = Vec::new();
        for operand in &assembly.operands {
            let Some(register) = x86_assembly::register_number(&operand.register.text) else {
                return unsupported(operand.register.span, "this register in `assembly`");
            };
            match (operand.kind, &operand.value) {
                (Kind::Clobber, _) => clobbers.push(register),
                (Kind::In, Some(value)) => {
                    inputs.push((register, self.lower_expression(state, value)?));
                }
                (Kind::Out | Kind::InOut, Some(place)) => {
                    if operand.kind == Kind::InOut {
                        inputs.push((register, self.lower_expression(state, place)?));
                    }
                    let Some(pointer) = self.place_if_in_memory(state, place)? else {
                        return unsupported(
                            place.span,
                            "an `assembly` output that is not a variable or a field",
                        );
                    };
                    outputs.push((register, pointer));
                }
                (_, None) => {
                    return unsupported(operand.register.span, "an operand without a value");
                }
            }
        }
        let commands = assembly
            .instructions
            .iter()
            .map(|(command, _)| command.clone())
            .collect();
        state.builder.append(
            Operation::Assembly {
                commands,
                inputs,
                outputs,
                clobbers,
            },
            IrType::Unit,
        );
        Ok(())
    }

    fn lower_if(
        &mut self,
        state: &mut FunctionState,
        if_statement: &IfStatement,
    ) -> LoweringResult<()> {
        let condition = self.lower_expression(state, &if_statement.condition)?;
        let then_block = state.builder.create_block();
        let else_block = state.builder.create_block();
        let join = state.builder.create_block();
        state
            .builder
            .branch(condition, then_block, else_block, join);

        state.builder.switch_to(then_block);
        self.lower_block(state, &if_statement.then_block)?;
        state.builder.jump(join, Vec::new());

        state.builder.switch_to(else_block);
        match &if_statement.else_branch {
            Some(ElseBranch::If(else_if)) => self.lower_if(state, else_if)?,
            Some(ElseBranch::Block(block)) => self.lower_block(state, block)?,
            None => {}
        }
        state.builder.jump(join, Vec::new());
        state.builder.switch_to(join);
        Ok(())
    }

    /// `while (условие) maximum_iterations N`: превышение границы останавливает программу —
    /// граница здесь обещание, а не способ выйти из цикла.
    /// `for (let item in cursor)`: копия курсора в скрытом месте; на каждом шаге —
    /// `Next` (ему передаётся адрес копии), `Some(item)` — тело, `None` — выход.
    fn lower_cursor_for(
        &mut self,
        state: &mut FunctionState,
        for_statement: &ForStatement,
        next: name_resolution::SymbolId,
    ) -> LoweringResult<()> {
        let span = for_statement.iterable.span;
        let cursor_type = self.expression_type(state, &for_statement.iterable);
        let type_checking::Type::Named {
            symbol: owner,
            arguments: owner_arguments,
        } = &cursor_type
        else {
            return unsupported(span, "a cursor of an unknown type");
        };
        let mut substitution = crate::lowerer::Substitution::new();
        for (index, argument) in owner_arguments.iter().enumerate() {
            substitution.insert(
                type_checking::TypeParameter {
                    owner: *owner,
                    index,
                },
                argument.clone(),
            );
        }
        let next_function = self.request_function(next, &substitution);
        let Some(signature) = self.typed.functions.get(&next).cloned() else {
            return unsupported(span, "a cursor without `Next`");
        };
        let option_type = crate::lowerer::substitute(&signature.return_type, &substitution);
        let option_layout = self.enum_layout(&option_type, span)?;
        let some = self.result_variant(option_layout, "Some");
        let element_type = self.module.enums[option_layout.0].variants[some].payload[0].clone();

        let cursor = self.lower_expression(state, &for_statement.iterable)?;
        let Local::Pointer(cursor_slot) = self.store_in_new_slot(state, cursor) else {
            unreachable!("store_in_new_slot всегда даёт указатель");
        };
        let limit = self.iteration_counter(state, for_statement.maximum_iterations.as_ref())?;
        let (header, step, exit) = self.begin_loop(state);
        let body = state.builder.create_block();
        let item = state.builder.append(
            Operation::Call {
                function: next_function,
                arguments: vec![cursor_slot],
            },
            IrType::Enum(option_layout),
        );
        let tag = state.builder.append(
            Operation::VariantTag { value: item },
            IrType::Integer(IntegerType::TAG),
        );
        let some_number = state.builder.append(
            Operation::Constant(Constant::Integer(some as i128)),
            IrType::Integer(IntegerType::TAG),
        );
        let is_some = state.builder.append(
            Operation::Compare {
                comparison: Comparison::Equal,
                left: tag,
                right: some_number,
            },
            IrType::Boolean,
        );
        state.builder.branch(is_some, body, exit, body);

        state.builder.switch_to(body);
        self.count_iteration(state, limit);
        let value = state.builder.append(
            Operation::ExtractVariantField {
                value: item,
                variant: some,
                field: 0,
            },
            element_type,
        );
        let variable = &for_statement.variable;
        let local = if variable.is_mutable {
            self.store_in_new_slot(state, value)
        } else {
            Local::Value(value)
        };
        if let Some(symbol) = self.symbol_at(state.file, variable.name.span) {
            state.locals.insert(symbol, local);
        }
        state.loops.push((step, exit, state.regions.len()));
        self.lower_block(state, &for_statement.body)?;
        state.loops.pop();
        self.end_loop(state, header, step, exit);
        Ok(())
    }

    /// Начало цикла: заголовок (он только переходит в тело — так требует структура для
    /// видеокарты), блок перехода к следующему шагу и выход. Текущим становится первый блок
    /// тела.
    pub(crate) fn begin_loop(
        &mut self,
        state: &mut FunctionState,
    ) -> (
        intermediate_representation::BlockId,
        intermediate_representation::BlockId,
        intermediate_representation::BlockId,
    ) {
        let header = state.builder.create_block();
        let step = state.builder.create_block();
        let exit = state.builder.create_block();
        let first = state.builder.create_block();
        state.builder.jump(header, Vec::new());
        state.builder.switch_to(header);
        state.builder.enter_loop(first, exit, step);
        state.builder.switch_to(first);
        (header, step, exit)
    }

    /// Конец тела цикла: переход к шагу, шаг — снова в заголовок; дальше код после цикла.
    pub(crate) fn end_loop(
        &mut self,
        state: &mut FunctionState,
        header: intermediate_representation::BlockId,
        step: intermediate_representation::BlockId,
        exit: intermediate_representation::BlockId,
    ) {
        state.builder.jump(step, Vec::new());
        state.builder.switch_to(step);
        state.builder.jump(header, Vec::new());
        state.builder.switch_to(exit);
    }

    /// Скрытый счётчик шагов для `maximum_iterations`: место и предел.
    fn iteration_counter(
        &mut self,
        state: &mut FunctionState,
        maximum: Option<&Expression>,
    ) -> LoweringResult<Option<(ValueId, ValueId)>> {
        let Some(maximum) = maximum else {
            return Ok(None);
        };
        let limit = self.lower_expression(state, maximum)?;
        let zero = state.builder.append(
            Operation::Constant(Constant::Integer(0)),
            IrType::Integer(IntegerType::INDEX),
        );
        let Local::Pointer(slot) = self.store_in_new_slot(state, zero) else {
            unreachable!("store_in_new_slot всегда даёт указатель");
        };
        Ok(Some((slot, limit)))
    }

    /// Шаг цикла: счётчик + 1; больше предела — остановка `IterationLimitExceeded`.
    fn count_iteration(&mut self, state: &mut FunctionState, counter: Option<(ValueId, ValueId)>) {
        let Some((slot, limit)) = counter else {
            return;
        };
        let index = IrType::Integer(IntegerType::INDEX);
        let current = state
            .builder
            .append(Operation::Load { pointer: slot }, index.clone());
        let one = state
            .builder
            .append(Operation::Constant(Constant::Integer(1)), index.clone());
        let next = state.builder.append(
            Operation::Binary {
                operator: BinaryOperator::Add,
                mode: ArithmeticMode::Checked,
                left: current,
                right: one,
            },
            index,
        );
        state.builder.append(
            Operation::Store {
                pointer: slot,
                value: next,
            },
            IrType::Unit,
        );
        let exceeded = state.builder.append(
            Operation::Compare {
                comparison: Comparison::Greater,
                left: next,
                right: limit,
            },
            IrType::Boolean,
        );
        let trap = state.builder.create_block();
        let work = state.builder.create_block();
        state.builder.branch(exceeded, trap, work, work);
        state.builder.switch_to(trap);
        state
            .builder
            .terminate(Terminator::Trap(TrapCode::IterationLimitExceeded));
        state.builder.switch_to(work);
    }

    fn lower_while(
        &mut self,
        state: &mut FunctionState,
        while_statement: &WhileStatement,
    ) -> LoweringResult<()> {
        let counter = self.iteration_counter(state, while_statement.maximum_iterations.as_ref())?;
        let (header, step, exit) = self.begin_loop(state);
        let condition = self.lower_expression(state, &while_statement.condition)?;
        let body = state.builder.create_block();
        state.builder.branch(condition, body, exit, body);

        state.builder.switch_to(body);
        self.count_iteration(state, counter);
        state.loops.push((step, exit, state.regions.len()));
        self.lower_block(state, &while_statement.body)?;
        state.loops.pop();
        self.end_loop(state, header, step, exit);
        Ok(())
    }

    /// `for` по диапазону `first..last` (без `last`) или по массиву.
    fn lower_for(
        &mut self,
        state: &mut FunctionState,
        for_statement: &ForStatement,
    ) -> LoweringResult<()> {
        let iterable_location = name_resolution::Location {
            file: state.file,
            span: for_statement.iterable.span,
        };
        if let Some(&next) = self.typed.cursor_methods.get(&iterable_location) {
            return self.lower_cursor_for(state, for_statement, next);
        }
        let index_type = IrType::Integer(IntegerType::INDEX);
        let over_characters = matches!(
            self.expression_type(state, &for_statement.iterable),
            type_checking::Type::Named { symbol, .. } if Some(symbol) == self.text_characters_symbol
        );
        // Диапазон: счётчик от начала до конца. Массив: номер элемента от 0 до числа элементов.
        // Символы текста: номер байта; шаг — число байтов символа.
        let (start, end, array, counter_type) = match &for_statement.iterable.kind {
            ExpressionKind::Binary {
                operator: SourceBinaryOperator::Range,
                left,
                right,
            } => {
                let start = self.lower_expression(state, left)?;
                let end = self.lower_expression(state, right)?;
                let counter_type = state.builder.value_type(start).clone();
                (start, end, None, counter_type)
            }
            _ => {
                let mut array = self.lower_expression(state, &for_statement.iterable)?;
                if over_characters {
                    array = state.builder.append(
                        Operation::TextBytes { text: array },
                        IrType::Array(Box::new(IrType::Integer(IntegerType::UINT8))),
                    );
                }
                let start = state.builder.append(
                    Operation::Constant(Constant::Integer(0)),
                    index_type.clone(),
                );
                let end = state
                    .builder
                    .append(Operation::ArrayCount { array }, index_type.clone());
                (start, end, Some(array), index_type.clone())
            }
        };
        let Local::Pointer(counter) = self.store_in_new_slot(state, start) else {
            unreachable!("store_in_new_slot всегда даёт указатель");
        };
        let limit = self.iteration_counter(state, for_statement.maximum_iterations.as_ref())?;
        // Сколько байтов у текущего символа: шаг цикла по символам.
        let character_width = if over_characters {
            let one = state.builder.append(
                Operation::Constant(Constant::Integer(1)),
                index_type.clone(),
            );
            let Local::Pointer(width) = self.store_in_new_slot(state, one) else {
                unreachable!("store_in_new_slot всегда даёт указатель");
            };
            Some(width)
        } else {
            None
        };

        let (header, step, exit) = self.begin_loop(state);
        let body = state.builder.create_block();
        let current = state
            .builder
            .append(Operation::Load { pointer: counter }, counter_type.clone());
        let is_inside = state.builder.append(
            Operation::Compare {
                comparison: Comparison::Less,
                left: current,
                right: end,
            },
            IrType::Boolean,
        );
        state.builder.branch(is_inside, body, exit, body);

        state.builder.switch_to(body);
        self.count_iteration(state, limit);
        let variable = &for_statement.variable;
        let local = match array {
            Some(bytes) if let Some(width) = character_width => {
                let character = self.decode_character(state, bytes, current, width);
                if variable.is_mutable {
                    self.store_in_new_slot(state, character)
                } else {
                    Local::Value(character)
                }
            }
            Some(array) => {
                let element_type = match state.builder.value_type(array) {
                    IrType::Array(element) => (**element).clone(),
                    _ => return unsupported(for_statement.iterable.span, "a loop over this value"),
                };
                let element = state.builder.append(
                    Operation::ArrayElementAddress {
                        array,
                        index: current,
                    },
                    IrType::pointer_to(element_type.clone()),
                );
                if variable.passing == Some(PassingMode::Exclusive) {
                    Local::Pointer(element)
                } else {
                    let value = state
                        .builder
                        .append(Operation::Load { pointer: element }, element_type);
                    if variable.is_mutable {
                        self.store_in_new_slot(state, value)
                    } else {
                        Local::Value(value)
                    }
                }
            }
            None if variable.is_mutable => self.store_in_new_slot(state, current),
            None => Local::Value(current),
        };
        if let Some(symbol) = self.symbol_at(state.file, variable.name.span) {
            state.locals.insert(symbol, local);
        }
        state.loops.push((step, exit, state.regions.len()));
        self.lower_block(state, &for_statement.body)?;
        state.loops.pop();
        state.builder.jump(step, Vec::new());

        // Шаг: счётчик меньше конца, поэтому `+ 1` не переполняется, и проверка не нужна
        // (сам счётчик — скрытое место, переменная цикла его не меняет).
        state.builder.switch_to(step);
        let current = state
            .builder
            .append(Operation::Load { pointer: counter }, counter_type.clone());
        let one = match character_width {
            Some(width) => state
                .builder
                .append(Operation::Load { pointer: width }, counter_type.clone()),
            None => state.builder.append(
                Operation::Constant(Constant::Integer(1)),
                counter_type.clone(),
            ),
        };
        let next = state.builder.append(
            Operation::Binary {
                operator: BinaryOperator::Add,
                mode: ArithmeticMode::Wrapping,
                left: current,
                right: one,
            },
            counter_type,
        );
        state.builder.append(
            Operation::Store {
                pointer: counter,
                value: next,
            },
            IrType::Unit,
        );
        state.builder.jump(header, Vec::new());
        state.builder.switch_to(exit);
        Ok(())
    }

    /// Символ текста, начинающийся с байта `position`: код Unicode (`uint32`). Текст —
    /// всегда правильный UTF-8, поэтому первый байт говорит, сколько байтов у символа
    /// (их число пишется в `width`), и все они есть.
    fn decode_character(
        &mut self,
        state: &mut FunctionState,
        bytes: ValueId,
        position: ValueId,
        width: ValueId,
    ) -> ValueId {
        let code_type = IrType::Integer(IntegerType::UINT32);
        let index_type = IrType::Integer(IntegerType::INDEX);
        let byte_at = |state: &mut FunctionState, offset: i128| {
            let offset = state.builder.append(
                Operation::Constant(Constant::Integer(offset)),
                index_type.clone(),
            );
            let index = state.builder.append(
                Operation::Binary {
                    operator: BinaryOperator::Add,
                    mode: ArithmeticMode::Wrapping,
                    left: position,
                    right: offset,
                },
                index_type.clone(),
            );
            let address = state.builder.append(
                Operation::ArrayElementAddress {
                    array: bytes,
                    index,
                },
                IrType::pointer_to(IrType::Integer(IntegerType::UINT8)),
            );
            let byte = state.builder.append(
                Operation::Load { pointer: address },
                IrType::Integer(IntegerType::UINT8),
            );
            state.builder.append(
                Operation::Convert {
                    value: byte,
                    mode: ConversionMode::Exact,
                },
                IrType::Integer(IntegerType::UINT32),
            )
        };
        let constant = |state: &mut FunctionState, value: i128, value_type: &IrType| {
            state.builder.append(
                Operation::Constant(Constant::Integer(value)),
                value_type.clone(),
            )
        };
        let binary = |state: &mut FunctionState, operator, left, right| {
            state.builder.append(
                Operation::Binary {
                    operator,
                    mode: ArithmeticMode::Wrapping,
                    left,
                    right,
                },
                IrType::Integer(IntegerType::UINT32),
            )
        };
        // Байт продолжения: шесть младших битов, сдвинутые на своё место.
        let continuation = |state: &mut FunctionState, offset: i128, shift: i128| {
            let byte = byte_at(state, offset);
            let mask = constant(state, 0x3F, &IrType::Integer(IntegerType::UINT32));
            let bits = binary(state, BinaryOperator::BitwiseAnd, byte, mask);
            let shift = constant(state, shift, &IrType::Integer(IntegerType::UINT32));
            binary(state, BinaryOperator::ShiftLeft, bits, shift)
        };
        // Первый байт: `lead_mask` оставляет биты кода, сдвиг ставит их на место.
        let lead = |state: &mut FunctionState, first: ValueId, lead_mask: i128, shift: i128| {
            let mask = constant(state, lead_mask, &IrType::Integer(IntegerType::UINT32));
            let bits = binary(state, BinaryOperator::BitwiseAnd, first, mask);
            let shift = constant(state, shift, &IrType::Integer(IntegerType::UINT32));
            binary(state, BinaryOperator::ShiftLeft, bits, shift)
        };
        let below = |state: &mut FunctionState, value: ValueId, limit: i128| {
            let limit = constant(state, limit, &IrType::Integer(IntegerType::UINT32));
            state.builder.append(
                Operation::Compare {
                    comparison: Comparison::Less,
                    left: value,
                    right: limit,
                },
                IrType::Boolean,
            )
        };

        let decoded = state.builder.create_block();
        let code = state
            .builder
            .add_block_parameter(decoded, code_type.clone());
        let byte_count = state
            .builder
            .add_block_parameter(decoded, index_type.clone());
        let one_byte = state.builder.create_block();
        let several = state.builder.create_block();
        let two_bytes = state.builder.create_block();
        let more = state.builder.create_block();
        let three_bytes = state.builder.create_block();
        let four_bytes = state.builder.create_block();

        // Своя точка слияния у каждой развилки: «несколько байтов» и «больше двух».
        let several_done = state.builder.create_block();
        let several_code = state
            .builder
            .add_block_parameter(several_done, code_type.clone());
        let several_count = state
            .builder
            .add_block_parameter(several_done, index_type.clone());
        let more_done = state.builder.create_block();
        let more_code = state
            .builder
            .add_block_parameter(more_done, code_type.clone());
        let more_count = state
            .builder
            .add_block_parameter(more_done, index_type.clone());

        let first = byte_at(state, 0);
        let is_ascii = below(state, first, 0x80);
        state.builder.branch(is_ascii, one_byte, several, decoded);

        state.builder.switch_to(one_byte);
        let count = constant(state, 1, &index_type);
        state.builder.jump(decoded, vec![first, count]);

        state.builder.switch_to(several);
        let second = continuation(state, 1, 0);
        let is_two = below(state, first, 0xE0);
        state.builder.branch(is_two, two_bytes, more, several_done);

        state.builder.switch_to(two_bytes);
        let high = lead(state, first, 0x1F, 6);
        let value = binary(state, BinaryOperator::BitwiseOr, high, second);
        let count = constant(state, 2, &index_type);
        state.builder.jump(several_done, vec![value, count]);

        state.builder.switch_to(more);
        let is_three = below(state, first, 0xF0);
        state
            .builder
            .branch(is_three, three_bytes, four_bytes, more_done);

        state.builder.switch_to(three_bytes);
        let high = lead(state, first, 0x0F, 12);
        let shift = constant(state, 6, &code_type);
        let middle = binary(state, BinaryOperator::ShiftLeft, second, shift);
        let third = continuation(state, 2, 0);
        let value = binary(state, BinaryOperator::BitwiseOr, high, middle);
        let value = binary(state, BinaryOperator::BitwiseOr, value, third);
        let count = constant(state, 3, &index_type);
        state.builder.jump(more_done, vec![value, count]);

        state.builder.switch_to(four_bytes);
        let high = lead(state, first, 0x07, 18);
        let shift = constant(state, 12, &code_type);
        let second_part = binary(state, BinaryOperator::ShiftLeft, second, shift);
        let third = continuation(state, 2, 6);
        let fourth = continuation(state, 3, 0);
        let value = binary(state, BinaryOperator::BitwiseOr, high, second_part);
        let value = binary(state, BinaryOperator::BitwiseOr, value, third);
        let value = binary(state, BinaryOperator::BitwiseOr, value, fourth);
        let count = constant(state, 4, &index_type);
        state.builder.jump(more_done, vec![value, count]);

        state.builder.switch_to(more_done);
        state
            .builder
            .jump(several_done, vec![more_code, more_count]);
        state.builder.switch_to(several_done);
        state
            .builder
            .jump(decoded, vec![several_code, several_count]);

        state.builder.switch_to(decoded);
        state.builder.append(
            Operation::Store {
                pointer: width,
                value: byte_count,
            },
            IrType::Unit,
        );
        code
    }

    /// Тип выражения из проверки типов, с подставленными параметрами копии.
    pub(crate) fn expression_type(
        &self,
        state: &FunctionState,
        expression: &Expression,
    ) -> type_checking::Type {
        let location = name_resolution::Location {
            file: state.file,
            span: expression.span,
        };
        let value_type = self
            .typed
            .expression_types
            .get(&location)
            .cloned()
            .unwrap_or(type_checking::Type::Error);
        substitute(&value_type, &state.substitution)
    }
}

/// Закрывает регион блока: свой — освобождает, кусок другого — возвращает тому.
fn close_region(state: &mut FunctionState, region: OpenRegion) {
    match region {
        OpenRegion::Own(region) => {
            state
                .builder
                .append(Operation::RegionRelease { region }, IrType::Unit);
        }
        OpenRegion::Inside { parent, mark } => {
            state.builder.append(
                Operation::RegionRewind {
                    region: parent,
                    mark,
                },
                IrType::Unit,
            );
        }
    }
}
