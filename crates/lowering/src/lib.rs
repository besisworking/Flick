//! Перевод проверенной программы в IR (`intermediate_representation`).
//!
//! Работает после всех проверок и рассчитывает, что ошибок в программе нет.
//!
//! - **Обобщения разворачиваются.** Для каждого набора типов создаётся своя копия функции
//!   (`Max<float32>`), структуры и перечисления (`Option<int32>`). Копии создаются по мере
//!   того, как встречаются вызовы: сначала переводятся все необобщённые функции.
//! - **`distinct`-типы и псевдонимы исчезают:** `Nanoseconds` становится `u64`.
//! - **Изменяемое живёт в памяти.** Переменные `var` и `mutable`, параметры `owned` получают
//!   место в памяти функции (`stack_slot`). Параметр `exclusive` и `exclusive this`
//!   передаются указателем: изменения видит вызывающий. Остальное — значения SSA.
//! - **После перевода граф блоков упрощается** (`simplify_module`): пустые и недостижимые
//!   блоки убираются, цепочки склеиваются.

mod expressions;
mod lowerer;
mod patterns;
mod registers;
mod statements;
#[cfg(test)]
mod tests;

use diagnostics::Diagnostic;
use intermediate_representation::Module;
use name_resolution::{ProgramFile, ResolvedProgram};
use type_checking::TypedProgram;

/// Результат перевода: модуль IR и сообщения о том, что IR пока не умеет.
#[derive(Debug)]
pub struct LoweredProgram {
    pub module: Module,
    /// Проверки (`test Name { ... }`) в порядке объявления: их запускает `flick test`.
    pub tests: Vec<intermediate_representation::FunctionId>,
    pub diagnostics: Vec<Vec<Diagnostic>>,
}

/// Переводит программу в IR. Вызывать только для программы без ошибок.
pub fn lower_program(
    files: &[ProgramFile],
    program: &ResolvedProgram,
    typed: &TypedProgram,
) -> LoweredProgram {
    let mut lowerer = lowerer::Lowerer::new(files, program, typed);
    lowerer.collect_declarations();
    lowerer.lower_all();
    let mut lowered = lowerer.finish();
    intermediate_representation::simplify_module(&mut lowered.module);
    lowered
}
