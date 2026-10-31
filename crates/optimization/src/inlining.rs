//! Встраивание функций: вызов заменяется копией тела функции.
//!
//! Вызов стоит дорого не сам по себе, а тем, что за ним оптимизатор не видит: значения
//! уходят в память, аргументы-структуры копируются, свёртка констант и повторные
//! вычисления останавливаются на границе функции. После встраивания `position.Scaled(step)`
//! превращается в несколько команд прямо в цикле.
//!
//! Что встраивается (функция не должна быть рекурсивной — ни прямо, ни через другие:
//! это видно по графу вызовов, поэтому встраивание всегда кончается):
//! - короткая функция (до `SMALL_FUNCTION` команд) — везде;
//! - функция средней длины (до `LOOP_FUNCTION`) — если вызов стоит в цикле: там вызов
//!   повторяется много раз, и выигрыш больше, чем рост кода;
//! - функция с единственным местом вызова во всей программе (до `SINGLE_CALL_FUNCTION`) —
//!   копия не раздувает код, она просто занимает место вызова.
//!
//! Вызывающая функция не растёт больше `MAXIMUM_CALLER` команд.
//!
//! Как устроено (вызов `v7 = call f(v1, v2)` в блоке `block3`):
//! - команды после вызова и переход блока переезжают в новый блок-продолжение;
//!   его параметр — сам `v7` (так все места, где `v7` уже используется, остаются верны);
//! - блоки `f` копируются с новыми номерами значений; `block3` переходит во вход копии
//!   с аргументами `v1, v2`;
//! - каждый `return x` копии становится переходом в продолжение с `x`.
//!
//! Смысл программы не меняется: те же команды выполняются в том же порядке, остановки
//! (`trap`) остаются на своих местах.

use std::collections::HashMap;

use intermediate_representation::{
    Block, BlockId, Constant, Function, FunctionId, Instruction, IrType, Module, Operation,
    Terminator, ValueId, visit_operands_mut,
};

/// Встраивается везде: копия почти не больше самого вызова с подготовкой аргументов.
const SMALL_FUNCTION: usize = 40;
/// Встраивается в циклах.
const LOOP_FUNCTION: usize = 160;
/// Встраивается, если это единственное место вызова.
const SINGLE_CALL_FUNCTION: usize = 600;
/// Больше вызывающая функция не растёт: длинное тело хуже для кэша команд и медленнее
/// собирается.
const MAXIMUM_CALLER: usize = 4000;

/// Встраивает вызовы в нужные функции (`needed`; места вызова считаются только в них).
/// Возвращает номера изменённых функций.
pub fn inline_small_functions(module: &mut Module, needed: &[bool]) -> Vec<FunctionId> {
    let callees: Vec<Vec<usize>> = module
        .functions
        .iter()
        .enumerate()
        .map(|(index, function)| {
            if needed[index] {
                called_functions(function)
            } else {
                Vec::new()
            }
        })
        .collect();
    let recursive = in_cycles(&callees);
    let mut call_sites = vec![0usize; module.functions.len()];
    for called in &callees {
        for callee in called {
            call_sites[*callee] += 1;
        }
    }
    let candidates: HashMap<FunctionId, Candidate> = module
        .functions
        .iter()
        .enumerate()
        .filter(|(index, function)| !recursive[*index] && !function.blocks.is_empty())
        .filter_map(|(index, function)| {
            let size = instruction_count(function);
            let limit = if call_sites[index] == 1 {
                SINGLE_CALL_FUNCTION
            } else {
                LOOP_FUNCTION
            };
            (size <= limit).then(|| {
                (
                    FunctionId(index),
                    Candidate {
                        body: function.clone(),
                        size,
                        is_single_call: call_sites[index] == 1,
                    },
                )
            })
        })
        .collect();
    let mut changed = Vec::new();
    for (index, function) in module.functions.iter_mut().enumerate() {
        if !needed[index] {
            continue;
        }
        let caller = FunctionId(index);
        let mut is_changed = false;
        while let Some((block, position, callee)) =
            find_inlinable_call(function, caller, &candidates)
        {
            inline_call(function, block, position, &candidates[&callee].body);
            is_changed = true;
        }
        if is_changed {
            changed.push(caller);
        }
    }
    changed
}

/// Функция, которую можно встроить: её тело на начало круга и длина.
struct Candidate {
    body: Function,
    size: usize,
    is_single_call: bool,
}

fn instruction_count(function: &Function) -> usize {
    function
        .blocks
        .iter()
        .map(|block| block.instructions.len())
        .sum()
}

/// Номера всех вызванных функций (с повторами: каждое место вызова отдельно).
fn called_functions(function: &Function) -> Vec<usize> {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter_map(|instruction| match &instruction.operation {
            Operation::Call { function, .. } => Some(function.0),
            _ => None,
        })
        .collect()
}

