//! Коды сообщений: у каждого кода есть объяснение для `flick explain`, пример в объяснении
//! действительно даёт этот код, исправленный пример проходит проверку без сообщений, каждый
//! код где-то выдаётся компилятором, а `flick check --json` пишет сообщения в обещанном виде.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use diagnostics::{Code, Diagnostic, codes};
use language_server::json::{self, Json};
use source_files::SourceFile;

/// Коды без примеров: программы, которая их даёт, сегодня нет (так и сказано в объяснении).
const CODES_WITHOUT_EXAMPLES: &[Code] = &[codes::NOT_SUPPORTED_YET];

/// Заголовки разделов `## код` по порядку.
fn section_names() -> Vec<String> {
    codes::EXPLANATIONS
        .lines()
        .filter_map(|line| line.strip_prefix("## "))
        .map(|name| name.trim().to_string())
        .collect()
}

#[test]
fn every_code_has_one_explanation_in_the_order_of_the_list() {
    let names: Vec<&str> = codes::ALL.iter().map(|code| code.name()).collect();
    assert_eq!(section_names(), names);
    let distinct: BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(distinct.len(), names.len(), "коды не повторяются");
    for code in codes::ALL {
        assert!(
            code.name()
                .chars()
                .all(|character| character.is_ascii_lowercase() || character == '-'),
            "код `{code}` пишется строчными буквами через дефис"
        );
        let summary = code.summary();
        assert!(
            summary.len() > 15 && summary.len() < 120 && summary.ends_with('.'),
            "у `{code}` объяснение начинается коротким предложением: {summary:?}"
        );
    }
}

/// Блоки ```flick … ``` объяснения.
fn example_blocks(explanation: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in explanation.lines() {
        match (&mut current, line) {
            (None, "```flick") => current = Some(Vec::new()),
            (Some(block), "```") => {
                blocks.push(block.join("\n"));
                current = None;
            }
            (Some(block), _) => block.push(line),
            (None, _) => {}
        }
    }
    blocks
}

/// Файлы примера: строка `// file: имя.flick` начинает следующий файл; `⇥` — табуляция,
/// `␍` — возврат каретки.
fn example_files(block: &str) -> Vec<SourceFile> {
    let block = block.replace('⇥', "\t").replace('␍', "\r");
    let mut files = Vec::new();
    let mut name = "example.flick".to_string();
    let mut lines: Vec<&str> = Vec::new();
    for line in block.lines() {
        if let Some(next) = line.strip_prefix("// file: ") {
            files.push(SourceFile::new(name, lines.join("\n") + "\n"));
            name = next.trim().to_string();
            lines.clear();
        } else {
            lines.push(line);
        }
    }
    files.push(SourceFile::new(name, lines.join("\n") + "\n"));
    files
}

/// Все сообщения программы: проверки и, если ошибок нет, перевода в IR.
fn example_diagnostics(block: &str) -> Vec<Diagnostic> {
    let mut source_files = example_files(block);
    let user_file_count = source_files.len();
    program_checking::add_standard_library(&mut source_files);
    let checked = program_checking::check_program(&source_files);
    let mut found: Vec<Diagnostic> = checked.diagnostics[..user_file_count].concat();
    if !checked.has_errors() {
        let files = program_checking::program_files(&source_files, &checked.parsed);
        let lowered = lowering::lower_program(&files, &checked.program, &checked.typed);
        found.extend(lowered.diagnostics.into_iter().flatten());
    }
    found
}

