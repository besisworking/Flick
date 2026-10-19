//! Лишние параметры блоков.
//!
//! Если во все входы блока приходит одно и то же значение `x` (или сам параметр — по
//! циклу, который его не меняет), параметр не нужен: он заменяется на `x`. Такие параметры
//! оставляет перевод переменных из памяти для переменных, которые в цикле не меняются.

use std::collections::HashMap;

use intermediate_representation::{Function, Terminator, ValueId};

/// Возвращает `true`, если что-то изменилось.
pub fn remove_redundant_block_parameters(function: &mut Function) -> bool {
    let mut is_changed = false;
    loop {
        let Some((block, position, replacement)) = find_redundant_parameter(function) else {
            return is_changed;
        };
        is_changed = true;
        let parameter = function.blocks[block].parameters.remove(position);
        for predecessor in &mut function.blocks {
            if let Terminator::Jump { target, arguments } = &mut predecessor.terminator
                && target.0 == block
            {
                arguments.remove(position);
            }
        }
        function.replace_uses(&HashMap::from([(parameter, replacement)]));
    }
}

fn find_redundant_parameter(function: &Function) -> Option<(usize, usize, ValueId)> {
    let predecessors = function.predecessors();
    for (block_index, block) in function.blocks.iter().enumerate().skip(1) {
        if predecessors[block_index].is_empty() {
            continue;
        }
        for (position, parameter) in block.parameters.iter().enumerate() {
            let mut single: Option<ValueId> = None;
            let mut is_redundant = true;
            for predecessor in &predecessors[block_index] {
                let Terminator::Jump { arguments, .. } = &function.blocks[predecessor.0].terminator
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
            if is_redundant && let Some(value) = single {
                return Some((block_index, position, value));
            }
        }
    }
    None
}
