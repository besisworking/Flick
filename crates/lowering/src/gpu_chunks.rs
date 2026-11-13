//! `Gpu.Run` на процессоре — на всех его ядрах.
//!
//! Сетка потоков (у ядра с обменом — сетка групп) делится на куски по номеру: функция
//! `<ядро>.chunk(first, last, countX, countY, countZ, аргументы…)` выполняет потоки (группы)
//! с номерами `first ≤ i < last` по порядку. Большая сетка — `CHUNKS` кусков одной
//! командой `parallel` (задачи идут на разных ядрах процессора); маленькая — один кусок
//! прямо здесь. Ядро не мешает другим потокам по построению (своя точка, неделимые
//! счётчики), поэтому порядок кусков ответа не меняет; интерпретатор выполняет их по
//! очереди, как раньше.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, FunctionBuilder,
    FunctionId, IntegerType, IrType, Operation, ParallelCall, StructId, Terminator, ValueId,
};
use name_resolution::SymbolId;
use source_files::Span;
use type_checking::{Primitive, Type};

use crate::lowerer::{
    FunctionState, Lowerer, LoweringResult, Substitution, passed_type, unsupported,
};

const UINT32: IrType = IrType::Integer(IntegerType {
    bits: 32,
    is_signed: false,
});
const INDEX: IrType = IrType::Integer(IntegerType::INDEX);

/// На сколько задач делится большая сетка: с запасом на число ядер процессора (лишние
/// задачи берут свободные ядра).
const CHUNKS: usize = 16;
/// Сетка меньше этого числа потоков (групп) идёт одним куском: задачи стоят дороже.
const SMALLEST_PARALLEL_GRID: i128 = 4096;

