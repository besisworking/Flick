//! Проверка памяти Flick (`memory-model-v1.md`, `memory-v1.md`).
//!
//! Работает после проверки типов и гарантирует, что программа не обратится к памяти,
//! которой уже нет, и не изменит данные, которые кто-то в это время читает:
//!
//! - **Данные региона не переживают регион.** Массив из `frame.NewArray(...)` нельзя
//!   сохранить в переменную, объявленную снаружи блока `region frame`, положить в данные
//!   внешнего региона или вернуть из функции. Ссылки идут только «вверх» по дереву регионов:
//!   данные вложенного региона могут хранить данные внешнего, но не наоборот.
//! - **Данные вызывающего принадлежат ему.** В параметр (`exclusive state`) нельзя положить
//!   данные других регионов и других параметров: вызывающий не знает о них.
//! - **Правило C: одна изменяющая ссылка или сколько угодно читающих.** Значение, переданное
//!   как `exclusive`, не может быть передано в тот же вызов ещё раз, под тем же или другим
//!   именем; массив, элементы которого меняет `for (exclusive ...)`, нельзя трогать в теле
//!   цикла.
//! - **Регион только выделяет.** Регион нельзя скопировать, сохранить или вернуть; его можно
//!   передать параметру типа `Region` или выделить в нём память.
//!
//! Ссылок как значений во Flick нет: изменяемые данные передаются параметрами `exclusive`,
//! а массивы — ручками. Поэтому проверка обходится без аннотаций времени жизни: каждое
//! значение помнит, откуда его данные («происхождение»), и этого достаточно.

mod checker;
#[cfg(test)]
mod tests;

use diagnostics::Diagnostic;
use name_resolution::{ProgramFile, ResolvedProgram};
use type_checking::TypedProgram;

/// Проверяет память во всей программе. Возвращает сообщения для каждого файла.
pub fn check_memory(
    files: &[ProgramFile],
    program: &ResolvedProgram,
    typed: &TypedProgram,
) -> Vec<Vec<Diagnostic>> {
    let mut diagnostics: Vec<Vec<Diagnostic>> = files.iter().map(|_| Vec::new()).collect();
    for (index, file) in files.iter().enumerate() {
        if file.tree.module.is_none() {
            continue;
        }
        let file_id = source_files::FileId(index);
        for declaration in checker::function_declarations(&file.tree.items) {
            let mut function = checker::FunctionChecker::new(file_id, program, typed);
            function.check(declaration);
            diagnostics[index].extend(function.into_diagnostics());
        }
    }
    for file_diagnostics in &mut diagnostics {
        file_diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
        file_diagnostics
            .dedup_by(|first, second| first.span == second.span && first.message == second.message);
    }
    diagnostics
}
