//! Ядро, которое делит значения с группой (`thread.ShareWithGroup`), по плану проверки
//! типов (`type_checking::GroupPlan`): остов — общий ход группы (обмены, `if` и циклы с
//! общим условием, общие `let`), отрезки между ними — функции потока.
//!
//! **Видеокарта.** Само ядро — функция потока. Отрезок — вызов функции `Ядро.partN`, которая
//! отвечает `false`, если поток закончил (`return`). Генератор SPIR-V зовёт отрезки только у
//! живых потоков (закончившийся или с ловушкой поток дальше только ждёт группу у барьеров).
//! Обмен — `GroupShare` (запись своей ячейки и барьер) и `GroupTile` (общая память).
//!
//! **Процессор.** Функция группы `Ядро.group` выполняет остов один раз на группу; отрезок —
//! цикл по её потокам; значения потоков между отрезками лежат в массиве контекстов, общая
//! память — массивы в регионе группы.

use intermediate_representation::{
    BinaryOperator, Comparison, Constant, ConversionMode, FunctionBuilder, FunctionId, IntegerType,
    IrType, Operation, StructId, StructLayout, Terminator, UnaryOperator, ValueId,
};
use name_resolution::{Location, SymbolId};
use source_files::Span;
use syntax_tree::{Block, ExpressionKind, PassingMode, Statement, StatementKind};
use type_checking::{GroupPlan, Primitive, Type};

use crate::lowerer::{FunctionState, Local, Lowerer, LoweringResult, passed_type, unsupported};

const UINT32: IrType = IrType::Integer(IntegerType {
    bits: 32,
    is_signed: false,
});

/// Функция, которая строит остов ядра с обменом.
pub(crate) struct GroupState {
    pub(crate) kernel: SymbolId,
    /// `thread` ядра и его параметры после него (имя и как передан).
    pub(crate) thread_symbol: SymbolId,
    pub(crate) parameter_symbols: Vec<(SymbolId, Option<PassingMode>)>,
    /// Значения параметров ядра после `thread` в этой функции (их получают отрезки).
    pub(crate) parameters: Vec<ValueId>,
    /// Общие для группы имена, видимые сейчас: отрезки получают их параметрами.
    pub(crate) uniforms: Vec<SymbolId>,
    pub(crate) mode: GroupMode,
}

pub(crate) enum GroupMode {
    /// Функция потока на видеокарте: его `GpuThread` и указатель на его контекст.
    Gpu { thread: ValueId, context: ValueId },
    /// Функция группы на процессоре.
    Cpu(CpuGroup),
}

pub(crate) struct CpuGroup {
    /// Контексты потоков группы, «жив ли поток» и общая память каждого обмена.
    contexts: ValueId,
    active: ValueId,
    tiles: Vec<ValueId>,
    /// Номер группы, число потоков и число групп по каждому измерению.
    group: [ValueId; 3],
    counts: [ValueId; 3],
    groups: [ValueId; 3],
    sizes: [u32; 3],
}

/// Контекст потока: имена потока, которые живут между отрезками, и значения обменов.
pub(crate) struct GroupContext {
    layout: StructId,
    locals: Vec<SymbolId>,
    pub(crate) share_types: Vec<IrType>,
}

