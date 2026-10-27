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
//! Факты считаются от пустых наборов вверх, пока они растут (наименьшая неподвижная точка):
//! каждый факт выведен из настоящего условия, а не из самого себя по кругу.
//! Доказанное обращение становится `element_address.inside` — машинный код без проверки;
//! интерпретатор проверяет и его, так что ошибка доказательства была бы видна в тестах.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    Comparison, Function, IntegerType, IrType, Operation, Terminator, ValueId,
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

    let mut entry: Vec<HashSet<Fact>> = vec![HashSet::new(); block_count];
    loop {
        let mut is_changed = false;
        for block in 1..block_count {
            let incoming = &predecessors[block];
            if incoming.is_empty() {
                continue;
            }
            // Факты на конце каждого входящего перехода.
            let outgoing: Vec<HashSet<Fact>> = incoming
                .iter()
                .map(|&from| {
                    let mut facts = entry[from].clone();
                    facts.extend(edge_fact(from, block));
                    facts
                })
                .collect();
            let mut facts: HashSet<Fact> = outgoing[0]
                .iter()
                .filter(|fact| outgoing[1..].iter().all(|other| other.contains(fact)))
                .copied()
                .collect();
            for (position, parameter) in function.blocks[block].parameters.iter().enumerate() {
                let mut arrays: Option<HashSet<ValueId>> = None;
                for (&from, facts_at_edge) in incoming.iter().zip(&outgoing) {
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
            if facts.len() != entry[block].len() {
                entry[block] = facts;
                is_changed = true;
            }
        }
        if !is_changed {
            break;
        }
    }

    let mut is_changed = false;
    for (block, facts) in function.blocks.iter_mut().zip(&entry) {
        for instruction in &mut block.instructions {
            if let Operation::ArrayElementAddress { array, index } = instruction.operation
                && facts.contains(&(index, array))
            {
                instruction.operation = Operation::ArrayElementAddressInside { array, index };
                is_changed = true;
            }
        }
    }
    is_changed
}
