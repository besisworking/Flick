//! Встраивание маленьких функций: вызов заменяется копией тела функции.
//!
//! Вызов стоит дорого не сам по себе, а тем, что за ним оптимизатор не видит: значения
//! уходят в память, аргументы-структуры копируются, свёртка констант и повторные
//! вычисления останавливаются на границе функции. После встраивания `position.Scaled(step)`
//! превращается в несколько команд прямо в цикле.
//!
//! Встраиваются только «листья» — функции без вызовов, не длиннее
//! `MAXIMUM_INLINED_INSTRUCTIONS` команд. Лист не может вызвать сам себя, поэтому
//! бесконечного встраивания не бывает. Функция, в которую встроили все вызовы, сама
//! становится листом и может встроиться на следующем круге.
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

/// Длиннее — копия тела начинает раздувать код больше, чем экономит вызов.
const MAXIMUM_INLINED_INSTRUCTIONS: usize = 40;

/// Встраивает вызовы листьев во все функции. Возвращает номера изменённых функций.
pub fn inline_small_functions(module: &mut Module) -> Vec<FunctionId> {
    let candidates: HashMap<FunctionId, Function> = module
        .functions
        .iter()
        .enumerate()
        .filter(|(_, function)| is_inlinable(function))
        .map(|(index, function)| (FunctionId(index), function.clone()))
        .collect();
    let mut changed = Vec::new();
    for (index, function) in module.functions.iter_mut().enumerate() {
        let caller = FunctionId(index);
        let mut is_changed = false;
        while let Some((block, position, callee)) =
            find_inlinable_call(function, caller, &candidates)
        {
            inline_call(function, block, position, &candidates[&callee]);
            is_changed = true;
        }
        if is_changed {
            changed.push(caller);
        }
    }
    changed
}

fn is_inlinable(function: &Function) -> bool {
    let instruction_count: usize = function
        .blocks
        .iter()
        .map(|block| block.instructions.len())
        .sum();
    let has_calls = function.blocks.iter().any(|block| {
        block
            .instructions
            .iter()
            .any(|instruction| matches!(instruction.operation, Operation::Call { .. }))
    });
    !function.blocks.is_empty() && !has_calls && instruction_count <= MAXIMUM_INLINED_INSTRUCTIONS
}

/// Первый вызов листа: блок, место команды в нём и вызываемая функция.
fn find_inlinable_call(
    function: &Function,
    caller: FunctionId,
    candidates: &HashMap<FunctionId, Function>,
) -> Option<(usize, usize, FunctionId)> {
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (position, instruction) in block.instructions.iter().enumerate() {
            if let Operation::Call {
                function: callee, ..
            } = &instruction.operation
                && *callee != caller
                && candidates.contains_key(callee)
            {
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
            },
        );
    }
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
