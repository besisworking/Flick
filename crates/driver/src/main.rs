//! Команда `flick` — точка входа компилятора.
//!
//! Пока это отладочные команды для проверки первых этапов компилятора:
//! `flick tokens <файл>` показывает токены, `flick parse <файл>` показывает дерево программы,
//! `flick check <путь>` проверяет программу (разбор и анализ имён),
//! `flick names <путь>` показывает, к какому объявлению относится каждое имя.
//! Остальные команды появятся вместе с остальными частями компилятора.

use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use diagnostics::{Diagnostic, Severity, has_errors};
use name_resolution::{ProgramFile, render_resolutions, resolve_names};
use source_files::SourceFile;

const USAGE: &str = "\
flick: the Flick compiler (early development)

Usage:
  flick tokens <file>    print the tokens of a source file (lexer debugging)
  flick parse <file>     print the syntax tree of a source file (parser debugging)
  flick check <path>     check a program: a .flick file or a folder with .flick files
  flick names <path>     print what every name in the program refers to";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.as_slice() {
        [command, path] if command == "tokens" => run_on_file(path, show_tokens),
        [command, path] if command == "parse" => run_on_file(path, show_syntax_tree),
        [command, path] if command == "check" => {
            run_on_program(path, ProgramOutput::DiagnosticsOnly)
        }
        [command, path] if command == "names" => run_on_program(path, ProgramOutput::Names),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

// ----- Команды для одного файла -----

/// Читает файл, выполняет команду, печатает её вывод и сообщения об ошибках.
fn run_on_file(path: &str, command: fn(&SourceFile) -> (String, Vec<Diagnostic>)) -> ExitCode {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::from(2);
        }
    };

    let source_file = SourceFile::new(path, text);
    let (output, diagnostics) = command(&source_file);

    if let Some(exit_code) = print_to_standard_output(&output) {
        return exit_code;
    }

    for diagnostic in &diagnostics {
        eprintln!("\n{}", diagnostic.render(&source_file));
    }

    if has_errors(&diagnostics) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn show_tokens(source_file: &SourceFile) -> (String, Vec<Diagnostic>) {
    let lexed_file = lexer::tokenize(source_file);

    let mut output = String::new();
    for token in &lexed_file.tokens {
        let position = source_file.locate(token.span.start);
        output.push_str(&format!(
            "{:>4}:{:<3} {:<28} {:?}\n",
            position.line,
            position.column,
            format!("{:?}", token.kind),
            source_file.slice(token.span)
        ));
    }
    (output, lexed_file.diagnostics)
}

fn show_syntax_tree(source_file: &SourceFile) -> (String, Vec<Diagnostic>) {
    let parsed_file = parser::parse(source_file);
    (
        syntax_tree::render_tree(&parsed_file.tree),
        parsed_file.diagnostics,
    )
}

// ----- Команды для всей программы -----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProgramOutput {
    DiagnosticsOnly,
    Names,
}

/// Разбирает все файлы программы, анализирует имена и печатает сообщения обо всех файлах.
fn run_on_program(path: &str, output_kind: ProgramOutput) -> ExitCode {
    let file_paths = match collect_source_paths(Path::new(path)) {
        Ok(file_paths) => file_paths,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::from(2);
        }
    };
    if file_paths.is_empty() {
        eprintln!("error: there are no `.flick` files in `{path}`");
        return ExitCode::from(2);
    }

    let mut source_files = Vec::new();
    for file_path in &file_paths {
        match std::fs::read_to_string(file_path) {
            Ok(text) => source_files.push(SourceFile::new(file_path.display().to_string(), text)),
            Err(error) => {
                eprintln!("error: cannot read `{}`: {error}", file_path.display());
                return ExitCode::from(2);
            }
        }
    }

    let parsed_files: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    let program_files: Vec<ProgramFile> = source_files
        .iter()
        .zip(&parsed_files)
        .map(|(source_file, parsed_file)| ProgramFile {
            source_file,
            tree: &parsed_file.tree,
        })
        .collect();
    let program = resolve_names(&program_files);

    if output_kind == ProgramOutput::Names
        && let Some(exit_code) =
            print_to_standard_output(&render_resolutions(&program, &program_files))
    {
        return exit_code;
    }

    let mut error_count = 0;
    let mut warning_count = 0;
    for (index, source_file) in source_files.iter().enumerate() {
        // Если в файле есть синтаксические ошибки, часть кода выпала из дерева, и предупреждения
        // анализа имён (например, «переменная не используется») были бы ложными.
        let has_syntax_errors = has_errors(&parsed_files[index].diagnostics);
        let mut diagnostics: Vec<&Diagnostic> =
            parsed_files[index]
                .diagnostics
                .iter()
                .chain(program.diagnostics[index].iter().filter(|diagnostic| {
                    !has_syntax_errors || diagnostic.severity == Severity::Error
                }))
                .collect();
        diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
        for diagnostic in diagnostics {
            eprintln!("\n{}", diagnostic.render(source_file));
            match diagnostic.severity {
                Severity::Error => error_count += 1,
                Severity::Warning => warning_count += 1,
            }
        }
    }

    let file_word = if source_files.len() == 1 {
        "file"
    } else {
        "files"
    };
    eprintln!(
        "\nchecked {} {file_word}: {error_count} error(s), {warning_count} warning(s)",
        source_files.len()
    );
    if error_count > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Файл `.flick` или все файлы `.flick` в папке и её подпапках, в алфавитном порядке.
fn collect_source_paths(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut file_paths = Vec::new();
    let mut folders = vec![path.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry_path = entry?.path();
            if entry_path.is_dir() {
                folders.push(entry_path);
            } else if entry_path
                .extension()
                .is_some_and(|extension| extension == "flick")
            {
                file_paths.push(entry_path);
            }
        }
    }
    file_paths.sort();
    Ok(file_paths)
}

/// Печатает текст. Возвращает код завершения, если печатать дальше нет смысла.
fn print_to_standard_output(text: &str) -> Option<ExitCode> {
    let mut output = BufWriter::new(std::io::stdout().lock());
    match output
        .write_all(text.as_bytes())
        .and_then(|()| output.flush())
    {
        Ok(()) => None,
        // Читатель закрыл трубу (например, `flick tokens file | head`): это не ошибка.
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Some(ExitCode::SUCCESS),
        Err(error) => {
            eprintln!("error: cannot write the output: {error}");
            Some(ExitCode::from(2))
        }
    }
}
