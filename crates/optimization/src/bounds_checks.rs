//! Снятие лишних проверок границ: `values[place]` под условием `place < values.count`
//! уже не может выйти за границы, и проверка перед обращением не нужна.
//!
//! Факт — пара «значение `x`, массив `A`»: `x < count(A)` (сравнение без знака; число
//! элементов ручки массива не меняется, значения SSA — тоже, поэтому факт про пару верен
//! везде, где он однажды доказан). Факты на входе в блок:
//! - переход по ветке «да» условия `x < count(A)` (или «нет» условия `x >= count(A)`) даёт
//!   факт `(x, A)` в блоке-цели, если в неё ведёт только эта ветка;
//! - факт верен на входе в блок, если он верен на всех входящих переходах;
//! - параметр блока получает факт `(p, A)`, если на каждом входящем переходе в него
//!   передаётся значение с фактом `(x, A)` — так факт проходит через цикл:
//!   `for (place in 0..values.count)` после поворота цикла проверяет `place + 1 < count`
//!   в конце шага и `0 < count` перед входом.
//!
//! Факты внутри блока, по порядку команд:
//! - после проверенного обращения `A[x]` программа идёт дальше, только если `x < count(A)`;
//! - выбор (`select`) из двух значений с фактом `(_, A)` — тоже меньше `count(A)`;
//! - `x & y`, `x >> y`, `x / y` (без знака не больше `x`) и `x % y` (меньше `y`) получают
//!   факт своего операнда, `x % A.count` — факт `(_, A)`.
//!
//! У постоянного массива число элементов известно при сборке: номер, который его меньше
//! (`table[(crc ^ byte) & 0xFF]` у таблицы из 256 элементов, `x >> 62` у таблицы из 4,
//! `x % n`), проверки не требует.
//!
//! Так обращения к выбранному потомку в пирамиде (`values[child]` после сравнения
//! `values[child]` и `values[child + 1]`) и к «дыре», которая сама — прошлый выбранный
//! потомок, идут без проверки.
//!
//! Факты считаются сверху вниз: ещё не достигнутый блок знает «всё» и не сужает
//! пересечение, наборы только сужаются, пока не перестанут меняться (наибольшая неподвижная
//! точка). Это верно по индукции: факт на входе в цикл верен до первого шага (его дал вход
//! перед циклом), и если он верен в начале шага, то верен и в конце (факты не перестают
//! быть верными: значения SSA и число элементов не меняются). Так условие `place < count`
//! перед циклом действует на каждом его шаге.
//!
//! Доказанное обращение становится `element_address.inside` — машинный код без проверки;
//! интерпретатор проверяет и его, так что ошибка доказательства была бы видна в тестах.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    BinaryOperator, Block, Comparison, Function, IntegerType, IrType, Operation, Terminator,
    ValueId,
};

/// Значение и массив: значение меньше числа элементов массива.
type Fact = (ValueId, ValueId);

