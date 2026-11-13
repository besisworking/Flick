//! Ветвление, которое только выбирает значение, — в выбор без перехода (`select`).
//!
//! ```text
//! block3:  branch v20, block5, block6        block3:  v40 = select v20, v15, v10
//! block5:  jump block7(v15)            →              jump block7(v40)
//! block6:  jump block7(v10)
//! ```
//!
//! Так выглядит `if (a < b) { x = c }`, `Maximum`, выбор потомка в пирамиде. Если условие
//! непредсказуемо (сравнение случайных данных), процессор ошибается в половине случаев и
//! теряет ~15 тактов на каждой ошибке; `select` (`cmov`) стоит такт и не ошибается.
//! Переводится «ромб» из ветвей, передающих числа. В ветвях допустимо несколько команд,
//! которые можно выполнить заранее: они ничего не меняют и не останавливают программу
//! (заворачивающая арифметика, сравнения, дробные действия). Чтение массива или
//! проверяемое сложение заранее выполнять нельзя — кроме счётчика `if (c) { n = n + 1 }`:
//! он становится `n + (c ? 1 : 0)` и останавливает программу ровно тогда же.

use std::collections::HashMap;

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, BlockId, Constant, ConversionMode, Function, Instruction,
    IrType, MathFunction, Operation, Terminator, UnaryOperator, ValueId,
};

/// Сколько команд ветвей (не считая констант) вычисляется заранее ради выбора: больше —
/// предсказанный переход дешевле лишней работы.
const MAXIMUM_SPECULATED_INSTRUCTIONS: usize = 3;

/// Возвращает, изменилось ли что-нибудь.
pub fn convert_branches_to_selects(function: &mut Function) -> bool {
    let mut is_changed = false;
    let mut predecessor_counts = vec![0usize; function.blocks.len()];
    for block in &function.blocks {
        for target in block.terminator.targets() {
            predecessor_counts[target.0] += 1;
        }
    }
    for block_index in 0..function.blocks.len() {
        let Terminator::Branch {
            condition,
            if_true,
            if_false,
        } = function.blocks[block_index].terminator
        else {
            continue;
        };
        if if_true == if_false {
            continue;
        }
        let Some(plan) = plan_of(
            function,
            block_index,
            if_true,
            if_false,
            &predecessor_counts,
        ) else {
            continue;
        };
        let Plan {
            merge,
            true_arguments,
            false_arguments,
            guarded,
        } = plan;
        // Команды ветвей — в блок перехода: сначала ветки «да», затем «нет».
        let mut moved: Vec<Instruction> = Vec::new();
        for arm in [if_true, if_false] {
            moved.append(&mut function.blocks[arm.0].instructions);
        }
        // Проверяемое `a + b` ветви вычислять заранее нельзя (оно может остановить
        // программу), но `a + (условие ? b : 0)` останавливает её тогда же, когда и ветвь, а
        // без ветви даёт `a` — то, что передаёт другая ветвь.
        for mut instruction in moved {
            if let Some(&is_in_true_arm) = guarded.get(&instruction.result)
                && let Operation::Binary { right, .. } = &mut instruction.operation
            {
                let operand_type = function.value_types[right.0].clone();
                function.value_types.push(operand_type.clone());
                let zero = ValueId(function.value_types.len() - 1);
                function.value_types.push(operand_type);
                let chosen = ValueId(function.value_types.len() - 1);
                let (when_true, when_false) = if is_in_true_arm {
                    (*right, zero)
                } else {
                    (zero, *right)
                };
                // Перед самой суммой: слагаемое могло быть определено в этой же ветви.
                function.blocks[block_index].instructions.push(Instruction {
                    result: zero,
                    operation: Operation::Constant(Constant::Integer(0)),
                    position: None,
                });
                function.blocks[block_index].instructions.push(Instruction {
                    result: chosen,
                    operation: Operation::Select {
                        condition,
                        if_true: when_true,
                        if_false: when_false,
                    },
                    position: None,
                });
                *right = chosen;
            }
            function.blocks[block_index].instructions.push(instruction);
        }
        let mut arguments = Vec::new();
        for (first, second) in true_arguments.iter().zip(&false_arguments) {
            if first == second {
                arguments.push(*first);
                continue;
            }
            // Сумма под условием уже равна значению другой ветви, когда условие не её.
            if guarded.get(first) == Some(&true) {
                arguments.push(*first);
                continue;
            }
            if guarded.get(second) == Some(&false) {
                arguments.push(*second);
                continue;
            }
            function
                .value_types
                .push(function.value_types[first.0].clone());
            let chosen = ValueId(function.value_types.len() - 1);
            function.blocks[block_index].instructions.push(Instruction {
                result: chosen,
                operation: Operation::Select {
                    condition,
                    if_true: *first,
                    if_false: *second,
                },
                position: None,
            });
            arguments.push(chosen);
        }
        function.blocks[block_index].terminator = Terminator::Jump {
            target: merge,
            arguments,
        };
        is_changed = true;
    }
    is_changed
}

