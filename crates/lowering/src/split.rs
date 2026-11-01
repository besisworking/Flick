//! `parallel { Move(split positions, split velocities, gravity) }`: массивы `split` делятся
//! на `PIECES` соседних кусков, задача идёт на каждом куске своей задачей `parallel` (на
//! разных ядрах). Остальные аргументы — всем кускам одни и те же (проверка типов следит,
//! что их никто не меняет). Если в блоке одна такая задача, а массив короче
//! `SMALLEST_SPLIT`, — один вызов без задач: задачи стоят дороже. Массивы `split` одной
//! задачи должны быть одной длины — иначе остановка.

use intermediate_representation::{
    BinaryOperator, Comparison, Constant, FunctionId, IntegerType, IrType, Operation, ParallelCall,
    Terminator, TrapCode, ValueId,
};
use syntax_tree::{Block, ExpressionKind, PassingMode, StatementKind};

use crate::expressions::order_arguments;
use crate::lowerer::{FunctionState, Lowerer, LoweringResult, unsupported};

const INDEX: IrType = IrType::Integer(IntegerType::INDEX);

/// На сколько кусков делится массив: с запасом на число ядер (лишние берут свободные ядра).
const PIECES: usize = 16;
/// Короче — одним вызовом (если задача в блоке одна).
const SMALLEST_SPLIT: i128 = 2048;

/// Задача блока: функция, её аргументы и места аргументов `split` (`exclusive` ли).
struct TaskCall {
    function: FunctionId,
    arguments: Vec<ValueId>,
    splits: Vec<(usize, bool)>,
}

