//! Компилятор на самом Flick (`compiler/`) против компилятора на Rust — на всех файлах
//! Flick в репозитории и на неправильных текстах, которые проходят ветки ошибок:
//! - лексер на Flick (`flick run compiler -- tokens …`) режет файлы на те же токены и пишет
//!   те же сообщения, что `crates/lexer`;
//! - парсер на Flick (`flick run compiler -- parse …`) строит то же дерево (печать — как у
//!   `flick parse`) и пишет те же сообщения, что `crates/parser`.

use std::path::{Path, PathBuf};
use std::process::Command;

use source_files::SourceFile;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Что сверяется: токены или дерево.
#[derive(Clone, Copy)]
enum Stage {
    Tokens,
    Tree,
}

impl Stage {
    fn command(self) -> &'static str {
        match self {
            Stage::Tokens => "tokens",
            Stage::Tree => "parse",
        }
    }
}

fn source_file_of(path: &Path) -> SourceFile {
    let bytes = std::fs::read(path).expect("файл читается");
    let text = String::from_utf8(bytes).expect("UTF-8");
    SourceFile::new(path.display().to_string(), text)
}

/// Сообщения по одному на строку: `error[код]: текст [начало..конец]` и `  help: подсказка`.
fn render_diagnostics(diagnostics: &[diagnostics::Diagnostic], output: &mut String) {
    for diagnostic in diagnostics {
        let severity = match diagnostic.severity {
            diagnostics::Severity::Error => "error",
            diagnostics::Severity::Warning => "warning",
        };
        output.push_str(&format!(
            "{severity}[{}]: {} [{}..{}]\n",
            diagnostic.code, diagnostic.message, diagnostic.span.start, diagnostic.span.end
        ));
        if let Some(help) = &diagnostic.help {
            output.push_str(&format!("  help: {help}\n"));
        }
    }
}

/// Вывод на Rust в виде, который печатает компилятор на Flick.
fn expected_output(path: &Path, stage: Stage) -> String {
    match stage {
        Stage::Tokens => expected_tokens(path),
        Stage::Tree => {
            let source_file = source_file_of(path);
            let parsed = parser::parse(&source_file);
            let mut output = syntax_tree::render_tree(&parsed.tree);
            render_diagnostics(&parsed.diagnostics, &mut output);
            output
        }
    }
}

/// Вывод лексера на Rust в виде, который печатает лексер на Flick.
fn expected_tokens(path: &Path) -> String {
    let source_file = source_file_of(path);
    let lexed = lexer::tokenize(&source_file);
    let mut output = String::new();
    for token in &lexed.tokens {
        let position = source_file.locate(token.span.start);
        output.push_str(&format!(
            "{:>4}:{:<3} {:<28} {:?}\n",
            position.line,
            position.column,
            format!("{:?}", token.kind),
            source_file.slice(token.span)
        ));
    }
    render_diagnostics(&lexed.diagnostics, &mut output);
    output
}

/// Вывод компилятора на Flick для всех файлов — одним запуском.
fn flick_output(paths: &[PathBuf], stage: Stage) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("run")
        .arg(repository().join("compiler"))
        .arg("--")
        .arg(stage.command())
        .args(paths)
        .output()
        .expect("flick запускается");
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("вывод — UTF-8")
}

/// Сверяет файлы: вывод Flick режется по строкам `== путь`.
fn compare(paths: &[PathBuf], stage: Stage) {
    let shown = flick_output(paths, stage);
    // Строки токенов начинаются с пробелов или цифр, дерева — со слов и отступов,
    // сообщений — с `error`, `warning` и `  help`: `== ` в начале строки бывает только у
    // заголовка файла.
    let mut parts: Vec<String> = Vec::new();
    for line in shown.lines() {
        if line.starts_with("== ") {
            parts.push(String::new());
        } else if let Some(part) = parts.last_mut() {
            part.push_str(line);
            part.push('\n');
        }
    }
    assert_eq!(parts.len(), paths.len(), "у каждого файла свой вывод");
    for (path, tokens) in paths.iter().zip(&parts) {
        let tokens = tokens.as_str();
        let expected = expected_output(path, stage);
        if tokens != expected {
            let line = tokens
                .lines()
                .zip(expected.lines())
                .position(|(flick, rust)| flick != rust)
                .unwrap_or(0);
            panic!(
                "{}: строка {}\n  Flick: {:?}\n  Rust:  {:?}",
                path.display(),
                line + 1,
                tokens.lines().nth(line),
                expected.lines().nth(line)
            );
        }
    }
}

fn flick_files(folder: &Path, found: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(folder)
        .expect("папка читается")
        .map(|entry| entry.expect("запись папки").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            flick_files(&path, found);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "flick")
        {
            found.push(path);
        }
    }
}

fn every_flick_file() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for folder in ["examples", "library", "compiler"] {
        flick_files(&repository().join(folder), &mut paths);
    }
    assert!(paths.len() > 50, "найдено {} файлов", paths.len());
    paths
}

/// Тексты во временной папке `name`: файл на текст.
fn compare_texts(name: &str, texts: &[&str], stage: Stage) {
    let folder = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let paths: Vec<PathBuf> = texts
        .iter()
        .enumerate()
        .map(|(number, text)| {
            let path = folder.join(format!("case{number}.flick"));
            std::fs::write(&path, text).expect("файл пишется");
            path
        })
        .collect();
    compare(&paths, stage);
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn the_flick_lexer_matches_the_rust_lexer_on_every_file() {
    compare(&every_flick_file(), Stage::Tokens);
}

#[test]
fn the_flick_parser_matches_the_rust_parser_on_every_file() {
    compare(&every_flick_file(), Stage::Tree);
}

#[test]
fn the_flick_lexer_reports_the_same_errors() {
    let texts: &[&str] = &[
        "module game\n\tlet x = 1;\r\nlet y = 2\r",
        "/* блок */ x\n/* без конца",
        "let a = \"\\q \\' \\ё \\\u{1b}\"\nlet b = \"нет конца\nlet c = \"\\",
        "let t = $\"{a} }} {{ } {b\nlet u = $\"x {f({1})} y\"\nlet v = $\"{w",
        "0x 0b 0b12 12abc 1_ 1e5 1.5e-3 16..19 0xFFg 1_000 2E+ 3e",
        "привет мир_2 x\u{201C}y\u{201D} # @ ` ' \\ \u{0} \u{1b} \u{7f} ¶",
        "\u{feff}module game\n//// обычный\n/// документ\n// просто\n\n\n",
        "a == b != c <= d >= e << f && g || h ! ~ ^ % => .. . : , [ ] ( ) { }",
    ];
    compare_texts("flick-compiler-lexer", texts, Stage::Tokens);
}

#[test]
fn the_flick_parser_reports_the_same_errors() {
    let cases = include_str!("parser_cases.txt");
    let texts: Vec<&str> = cases.split("\n==== case ====\n").skip(1).collect();
    assert!(texts.len() > 100, "найдено {} текстов", texts.len());
    compare_texts("flick-compiler-parser", &texts, Stage::Tree);
}