/// Одна и та же запись в конце обеих ветвей — одна запись после ветвления:
///
/// ```text
/// block7: branch v31, block4, block5          block7: v32 = element_address.inside v7[v21]
/// block4: v32 = element_address v7[v21]                branch v31, block4, block5
///         store v32, v13                      block4: jump block6(v13)
///         jump block6()                  →    block5: v36 = …
/// block5: v34 = element_address v7[v21]               jump block6(v36)
///         v36 = …; store v34, v36             block6(v40): store v32, v40
///         jump block6()
/// ```
///
/// Так `if (c) { a[i] = x } else { a[i] = y }` становится `a[i] = c ? x : y`: ветви только
/// передают значения, и `convert_branches_to_selects` убирает переход. Запись происходит
/// там же в порядке действий: сразу после ветви. Одинаковый адрес (одинаковые команды
/// адреса без проверок от одних и тех же значений) вычисляется один раз до ветвления.
pub fn merge_stores_of_both_arms(function: &mut Function) -> bool {
    let mut predecessor_counts = vec![0usize; function.blocks.len()];
    for block in &function.blocks {
        for target in block.terminator.targets() {
            predecessor_counts[target.0] += 1;
        }
    }
    let mut is_changed = false;
    for block_index in 0..function.blocks.len() {
        let Terminator::Branch {
            if_true, if_false, ..
        } = function.blocks[block_index].terminator
        else {
            continue;
        };
        let Some(merge) = arms_merge(function, block_index, if_true, if_false) else {
            continue;
        };
        if predecessor_counts[if_true.0] != 1
            || predecessor_counts[if_false.0] != 1
            || predecessor_counts[merge.0] != 2
        {
            continue;
        }
        let (Some(true_store), Some(false_store)) = (
            last_store(function, if_true.0),
            last_store(function, if_false.0),
        ) else {
            continue;
        };
        let store_parts =
            |arm: BlockId, index: usize| match function.blocks[arm.0].instructions[index].operation
            {
                Operation::Store { pointer, value } => (pointer, value),
                _ => unreachable!("найдено как запись"),
            };
        let (true_pointer, true_value) = store_parts(if_true, true_store);
        let (false_pointer, false_value) = store_parts(if_false, false_store);
        if function.value_types[true_value.0] != function.value_types[false_value.0] {
            continue;
        }
        let Some(hoisted) = same_address(function, if_true, if_false, true_pointer, false_pointer)
        else {
            continue;
        };
        // Команды адреса ветви «да» — в блок ветвления; адреса ветви «нет» — те же значения.
        let mut replacements = HashMap::new();
        let mut moved = Vec::new();
        for (true_address, false_address) in &hoisted {
            replacements.insert(*false_address, *true_address);
            moved.push(*true_address);
        }
        let position = function.blocks[if_true.0].instructions[true_store].position;
        function.blocks[if_true.0].instructions.remove(true_store);
        function.blocks[if_false.0].instructions.remove(false_store);
        let mut hoisted_instructions: Vec<Instruction> = Vec::new();
        function.blocks[if_true.0]
            .instructions
            .retain(|instruction| {
                if moved.contains(&instruction.result) {
                    hoisted_instructions.push(instruction.clone());
                    false
                } else {
                    true
                }
            });
        function.blocks[if_false.0]
            .instructions
            .retain(|instruction| !replacements.contains_key(&instruction.result));
        function.blocks[block_index]
            .instructions
            .extend(hoisted_instructions);
        // Значение записи — новый параметр блока слияния.
        function
            .value_types
            .push(function.value_types[true_value.0].clone());
        let parameter = ValueId(function.value_types.len() - 1);
        function.value_types.push(IrType::Unit);
        let store_result = ValueId(function.value_types.len() - 1);
        function.blocks[merge.0].parameters.push(parameter);
        for (arm, value) in [(if_true, true_value), (if_false, false_value)] {
            if let Terminator::Jump { arguments, .. } = &mut function.blocks[arm.0].terminator {
                arguments.push(value);
            }
        }
        let pointer = replacements
            .get(&true_pointer)
            .copied()
            .unwrap_or(true_pointer);
        function.blocks[merge.0].instructions.insert(
            0,
            Instruction {
                result: store_result,
                operation: Operation::Store {
                    pointer,
                    value: parameter,
                },
                position,
            },
        );
        function.replace_uses(&replacements);
        is_changed = true;
    }
    is_changed
}

