//! Оптимизации IR.
//!
//! Каждая оптимизация сохраняет смысл программы, включая остановки (`trap`): операция,
//! которая может остановить программу, не выбрасывается и не вычисляется заранее, если
//! она остановила бы программу.
//!
//! Порядок:
//! 1. **Переменные из памяти в значения** (`memory_to_registers`, «mem2reg»).
//! 2. **Лишние параметры блоков** — те, в которые всегда приходит одно и то же значение.
//! 3. **Свёртка констант**: `2 + 3` → `5`, `branch true` → `jump`.
//! 4. **Повторные вычисления**: второе такое же вычисление берёт ответ первого.
//! 5. **Удаление неиспользуемых значений.**
//! 6. **Упрощение графа блоков.**
//!
//! Шаги 2–6 повторяются, пока что-то меняется (каждый открывает работу другим).
//! В конце значения перенумеровываются подряд.

mod block_parameters;
mod constant_folding;
mod dead_code;
mod memory_to_registers;
mod repeated_computations;
#[cfg(test)]
mod tests;

use intermediate_representation::{Function, Module, simplify_control_flow};

pub use block_parameters::remove_redundant_block_parameters;
pub use constant_folding::fold_constants;
pub use dead_code::remove_dead_code;
pub use memory_to_registers::promote_memory_to_registers;
pub use repeated_computations::remove_repeated_computations;

/// Наибольшее число повторов шагов 2–6: обычно хватает двух-трёх.
const MAXIMUM_ROUNDS: usize = 8;

/// Оптимизирует все функции модуля.
pub fn optimize_module(module: &mut Module) {
    for function in &mut module.functions {
        optimize_function(function);
    }
}

pub fn optimize_function(function: &mut Function) {
    if function.blocks.is_empty() {
        return;
    }
    simplify_control_flow(function);
    promote_memory_to_registers(function);
    for _ in 0..MAXIMUM_ROUNDS {
        let mut is_changed = remove_redundant_block_parameters(function);
        is_changed |= fold_constants(function);
        is_changed |= remove_repeated_computations(function);
        is_changed |= remove_dead_code(function);
        let block_count = function.blocks.len();
        simplify_control_flow(function);
        is_changed |= function.blocks.len() != block_count;
        if !is_changed {
            break;
        }
    }
    function.renumber_values();
}
