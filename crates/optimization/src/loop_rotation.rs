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
//!
//! Цикл с двумя выходами в одно место (`while (count < 64 && x * x + y * y <= 4.0)`)
//! сначала готовится: переход из начала в выход получает свой блок, а блок, где выходы
//! сходятся, получает параметры начала, которые ему нужны, явно — от каждого выхода.
//! Тогда пути из тела и из выхода сходятся только в блоке, который параметров начала
//! не видит, и цикл поворачивается как обычно: проверка счёта — в конце шага.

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
    let mut tried: HashSet<usize> = HashSet::new();
    while let Some(header) = find_rotatable_header(function, &tried) {
        tried.insert(header);
        is_changed |= separate_exits(function, header);
        if paths_rejoin_seeing_header(function, header) {
            continue;
        }
        rotate(function, header);
        is_changed = true;
    }
    is_changed
}

/// Новый блок `jump target(arguments)` вместо прямого перехода `from → target` в ветвлении.
fn split_edge(function: &mut Function, from: usize, target: BlockId, arguments: Vec<ValueId>) {
    function.blocks.push(Block {
        parameters: Vec::new(),
        instructions: Vec::new(),
        terminator: Terminator::Jump { target, arguments },
        position: None,
    });
    let edge = BlockId(function.blocks.len() - 1);
    for destination in function.blocks[from].terminator.targets_mut() {
        if *destination == target {
            *destination = edge;
        }
    }
}

/// Готовит цикл с выходом, в который приходят и из других мест: переходы из начала в
/// тело и в выход получают свои блоки; блок, где пути снова сходятся и который видит
/// параметры начала, получает их явно (каждый вход передаёт свои). Возвращает `true`,
/// если что-то изменилось.
fn separate_exits(function: &mut Function, header: usize) -> bool {
    let Terminator::Branch {
        if_true, if_false, ..
    } = function.blocks[header].terminator
    else {
        return false;
    };
    let predecessors = function.predecessors();
    let mut is_changed = false;
    for target in [if_true, if_false] {
        if predecessors[target.0].len() != 1 {
            split_edge(function, header, target, Vec::new());
            is_changed = true;
        }
    }
    let Terminator::Branch {
        if_true: body,
        if_false: exit,
        ..
    } = function.blocks[header].terminator
    else {
        return is_changed;
    };
    let dominators = function.immediate_dominators();
    let rejoined = rejoined_blocks(function, &dominators, header, body.0, exit.0);
    let parameters = function.blocks[header].parameters.clone();
    let seen: Vec<ValueId> = parameters
        .iter()
        .copied()
        .filter(|parameter| {
            rejoined
                .iter()
                .any(|block| block_uses(&function.blocks[*block], *parameter))
        })
        .collect();
    if seen.is_empty() {
        return is_changed;
    }
    // Один вход в сходящиеся блоки, и он — над всеми ними.
    let predecessors = function.predecessors();
    let entries: Vec<usize> = rejoined
        .iter()
        .copied()
        .filter(|block| {
            predecessors[*block]
                .iter()
                .any(|predecessor| !rejoined.contains(&predecessor.0))
        })
        .collect();
    let [merge] = entries.as_slice() else {
        return is_changed;
    };
    let merge = *merge;
    if !rejoined
        .iter()
        .all(|block| dominates(&dominators, merge, *block))
        || !function.blocks[merge].parameters.is_empty()
        || predecessors[merge]
            .iter()
            .any(|predecessor| rejoined.contains(&predecessor.0))
    {
        return is_changed;
    }
    // Параметры начала — параметрами блока схождения.
    let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
    for parameter in &seen {
        let copy = function.new_value(function.value_type(*parameter).clone());
        function.blocks[merge].parameters.push(copy);
        replacements.insert(*parameter, copy);
    }
    let mut incoming: Vec<usize> = predecessors[merge]
        .iter()
        .map(|predecessor| predecessor.0)
        .collect();
    incoming.dedup();
    for predecessor in incoming {
        match &mut function.blocks[predecessor].terminator {
            Terminator::Jump { arguments, .. } => arguments.extend(seen.iter().copied()),
            _ => split_edge(function, predecessor, BlockId(merge), seen.clone()),
        }
    }
    for block in rejoined {
        replace_in_block(&mut function.blocks[block], &replacements);
    }
    true
}

/// Блоки под началом цикла, которые не под телом и не под выходом: там пути сходятся.
fn rejoined_blocks(
    function: &Function,
    dominators: &[Option<BlockId>],
    header: usize,
    body: usize,
    exit: usize,
) -> Vec<usize> {
    (0..function.blocks.len())
        .filter(|other| {
            *other != header
                && dominates(dominators, header, *other)
                && !dominates(dominators, body, *other)
                && !dominates(dominators, exit, *other)
        })
        .collect()
}

/// Читает ли блок значение (командами или переходом).
fn block_uses(block: &Block, value: ValueId) -> bool {
    block
        .instructions
        .iter()
        .any(|instruction| instruction.operation.operands().contains(&value))
        || block.terminator.operands().contains(&value)
}

/// Можно ли повернуть подготовленный цикл: тело и выход входят только из начала, а пути
/// из них если и сходятся, то в блоках, которые параметров начала не видят (их не
/// перепишешь ни на копию параметров тела, ни на копию выхода).
fn paths_rejoin_seeing_header(function: &Function, header: usize) -> bool {
    let Terminator::Branch {
        if_true, if_false, ..
    } = function.blocks[header].terminator
    else {
        return true;
    };
    let predecessors = function.predecessors();
    if predecessors[if_true.0].len() != 1 || predecessors[if_false.0].len() != 1 {
        return true;
    }
    let dominators = function.immediate_dominators();
    let parameters = &function.blocks[header].parameters;
    rejoined_blocks(function, &dominators, header, if_true.0, if_false.0)
        .iter()
        .any(|block| {
            parameters
                .iter()
                .any(|parameter| block_uses(&function.blocks[*block], *parameter))
        })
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

fn find_rotatable_header(function: &Function, tried: &HashSet<usize>) -> Option<usize> {
    let predecessors = function.predecessors();
    let dominators = function.immediate_dominators();
    for (index, block) in function.blocks.iter().enumerate().skip(1) {
        if tried.contains(&index) || block.instructions.len() > MAXIMUM_HEADER_INSTRUCTIONS {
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