/// Снимает проверки, которые доказаны. Ответ — изменилось ли что-то.
pub fn remove_proven_bounds_checks(function: &mut Function) -> bool {
    let has_checks = function.blocks.iter().any(|block| {
        block.instructions.iter().any(|instruction| {
            matches!(instruction.operation, Operation::ArrayElementAddress { .. })
        })
    });
    if !has_checks {
        return false;
    }
    let definitions: HashMap<ValueId, &Operation> = function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .map(|instruction| (instruction.result, &instruction.operation))
        .collect();
    let block_count = function.blocks.len();
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); block_count];
    for (index, block) in function.blocks.iter().enumerate() {
        for target in block.terminator.targets() {
            if !predecessors[target.0].contains(&index) {
                predecessors[target.0].push(index);
            }
        }
    }
    let condition_fact = |condition: ValueId, when: bool| -> Option<Fact> {
        let Operation::Compare {
            comparison,
            left,
            right,
        } = definitions.get(&condition)?
        else {
            return None;
        };
        // `x < n` при «да» или `x >= n` при «нет»; то же, записанное наоборот.
        let (value, count) = match (comparison, when) {
            (Comparison::Less, true) | (Comparison::GreaterOrEqual, false) => (*left, *right),
            (Comparison::Greater, true) | (Comparison::LessOrEqual, false) => (*right, *left),
            _ => return None,
        };
        if function.value_types[value.0] != IrType::Integer(IntegerType::INDEX) {
            return None;
        }
        match definitions.get(&count)? {
            Operation::ArrayCount { array } => Some((value, *array)),
            _ => None,
        }
    };
    // Факт ребра `from → to`: условие ветки, если в `to` ведёт только одна из её веток.
    let edge_fact = |from: usize, to: usize| -> Option<Fact> {
        match &function.blocks[from].terminator {
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } if if_true != if_false => condition_fact(*condition, if_true.0 == to),
            _ => None,
        }
    };

    // Факты на входе блоков; `None` — блок ещё не достигнут (все факты сразу: такой вход не
    // сужает пересечение). Наборы только сужаются, пока не перестанут меняться.
    let order = function.reverse_postorder();
    let mut entry: Vec<Option<HashSet<Fact>>> = vec![None; block_count];
    // Факты на конце блока (вход и команды) — пересчитываются, когда меняется вход.
    let mut exit: Vec<Option<HashSet<Fact>>> = vec![None; block_count];
    let exit_of = |block: usize, facts_at_entry: &HashSet<Fact>| {
        let mut facts = facts_at_entry.clone();
        after_instructions(
            &function.blocks[block],
            &function.value_types,
            &definitions,
            &mut facts,
            |_, _| {},
        );
        facts
    };
    entry[0] = Some(HashSet::new());
    exit[0] = Some(exit_of(0, &HashSet::new()));
    loop {
        let mut is_changed = false;
        for block in order
            .iter()
            .map(|block| block.0)
            .filter(|block| *block != 0)
        {
            // Факты на конце каждого достигнутого входящего перехода.
            let mut sources = Vec::new();
            let mut outgoing: Vec<HashSet<Fact>> = Vec::new();
            for &from in &predecessors[block] {
                let Some(facts_at_exit) = &exit[from] else {
                    continue;
                };
                let mut facts = facts_at_exit.clone();
                facts.extend(edge_fact(from, block));
                sources.push(from);
                outgoing.push(facts);
            }
            if outgoing.is_empty() {
                continue;
            }
            let mut facts: HashSet<Fact> = outgoing[0]
                .iter()
                .filter(|fact| outgoing[1..].iter().all(|other| other.contains(fact)))
                .copied()
                .collect();
            for (position, parameter) in function.blocks[block].parameters.iter().enumerate() {
                let mut arrays: Option<HashSet<ValueId>> = None;
                for (&from, facts_at_edge) in sources.iter().zip(&outgoing) {
                    let Terminator::Jump { arguments, .. } = &function.blocks[from].terminator
                    else {
                        arrays = Some(HashSet::new());
                        break;
                    };
                    let argument = arguments[position];
                    let proven: HashSet<ValueId> = facts_at_edge
                        .iter()
                        .filter(|(value, _)| *value == argument)
                        .map(|(_, array)| *array)
                        .collect();
                    arrays = Some(match arrays {
                        None => proven,
                        Some(previous) => previous.intersection(&proven).copied().collect(),
                    });
                }
                for array in arrays.unwrap_or_default() {
                    facts.insert((*parameter, array));
                }
            }
            if entry[block].as_ref() != Some(&facts) {
                exit[block] = Some(exit_of(block, &facts));
                entry[block] = Some(facts);
                is_changed = true;
            }
        }
        if !is_changed {
            break;
        }
    }

    // Доказанные обращения внутри блоков: по фактам входа и команд выше.
    let mut proven: Vec<(usize, usize)> = Vec::new();
    for (block_index, block) in function.blocks.iter().enumerate() {
        let Some(facts_at_entry) = &entry[block_index] else {
            continue;
        };
        let mut facts = facts_at_entry.clone();
        after_instructions(
            block,
            &function.value_types,
            &definitions,
            &mut facts,
            |number, is_proven| {
                if is_proven {
                    proven.push((block_index, number));
                }
            },
        );
    }
    let is_changed = !proven.is_empty();
    for (block, number) in proven {
        let instruction = &mut function.blocks[block].instructions[number];
        if let Operation::ArrayElementAddress { array, index } = instruction.operation {
            instruction.operation = Operation::ArrayElementAddressInside { array, index };
        }
    }
    is_changed
}

/// Номер меньше числа элементов массива, которое известно при сборке (постоянный массив):
/// `table[(crc ^ byte) & 0xFF]` у таблицы из 256 элементов не выходит за границы.
fn fits_known_count(
    definitions: &HashMap<ValueId, &Operation>,
    value_types: &[IrType],
    array: ValueId,
    index: ValueId,
) -> bool {
    let Some(Operation::ConstantArray { elements }) = definitions.get(&array) else {
        return false;
    };
    largest_value(definitions, value_types, index, 0)
        .is_some_and(|largest| largest < elements.len() as u128)
}

