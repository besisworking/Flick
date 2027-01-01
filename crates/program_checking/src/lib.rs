//! Проверка программы целиком: разбор, имена, типы, эффекты, память. Общая для команды
//! `flick` и сервера языка для редакторов — сообщения у них одни и те же.

use std::collections::HashSet;

use diagnostics::{Diagnostic, Severity, has_errors};
use effect_checking::check_effects;
use memory_checking::check_memory;
use name_resolution::{Location, ProgramFile, ResolvedProgram, resolve_names};
use parser::ParsedFile;
use source_files::{FileId, SourceFile};
use type_checking::{TypedProgram, check_types};

mod fixes;
mod upgrade;

pub use upgrade::canonical_upgrades;

/// Проверенная программа: деревья файлов, имена, типы и сообщения каждого файла.
pub struct CheckedProgram {
    pub parsed: Vec<ParsedFile>,
    pub program: ResolvedProgram,
    pub typed: TypedProgram,
    /// Сообщения каждого файла по порядку места — те, что показывает `flick check`.
    pub diagnostics: Vec<Vec<Diagnostic>>,
}

impl CheckedProgram {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|file| has_errors(file))
    }
}

/// Модуль файла по первой значимой строке (`module game`).
pub fn module_of_text(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("//"))
        .and_then(|line| line.strip_prefix("module "))
        .map(str::trim)
}

/// Добавляет стандартную библиотеку. Если программа сама содержит модуль `standard.…` (так
/// проверяется сама библиотека), берётся её версия.
pub fn add_standard_library(source_files: &mut Vec<SourceFile>) {
    let user_modules: HashSet<String> = source_files
        .iter()
        .filter_map(|file| module_of_text(file.text()))
        .map(str::to_string)
        .collect();
    for library_file in standard_library::FILES {
        if standard_library::module_name(library_file)
            .is_some_and(|module| !user_modules.contains(module))
        {
            source_files.push(SourceFile::new(library_file.name, library_file.text));
        }
    }
}

/// Файлы программы для следующих этапов (перевод в IR и т. п.).
pub fn program_files<'a>(
    source_files: &'a [SourceFile],
    parsed: &'a [ParsedFile],
) -> Vec<ProgramFile<'a>> {
    source_files
        .iter()
        .zip(parsed)
        .map(|(source_file, parsed_file)| ProgramFile {
            source_file,
            tree: &parsed_file.tree,
        })
        .collect()
}

/// Проверяет программу из этих файлов.
pub fn check_program(source_files: &[SourceFile]) -> CheckedProgram {
    let parsed: Vec<ParsedFile> = source_files.iter().map(parser::parse).collect();
    let files = program_files(source_files, &parsed);
    let program = resolve_names(&files);
    let typed = check_types(&files, &program);
    let effect_diagnostics = check_effects(&files, &program, &typed);
    // Проверка памяти опирается на типы: при ошибках типов её сообщения были бы ложными.
    let has_type_errors = typed
        .diagnostics
        .iter()
        .chain(&program.diagnostics)
        .any(|file_diagnostics| has_errors(file_diagnostics));
    let memory_diagnostics = if has_type_errors {
        files.iter().map(|_| Vec::new()).collect()
    } else {
        check_memory(&files, &program, &typed)
    };
    let mut diagnostics = Vec::new();
    for (index, parsed_file) in parsed.iter().enumerate() {
        // Если в файле есть синтаксические ошибки, часть кода выпала из дерева, и
        // предупреждения следующих этапов («переменная не используется») были бы ложными.
        let has_syntax_errors = has_errors(&parsed_file.diagnostics);
        let mut file_diagnostics: Vec<Diagnostic> = parsed_file
            .diagnostics
            .iter()
            .chain(
                program.diagnostics[index]
                    .iter()
                    .chain(&typed.diagnostics[index])
                    .chain(&effect_diagnostics[index])
                    .chain(&memory_diagnostics[index])
                    .filter(|diagnostic| {
                        !has_syntax_errors || diagnostic.severity == Severity::Error
                    })
                    // Владелец ресурса нужен и без упоминаний: он держит ресурс до конца
                    // блока, где компилятор его освободит.
                    .filter(|diagnostic| {
                        diagnostic.severity == Severity::Error
                            || !typed.cleanups.owner_declarations.contains(&Location {
                                file: FileId(index),
                                span: diagnostic.span,
                            })
                    }),
            )
            .cloned()
            .collect();
        file_diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
        diagnostics.push(file_diagnostics);
    }
    fixes::attach_fixes(source_files, &parsed, &program, &typed, &mut diagnostics);
    CheckedProgram {
        parsed,
        program,
        typed,
        diagnostics,
    }
}
