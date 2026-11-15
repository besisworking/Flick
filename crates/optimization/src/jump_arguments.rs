//! Аргумент перехода — ниже последнего чтения параметра, который он заменяет.
//!
//! На обратном переходе цикла новое состояние встаёт на место старого (`x = next`). Если
//! новое значение вычислено, пока старое ещё нужно:
//!
//! ```text
//! let next = x * x - y * y + real
//! y = 2.0 * x * y + imaginary     // старое `x` читается после `next`
//! x = next
//! ```
//!
//! — оба живут одновременно, `next` не может занять регистр `x`, и на каждом шаге цикла
//! остаётся лишняя пересылка `next` → `x`. Команда, которая вычисляет аргумент,
//! переносится ниже последнего чтения параметра — тогда аргумент получает регистр
//! параметра. Остальные команды остаются в прежнем порядке.
//!
//! Что переносится:
//! - команда без действий, которая не читает память и не может остановить программу; та,
//!   что может остановить, — только мимо команд, которые не могут (иначе изменилось бы, что
//!   случится раньше);
//! - если её ответ между старым и новым местом никто не читает;
//! - если перенос продлевает жизнь не больше чем одному операнду: там, где аргумент больше
//!   не живёт, живёт этот операнд, — живых значений не прибавляется, и регистров хватает
//!   так же, как до переноса.
//!
//! Перенос не разделяет пары, которые генератор кода выводит одной командой: сравнение и
//! переход по нему, сравнение и выбор по нему, произведение целых и сумма с ним.

use std::collections::HashMap;

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Block, BlockId, Function, Instruction, IrType, Operation,
    Terminator, ValueId,
};

use crate::dead_code::is_removable;
use crate::repeated_computations::is_pure;

/// Переносит команды аргументов переходов ниже последних чтений параметров, которые они
/// заменяют. Возвращает `true`, если что-то перенесено.
pub fn place_jump_arguments(function: &mut Function) -> bool {
    let mut uses: HashMap<ValueId, usize> = HashMap::new();
    let mut definitions: HashMap<ValueId, usize> = HashMap::new();
    for (index, block) in function.blocks.iter().enumerate() {
        for parameter in &block.parameters {
            definitions.insert(*parameter, index);
        }
        for instruction in &block.instructions {
            definitions.insert(instruction.result, index);
            for operand in instruction.operation.operands() {
                *uses.entry(operand).or_default() += 1;
            }
        }
        for operand in block.terminator.operands() {
            *uses.entry(operand).or_default() += 1;
        }
    }
    let predecessors = function.predecessors();
    let mut is_changed = false;
    for block in 0..function.blocks.len() {
        // Параметр, который живёт и после блока, занимает регистр до конца блока — перенос
        // ему не поможет.
        let pairs: Vec<(ValueId, ValueId)> = argument_pairs(function, &predecessors, block)
            .into_iter()
            .filter(|(parameter, argument)| {
                parameter != argument && !is_live_after(function, block, *parameter, &definitions)
            })
            .collect();
        for (parameter, argument) in &pairs {
            let context = Context {
                function,
                block,
                uses: &uses,
                definitions: &definitions,
            };
            let Some(order) = sink(&context, *parameter, *argument) else {
                continue;
            };
            let before = conflicts(&function.blocks[block], &pairs);
            let previous = std::mem::replace(&mut function.blocks[block].instructions, order);
            if conflicts(&function.blocks[block], &pairs) < before {
                is_changed = true;
            } else {
                function.blocks[block].instructions = previous;
            }
        }
    }
    is_changed
}

struct Context<'a> {
    function: &'a Function,
    block: usize,
    /// Сколько раз читается каждое значение (команды и переходы).
    uses: &'a HashMap<ValueId, usize>,
    /// Блок, где определено значение (параметр или команда).
    definitions: &'a HashMap<ValueId, usize>,
}

/// Пары (параметр, аргумент) переходов из блока: его собственного `jump` и пустых блоков,
/// которые только передают аргументы дальше (ветвь `branch` без своих команд).
fn argument_pairs(
    function: &Function,
    predecessors: &[Vec<BlockId>],
    block: usize,
) -> Vec<(ValueId, ValueId)> {
    let mut pairs = Vec::new();
    let mut add = |terminator: &Terminator| {
        if let Terminator::Jump { target, arguments } = terminator {
            pairs.extend(
                function.blocks[target.0]
                    .parameters
                    .iter()
                    .copied()
                    .zip(arguments.iter().copied()),
            );
        }
    };
    let terminator = &function.blocks[block].terminator;
    add(terminator);
    if let Terminator::Branch {
        if_true, if_false, ..
    } = terminator
    {
        for edge in [if_true, if_false] {
            let forward = &function.blocks[edge.0];
            let is_only_edge =
                predecessors[edge.0].len() == 1 && predecessors[edge.0][0].0 == block;
            if forward.parameters.is_empty() && forward.instructions.is_empty() && is_only_edge {
                add(&forward.terminator);
            }
            if if_true == if_false {
                break;
            }
        }
    }
    pairs
}