/// Блок слияния ромба: обе ветви без параметров кончаются переходом в один блок.
fn arms_merge(
    function: &Function,
    block_index: usize,
    if_true: BlockId,
    if_false: BlockId,
) -> Option<BlockId> {
    let jump_of = |arm: BlockId| {
        let block = &function.blocks[arm.0];
        match &block.terminator {
            Terminator::Jump { target, .. } if block.parameters.is_empty() => Some(*target),
            _ => None,
        }
    };
    let (first, second) = (jump_of(if_true)?, jump_of(if_false)?);
    (if_true != if_false
        && first == second
        && first.0 != block_index
        && first != if_true
        && first != if_false
        && if_true.0 != block_index
        && if_false.0 != block_index)
        .then_some(first)
}

/// Последняя запись ветви, после которой только вычисления, не читающие память.
fn last_store(function: &Function, arm: usize) -> Option<usize> {
    let instructions = &function.blocks[arm].instructions;
    let index = instructions
        .iter()
        .rposition(|instruction| matches!(instruction.operation, Operation::Store { .. }))?;
    let is_quiet_after = instructions[index + 1..].iter().all(|instruction| {
        crate::dead_code::is_removable(&instruction.operation, &function.value_types)
            && !matches!(instruction.operation, Operation::Load { .. })
    });
    is_quiet_after.then_some(index)
}

/// Одинаковы ли адреса записей ветвей: одно значение или одинаковые цепочки команд адреса
/// без проверок, построенные в своих ветвях от значений вне ветвей. Возвращает пары
/// (команда ветви «да», команда ветви «нет») в порядке вычисления — их можно перенести в
/// блок ветвления.
fn same_address(
    function: &Function,
    if_true: BlockId,
    if_false: BlockId,
    first: ValueId,
    second: ValueId,
) -> Option<Vec<(ValueId, ValueId)>> {
    let definition_in = |arm: BlockId, value: ValueId| {
        function.blocks[arm.0]
            .instructions
            .iter()
            .find(|instruction| instruction.result == value)
            .map(|instruction| &instruction.operation)
    };
    let mut pairs = Vec::new();
    let mut pending = vec![(first, second)];
    while let Some((first, second)) = pending.pop() {
        if first == second {
            // Значение не из ветвей (ветви его не определяют: у каждого значения одно место).
            if definition_in(if_true, first).is_some() || definition_in(if_false, first).is_some() {
                return None;
            }
            continue;
        }
        let (Some(first_operation), Some(second_operation)) = (
            definition_in(if_true, first),
            definition_in(if_false, second),
        ) else {
            return None;
        };
        match (first_operation, second_operation) {
            (
                Operation::ArrayElementAddressInside {
                    array: first_array,
                    index: first_index,
                },
                Operation::ArrayElementAddressInside {
                    array: second_array,
                    index: second_index,
                },
            ) => {
                pending.push((*first_array, *second_array));
                pending.push((*first_index, *second_index));
            }
            (
                Operation::FieldAddress {
                    pointer: first_pointer,
                    field: first_field,
                },
                Operation::FieldAddress {
                    pointer: second_pointer,
                    field: second_field,
                },
            ) if first_field == second_field => {
                pending.push((*first_pointer, *second_pointer));
            }
            _ => return None,
        }
        pairs.push((first, second));
    }
    // Сначала те, от кого зависят (найдены позже).
    pairs.reverse();
    Some(pairs)
}