impl Lowerer<'_> {
    /// Раскладка контекста потока ядра (строится один раз).
    fn group_context(&mut self, kernel: SymbolId, span: Span) -> LoweringResult<()> {
        if self.group_contexts.contains_key(&kernel) {
            return Ok(());
        }
        let typed = self.typed;
        let Some(plan) = typed.group_plans.get(&kernel) else {
            return unsupported(span, "a kernel without a group plan");
        };
        let mut fields = Vec::new();
        for symbol in &plan.thread_locals {
            let local_type = typed
                .local_types
                .get(symbol)
                .cloned()
                .unwrap_or(Type::Error);
            let ir_type = self.lower_type(&local_type, span)?;
            fields.push((self.program.symbol(*symbol).name.clone(), ir_type));
        }
        let mut share_types = Vec::new();
        for (number, location) in plan.share_values.iter().enumerate() {
            let value_type = typed
                .expression_types
                .get(location)
                .cloned()
                .unwrap_or(Type::Error);
            let ir_type = self.lower_type(&value_type, span)?;
            fields.push((format!("share{number}"), ir_type.clone()));
            share_types.push(ir_type);
        }
        let layout = StructId(self.module.structs.len());
        self.module.structs.push(StructLayout {
            name: format!("{}.Context", self.program.symbol(kernel).name),
            fields,
        });
        self.group_contexts.insert(
            kernel,
            GroupContext {
                layout,
                locals: plan.thread_locals.clone(),
                share_types,
            },
        );
        Ok(())
    }

    /// Начало функции ядра с обменом (на видеокарте): контекст потока в своём месте.
    /// `bound` — параметры ядра (имя, как передан, значение), первый — `thread`.
    pub(crate) fn begin_gpu_group(
        &mut self,
        state: &mut FunctionState,
        kernel: SymbolId,
        bound: &[(SymbolId, Option<PassingMode>, ValueId)],
        span: Span,
    ) -> LoweringResult<()> {
        let Some(&(thread_symbol, _, thread)) = bound.first() else {
            return unsupported(span, "a kernel without `thread`");
        };
        let parameter_symbols = bound[1..]
            .iter()
            .map(|(symbol, passing, _)| (*symbol, *passing))
            .collect();
        let parameters = bound[1..].iter().map(|(_, _, value)| *value).collect();
        self.group_context(kernel, span)?;
        let layout = self.group_contexts[&kernel].layout;
        let context = self.append(
            state,
            Operation::StackSlot {
                slot_type: IrType::Struct(layout),
            },
            IrType::pointer_to(IrType::Struct(layout)),
        );
        state.group = Some(GroupState {
            kernel,
            thread_symbol,
            parameter_symbols,
            parameters,
            uniforms: Vec::new(),
            mode: GroupMode::Gpu { thread, context },
        });
        Ok(())
    }

    /// Блок остова: отрезки между обменами и командами остова.
    pub(crate) fn lower_skeleton_block(
        &mut self,
        state: &mut FunctionState,
        block: &Block,
        plan: &GroupPlan,
    ) -> LoweringResult<()> {
        let file = state.file;
        let scope = state.group.as_ref().map_or(0, |group| group.uniforms.len());
        let block_location = Location {
            file,
            span: block.span,
        };
        if let Some(variable) = plan.loop_variable_of(&block_location)
            && let Some(group) = &mut state.group
        {
            group.uniforms.push(variable);
        }
        let mut run: Vec<&Statement> = Vec::new();
        for statement in &block.statements {
            let location = Location {
                file,
                span: statement.span,
            };
            if let Some(number) = plan.share_number(&location) {
                self.flush_segment(state, &run, Some((number, statement)))?;
                run.clear();
                self.lower_group_share(state, number, statement, plan)?;
                continue;
            }
            let uniform_let = match &statement.kind {
                StatementKind::VariableDeclaration(variable) => self
                    .symbol_at(file, variable.name.span)
                    .filter(|symbol| plan.uniform_lets.contains(symbol)),
                _ => None,
            };
            if uniform_let.is_some() || plan.skeleton_statements.contains(&location) {
                self.flush_segment(state, &run, None)?;
                run.clear();
                self.lower_statement(state, statement)?;
                if let (Some(symbol), Some(group)) = (uniform_let, &mut state.group) {
                    group.uniforms.push(symbol);
                }
                continue;
            }
            run.push(statement);
        }
        self.flush_segment(state, &run, None)?;
        if let Some(group) = &mut state.group {
            group.uniforms.truncate(scope);
        }
        Ok(())
    }

    /// Отрезок `run` (и значение обмена `share`, который идёт за ним): вызов его функции.
    fn flush_segment(
        &mut self,
        state: &mut FunctionState,
        run: &[&Statement],
        share: Option<(usize, &Statement)>,
    ) -> LoweringResult<()> {
        let Some(first_span) = run
            .first()
            .map(|statement| statement.span)
            .or(share.map(|(_, statement)| statement.span))
        else {
            return Ok(());
        };
        let Some(group) = &state.group else {
            return unsupported(first_span, "a group segment outside a kernel");
        };
        let kernel = group.kernel;
        let key = (
            kernel,
            Location {
                file: state.file,
                span: first_span,
            },
        );
        let mut uniform_values = Vec::new();
        for symbol in &group.uniforms {
            match state.locals.get(symbol) {
                Some(Local::Value(value)) => uniform_values.push(*value),
                _ => return unsupported(first_span, "a group-wide name without a value"),
            }
        }
        let segment = match self.group_segments.get(&key) {
            Some(&segment) => segment,
            None => self.create_segment(state, key, run, share, &uniform_values)?,
        };
        let Some(group) = &state.group else {
            return Ok(());
        };
        let parameters = group.parameters.clone();
        match &group.mode {
            GroupMode::Gpu { thread, context } => {
                let mut arguments = vec![*thread, *context];
                arguments.extend(parameters);
                arguments.extend(uniform_values);
                self.append(
                    state,
                    Operation::Call {
                        function: segment,
                        arguments,
                    },
                    IrType::Boolean,
                );
            }
            GroupMode::Cpu(cpu) => {
                let (contexts, active) = (cpu.contexts, cpu.active);
                let count = cpu.sizes.iter().product::<u32>();
                let count = self.constant(state, Constant::Integer(i128::from(count)), UINT32);
                self.group_loop(state, count, &mut |lowerer, state, thread_number| {
                    let index = lowerer.widen(state, thread_number);
                    let alive = lowerer.element(state, active, index, IrType::Boolean);
                    let is_alive =
                        lowerer.append(state, Operation::Load { pointer: alive }, IrType::Boolean);
                    lowerer.when(state, is_alive, &mut |lowerer, state| {
                        let thread = lowerer.cpu_thread(state, thread_number)?;
                        let context_type = lowerer.context_type(state)?;
                        let context = lowerer.element(state, contexts, index, context_type);
                        let mut arguments = vec![thread, context];
                        arguments.extend(parameters.iter().copied());
                        arguments.extend(uniform_values.iter().copied());
                        let goes_on = lowerer.append(
                            state,
                            Operation::Call {
                                function: segment,
                                arguments,
                            },
                            IrType::Boolean,
                        );
                        let finished = lowerer.append(
                            state,
                            Operation::Unary {
                                operator: UnaryOperator::LogicalNot,
                                operand: goes_on,
                            },
                            IrType::Boolean,
                        );
                        lowerer.when(state, finished, &mut |lowerer, state| {
                            let no =
                                lowerer.constant(state, Constant::Boolean(false), IrType::Boolean);
                            lowerer.append(
                                state,
                                Operation::Store {
                                    pointer: alive,
                                    value: no,
                                },
                                IrType::Unit,
                            );
                            Ok(())
                        })
                    })
                })?;
            }
        }
        Ok(())
    }

    /// Функция отрезка: `(thread, контекст, параметры ядра..., общие имена...) -> boolean`.
    fn create_segment(
        &mut self,
        state: &FunctionState,
        key: (SymbolId, Location),
        run: &[&Statement],
        share: Option<(usize, &Statement)>,
        uniform_values: &[ValueId],
    ) -> LoweringResult<FunctionId> {
        let Some(group) = &state.group else {
            return unsupported(key.1.span, "a group segment outside a kernel");
        };
        let kernel = group.kernel;
        let span = key.1.span;
        let thread_type = self.gpu_thread_type(span)?;
        let context = &self.group_contexts[&kernel];
        let context_layout = context.layout;
        let context_locals = context.locals.clone();
        let mut parameter_types = vec![
            thread_type,
            IrType::pointer_to(IrType::Struct(context_layout)),
        ];
        for value in &group.parameters {
            parameter_types.push(state.builder.value_type(*value).clone());
        }
        for value in uniform_values {
            parameter_types.push(state.builder.value_type(*value).clone());
        }
        let number = self.group_segment_lists.get(&kernel).map_or(0, Vec::len);
        let name = format!("{}.part{number}", self.program.symbol(kernel).name);
        let id = FunctionId(self.module.functions.len());
        self.module
            .functions
            .push(intermediate_representation::Function {
                name: name.clone(),
                parameters: Vec::new(),
                return_type: IrType::Boolean,
                blocks: Vec::new(),
                value_types: Vec::new(),
                constructs: Vec::new(),
            });
        self.group_segments.insert(key, id);
        self.group_segment_lists.entry(kernel).or_default().push(id);

        let builder = FunctionBuilder::new(name, parameter_types, IrType::Boolean);
        let parameters = builder.parameters().to_vec();
        let mut segment =
            FunctionState::new(builder, state.file, Type::Primitive(Primitive::Boolean));
        segment.in_segment = true;
        segment
            .locals
            .insert(group.thread_symbol, Local::Value(parameters[0]));
        let context_pointer = parameters[1];
        for (field, symbol) in context_locals.iter().enumerate() {
            let field_type = self.module.structs[context_layout.0].fields[field]
                .1
                .clone();
            let pointer = self.append(
                &mut segment,
                Operation::FieldAddress {
                    pointer: context_pointer,
                    field,
                },
                IrType::pointer_to(field_type),
            );
            segment.locals.insert(*symbol, Local::Pointer(pointer));
            segment.context_locals.insert(*symbol);
        }
        let mut next = 2;
        for (symbol, passing) in &group.parameter_symbols {
            let local = self.bind_parameter(&mut segment, parameters[next], *passing);
            segment.locals.insert(*symbol, local);
            next += 1;
        }
        for symbol in &group.uniforms {
            segment
                .locals
                .insert(*symbol, Local::Value(parameters[next]));
            next += 1;
        }
        for statement in run {
            if segment.builder.is_current_terminated() {
                break;
            }
            self.lower_statement(&mut segment, statement)?;
        }
        if !segment.builder.is_current_terminated() {
            if let Some((number, statement)) = share
                && let StatementKind::VariableDeclaration(variable) = &statement.kind
                && let ExpressionKind::Call { arguments, .. } = &variable.initializer.kind
                && let Some(argument) = arguments.first()
            {
                let value = self.lower_expression(&mut segment, &argument.value)?;
                let field = context_locals.len() + number;
                let field_type = self.module.structs[context_layout.0].fields[field]
                    .1
                    .clone();
                let pointer = self.append(
                    &mut segment,
                    Operation::FieldAddress {
                        pointer: context_pointer,
                        field,
                    },
                    IrType::pointer_to(field_type),
                );
                self.append(
                    &mut segment,
                    Operation::Store { pointer, value },
                    IrType::Unit,
                );
            }
            let yes = self.constant(&mut segment, Constant::Boolean(true), IrType::Boolean);
            segment.builder.terminate(Terminator::Return(Some(yes)));
        }
        self.module.functions[id.0] = segment.builder.finish();
        Ok(id)
    }

    /// Обмен номер `number`: значение потока — в общую память, все ждут, имя получает
    /// общую память.
    fn lower_group_share(
        &mut self,
        state: &mut FunctionState,
        number: usize,
        statement: &Statement,
        plan: &GroupPlan,
    ) -> LoweringResult<()> {
        let StatementKind::VariableDeclaration(variable) = &statement.kind else {
            return unsupported(statement.span, "a share that is not `let`");
        };
        let Some(symbol) = self.symbol_at(state.file, variable.name.span) else {
            return unsupported(statement.span, "a share without a name");
        };
        let Some(group) = &state.group else {
            return unsupported(statement.span, "a share outside a kernel");
        };
        let kernel = group.kernel;
        let context = &self.group_contexts[&kernel];
        let field = context.locals.len() + number;
        let value_type = context.share_types[number].clone();
        let tile_type = IrType::Array(Box::new(value_type.clone()));
        let location = Location {
            file: state.file,
            span: statement.span,
        };
        let repeated = plan.repeated_shares.contains(&location);
        let tile = match &group.mode {
            GroupMode::Gpu { context, .. } => {
                let context = *context;
                let pointer = self.append(
                    state,
                    Operation::FieldAddress {
                        pointer: context,
                        field,
                    },
                    IrType::pointer_to(value_type.clone()),
                );
                let value = self.append(state, Operation::Load { pointer }, value_type.clone());
                self.append(
                    state,
                    Operation::GroupShare {
                        tile: number as u32,
                        value,
                        repeated,
                    },
                    IrType::Unit,
                );
                self.append(
                    state,
                    Operation::GroupTile {
                        tile: number as u32,
                    },
                    tile_type,
                )
            }
            GroupMode::Cpu(cpu) => {
                let (contexts, active, tile) = (cpu.contexts, cpu.active, cpu.tiles[number]);
                let count = cpu.sizes.iter().product::<u32>();
                let count = self.constant(state, Constant::Integer(i128::from(count)), UINT32);
                self.group_loop(state, count, &mut |lowerer, state, thread_number| {
                    let index = lowerer.widen(state, thread_number);
                    let slot = lowerer.element(state, tile, index, value_type.clone());
                    // Ячейка потока, который закончил, — ноль (как на видеокарте).
                    let zero = lowerer.zero_value(state, &value_type, statement.span)?;
                    lowerer.append(
                        state,
                        Operation::Store {
                            pointer: slot,
                            value: zero,
                        },
                        IrType::Unit,
                    );
                    let alive = lowerer.element(state, active, index, IrType::Boolean);
                    let is_alive =
                        lowerer.append(state, Operation::Load { pointer: alive }, IrType::Boolean);
                    lowerer.when(state, is_alive, &mut |lowerer, state| {
                        let context_type = lowerer.context_type(state)?;
                        let context = lowerer.element(state, contexts, index, context_type);
                        let pointer = lowerer.append(
                            state,
                            Operation::FieldAddress {
                                pointer: context,
                                field,
                            },
                            IrType::pointer_to(value_type.clone()),
                        );
                        let value =
                            lowerer.append(state, Operation::Load { pointer }, value_type.clone());
                        lowerer.append(
                            state,
                            Operation::Store {
                                pointer: slot,
                                value,
                            },
                            IrType::Unit,
                        );
                        Ok(())
                    })
                })?;
                tile
            }
        };
        state.locals.insert(symbol, Local::Value(tile));
        if let Some(group) = &mut state.group {
            group.uniforms.push(symbol);
        }
        Ok(())
    }

    /// Функция группы ядра с обменом на процессоре (строится один раз):
    /// `(группа x, y, z, потоков x, y, z, параметры ядра после thread...)`.
    pub(crate) fn group_function(
        &mut self,
        kernel: SymbolId,
        span: Span,
    ) -> LoweringResult<FunctionId> {
        if let Some(&id) = self.group_functions.get(&kernel) {
            return Ok(id);
        }
        let Some(&(file, declaration)) = self.functions.get(&kernel) else {
            return unsupported(span, "`Gpu.Run` of an unknown kernel");
        };
        let Some(signature) = self.typed.functions.get(&kernel).cloned() else {
            return unsupported(span, "`Gpu.Run` of an unknown kernel");
        };
        let typed = self.typed;
        let Some(plan) = typed.group_plans.get(&kernel) else {
            return unsupported(span, "a kernel without a group plan");
        };
        let sizes = {
            let group_size = typed.kernels.get(&kernel).cloned().unwrap_or_default();
            let mut sizes = [1u32; 3];
            for (axis, value) in group_size.iter().take(3).enumerate() {
                sizes[axis] = *value;
            }
            sizes
        };
        self.group_context(kernel, span)?;
        let name = format!("{}.group", self.program.symbol(kernel).name);
        let id = FunctionId(self.module.functions.len());
        self.module
            .functions
            .push(intermediate_representation::Function {
                name: name.clone(),
                parameters: Vec::new(),
                return_type: IrType::Unit,
                blocks: Vec::new(),
                value_types: Vec::new(),
                constructs: Vec::new(),
            });
        self.group_functions.insert(kernel, id);

        let mut parameter_types = vec![UINT32; 6];
        for parameter in signature.parameters.iter().skip(1) {
            let lowered = self.lower_type(&parameter.field_type, span)?;
            parameter_types.push(passed_type(parameter.passing, lowered));
        }
        let builder = FunctionBuilder::new(name, parameter_types, IrType::Unit);
        let parameters = builder.parameters().to_vec();
        let mut state = FunctionState::new(builder, file, Type::Primitive(Primitive::Void));
        let group = [parameters[0], parameters[1], parameters[2]];
        let counts = [parameters[3], parameters[4], parameters[5]];
        let mut groups = [parameters[0]; 3];
        for axis in 0..3 {
            let size = self.constant(
                &mut state,
                Constant::Integer(i128::from(sizes[axis])),
                UINT32,
            );
            let one = self.constant(&mut state, Constant::Integer(1), UINT32);
            let rounded = self.add_u32(&mut state, BinaryOperator::Add, counts[axis], size);
            let rounded = self.add_u32(&mut state, BinaryOperator::Subtract, rounded, one);
            groups[axis] = self.add_u32(&mut state, BinaryOperator::Divide, rounded, size);
        }
        // Память группы: контексты, «жив ли поток», общая память каждого обмена.
        let thread_count = sizes.iter().product::<u32>();
        let context_layout = self.group_contexts[&kernel].layout;
        let share_types = self.group_contexts[&kernel].share_types.clone();
        let data_layout = intermediate_representation::DataLayout::new(&self.module);
        let mut capacity: u64 = 64;
        for element in std::iter::once(IrType::Struct(context_layout))
            .chain(std::iter::once(IrType::Boolean))
            .chain(share_types.iter().cloned())
        {
            let layout = data_layout.layout_of(&element);
            capacity += u64::from(thread_count) * layout.size + layout.alignment.max(1) + 16;
        }
        let capacity = self.constant(
            &mut state,
            Constant::Integer(i128::from(capacity)),
            IrType::Integer(IntegerType::INDEX),
        );
        let region = self.append(
            &mut state,
            Operation::RegionCreate {
                capacity,
                for_gpu: false,
            },
            IrType::Region,
        );
        let count = self.constant(
            &mut state,
            Constant::Integer(i128::from(thread_count)),
            IrType::Integer(IntegerType::INDEX),
        );
        let zero_context = self.zero_value(&mut state, &IrType::Struct(context_layout), span)?;
        let contexts = self.group_array(&mut state, region, count, zero_context, span)?;
        let no = self.constant(&mut state, Constant::Boolean(false), IrType::Boolean);
        let active = self.group_array(&mut state, region, count, no, span)?;
        let mut tiles = Vec::new();
        for share_type in &share_types {
            let zero = self.zero_value(&mut state, share_type, span)?;
            tiles.push(self.group_array(&mut state, region, count, zero, span)?);
        }
        state.group = Some(GroupState {
            kernel,
            thread_symbol: kernel,
            parameter_symbols: Vec::new(),
            parameters: parameters[6..].to_vec(),
            uniforms: Vec::new(),
            mode: GroupMode::Cpu(CpuGroup {
                contexts,
                active,
                tiles,
                group,
                counts,
                groups,
                sizes,
            }),
        });
        // Живы потоки внутри сетки.
        let threads = self.constant(
            &mut state,
            Constant::Integer(i128::from(thread_count)),
            UINT32,
        );
        self.group_loop(&mut state, threads, &mut |lowerer, state, thread_number| {
            let inside = lowerer.cpu_inside(state, thread_number)?;
            let index = lowerer.widen(state, thread_number);
            let alive = lowerer.element(state, active, index, IrType::Boolean);
            lowerer.append(
                state,
                Operation::Store {
                    pointer: alive,
                    value: inside,
                },
                IrType::Unit,
            );
            Ok(())
        })?;
        // Имена ядра: `thread` остова — поток 0 группы (остов читает только общее для
        // группы — `thread.groupIndex`), параметры — как у ядра.
        let zero = self.constant(&mut state, Constant::Integer(0), UINT32);
        let first_thread = self.cpu_thread(&mut state, zero)?;
        let mut parameter_symbols = Vec::new();
        for (position, parameter) in declaration.parameters.iter().enumerate() {
            let Some(symbol) = self.symbol_at(file, parameter.name.span) else {
                continue;
            };
            if position == 0 {
                state.locals.insert(symbol, Local::Value(first_thread));
                if let Some(group) = &mut state.group {
                    group.thread_symbol = symbol;
                }
                continue;
            }
            let value = parameters[6 + position - 1];
            let local = self.bind_parameter(&mut state, value, parameter.passing);
            state.locals.insert(symbol, local);
            parameter_symbols.push((symbol, parameter.passing));
        }
        if let Some(group) = &mut state.group {
            group.parameter_symbols = parameter_symbols;
        }
        self.lower_skeleton_block(&mut state, &declaration.body, plan)?;
        self.append(
            &mut state,
            Operation::RegionRelease { region },
            IrType::Unit,
        );
        state.builder.terminate(Terminator::Return(None));
        self.module.functions[id.0] = state.builder.finish();
        Ok(id)
    }

    /// `GpuThread` потока номер `thread_number` группы (на процессоре).
    fn cpu_thread(
        &mut self,
        state: &mut FunctionState,
        thread_number: ValueId,
    ) -> LoweringResult<ValueId> {
        let Some(GroupState {
            mode: GroupMode::Cpu(cpu),
            ..
        }) = &state.group
        else {
            return unsupported(
                Span::new(0, 0),
                "a CPU group thread outside a group function",
            );
        };
        let (group, counts, groups, sizes) = (cpu.group, cpu.counts, cpu.groups, cpu.sizes);
        let position = self.cpu_position(state, thread_number, group, sizes);
        let row = self.add_u32(state, BinaryOperator::Multiply, position[1], counts[0]);
        let plane_size = self.add_u32(state, BinaryOperator::Multiply, counts[0], counts[1]);
        let plane = self.add_u32(state, BinaryOperator::Multiply, position[2], plane_size);
        let partial = self.add_u32(state, BinaryOperator::Add, position[0], row);
        let index = self.add_u32(state, BinaryOperator::Add, partial, plane);
        let group_row = self.add_u32(state, BinaryOperator::Multiply, group[1], groups[0]);
        let group_plane_size = self.add_u32(state, BinaryOperator::Multiply, groups[0], groups[1]);
        let group_plane = self.add_u32(state, BinaryOperator::Multiply, group[2], group_plane_size);
        let group_partial = self.add_u32(state, BinaryOperator::Add, group[0], group_row);
        let group_index = self.add_u32(state, BinaryOperator::Add, group_partial, group_plane);
        let thread_type = self.gpu_thread_type(Span::new(0, 0))?;
        let IrType::Struct(layout) = thread_type else {
            return unsupported(Span::new(0, 0), "`GpuThread` that is not a struct");
        };
        Ok(self.append(
            state,
            Operation::MakeStruct {
                layout,
                fields: vec![
                    index,
                    position[0],
                    position[1],
                    position[2],
                    thread_number,
                    group_index,
                ],
            },
            IrType::Struct(layout),
        ))
    }

    /// Положение потока группы во всей сетке.
    fn cpu_position(
        &mut self,
        state: &mut FunctionState,
        thread_number: ValueId,
        group: [ValueId; 3],
        sizes: [u32; 3],
    ) -> [ValueId; 3] {
        let size_x = self.constant(state, Constant::Integer(i128::from(sizes[0])), UINT32);
        let size_y = self.constant(state, Constant::Integer(i128::from(sizes[1])), UINT32);
        let plane = self.constant(
            state,
            Constant::Integer(i128::from(sizes[0] * sizes[1])),
            UINT32,
        );
        let local_x = self.add_u32(state, BinaryOperator::Remainder, thread_number, size_x);
        let row = self.add_u32(state, BinaryOperator::Divide, thread_number, size_x);
        let local_y = self.add_u32(state, BinaryOperator::Remainder, row, size_y);
        let local_z = self.add_u32(state, BinaryOperator::Divide, thread_number, plane);
        let local = [local_x, local_y, local_z];
        let mut position = [thread_number; 3];
        for axis in 0..3 {
            let size = self.constant(state, Constant::Integer(i128::from(sizes[axis])), UINT32);
            let start = self.add_u32(state, BinaryOperator::Multiply, group[axis], size);
            position[axis] = self.add_u32(state, BinaryOperator::Add, start, local[axis]);
        }
        position
    }

    /// Поток внутри сетки (лишние потоки последней группы только ждут остальных).
    fn cpu_inside(
        &mut self,
        state: &mut FunctionState,
        thread_number: ValueId,
    ) -> LoweringResult<ValueId> {
        let Some(GroupState {
            mode: GroupMode::Cpu(cpu),
            ..
        }) = &state.group
        else {
            return unsupported(
                Span::new(0, 0),
                "a CPU group thread outside a group function",
            );
        };
        let (group, counts, sizes) = (cpu.group, cpu.counts, cpu.sizes);
        let position = self.cpu_position(state, thread_number, group, sizes);
        let mut inside = self.constant(state, Constant::Boolean(true), IrType::Boolean);
        for axis in 0..3 {
            let below = self.append(
                state,
                Operation::Compare {
                    comparison: Comparison::Less,
                    left: position[axis],
                    right: counts[axis],
                },
                IrType::Boolean,
            );
            inside = self.and_then(state, inside, &mut |_, _| Ok(below))?;
        }
        Ok(inside)
    }

    fn context_type(&self, state: &FunctionState) -> LoweringResult<IrType> {
        let Some(group) = &state.group else {
            return unsupported(Span::new(0, 0), "a group context outside a kernel");
        };
        Ok(IrType::Struct(self.group_contexts[&group.kernel].layout))
    }

    fn gpu_thread_type(&mut self, span: Span) -> LoweringResult<IrType> {
        let Some(thread_symbol) = self.gpu_thread_symbol else {
            return unsupported(span, "`GpuThread` is missing");
        };
        self.lower_type(
            &Type::Named {
                symbol: thread_symbol,
                arguments: Vec::new(),
            },
            span,
        )
    }

    /// Раскладка `Result<Array<T>, MemoryError>` для выделения массива в регионе.
    fn allocation_result_layout(
        &mut self,
        element: &IrType,
        span: Span,
    ) -> LoweringResult<intermediate_representation::EnumId> {
        let array = IrType::Array(Box::new(element.clone()));
        if let Some((_, id)) = self
            .group_allocation_layouts
            .iter()
            .find(|(known, _)| *known == array)
        {
            return Ok(*id);
        }
        let Some(memory_error) = self.memory_error_symbol else {
            return unsupported(span, "`MemoryError` is missing");
        };
        let memory_error = self.lower_type(
            &Type::Named {
                symbol: memory_error,
                arguments: Vec::new(),
            },
            span,
        )?;
        let id = intermediate_representation::EnumId(self.module.enums.len());
        self.module
            .enums
            .push(intermediate_representation::EnumLayout {
                name: "Result<group memory>".to_string(),
                variants: vec![
                    intermediate_representation::VariantLayout {
                        name: "Ok".to_string(),
                        payload: vec![array.clone()],
                    },
                    intermediate_representation::VariantLayout {
                        name: "Error".to_string(),
                        payload: vec![memory_error],
                    },
                ],
            });
        self.group_allocation_layouts.push((array, id));
        Ok(id)
    }

    /// Массив из `count` копий `initial` в регионе группы (ёмкость рассчитана заранее).
    fn group_array(
        &mut self,
        state: &mut FunctionState,
        region: ValueId,
        count: ValueId,
        initial: ValueId,
        span: Span,
    ) -> LoweringResult<ValueId> {
        let element = state.builder.value_type(initial).clone();
        let layout = self.allocation_result_layout(&element, span)?;
        let allocated = self.append(
            state,
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result: layout,
            },
            IrType::Enum(layout),
        );
        let ok = self.result_variant(layout, "Ok");
        Ok(self.append(
            state,
            Operation::ExtractVariantField {
                value: allocated,
                variant: ok,
                field: 0,
            },
            IrType::Array(Box::new(element)),
        ))
    }

    /// Нулевое значение типа: числа — 0, `boolean` — `false`, у перечисления — первый
    /// вариант с нулями. Используется и `NewArray<T>(count)` без заполнителя.
    pub(crate) fn zero_value(
        &mut self,
        state: &mut FunctionState,
        value_type: &IrType,
        span: Span,
    ) -> LoweringResult<ValueId> {
        Ok(match value_type {
            IrType::Unit => self.constant(state, Constant::Unit, IrType::Unit),
            IrType::Boolean => self.constant(state, Constant::Boolean(false), IrType::Boolean),
            IrType::Integer(_) => self.constant(state, Constant::Integer(0), value_type.clone()),
            IrType::Float32 | IrType::Float64 => {
                self.constant(state, Constant::Float(0.0), value_type.clone())
            }
            IrType::Vector(lanes) => {
                let zero = self.constant(state, Constant::Float(0.0), IrType::Float32);
                self.append(
                    state,
                    Operation::MakeVector {
                        lanes: vec![zero; *lanes as usize],
                    },
                    value_type.clone(),
                )
            }
            IrType::Struct(id) => {
                let fields = self.module.structs[id.0].fields.clone();
                let mut values = Vec::new();
                for (_, field_type) in &fields {
                    values.push(self.zero_value(state, field_type, span)?);
                }
                self.append(
                    state,
                    Operation::MakeStruct {
                        layout: *id,
                        fields: values,
                    },
                    value_type.clone(),
                )
            }
            IrType::Enum(id) => {
                let payload_types = self.module.enums[id.0]
                    .variants
                    .first()
                    .map(|variant| variant.payload.clone())
                    .unwrap_or_default();
                let mut payload = Vec::new();
                for payload_type in &payload_types {
                    payload.push(self.zero_value(state, payload_type, span)?);
                }
                self.append(
                    state,
                    Operation::MakeVariant {
                        layout: *id,
                        variant: 0,
                        payload,
                    },
                    value_type.clone(),
                )
            }
            _ => return unsupported(span, "this value in group memory"),
        })
    }

    /// Цикл по потокам группы (`0..count`, `uint32`).
    fn group_loop(
        &mut self,
        state: &mut FunctionState,
        count: ValueId,
        body: &mut dyn FnMut(&mut Self, &mut FunctionState, ValueId) -> LoweringResult<()>,
    ) -> LoweringResult<()> {
        self.counted_loop(state, count, Span::new(0, 0), body)
    }

    /// `if (condition) { body }` без значения.
    fn when(
        &mut self,
        state: &mut FunctionState,
        condition: ValueId,
        body: &mut dyn FnMut(&mut Self, &mut FunctionState) -> LoweringResult<()>,
    ) -> LoweringResult<()> {
        let mut chain = self.chain_start(None);
        self.chain_case(state, &mut chain, condition);
        body(self, state)?;
        self.chain_case_end(state, &chain, None);
        self.chain_finish(state, chain, None);
        Ok(())
    }

    pub(crate) fn widen(&mut self, state: &mut FunctionState, value: ValueId) -> ValueId {
        self.append(
            state,
            Operation::Convert {
                value,
                mode: ConversionMode::Exact,
            },
            IrType::Integer(IntegerType::INDEX),
        )
    }

    fn element(
        &mut self,
        state: &mut FunctionState,
        array: ValueId,
        index: ValueId,
        element_type: IrType,
    ) -> ValueId {
        self.append(
            state,
            Operation::ArrayElementAddress { array, index },
            IrType::pointer_to(element_type),
        )
    }

    fn add_u32(
        &mut self,
        state: &mut FunctionState,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        self.u32_binary(state, operator, left, right)
    }
}