#[test]
fn examples_of_explanations_show_the_code_and_its_fix() {
    let mut failures = Vec::new();
    for &code in codes::ALL {
        let blocks = example_blocks(code.explanation());
        if CODES_WITHOUT_EXAMPLES.contains(&code) {
            assert!(blocks.is_empty(), "у `{code}` нет примеров");
            continue;
        }
        let [wrong, right] = blocks.as_slice() else {
            failures.push(format!("{code}: нужно два примера, а их {}", blocks.len()));
            continue;
        };
        let wrong_codes: Vec<Code> = example_diagnostics(wrong)
            .iter()
            .map(|diagnostic| diagnostic.code)
            .collect();
        if !wrong_codes.contains(&code) {
            failures.push(format!(
                "{code}: первый пример не даёт этот код, а даёт {wrong_codes:?}"
            ));
        }
        let right_messages: Vec<String> = example_diagnostics(right)
            .iter()
            .map(|diagnostic| format!("[{}] {}", diagnostic.code, diagnostic.message))
            .collect();
        if !right_messages.is_empty() {
            failures.push(format!(
                "{code}: исправленный пример даёт сообщения {right_messages:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Все файлы `.rs` в `src` пакетов компилятора.
fn compiler_sources() -> Vec<PathBuf> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut pending = vec![crates];
    let mut files = Vec::new();
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).expect("папка читается") {
            let path = entry.expect("запись папки").path();
            let is_tests = path.file_name().is_some_and(|name| name == "tests");
            if path.is_dir() && !is_tests && !path.ends_with("diagnostics") {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs")
                && path.components().any(|part| part.as_os_str() == "src")
            {
                files.push(path);
            }
        }
    }
    files
}

#[test]
fn every_code_is_given_by_the_compiler() {
    let sources: String = compiler_sources()
        .iter()
        .map(|path| std::fs::read_to_string(path).expect("файл читается"))
        .collect();
    let codes_source = include_str!("../../diagnostics/src/codes.rs");
    let unused: Vec<&str> = codes_source
        .lines()
        .filter_map(|line| line.trim().split_once(" = \""))
        .map(|(constant, _)| constant)
        .filter(|constant| !sources.contains(&format!("codes::{constant}")))
        .collect();
    assert!(
        unused.is_empty(),
        "коды, которых компилятор не выдаёт: {unused:?}"
    );
}

/// Запускает `flick` с аргументами в папке с одним файлом `main.flick`.
fn run_flick(test_name: &str, text: &str, arguments: &[&str]) -> (String, String, i32) {
    let folder =
        std::env::temp_dir().join(format!("flick-codes-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let file = folder.join("main.flick");
    std::fs::write(&file, text).expect("файл пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(arguments)
        .arg(&file)
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().unwrap_or(-1),
    )
}

fn number(value: &Json, path: &[&str]) -> usize {
    value
        .at(path)
        .and_then(Json::as_index)
        .unwrap_or_else(|| panic!("число {path:?} в {value:?}"))
}

fn text<'a>(value: &'a Json, path: &[&str]) -> &'a str {
    value
        .at(path)
        .and_then(Json::as_text)
        .unwrap_or_else(|| panic!("текст {path:?} в {value:?}"))
}

#[test]
fn check_json_reports_every_message_with_code_place_help_and_fixes() {
    let program =
        "module game\n\nfunction int32 Answer()\n{\n    let five = 5;\n    return fiv\n}\n";
    let (output, errors, status) = run_flick("json", program, &["check", "--json"]);
    assert_eq!(status, 1, "есть ошибки: {errors}");
    assert!(errors.is_empty(), "всё — на стандартный вывод: {errors}");
    let report = json::parse(&output).expect("вывод — JSON");
    assert_eq!(number(&report, &["errors"]), 1);
    assert_eq!(number(&report, &["warnings"]), 2);
    assert!(number(&report, &["files"]) >= 1);
    let Some(Json::Array(diagnostics)) = report.get("diagnostics") else {
        panic!("список сообщений: {report:?}");
    };
    assert_eq!(diagnostics.len(), 3);
    let by_code = |code: &str| {
        diagnostics
            .iter()
            .find(|diagnostic| text(diagnostic, &["code"]) == code)
            .unwrap_or_else(|| panic!("нет сообщения `{code}`: {report:?}"))
    };

    let semicolon = by_code("semicolon");
    assert_eq!(text(semicolon, &["severity"]), "warning");
    assert!(text(semicolon, &["file"]).ends_with("main.flick"));
    assert_eq!(number(semicolon, &["start", "line"]), 5);
    assert_eq!(number(semicolon, &["start", "column"]), 17);
    let offset = program.find(';').expect("в программе есть `;`");
    assert_eq!(number(semicolon, &["start", "offset"]), offset);
    assert_eq!(number(semicolon, &["end", "offset"]), offset + 1);
    assert_eq!(
        text(semicolon, &["message"]),
        "Flick does not use semicolons"
    );
    assert!(text(semicolon, &["help"]).contains("remove the `;`"));
    let Some(Json::Array(fixes)) = semicolon.get("fixes") else {
        panic!("исправления: {semicolon:?}");
    };
    assert_eq!(fixes.len(), 1);
    assert_eq!(text(&fixes[0], &["description"]), "remove the `;`");
    let Some(Json::Array(edits)) = fixes[0].get("edits") else {
        panic!("замены: {:?}", fixes[0]);
    };
    assert_eq!(edits.len(), 1);
    assert_eq!(number(&edits[0], &["start", "offset"]), offset);
    assert_eq!(number(&edits[0], &["end", "offset"]), offset + 1);
    assert_eq!(text(&edits[0], &["replacement"]), "");

    let unknown = by_code("unknown-name");
    assert_eq!(number(unknown, &["start", "line"]), 6);
    assert_eq!(number(unknown, &["start", "column"]), 12);
    assert_eq!(
        unknown.get("help"),
        Some(&Json::text("did you mean `five`?"))
    );
    assert_eq!(unknown.get("fixes"), Some(&Json::Array(Vec::new())));
}

#[test]
fn check_json_of_a_clean_program_has_no_messages() {
    let program = "module game\n\nfunction int32 Five()\n{\n    return 5\n}\n";
    let (output, errors, status) = run_flick("clean", program, &["check", "--json"]);
    assert_eq!(status, 0, "{errors}");
    let report = json::parse(&output).expect("вывод — JSON");
    assert_eq!(number(&report, &["errors"]), 0);
    assert_eq!(report.get("diagnostics"), Some(&Json::Array(Vec::new())));
}

#[test]
fn texts_in_json_are_escaped() {
    let program = "module game\n\nfunction Text Path()\n{\n    return \"C:\\games\"\n}\n";
    let (output, _, _) = run_flick("escape", program, &["check", "--json"]);
    let report = json::parse(&output).expect("вывод — JSON");
    let Some(Json::Array(diagnostics)) = report.get("diagnostics") else {
        panic!("список сообщений: {report:?}");
    };
    assert_eq!(text(&diagnostics[0], &["code"]), "unknown-escape");
    assert!(text(&diagnostics[0], &["message"]).contains("`\\g`"));
}

#[test]
fn text_messages_show_the_code() {
    let program = "module game\n\nfunction int32 Five()\n{\n    return fiv\n}\n";
    let (_, errors, status) = run_flick("text", program, &["check"]);
    assert_eq!(status, 1);
    assert!(
        errors.contains("error[unknown-name]: unknown name `fiv`"),
        "{errors}"
    );
}

#[test]
fn explain_prints_the_explanation_of_a_code() {
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(["explain", "error[semicolon]"])
        .output()
        .expect("flick запускается");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.starts_with("semicolon\n\nFlick does not use semicolons"),
        "{text}"
    );
    assert_eq!(text.matches("```flick").count(), 2, "{text}");

    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(["explain", "no-such-code"])
        .output()
        .expect("flick запускается");
    assert_eq!(output.status.code(), Some(2));

    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("explain")
        .output()
        .expect("flick запускается");
    let list = String::from_utf8_lossy(&output.stdout);
    for code in codes::ALL {
        assert!(list.contains(code.name()), "список кодов содержит `{code}`");
    }
}