impl Lowerer<'_> {
    /// Ядро на процессоре: `total` потоков (групп) кусками.
    pub(crate) fn run_kernel_on_processor(
        &mut self,
        state: &mut FunctionState,
        kernel: SymbolId,
        grouped: bool,
        counts: &[ValueId],
        kernel_arguments: &[ValueId],
        span: Span,
    ) -> LoweringResult<()> {
        let chunk = self.kernel_chunk_function(kernel, grouped, span)?;
        let group_size = self.typed.kernels.get(&kernel).cloned().unwrap_or_default();
        // Сколько всего потоков (групп): произведение по трём осям, в `index`.
        let mut total = self.constant(state, Constant::Integer(1), INDEX);
        for (axis, &axis_count) in counts.iter().enumerate().take(3) {
            let mut count = self.widen(state, axis_count);
            if grouped {
                let size = i128::from(group_size.get(axis).copied().unwrap_or(1));
                count = self.groups_along(state, count, size);
            }
            total = self.index_binary(state, BinaryOperator::Multiply, total, count);
        }
        let call_arguments = |first: ValueId, last: ValueId| {
            let mut arguments = vec![first, last, counts[0], counts[1], counts[2]];
            arguments.extend_from_slice(kernel_arguments);
            arguments
        };
        let zero = self.constant(state, Constant::Integer(0), INDEX);
        let threshold = self.constant(state, Constant::Integer(SMALLEST_PARALLEL_GRID), INDEX);
        let small = self.append(
            state,
            Operation::Compare {
                comparison: Comparison::Less,
                left: total,
                right: threshold,
            },
            IrType::Boolean,
        );
        let alone = state.builder.create_block();
        let split = state.builder.create_block();
        let after = state.builder.create_block();
        state.builder.branch(small, alone, split, after);
        state.builder.switch_to(alone);
        self.append(
            state,
            Operation::Call {
                function: chunk,
                arguments: call_arguments(zero, total),
            },
            IrType::Unit,
        );
        state.builder.jump(after, Vec::new());
        state.builder.switch_to(split);
        let pieces = self.constant(state, Constant::Integer(CHUNKS as i128), INDEX);
        let mut bounds = Vec::new();
        for piece in 0..=CHUNKS {
            let number = self.constant(state, Constant::Integer(piece as i128), INDEX);
            let scaled = self.index_binary(state, BinaryOperator::Multiply, total, number);
            bounds.push(self.index_binary(state, BinaryOperator::Divide, scaled, pieces));
        }
        let calls = (0..CHUNKS)
            .map(|piece| ParallelCall {
                function: chunk,
                arguments: call_arguments(bounds[piece], bounds[piece + 1]),
            })
            .collect();
        self.append(state, Operation::Parallel { calls }, IrType::Unit);
        state.builder.jump(after, Vec::new());
        state.builder.switch_to(after);
        Ok(())
    }

    /// `<ядро>.chunk(first, last, countX, countY, countZ, аргументы…)`.
    fn kernel_chunk_function(
        &mut self,
        kernel: SymbolId,
        grouped: bool,
        span: Span,
    ) -> LoweringResult<FunctionId> {
        if let Some(&id) = self.chunk_functions.get(&kernel) {
            return Ok(id);
        }
        let Some(&(file, _)) = self.functions.get(&kernel) else {
            return unsupported(span, "`Gpu.Run` of an unknown kernel");
        };
        let Some(signature) = self.typed.functions.get(&kernel).cloned() else {
            return unsupported(span, "`Gpu.Run` of an unknown kernel");
        };
        let group_size = self.typed.kernels.get(&kernel).cloned().unwrap_or_default();
        let sizes: Vec<u32> = (0..3)
            .map(|axis| group_size.get(axis).copied().unwrap_or(1))
            .collect();
        // Вызываемое: функция группы (ядро с обменом) или само ядро.
        let callee = if grouped {
            self.group_function(kernel, span)?
        } else {
            self.request_function(kernel, &Substitution::new())
        };
        let thread_layout = self.thread_layout(span)?;
        let name = format!("{}.chunk", self.program.symbol(kernel).name);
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
        self.chunk_functions.insert(kernel, id);

        let mut parameter_types = vec![INDEX, INDEX, UINT32, UINT32, UINT32];
        for parameter in signature.parameters.iter().skip(1) {
            let lowered = self.lower_type(&parameter.field_type, span)?;
            parameter_types.push(passed_type(parameter.passing, lowered));
        }
        let builder = FunctionBuilder::new(name, parameter_types, IrType::Unit);
        let parameters = builder.parameters().to_vec();
        let mut state = FunctionState::new(builder, file, Type::Primitive(Primitive::Void));
        let state = &mut state;
        let (first, last) = (parameters[0], parameters[1]);
        let counts = [parameters[2], parameters[3], parameters[4]];
        let kernel_arguments = parameters[5..].to_vec();
        // Размеры групп и число групп по осям.
        let mut size_values = Vec::new();
        let mut group_counts = Vec::new();
        for axis in 0..3 {
            let size = self.constant(state, Constant::Integer(i128::from(sizes[axis])), UINT32);
            size_values.push(size);
            let one = self.constant(state, Constant::Integer(1), UINT32);
            let rounded = self.u32_binary(state, BinaryOperator::Add, counts[axis], size);
            let rounded = self.u32_binary(state, BinaryOperator::Subtract, rounded, one);
            group_counts.push(self.u32_binary(state, BinaryOperator::Divide, rounded, size));
        }
        // Оси номера: у потоков — число потоков, у групп — число групп.
        let axes = if grouped {
            group_counts.clone()
        } else {
            counts.to_vec()
        };
        let width = self.widen(state, axes[0]);
        let height = self.widen(state, axes[1]);
        self.position_loop(
            state,
            first,
            last,
            [width, height],
            |lowerer, state, number, place| {
                let position: Vec<ValueId> = place
                    .into_iter()
                    .map(|value| lowerer.narrow(state, value))
                    .collect();
                let mut call_arguments = Vec::new();
                if grouped {
                    call_arguments.extend_from_slice(&position);
                    call_arguments.extend_from_slice(&counts);
                } else {
                    let index = lowerer.narrow(state, number);
                    let mut group = Vec::new();
                    let mut local = Vec::new();
                    for axis in 0..3 {
                        group.push(lowerer.u32_binary(
                            state,
                            BinaryOperator::Divide,
                            position[axis],
                            size_values[axis],
                        ));
                        local.push(lowerer.u32_binary(
                            state,
                            BinaryOperator::Remainder,
                            position[axis],
                            size_values[axis],
                        ));
                    }
                    let local_index = lowerer.linear_u32(state, &local, &size_values);
                    let group_index = lowerer.linear_u32(state, &group, &group_counts);
                    let thread = lowerer.append(
                        state,
                        Operation::MakeStruct {
                            layout: thread_layout,
                            fields: vec![
                                index,
                                position[0],
                                position[1],
                                position[2],
                                local_index,
                                group_index,
                            ],
                        },
                        IrType::Struct(thread_layout),
                    );
                    call_arguments.push(thread);
                }
                call_arguments.extend_from_slice(&kernel_arguments);
                lowerer.append(
                    state,
                    Operation::Call {
                        function: callee,
                        arguments: call_arguments,
                    },
                    IrType::Unit,
                );
                Ok(())
            },
        )?;
        state.builder.terminate(Terminator::Return(None));
        let builder = std::mem::replace(
            &mut state.builder,
            FunctionBuilder::new(String::new(), Vec::new(), IrType::Unit),
        );
        self.module.functions[id.0] = builder.finish();
        Ok(id)
    }

    /// Раскладка `GpuThread`.
    pub(crate) fn thread_layout(&mut self, span: Span) -> LoweringResult<StructId> {
        let Some(thread_symbol) = self.gpu_thread_symbol else {
            return unsupported(span, "`Gpu.Run` without `GpuThread`");
        };
        let thread_type = self.lower_type(
            &Type::Named {
                symbol: thread_symbol,
                arguments: Vec::new(),
            },
            span,
        )?;
        let IrType::Struct(layout) = thread_type else {
            return unsupported(span, "`GpuThread` that is not a struct");
        };
        Ok(layout)
    }

    /// Групп вдоль оси: ⌈потоков / размер⌉ (в `index`).
    fn groups_along(&mut self, state: &mut FunctionState, count: ValueId, size: i128) -> ValueId {
        let size = self.constant(state, Constant::Integer(size), INDEX);
        let one = self.constant(state, Constant::Integer(1), INDEX);
        let rounded = self.index_binary(state, BinaryOperator::Add, count, size);
        let rounded = self.index_binary(state, BinaryOperator::Subtract, rounded, one);
        self.index_binary(state, BinaryOperator::Divide, rounded, size)
    }

    /// `a + b·размерA + c·размерA·размерB` для трёх `uint32`.
    fn linear_u32(
        &mut self,
        state: &mut FunctionState,
        parts: &[ValueId],
        sizes: &[ValueId],
    ) -> ValueId {
        let row = self.u32_binary(state, BinaryOperator::Multiply, parts[1], sizes[0]);
        let plane_size = self.u32_binary(state, BinaryOperator::Multiply, sizes[0], sizes[1]);
        let plane = self.u32_binary(state, BinaryOperator::Multiply, parts[2], plane_size);
        let partial = self.u32_binary(state, BinaryOperator::Add, parts[0], row);
        self.u32_binary(state, BinaryOperator::Add, partial, plane)
    }

    pub(crate) fn index_binary(
        &mut self,
        state: &mut FunctionState,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        self.append(
            state,
            Operation::Binary {
                operator,
                mode: ArithmeticMode::Checked,
                left,
                right,
            },
            INDEX,
        )
    }

    /// `index` → `uint32` (номер потока помещается: потоков меньше 2³²).
    fn narrow(&mut self, state: &mut FunctionState, value: ValueId) -> ValueId {
        self.append(
            state,
            Operation::Convert {
                value,
                mode: ConversionMode::Exact,
            },
            UINT32,
        )
    }

    /// Цикл по номерам `first..last` сетки шириной `sizes[0]` и высотой `sizes[1]`: тело
    /// получает номер и место (x, y, z). Место считается делением один раз, до цикла, а
    /// дальше идёт как счётчик с переносом: `x + 1`, на конце строки — 0 и `y + 1`, на
    /// конце слоя — 0 и `z + 1`. Без двух делений на каждый поток (деление 64-битных —
    /// десятки тактов).
    fn position_loop<Body>(
        &mut self,
        state: &mut FunctionState,
        first: ValueId,
        last: ValueId,
        sizes: [ValueId; 2],
        mut body: Body,
    ) -> LoweringResult<()>
    where
        Body: FnMut(&mut Self, &mut FunctionState, ValueId, [ValueId; 3]) -> LoweringResult<()>,
    {
        let [width, height] = sizes;
        let header = state.builder.create_block();
        let counter = state.builder.add_block_parameter(header, INDEX);
        let place: [ValueId; 3] =
            std::array::from_fn(|_| state.builder.add_block_parameter(header, INDEX));
        let check = state.builder.create_block();
        let inside = state.builder.create_block();
        let step = state.builder.create_block();
        let next = state.builder.add_block_parameter(step, INDEX);
        let next_place: [ValueId; 3] =
            std::array::from_fn(|_| state.builder.add_block_parameter(step, INDEX));
        let exit = state.builder.create_block();
        // Первое место. Если потоков нет, цикла нет и делить на ноль не придётся.
        let start = state.builder.create_block();
        let after = state.builder.create_block();
        let more = self.compare(state, Comparison::Less, first, last);
        state.builder.branch(more, start, after, after);
        state.builder.switch_to(start);
        let x = self.index_binary(state, BinaryOperator::Remainder, first, width);
        let rest = self.index_binary(state, BinaryOperator::Divide, first, width);
        let y = self.index_binary(state, BinaryOperator::Remainder, rest, height);
        let z = self.index_binary(state, BinaryOperator::Divide, rest, height);
        state.builder.jump(header, vec![first, x, y, z]);
        state.builder.switch_to(header);
        state.builder.enter_loop(check, exit, step);
        state.builder.switch_to(check);
        let more = self.compare(state, Comparison::Less, counter, last);
        state.builder.branch(more, inside, exit, inside);
        state.builder.switch_to(inside);
        body(self, state, counter, place)?;
        let one = self.constant(state, Constant::Integer(1), INDEX);
        let zero = self.constant(state, Constant::Integer(0), INDEX);
        let following = self.index_binary(state, BinaryOperator::Add, counter, one);
        // Перенос без ветвлений: выбором.
        let x_next = self.index_binary(state, BinaryOperator::Add, place[0], one);
        let row_ends = self.compare(state, Comparison::Equal, x_next, width);
        let x_next = self.select_index(state, row_ends, zero, x_next);
        let y_step = self.select_index(state, row_ends, one, zero);
        let y_next = self.index_binary(state, BinaryOperator::Add, place[1], y_step);
        let layer_ends = self.compare(state, Comparison::Equal, y_next, height);
        let y_next = self.select_index(state, layer_ends, zero, y_next);
        let z_step = self.select_index(state, layer_ends, one, zero);
        let z_next = self.index_binary(state, BinaryOperator::Add, place[2], z_step);
        state
            .builder
            .jump(step, vec![following, x_next, y_next, z_next]);
        state.builder.switch_to(step);
        state.builder.jump(
            header,
            vec![next, next_place[0], next_place[1], next_place[2]],
        );
        state.builder.switch_to(exit);
        state.builder.jump(after, Vec::new());
        state.builder.switch_to(after);
        Ok(())
    }

    fn select_index(
        &mut self,
        state: &mut FunctionState,
        condition: ValueId,
        if_true: ValueId,
        if_false: ValueId,
    ) -> ValueId {
        self.append(
            state,
            Operation::Select {
                condition,
                if_true,
                if_false,
            },
            INDEX,
        )
    }
}