/// Наибольшее значение целого без знака по его определению (без знака: `x & y` — не больше
/// меньшего, `x >> c`, `x % c`, расширение узкого, чтение узкого), если оно известно.
fn largest_value(
    definitions: &HashMap<ValueId, &Operation>,
    value_types: &[IrType],
    value: ValueId,
    depth: usize,
) -> Option<u128> {
    let IrType::Integer(integer) = value_types[value.0] else {
        return None;
    };
    if integer.is_signed || depth > 8 {
        return None;
    }
    let by_type = if integer.bits >= 128 {
        u128::MAX
    } else {
        (1u128 << integer.bits) - 1
    };
    let largest = |operand: ValueId| largest_value(definitions, value_types, operand, depth + 1);
    let known = match definitions.get(&value) {
        Some(Operation::Constant(intermediate_representation::Constant::Integer(bits))) => {
            u128::try_from(*bits).ok()
        }
        Some(Operation::Binary {
            operator: BinaryOperator::BitwiseAnd,
            left,
            right,
            ..
        }) => match (largest(*left), largest(*right)) {
            (Some(first), Some(second)) => Some(first.min(second)),
            (Some(only), None) | (None, Some(only)) => Some(only),
            (None, None) => None,
        },
        Some(Operation::Binary {
            operator: BinaryOperator::ShiftRight,
            left,
            right,
            ..
        }) => match definitions.get(right) {
            Some(Operation::Constant(intermediate_representation::Constant::Integer(shift)))
                if (0..128).contains(shift) =>
            {
                Some(largest(*left).unwrap_or(by_type) >> *shift)
            }
            _ => None,
        },
        Some(Operation::Binary {
            operator: BinaryOperator::Remainder,
            right,
            ..
        }) => largest(*right).map(|divisor| divisor.saturating_sub(1)),
        Some(Operation::Convert { value: source, .. }) => match value_types[source.0] {
            IrType::Integer(from) if !from.is_signed => largest(*source),
            _ => None,
        },
        _ => None,
    };
    Some(known.unwrap_or(by_type).min(by_type))
}

/// Добавляет факты команд блока по порядку: после проверенного обращения `values[x]`
/// программа идёт дальше, только если `x < count`; выбор из двух значений с фактом, `x & y`,
/// `x >> y`, `x / y` (без знака — не больше `x`) и `x % count` тоже меньше `count`.
/// `on_access(номер, доказано)` — для каждого проверенного обращения: доказано ли оно
/// фактами выше.
fn after_instructions(
    block: &Block,
    value_types: &[IrType],
    definitions: &HashMap<ValueId, &Operation>,
    facts: &mut HashSet<Fact>,
    mut on_access: impl FnMut(usize, bool),
) {
    let arrays_of = |facts: &HashSet<Fact>, value: ValueId| -> Vec<ValueId> {
        facts
            .iter()
            .filter(|(known, _)| *known == value)
            .map(|(_, array)| *array)
            .collect()
    };
    for (number, instruction) in block.instructions.iter().enumerate() {
        let result = instruction.result;
        match &instruction.operation {
            Operation::ArrayElementAddress { array, index } => {
                let is_known = facts.contains(&(*index, *array))
                    || fits_known_count(definitions, value_types, *array, *index);
                on_access(number, is_known);
                facts.insert((*index, *array));
            }
            Operation::ArrayElementAddressInside { array, index } => {
                facts.insert((*index, *array));
            }
            Operation::Select {
                if_true, if_false, ..
            } => {
                for array in arrays_of(facts, *if_true) {
                    if facts.contains(&(*if_false, array)) {
                        facts.insert((result, array));
                    }
                }
            }
            Operation::Binary {
                operator,
                left,
                right,
                ..
            } if value_types[result.0] == IrType::Integer(IntegerType::INDEX) => {
                let mut arrays = Vec::new();
                match operator {
                    BinaryOperator::BitwiseAnd => {
                        arrays.extend(arrays_of(facts, *left));
                        arrays.extend(arrays_of(facts, *right));
                    }
                    BinaryOperator::ShiftRight | BinaryOperator::Divide => {
                        arrays.extend(arrays_of(facts, *left));
                    }
                    BinaryOperator::Remainder => {
                        arrays.extend(arrays_of(facts, *left));
                        arrays.extend(arrays_of(facts, *right));
                        if let Some(Operation::ArrayCount { array }) = definitions.get(right) {
                            arrays.push(*array);
                        }
                    }
                    _ => {}
                }
                for array in arrays {
                    facts.insert((result, array));
                }
            }
            _ => {}
        }
    }
}
