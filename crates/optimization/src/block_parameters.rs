//! Лишние параметры блоков.
//!
//! Если во все входы блока приходит одно и то же значение `x` (или сам параметр — по
//! циклу, который его не меняет), параметр не нужен: он заменяется на `x`. Такие параметры
//! оставляет перевод переменных из памяти для переменных, которые в цикле не меняются.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{Function, Terminator, ValueId};

/// Возвращает `true`, если что-то изменилось.
///
/// Проходами: за проход находятся все лишние параметры, убираются разом, и одна замена
/// проходит по функции (переходы между блоками при этом не меняются). Параметр, который сам
/// стал заменой другого или чья замена убирается в этом же проходе, ждёт следующего
/// прохода — так замены не образуют цепочек и кругов.
pub fn remove_redundant_block_parameters(function: &mut Function) -> bool {
    let predecessors: Vec<Vec<usize>> = function
        .predecessors()
        .into_iter()
        .map(|blocks| blocks.into_iter().map(|block| block.0).collect())
        .collect();
    let mut is_changed = false;
    loop {
        let found = redundant_parameters(function, &predecessors);
        if found.is_empty() {
            return is_changed;
        }
        is_changed = true;
        let mut replacements = HashMap::new();
        let mut positions_by_block: HashMap<usize, Vec<usize>> = HashMap::new();
        for (block, position, replacement) in found {
            replacements.insert(function.blocks[block].parameters[position], replacement);
            positions_by_block.entry(block).or_default().push(position);
        }
        for (block, mut positions) in positions_by_block {
            // С конца: номера оставшихся не сдвигаются.
            positions.sort_unstable_by(|first, second| second.cmp(first));
            for position in positions {
                function.blocks[block].parameters.remove(position);
                for predecessor in &predecessors[block] {
                    if let Terminator::Jump { target, arguments } =
                        &mut function.blocks[*predecessor].terminator
                        && target.0 == block
                    {
                        arguments.remove(position);
                    }
                }
            }
        }
        function.replace_uses(&replacements);
    }
}

/// Лишние параметры (блок, место, замена) одного прохода.
fn redundant_parameters(
    function: &Function,
    predecessors: &[Vec<usize>],
) -> Vec<(usize, usize, ValueId)> {
    let mut found = Vec::new();
    let mut removed: HashSet<ValueId> = HashSet::new();
    let mut used_as_replacement: HashSet<ValueId> = HashSet::new();
    for (block_index, block) in function.blocks.iter().enumerate().skip(1) {
        if predecessors[block_index].is_empty() {
            continue;
        }
        for (position, parameter) in block.parameters.iter().enumerate() {
            let mut single: Option<ValueId> = None;
            let mut is_redundant = true;
            for predecessor in &predecessors[block_index] {
                let Terminator::Jump { arguments, .. } = &function.blocks[*predecessor].terminator
                else {
                    is_redundant = false;
                    break;
                };
                let Some(argument) = arguments.get(position) else {
                    is_redundant = false;
                    break;
                };
                if argument == parameter {
                    continue;
                }
                match single {
                    None => single = Some(*argument),
                    Some(value) if value == *argument => {}
                    Some(_) => {
                        is_redundant = false;
                        break;
                    }
                }
            }
            if is_redundant
                && let Some(value) = single
                && !removed.contains(&value)
                && !used_as_replacement.contains(parameter)
            {
                removed.insert(*parameter);
                used_as_replacement.insert(value);
                found.push((block_index, position, value));
            }
        }
    }
    found
}
