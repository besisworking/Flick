//! `try` в проверках (пакет 2.4): при ошибке проверка проваливается и печатает место,
//! при успехе — проходит. Запускается и интерпретатором, и машинным кодом (`flick test`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// Временная папка с одним файлом программы.
fn program_folder(test_name: &str, text: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("flick-try-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    std::fs::write(folder.join("main.flick"), text).expect("файл пишется");
    folder
}

/// Запускает `flick` с аргументами и папкой программы.
fn run_flick(folder: &Path, arguments: &[&str]) -> (String, String, i32) {
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(arguments)
        .arg(folder)
        .output()
        .expect("flick запускается");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().unwrap_or(-1),
    )
}

#[test]
fn try_in_a_test_fails_on_error_and_passes_on_success() {
    let program = "module trytest\n\nenum ParseError\n{\n    Bad\n}\n\nfunction Result<int32, ParseError> Parse(boolean present)\n{\n    return present ? ok(5) : error(ParseError.Bad)\n}\n\ntest TryPasses\n{\n    let value = try Parse(true)\n    Test.ExpectEqual(value, 5)\n}\n\ntest TryFails\n{\n    let value = try Parse(false)\n    Test.ExpectEqual(value, 5)\n}\n";
    let folder = program_folder("checks", program);
    let (output, errors, status) = run_flick(&folder, &["test"]);
    let _ = std::fs::remove_dir_all(&folder);
    let shown = format!("{output}{errors}");
    assert_eq!(status, 1, "одна проверка провалена: {shown}");
    assert!(shown.contains("TryPasses ... ok"), "{shown}");
    assert!(shown.contains("TryFails ... FAILED"), "{shown}");
    assert!(shown.contains("`try` failed"), "{shown}");
}