/// Живо ли значение после блока: есть ли чтение, до которого из конца блока можно дойти,
/// не проходя место, где значение определяется заново (его блок).
fn is_live_after(
    function: &Function,
    block: usize,
    value: ValueId,
    definitions: &HashMap<ValueId, usize>,
) -> bool {
    let Some(&home) = definitions.get(&value) else {
        return false;
    };
    let mut seen = vec![false; function.blocks.len()];
    let mut pending: Vec<usize> = function.blocks[block]
        .terminator
        .targets()
        .iter()
        .map(|target| target.0)
        .collect();
    while let Some(current) = pending.pop() {
        if current == home || std::mem::replace(&mut seen[current], true) {
            continue;
        }
        let current_block = &function.blocks[current];
        let reads = current_block
            .instructions
            .iter()
            .any(|instruction| instruction.operation.operands().contains(&value))
            || current_block.terminator.operands().contains(&value);
        if reads {
            return true;
        }
        pending.extend(
            current_block
                .terminator
                .targets()
                .iter()
                .map(|target| target.0),
        );
    }
    false
}

/// Сколько пар, где аргумент вычислен в блоке раньше последнего чтения своего параметра.
fn conflicts(block: &Block, pairs: &[(ValueId, ValueId)]) -> usize {
    pairs
        .iter()
        .filter(|(parameter, argument)| {
            let Some(defined) = block
                .instructions
                .iter()
                .position(|instruction| instruction.result == *argument)
            else {
                return false;
            };
            block.terminator.operands().contains(parameter)
                || block.instructions[defined + 1..]
                    .iter()
                    .any(|instruction| instruction.operation.operands().contains(parameter))
        })
        .count()
}

/// Новый порядок команд блока: команда аргумента — сразу за последним чтением параметра.
/// `None`, если переносить не нужно или нельзя.
fn sink(context: &Context, parameter: ValueId, argument: ValueId) -> Option<Vec<Instruction>> {
    let function = context.function;
    let block = &function.blocks[context.block];
    let instructions = &block.instructions;
    let from = instructions
        .iter()
        .position(|instruction| instruction.result == argument)?;
    let last_read = instructions
        .iter()
        .rposition(|instruction| instruction.operation.operands().contains(&parameter))?;
    if last_read <= from || block.terminator.operands().contains(&parameter) {
        return None;
    }
    // Новое место — перед `to` (в старых номерах): сразу за последним чтением параметра и
    // за цепочкой команд, каждую из которых читает только следующая за ней. Ответы такой
    // цепочки обычно наследуют регистр параметра, а пары «сравнение и выбор»,
    // «произведение и сумма» генератор выводит одной командой — их не разделять.
    let is_read_only_by_next = |index: usize| {
        let result = instructions[index].result;
        context.uses.get(&result) == Some(&1)
            && instructions
                .get(index + 1)
                .is_some_and(|next| next.operation.operands().contains(&result))
    };
    let mut to = last_read + 1;
    while to < instructions.len() && is_read_only_by_next(to - 1) {
        to += 1;
    }
    // Сравнение, по которому блок ветвится, остаётся рядом с переходом.
    if to == instructions.len()
        && let Terminator::Branch { condition, .. } = &block.terminator
        && instructions[to - 1].result == *condition
        && context.uses.get(condition) == Some(&1)
    {
        return None;
    }
    let moved = &instructions[from];
    let crossed = &instructions[from + 1..to];
    if crossed
        .iter()
        .any(|instruction| instruction.operation.operands().contains(&argument))
    {
        return None;
    }
    let is_free = |operation: &Operation| {
        is_removable(operation, &function.value_types)
            && !matches!(
                operation,
                Operation::Load { .. }
                    | Operation::StackSlot { .. }
                    | Operation::ConstantArray { .. }
            )
    };
    let is_movable = is_free(&moved.operation)
        || (is_pure(&moved.operation)
            && crossed
                .iter()
                .all(|instruction| is_free(&instruction.operation)));
    if !is_movable || is_second_of_pair(context, from) {
        return None;
    }
    // Операнды, жизнь которых продлится: их больше никто не читает ни после нового места,
    // ни после блока.
    let mut operands = moved.operation.operands();
    operands.sort_unstable_by_key(|operand| operand.0);
    operands.dedup();
    let extended = operands
        .iter()
        .filter(|operand| {
            let read_after = instructions[to..]
                .iter()
                .any(|instruction| instruction.operation.operands().contains(operand))
                || block.terminator.operands().contains(operand)
                || is_live_after(function, context.block, **operand, context.definitions);
            !read_after
        })
        .count();
    if extended > 1 {
        return None;
    }
    let mut order = instructions.clone();
    let instruction = order.remove(from);
    order.insert(to - 1, instruction);
    Some(order)
}

/// Вторая команда пары, которую генератор выводит одной командой: выбор по сравнению
/// прямо перед ним, сумма с произведением целых прямо перед ней (`lea`).
fn is_second_of_pair(context: &Context, place: usize) -> bool {
    let instructions = &context.function.blocks[context.block].instructions;
    let Some(previous) = place.checked_sub(1).map(|index| &instructions[index]) else {
        return false;
    };
    if context.uses.get(&previous.result) != Some(&1) {
        return false;
    }
    let reads_previous = instructions[place]
        .operation
        .operands()
        .contains(&previous.result);
    let is_integer = matches!(
        context.function.value_types[previous.result.0],
        IrType::Integer(_)
    );
    reads_previous
        && match (&previous.operation, &instructions[place].operation) {
            (Operation::Compare { .. }, Operation::Select { .. }) => true,
            (
                Operation::Binary {
                    operator: BinaryOperator::Multiply,
                    ..
                },
                Operation::Binary {
                    operator: BinaryOperator::Add,
                    mode: ArithmeticMode::Wrapping,
                    ..
                },
            ) => is_integer,
            _ => false,
        }
}