/// Что делать с ветвлением, которое можно заменить выбором.
struct Plan {
    merge: BlockId,
    true_arguments: Vec<ValueId>,
    false_arguments: Vec<ValueId>,
    /// Проверяемые суммы ветвей, которые считаются как `a + (условие ? b : 0)`: значение →
    /// в ветви ли «да» оно стоит.
    guarded: HashMap<ValueId, bool>,
}

fn plan_of(
    function: &Function,
    block_index: usize,
    if_true: BlockId,
    if_false: BlockId,
    predecessor_counts: &[usize],
) -> Option<Plan> {
    let passes = |target: BlockId| {
        let block = &function.blocks[target.0];
        match &block.terminator {
            Terminator::Jump { target, arguments } if block.parameters.is_empty() => {
                Some((*target, arguments.clone()))
            }
            _ => None,
        }
    };
    let (merge_true, true_arguments) = passes(if_true)?;
    let (merge_false, false_arguments) = passes(if_false)?;
    if merge_true != merge_false
        || true_arguments.len() != false_arguments.len()
        || merge_true.0 == block_index
        || merge_true == if_true
        || merge_true == if_false
    {
        return None;
    }
    let is_number = |value: &ValueId| {
        matches!(
            function.value_types[value.0],
            IrType::Integer(_) | IrType::Boolean | IrType::Float32 | IrType::Float64
        )
    };
    if true_arguments
        .iter()
        .zip(&false_arguments)
        .any(|(first, second)| first != second && !is_number(first))
    {
        return None;
    }
    // Команды ветвей: только те, что можно выполнить заранее.
    let mut guarded = HashMap::new();
    let mut speculated = 0;
    for (arm, own_arguments, other_arguments, is_true_arm) in [
        (if_true, &true_arguments, &false_arguments, true),
        (if_false, &false_arguments, &true_arguments, false),
    ] {
        let instructions = &function.blocks[arm.0].instructions;
        if instructions.is_empty() {
            continue;
        }
        // Команды уходят в блок перехода: в ветвь никто другой входить не должен.
        if predecessor_counts[arm.0] != 1 {
            return None;
        }
        for instruction in instructions {
            if matches!(instruction.operation, Operation::Constant(_)) {
                continue;
            }
            speculated += 1;
            if is_speculatable(function, &instruction.operation) {
                continue;
            }
            // `a + b` с проверкой: годится, если это значение ветви, а другая передаёт `a`.
            let Operation::Binary {
                operator: BinaryOperator::Add | BinaryOperator::Subtract,
                mode: ArithmeticMode::Checked,
                left,
                ..
            } = instruction.operation
            else {
                return None;
            };
            let positions: Vec<usize> = own_arguments
                .iter()
                .enumerate()
                .filter(|(_, argument)| **argument == instruction.result)
                .map(|(position, _)| position)
                .collect();
            let is_used_in_arm = instructions
                .iter()
                .any(|other| other.operation.operands().contains(&instruction.result));
            if positions.is_empty()
                || is_used_in_arm
                || positions
                    .iter()
                    .any(|position| other_arguments[*position] != left)
                || !matches!(function.value_types[left.0], IrType::Integer(_))
            {
                return None;
            }
            guarded.insert(instruction.result, is_true_arm);
            // Выбор слагаемого — ещё одна команда.
            speculated += 1;
        }
    }
    if speculated > MAXIMUM_SPECULATED_INSTRUCTIONS {
        return None;
    }
    // Сумма под условием не должна понадобиться кому-то ещё: вне своей ветви она — `a`.
    if !guarded.is_empty() {
        for (index, block) in function.blocks.iter().enumerate() {
            if index == if_true.0 || index == if_false.0 {
                continue;
            }
            let reads = block
                .instructions
                .iter()
                .flat_map(|instruction| instruction.operation.operands())
                .chain(block.terminator.operands())
                .any(|operand| guarded.contains_key(&operand));
            if reads {
                return None;
            }
        }
    }
    Some(Plan {
        merge: merge_true,
        true_arguments,
        false_arguments,
        guarded,
    })
}

