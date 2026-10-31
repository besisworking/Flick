//! Поворот циклов: проверка условия переносится из начала цикла в конец.
//!
//! Было (два перехода на каждый шаг — в тело и обратно в начало):
//! ```text
//! block0: jump header(start)
//! header(i): c = i < limit; branch c, body, exit
//! body: ...; jump header(next)
//! ```
//! Стало (условие считается там, откуда приходят в начало цикла):
//! ```text
//! block0: c0 = start < limit; branch c0, to_body(start), to_exit(start)
//! body(i): ...; c1 = next < limit; branch c1, to_body(next), to_exit(next)
//! ```
//! Начало цикла копируется в каждый вход в него, поэтому поворачиваются только короткие
//! начала (до `MAXIMUM_HEADER_INSTRUCTIONS` команд), значения которых нужны только им самим.
//! Смысл программы не меняется: те же команды выполняются в том же порядке.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    Block, BlockId, Function, Instruction, Terminator, ValueId, visit_operands_mut,
};

/// Больше — слишком много кода копируется в каждый вход.
const MAXIMUM_HEADER_INSTRUCTIONS: usize = 8;

/// Поворачивает все подходящие циклы. Возвращает `true`, если что-то изменилось.
pub fn rotate_loops(function: &mut Function) -> bool {
    let mut is_changed = false;
    // Каждый поворот меняет граф, поэтому кандидаты ищутся заново.
    let mut rotated: HashSet<usize> = HashSet::new();
    while let Some(header) = find_rotatable_header(function, &rotated) {
        rotate(function, header);
        rotated.insert(header);
        is_changed = true;
    }
    is_changed
}

/// Доминирует ли `dominator` над `block` (каждый путь от входа к `block` проходит через него).
fn dominates(immediate_dominators: &[Option<BlockId>], dominator: usize, block: usize) -> bool {
    let mut current = Some(block);
    // Цепочка ближайших доминаторов не длиннее числа блоков.
    for _ in 0..=immediate_dominators.len() {
        match current {
            Some(candidate) if candidate == dominator => return true,
            Some(candidate) => current = immediate_dominators[candidate].map(|parent| parent.0),
            None => return false,
        }
    }
    false
}

fn find_rotatable_header(function: &Function, rotated: &HashSet<usize>) -> Option<usize> {
    let predecessors = function.predecessors();
    let dominators = function.immediate_dominators();
    for (index, block) in function.blocks.iter().enumerate().skip(1) {
        if rotated.contains(&index) || block.instructions.len() > MAXIMUM_HEADER_INSTRUCTIONS {
            continue;
        }
        let Terminator::Branch {
            if_true, if_false, ..
        } = &block.terminator
        else {
            continue;
        };
        let (body, exit) = (if_true.0, if_false.0);
        if body == index || exit == index || body == exit {
            continue;
        }
        // Тело и выход входят только из начала цикла: тогда всё, что видит параметры начала,
        // находится «под» телом или выходом.
        if predecessors[body].len() != 1 || predecessors[exit].len() != 1 {
            continue;
        }
        // Во начало цикла входят только переходы `jump`, и хотя бы один — изнутри цикла.
        let header_predecessors = &predecessors[index];
        let all_jumps = header_predecessors.iter().all(|predecessor| {
            matches!(
                function.blocks[predecessor.0].terminator,
                Terminator::Jump { .. }
            )
        });
        let is_loop = header_predecessors
            .iter()
            .any(|predecessor| dominates(&dominators, index, predecessor.0));
        if !all_jumps || !is_loop {
            continue;
        }
        // Всё, что лежит под началом цикла, лежит под телом или под выходом: пути из тела и
        // из выхода не сходятся снова. Иначе блок схождения видел бы параметры начала, а его
        // не перепишешь ни на копию параметров тела, ни на копию выхода. (Так бывает, когда
        // «началом» кажется проверка внутри тела, например `if` после встраивания `Pop`.)
        let paths_rejoin = (0..function.blocks.len()).any(|other| {
            other != index
                && dominates(&dominators, index, other)
                && !dominates(&dominators, body, other)
                && !dominates(&dominators, exit, other)
        });
        if paths_rejoin {
            continue;
        }
        // Значения начала цикла нужны только ему самому.
        let defined: HashSet<ValueId> = block
            .instructions
            .iter()
            .map(|instruction| instruction.result)
            .collect();
        let used_elsewhere = function
            .blocks
            .iter()
            .enumerate()
            .any(|(other, other_block)| {
                other != index
                    && (other_block.instructions.iter().any(|instruction| {
                        instruction
                            .operation
                            .operands()
                            .iter()
                            .any(|value| defined.contains(value))
                    }) || other_block
                        .terminator
                        .operands()
                        .iter()
                        .any(|value| defined.contains(value)))
            });
        if !used_elsewhere {
            return Some(index);
        }
    }
    None
}

