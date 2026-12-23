//! Карточка языка (пакет 1.3): каждый блок ```flick карточки — программа, которая проходит
//! проверку без единого сообщения; карточка укладывается в 10 тысяч токенов; `flick card`
//! печатает её; `flick new` создаёт программу с `AGENTS.md`, и она проходит `flick check`,
//! `flick test` и `flick run`.

use std::path::Path;
use std::process::Command;

use source_files::SourceFile;

/// Карточка языка — та же, что встроена в компилятор.
const CARD: &str = include_str!("../../../docs/flick-card.md");

/// Блоки ```flick … ``` карточки.
fn flick_blocks() -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in CARD.lines() {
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
    assert!(current.is_none(), "у каждого блока есть закрывающие ```");
    blocks
}

/// Файлы блока: строка `// file: имя.flick` начинает следующий файл программы.
fn block_files(block: &str) -> Vec<SourceFile> {
    let mut files = Vec::new();
    let mut name = String::from("example.flick");
    let mut lines: Vec<&str> = Vec::new();
    for line in block.lines() {
        if let Some(next) = line.strip_prefix("// file: ") {
            if !lines.is_empty() {
                files.push(SourceFile::new(name, lines.join("\n") + "\n"));
            }
            name = next.trim().to_string();
            lines.clear();
        } else {
            lines.push(line);
        }
    }
    files.push(SourceFile::new(name, lines.join("\n") + "\n"));
    files
}

/// Все сообщения программы: проверки и, если ошибок нет, перевод в IR.
fn block_diagnostics(block: &str) -> Vec<String> {
    let mut source_files = block_files(block);
    let user_file_count = source_files.len();
    program_checking::add_standard_library(&mut source_files);
    let checked = program_checking::check_program(&source_files);
    let mut found: Vec<String> = checked.diagnostics[..user_file_count]
        .concat()
        .iter()
        .map(|diagnostic| format!("[{}] {}", diagnostic.code, diagnostic.message))
        .collect();
    if !checked.has_errors() {
        let files = program_checking::program_files(&source_files, &checked.parsed);
        let lowered = lowering::lower_program(&files, &checked.program, &checked.typed);
        found.extend(
            lowered
                .diagnostics
                .into_iter()
                .flatten()
                .map(|diagnostic| format!("[{}] {}", diagnostic.code, diagnostic.message)),
        );
    }
    found
}

#[test]
fn every_flick_block_of_the_card_compiles_without_messages() {
    let blocks = flick_blocks();
    assert!(
        blocks.len() >= 10,
        "карточка покрывает весь язык: {}",
        blocks.len()
    );
    let mut failures = Vec::new();
    for (number, block) in blocks.iter().enumerate() {
        let messages = block_diagnostics(block);
        if !messages.is_empty() {
            let first_line = block.lines().next().unwrap_or("");
            failures.push(format!("блок {} ({first_line}): {messages:?}", number + 1));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_card_fits_ten_thousand_tokens() {
    // Грубая оценка числа токенов: латиница и знаки — около 4 знаков на токен,
    // кириллица — около 2. Точный счётчик токенов модели в компиляторе не нужен.
    let mut estimate = 0.0;
    for character in CARD.chars() {
        estimate += if character.is_ascii() { 0.25 } else { 0.5 };
    }
    assert!(
        estimate <= 10_000.0,
        "карточка выросла: примерно {estimate:.0} токенов"
    );
}

/// Запускает `flick` с аргументами в указанной папке.
fn run_flick(folder: &Path, arguments: &[&str]) -> (String, String, i32) {
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(arguments)
        .current_dir(folder)
        .output()
        .expect("flick запускается");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().unwrap_or(-1),
    )
}

/// Временная папка теста.
fn test_folder(test_name: &str) -> std::path::PathBuf {
    let folder =
        std::env::temp_dir().join(format!("flick-card-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    folder
}

#[test]
fn card_command_prints_the_card() {
    let folder = test_folder("print");
    let (output, errors, status) = run_flick(&folder, &["card"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 0, "{errors}");
    assert_eq!(output, CARD, "flick card печатает карточку без изменений");
}

#[test]
fn new_creates_a_program_that_passes_check_test_and_run() {
    let folder = test_folder("new");
    let (output, errors, status) = run_flick(&folder, &["new", "sample"]);
    assert_eq!(status, 0, "{output}\n{errors}");
    let agents =
        std::fs::read_to_string(folder.join("sample").join("AGENTS.md")).expect("AGENTS.md создан");
    assert!(agents.contains(CARD), "AGENTS.md содержит карточку");
    assert!(
        agents.contains("flick check sample"),
        "AGENTS.md содержит команды: {agents}"
    );

    let (output, errors, status) = run_flick(&folder, &["check", "sample"]);
    assert_eq!(
        status, 0,
        "новая программа проходит проверку: {output}\n{errors}"
    );

    let (output, errors, status) = run_flick(&folder, &["test", "--interpreter", "sample"]);
    assert_eq!(
        status, 0,
        "проверки новой программы проходят: {output}\n{errors}"
    );
    assert!(output.contains("1 passed"), "{output}");

    let (output, errors, status) = run_flick(&folder, &["run", "sample", "sample.Main"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(
        status, 0,
        "Main новой программы работает: {output}\n{errors}"
    );
    assert!(output.contains("2 + 2 = 4"), "{output}");
}

#[test]
fn new_refuses_wrong_names_and_existing_folders() {
    let folder = test_folder("refuse");
    for name in ["Bad", "bad-name", "1bad", "bad..name"] {
        let (_, errors, status) = run_flick(&folder, &["new", name]);
        assert_eq!(status, 2, "имя `{name}` отклонено: {errors}");
    }
    let (_, _, status) = run_flick(&folder, &["new", "sample"]);
    assert_eq!(status, 0);
    let (_, errors, status) = run_flick(&folder, &["new", "sample"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 2, "существующая папка не трогается: {errors}");
}