impl Lowerer<'_> {
    pub(crate) fn lower_parallel(
        &mut self,
        state: &mut FunctionState,
        body: &Block,
    ) -> LoweringResult<()> {
        let mut tasks = Vec::new();
        for task_statement in &body.statements {
            let StatementKind::Expression(expression) = &task_statement.kind else {
                return unsupported(task_statement.span, "a `parallel` statement");
            };
            let ExpressionKind::Call {
                callee, arguments, ..
            } = &expression.kind
            else {
                return unsupported(expression.span, "a `parallel` statement");
            };
            let location = name_resolution::Location {
                file: state.file,
                span: expression.span,
            };
            let Some(&target) = self.typed.call_targets.get(&location) else {
                return unsupported(expression.span, "a call of an unknown task");
            };
            let (function, lowered) =
                self.lower_call_parts(state, target, callee, arguments, expression)?;
            let mut splits = Vec::new();
            if let Some(signature) = self.typed.functions.get(&target) {
                let offset = usize::from(signature.receiver.is_some());
                let ordered = order_arguments(arguments, &signature.parameters);
                for (position, (argument, parameter)) in
                    ordered.iter().zip(&signature.parameters).enumerate()
                {
                    if argument.is_some_and(|argument| argument.is_split) {
                        splits.push((
                            position + offset,
                            parameter.passing == Some(PassingMode::Exclusive),
                        ));
                    }
                }
            }
            tasks.push(TaskCall {
                function,
                arguments: lowered,
                splits,
            });
        }
        let alone = tasks.len() == 1;
        let mut calls = Vec::new();
        for task in tasks {
            if task.splits.is_empty() {
                calls.push(ParallelCall {
                    function: task.function,
                    arguments: task.arguments,
                });
                continue;
            }
            let arrays: Vec<(ValueId, IrType)> = task
                .splits
                .iter()
                .map(|&(position, exclusive)| {
                    let argument = task.arguments[position];
                    let argument_type = state.builder.value_type(argument).clone();
                    match (exclusive, argument_type) {
                        (true, IrType::Pointer(array_type)) => {
                            let array = state.builder.append(
                                Operation::Load { pointer: argument },
                                (*array_type).clone(),
                            );
                            (array, *array_type)
                        }
                        (_, array_type) => (argument, array_type),
                    }
                })
                .collect();
            let count = length_of(state, arrays[0].0, &arrays[0].1);
            self.require_equal_lengths(state, count, &arrays[1..]);
            if alone {
                // Короткий массив — прямо здесь, одним вызовом.
                let threshold = self.constant(state, Constant::Integer(SMALLEST_SPLIT), INDEX);
                let small = state.builder.append(
                    Operation::Compare {
                        comparison: Comparison::Less,
                        left: count,
                        right: threshold,
                    },
                    IrType::Boolean,
                );
                let direct = state.builder.create_block();
                let split = state.builder.create_block();
                let after = state.builder.create_block();
                state.builder.branch(small, direct, split, after);
                state.builder.switch_to(direct);
                state.builder.append(
                    Operation::Call {
                        function: task.function,
                        arguments: task.arguments.clone(),
                    },
                    IrType::Unit,
                );
                state.builder.jump(after, Vec::new());
                state.builder.switch_to(split);
                let pieces = self.pieces(state, &task, &arrays, count);
                state
                    .builder
                    .append(Operation::Parallel { calls: pieces }, IrType::Unit);
                state.builder.jump(after, Vec::new());
                state.builder.switch_to(after);
                return Ok(());
            }
            calls.extend(self.pieces(state, &task, &arrays, count));
        }
        state
            .builder
            .append(Operation::Parallel { calls }, IrType::Unit);
        Ok(())
    }

    /// Задачи-куски: у каждой вместо массивов `split` — их куски
    /// `[count·i/PIECES, count·(i+1)/PIECES)` (у `exclusive` — в своём месте функции).
    fn pieces(
        &mut self,
        state: &mut FunctionState,
        task: &TaskCall,
        arrays: &[(ValueId, IrType)],
        count: ValueId,
    ) -> Vec<ParallelCall> {
        let total = self.constant(state, Constant::Integer(PIECES as i128), INDEX);
        let mut bounds = Vec::new();
        for piece in 0..=PIECES {
            let number = self.constant(state, Constant::Integer(piece as i128), INDEX);
            let scaled = self.index_binary(state, BinaryOperator::Multiply, count, number);
            bounds.push(self.index_binary(state, BinaryOperator::Divide, scaled, total));
        }
        let mut calls = Vec::new();
        for piece in 0..PIECES {
            let mut arguments = task.arguments.clone();
            for (&(position, exclusive), (array, array_type)) in task.splits.iter().zip(arrays) {
                let slice =
                    self.piece_of(state, *array, array_type, bounds[piece], bounds[piece + 1]);
                arguments[position] = if exclusive {
                    let place = state.builder.append(
                        Operation::StackSlot {
                            slot_type: array_type.clone(),
                        },
                        IrType::pointer_to(array_type.clone()),
                    );
                    state.builder.append(
                        Operation::Store {
                            pointer: place,
                            value: slice,
                        },
                        IrType::Unit,
                    );
                    place
                } else {
                    slice
                };
            }
            calls.push(ParallelCall {
                function: task.function,
                arguments,
            });
        }
        calls
    }

    /// Кусок `[start, end)`: у массива — срез, у `Columns` — срезы всех столбцов и новое
    /// число элементов.
    fn piece_of(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        value_type: &IrType,
        start: ValueId,
        end: ValueId,
    ) -> ValueId {
        let IrType::Struct(layout) = value_type else {
            return state.builder.append(
                Operation::ArraySlice {
                    array: value,
                    start,
                    end,
                },
                value_type.clone(),
            );
        };
        let field_types: Vec<IrType> = self.module.structs[layout.0]
            .fields
            .iter()
            .map(|(_, field_type)| field_type.clone())
            .collect();
        let mut fields = vec![self.index_binary(state, BinaryOperator::Subtract, end, start)];
        for (field, field_type) in field_types.iter().enumerate().skip(1) {
            let column = state
                .builder
                .append(Operation::ExtractField { value, field }, field_type.clone());
            fields.push(state.builder.append(
                Operation::ArraySlice {
                    array: column,
                    start,
                    end,
                },
                field_type.clone(),
            ));
        }
        state.builder.append(
            Operation::MakeStruct {
                layout: *layout,
                fields,
            },
            value_type.clone(),
        )
    }

    /// Остальные массивы `split` — той же длины, что первый; иначе остановка.
    fn require_equal_lengths(
        &mut self,
        state: &mut FunctionState,
        count: ValueId,
        others: &[(ValueId, IrType)],
    ) {
        for (array, array_type) in others {
            let other = length_of(state, *array, array_type);
            let same = state.builder.append(
                Operation::Compare {
                    comparison: Comparison::Equal,
                    left: count,
                    right: other,
                },
                IrType::Boolean,
            );
            let fine = state.builder.create_block();
            let differ = state.builder.create_block();
            state.builder.branch(same, fine, differ, fine);
            state.builder.switch_to(differ);
            state
                .builder
                .terminate(Terminator::Trap(TrapCode::SplitLengthsDiffer));
            state.builder.switch_to(fine);
        }
    }
}

/// Число элементов массива или `Columns` (первое поле — число).
fn length_of(state: &mut FunctionState, value: ValueId, value_type: &IrType) -> ValueId {
    match value_type {
        IrType::Struct(_) => state
            .builder
            .append(Operation::ExtractField { value, field: 0 }, INDEX),
        _ => state
            .builder
            .append(Operation::ArrayCount { array: value }, INDEX),
    }
}