fn rotate(function: &mut Function, header: usize) {
    let dominators = function.immediate_dominators();
    let header_block = function.blocks[header].clone();
    let Terminator::Branch {
        condition,
        if_true,
        if_false,
    } = header_block.terminator
    else {
        unreachable!("кандидат найден по `branch`");
    };
    let header_parameters = header_block.parameters.clone();

    // 1. Тело и выход получают свои копии параметров начала — только тех, что им нужны.
    let mut region_parameters: Vec<(usize, Vec<(usize, ValueId)>)> = Vec::new();
    for target in [if_true.0, if_false.0] {
        let region: Vec<usize> = (0..function.blocks.len())
            .filter(|block| *block != header && dominates(&dominators, target, *block))
            .collect();
        let mut used: HashSet<ValueId> = HashSet::new();
        for block in &region {
            let block = &function.blocks[*block];
            for instruction in &block.instructions {
                used.extend(instruction.operation.operands());
            }
            used.extend(block.terminator.operands());
        }
        let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
        let mut parameters = Vec::new();
        for (position, parameter) in header_parameters.iter().enumerate() {
            if used.contains(parameter) {
                let copy = function.new_value(function.value_type(*parameter).clone());
                function.blocks[target].parameters.push(copy);
                replacements.insert(*parameter, copy);
                parameters.push((position, copy));
            }
        }
        for block in region {
            replace_in_block(&mut function.blocks[block], &replacements);
        }
        region_parameters.push((target, parameters));
    }

    // 2. Каждый вход в начало цикла сам считает условие и сразу переходит в тело или выход.
    let predecessors = function.predecessors()[header].clone();
    for predecessor in predecessors {
        let Terminator::Jump { arguments, .. } = function.blocks[predecessor.0].terminator.clone()
        else {
            unreachable!("в начало цикла входят только `jump`");
        };
        let mut mapping: HashMap<ValueId, ValueId> = header_parameters
            .iter()
            .copied()
            .zip(arguments.iter().copied())
            .collect();
        let mut copied = Vec::with_capacity(header_block.instructions.len());
        for instruction in &header_block.instructions {
            let result = function.new_value(function.value_type(instruction.result).clone());
            let mut operation = instruction.operation.clone();
            visit_operands_mut(&mut operation, |value| {
                if let Some(mapped) = mapping.get(value) {
                    *value = *mapped;
                }
            });
            mapping.insert(instruction.result, result);
            copied.push(Instruction {
                result,
                operation,
                position: instruction.position,
            });
        }
        let mut edges = Vec::new();
        for (target, parameters) in &region_parameters {
            let edge_arguments: Vec<ValueId> = parameters
                .iter()
                .map(|(position, _)| arguments[*position])
                .collect();
            function.blocks.push(Block {
                parameters: Vec::new(),
                instructions: Vec::new(),
                terminator: Terminator::Jump {
                    target: BlockId(*target),
                    arguments: edge_arguments,
                },
                position: None,
            });
            edges.push(BlockId(function.blocks.len() - 1));
        }
        let block = &mut function.blocks[predecessor.0];
        block.instructions.extend(copied);
        block.terminator = Terminator::Branch {
            condition: mapping.get(&condition).copied().unwrap_or(condition),
            if_true: edges[0],
            if_false: edges[1],
        };
    }
    // Начало цикла больше недостижимо; его уберёт упрощение графа блоков.
}

fn replace_in_block(block: &mut Block, replacements: &HashMap<ValueId, ValueId>) {
    let replace = |value: &mut ValueId| {
        if let Some(replacement) = replacements.get(value) {
            *value = *replacement;
        }
    };
    for instruction in &mut block.instructions {
        visit_operands_mut(&mut instruction.operation, replace);
    }
    block.terminator.visit_operands_mut(replace);
}
