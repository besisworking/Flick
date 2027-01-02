//! Проверка эффектов Flick: что функции разрешено делать и что она обещает вызывающим.
//!
//! Эффекты пишутся перед `function` (`realtime`, `may_block`, `touches_hardware`,
//! `compile_time`, `interrupt_handler`), и компилятор проверяет их по всему графу вызовов:
//!
//! - **`realtime`** — работа с ограниченным временем: вызывает только `realtime`-функции,
//!   не ждёт, `while` только с `maximum_iterations`, без `loop` и без рекурсии.
//! - **`interrupt_handler`** — обработчик прерывания: те же ограничения, что у `realtime`.
//! - **`may_block`** — функция может ждать (блокировки, ввод-вывод). Кто её вызывает, тоже
//!   помечен `may_block`: ожидание всегда видно в тексте.
//! - **`touches_hardware`** — функция работает с железом (блок `hardware` или вызов такой же
//!   функции). Вызывающие тоже помечены. Блок `hardware` требует манифеста `hardware_permissions`.
//! - **`compile_time`** — функция, которую может выполнить компилятор: вызывает только
//!   `compile_time`-функции и не трогает железо. Константы вызывают только их.
//! - **Лямбда**: эффекты выводятся по телу и должны укладываться в тип параметра-функции
//!   (`realtime`-параметр принимает только `realtime`-тело); эффекты тела поднимаются
//!   к вызывающему — он ждёт вызов.
//!
//! Встроенные методы (`int64.From`, `AddWrapping`) безопасны везде.

mod checker;
mod effects;
#[cfg(test)]
mod tests;

use diagnostics::Diagnostic;
use name_resolution::{ProgramFile, ResolvedProgram};
use type_checking::TypedProgram;

pub use effects::EffectSet;

/// Проверяет эффекты всей программы. Возвращает сообщения для каждого файла.
pub fn check_effects(
    files: &[ProgramFile],
    program: &ResolvedProgram,
    typed: &TypedProgram,
) -> Vec<Vec<Diagnostic>> {
    let mut checker = checker::EffectChecker::new(files, program, typed);
    checker.collect_functions();
    checker.check_declared_effects();
    checker.check_bodies();
    checker.check_gpu_code();
    checker.check_realtime_recursion();
    checker.check_constants();
    checker.check_contract_implementations();
    checker.finish()
}