/// Какие узлы графа лежат на цикле (компонента сильной связности из нескольких узлов
/// или петля). Алгоритм Тарьяна без рекурсии: граф бывает глубоким.
pub(crate) fn in_cycles(successors: &[Vec<usize>]) -> Vec<bool> {
    let count = successors.len();
    let mut order = vec![usize::MAX; count];
    let mut lowest = vec![0usize; count];
    let mut on_stack = vec![false; count];
    let mut stack = Vec::new();
    let mut result = vec![false; count];
    let mut next_order = 0;
    for start in 0..count {
        if order[start] != usize::MAX {
            continue;
        }
        // Кадр обхода: узел и номер следующего соседа.
        let mut frames = vec![(start, 0usize)];
        order[start] = next_order;
        lowest[start] = next_order;
        next_order += 1;
        stack.push(start);
        on_stack[start] = true;
        while let Some(&mut (node, ref mut next)) = frames.last_mut() {
            if let Some(&neighbour) = successors[node].get(*next) {
                *next += 1;
                if neighbour == node {
                    result[node] = true;
                }
                if order[neighbour] == usize::MAX {
                    order[neighbour] = next_order;
                    lowest[neighbour] = next_order;
                    next_order += 1;
                    stack.push(neighbour);
                    on_stack[neighbour] = true;
                    frames.push((neighbour, 0));
                } else if on_stack[neighbour] {
                    lowest[node] = lowest[node].min(order[neighbour]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                lowest[parent] = lowest[parent].min(lowest[node]);
            }
            if lowest[node] == order[node] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                if component.len() > 1 {
                    for member in component {
                        result[member] = true;
                    }
                }
            }
        }
    }
    result
}

/// Блоки, лежащие в цикле функции.
fn blocks_in_loops(function: &Function) -> Vec<bool> {
    let successors: Vec<Vec<usize>> = function
        .blocks
        .iter()
        .map(|block| {
            block
                .terminator
                .targets()
                .into_iter()
                .map(|target| target.0)
                .collect()
        })
        .collect();
    in_cycles(&successors)
}

/// Первый вызов, который стоит встроить: блок, место команды в нём и вызываемая функция.
fn find_inlinable_call(
    function: &Function,
    caller: FunctionId,
    candidates: &HashMap<FunctionId, Candidate>,
) -> Option<(usize, usize, FunctionId)> {
    let caller_size = instruction_count(function);
    let mut loops: Option<Vec<bool>> = None;
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (position, instruction) in block.instructions.iter().enumerate() {
            let Operation::Call {
                function: callee, ..
            } = &instruction.operation
            else {
                continue;
            };
            let Some(candidate) = candidates.get(callee) else {
                continue;
            };
            if *callee == caller || caller_size + candidate.size > MAXIMUM_CALLER {
                continue;
            }
            let worth_it = candidate.size <= SMALL_FUNCTION
                || candidate.is_single_call
                || loops.get_or_insert_with(|| blocks_in_loops(function))[block_index];
            if worth_it {
                return Some((block_index, position, *callee));
            }
        }
    }
    None
}

fn inline_call(function: &mut Function, block: usize, position: usize, callee: &Function) {
    let mut tail = function.blocks[block].instructions.split_off(position);
    let call = tail.remove(0);
    let Operation::Call { arguments, .. } = call.operation else {
        unreachable!("на этом месте найден вызов");
    };
    let result = call.result;
    let returns_value = callee.return_type != IrType::Unit;

    // Продолжение: всё, что шло после вызова. У функции без результата `v7` — `unit`,
    // и его определяет константа (на случай, если `v7` где-то упомянут).
    let continuation = BlockId(function.blocks.len());
    let callee_entry = BlockId(function.blocks.len() + 1);
    if !returns_value {
        tail.insert(
            0,
            Instruction {
                result,
                operation: Operation::Constant(Constant::Unit),
                position: None,
            },
        );
    }
    let old_position = function.blocks[block].position;
    let old_terminator = std::mem::replace(
        &mut function.blocks[block].terminator,
        Terminator::Jump {
            target: callee_entry,
            arguments,
        },
    );
    function.blocks.push(Block {
        parameters: if returns_value {
            vec![result]
        } else {
            Vec::new()
        },
        instructions: tail,
        terminator: old_terminator,
        position: old_position,
    });

    // Копия тела: новые номера значений и блоков.
    let value_map: Vec<ValueId> = callee
        .value_types
        .iter()
        .map(|value_type| {
            function.value_types.push(value_type.clone());
            ValueId(function.value_types.len() - 1)
        })
        .collect();
    let map_value = |value: &mut ValueId| *value = value_map[value.0];
    let block_offset = callee_entry.0;
    for callee_block in &callee.blocks {
        let mut copied = callee_block.clone();
        copied.parameters.iter_mut().for_each(map_value);
        for instruction in &mut copied.instructions {
            map_value(&mut instruction.result);
            visit_operands_mut(&mut instruction.operation, map_value);
        }
        copied.terminator.visit_operands_mut(map_value);
        for target in copied.terminator.targets_mut() {
            target.0 += block_offset;
        }
        if let Terminator::Return(value) = &copied.terminator {
            copied.terminator = Terminator::Jump {
                target: continuation,
                arguments: value.iter().copied().filter(|_| returns_value).collect(),
            };
        }
        function.blocks.push(copied);
    }
}
