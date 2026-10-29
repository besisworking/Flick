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
    let declarations: Vec<(usize, &syntax_tree::FunctionDeclaration)> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.tree.module.is_some())
        .flat_map(|(index, file)| {
            checker::function_declarations(&file.tree.items)
                .into_iter()
                .map(move |declaration| (index, declaration))
        })
        .collect();
    let symbol_of = |index: usize, declaration: &syntax_tree::FunctionDeclaration| {
        let location = name_resolution::Location {
            file: source_files::FileId(index),
            span: declaration.name.span,
        };
        match program.resolutions.get(&location) {
            Some(name_resolution::Resolution::Declaration(symbol)) => Some(*symbol),
            _ => None,
        }
    };

    // Обязательства функций зависят от обязательств вызываемых: считаем, пока они растут
    // (каждый круг только добавляет пары, а пар конечное число).
    let mut summaries = checker::Summaries {
        declared: declarations
            .iter()
            .filter_map(|&(index, declaration)| symbol_of(index, declaration))
            .collect(),
        ..checker::Summaries::default()
    };
    loop {
        let mut grown = summaries.clone();
        for &(index, declaration) in &declarations {
            let mut function = checker::FunctionChecker::new(
                source_files::FileId(index),
                program,
                typed,
                &summaries,
            );
            function.check(declaration);
            if let Some(symbol) = symbol_of(index, declaration) {
                if !function.requirements().is_empty() {
                    grown
                        .requirements
                        .entry(symbol)
                        .or_default()
                        .extend(function.requirements().iter().copied());
                }
                if !function.results().is_empty() {
                    grown
                        .results
                        .entry(symbol)
                        .or_default()
                        .extend(function.results().iter().copied());
                }
            }
        }
        // Вызов через контракт может прийти в любой метод, который его выполняет.
        for (contract_method, implementations) in &typed.contract_implementations {
            let union: Vec<(usize, usize)> = implementations
                .iter()
                .filter_map(|implementation| grown.requirements.get(implementation))
                .flat_map(|pairs| pairs.iter().copied())
                .collect();
            if !union.is_empty() {
                grown
                    .requirements
                    .entry(*contract_method)
                    .or_default()
                    .extend(union);
            }
        }
        if grown == summaries {
            break;
        }
        summaries = grown;
    }

    let mut diagnostics: Vec<Vec<Diagnostic>> = files.iter().map(|_| Vec::new()).collect();
    for &(index, declaration) in &declarations {
        let mut function =
            checker::FunctionChecker::new(source_files::FileId(index), program, typed, &summaries);
        function.check(declaration);
        diagnostics[index].extend(function.into_diagnostics());
    }
    for file_diagnostics in &mut diagnostics {
        file_diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
        file_diagnostics
            .dedup_by(|first, second| first.span == second.span && first.message == second.message);
    }
    diagnostics
}