/// Можно ли выполнить команду, не зная, понадобится ли ответ: она ничего не меняет, не
/// может остановить программу и стоит не дороже ошибки предсказания перехода.
fn is_speculatable(function: &Function, operation: &Operation) -> bool {
    let is_number = |value: ValueId| {
        matches!(
            function.value_types[value.0],
            IrType::Integer(_) | IrType::Boolean | IrType::Float32 | IrType::Float64
        )
    };
    let is_float = |value: ValueId| {
        matches!(
            function.value_types[value.0],
            IrType::Float32 | IrType::Float64
        )
    };
    match operation {
        Operation::Unary { operator, operand } => match operator {
            UnaryOperator::LogicalNot | UnaryOperator::BitwiseNot => is_number(*operand),
            // У целых смена знака наименьшего числа — остановка.
            UnaryOperator::Negate => is_float(*operand),
        },
        Operation::Binary {
            operator,
            mode,
            left,
            right,
        } => {
            if is_float(*left) {
                return matches!(
                    operator,
                    BinaryOperator::Add
                        | BinaryOperator::Subtract
                        | BinaryOperator::Multiply
                        | BinaryOperator::Divide
                );
            }
            let IrType::Integer(integer) = function.value_types[left.0] else {
                return false;
            };
            match operator {
                BinaryOperator::BitwiseAnd
                | BinaryOperator::BitwiseOr
                | BinaryOperator::BitwiseXor => true,
                BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply => {
                    matches!(mode, ArithmeticMode::Wrapping | ArithmeticMode::Saturating)
                }
                // Слишком большой сдвиг — остановка: только на известное число битов.
                BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight => function
                    .blocks
                    .iter()
                    .flat_map(|block| &block.instructions)
                    .any(|instruction| {
                        instruction.result == *right
                            && matches!(
                                instruction.operation,
                                Operation::Constant(Constant::Integer(amount))
                                    if amount >= 0 && amount < i128::from(integer.bits)
                            )
                    }),
                BinaryOperator::Divide | BinaryOperator::Remainder => false,
            }
        }
        Operation::Compare { left, .. } => is_number(*left),
        Operation::Select { if_true, .. } => is_number(*if_true),
        Operation::Convert { value, mode } => {
            is_number(*value)
                && matches!(
                    mode,
                    ConversionMode::Exact
                        | ConversionMode::Bits
                        | ConversionMode::Wrapping
                        | ConversionMode::Nearest
                )
        }
        Operation::Math {
            function: math,
            arguments,
        } => {
            arguments.iter().all(|argument| is_number(*argument))
                && match math {
                    MathFunction::SquareRoot
                    | MathFunction::Floor
                    | MathFunction::Ceiling
                    | MathFunction::Round
                    | MathFunction::Truncate
                    | MathFunction::Minimum
                    | MathFunction::Maximum
                    | MathFunction::CountOnes
                    | MathFunction::LeadingZeros
                    | MathFunction::TrailingZeros => true,
                    // Модуль наименьшего целого — остановка.
                    MathFunction::Absolute => arguments.iter().all(|argument| is_float(*argument)),
                    MathFunction::Dot => false,
                }
        }
        _ => false,
    }
}
