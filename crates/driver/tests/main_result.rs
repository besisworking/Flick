//! `Main` с `Result` (пакет 2.4, часть 2, «вахтёр»): компилятор оборачивает точку входа,
//! открывает `Result` внутри программы и отдаёт код завершения: `Ok` → 0, `Error` → печать и 1.
//! Работает интерпретатором, машинным кодом и в готовом файле `flick build`.

use std::path::PathBuf;
use std::process::Command;

/// Временная папка с одним файлом программы.
fn program_folder(test_name: &str, text: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!(
        "flick-main-result-{test_name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    std::fs::write(folder.join("main.flick"), text).expect("файл пишется");
    folder
}

/// Запускает `flick` с аргументами.
fn run_flick(arguments: &[&str]) -> (String, String, i32) {
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(arguments)
        .output()
        .expect("flick запускается");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().unwrap_or(-1),
    )
}

const PROGRAM: &str = "module entry\n\nenum RunError\n{\n    Bad\n}\n\npublic function Result<int32, RunError> Main()\n{\n    return error(RunError.Bad)\n}\n";
const OK_PROGRAM: &str = "module entry\n\nenum RunError\n{\n    Bad\n}\n\npublic function Result<int32, RunError> Main()\n{\n    return ok(42)\n}\n";

#[test]
fn main_returning_error_prints_and_exits_with_one() {
    let folder = program_folder("error", PROGRAM);
    let folder_text = folder.to_string_lossy().to_string();
    for mode in ["--interpreter", "--cranelift", ""] {
        let arguments: Vec<&str> = if mode.is_empty() {
            vec!["run", &folder_text]
        } else {
            vec!["run", mode, &folder_text]
        };
        let (output, errors, status) = run_flick(&arguments);
        assert_eq!(status, 1, "{mode}: {output}{errors}");
        assert!(
            format!("{output}{errors}").contains("Main returned an error"),
            "{mode}: {output}{errors}"
        );
    }
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn main_returning_ok_exits_with_zero() {
    let folder = program_folder("ok", OK_PROGRAM);
    let folder_text = folder.to_string_lossy().to_string();
    let (output, errors, status) = run_flick(&["run", &folder_text]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 0, "{output}{errors}");
}

#[test]
fn built_program_with_result_main_opens_the_box_itself() {
    let folder = program_folder("build", PROGRAM);
    let exe = folder.join("app.exe");
    let exe_text = exe.to_string_lossy().to_string();
    let folder_text = folder.to_string_lossy().to_string();
    let (output, errors, status) = run_flick(&["build", "-o", &exe_text, &folder_text]);
    assert_eq!(status, 0, "build: {output}{errors}");
    let built = Command::new(&exe)
        .output()
        .expect("готовая программа запускается");
    let _ = std::fs::remove_dir_all(&folder);
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    assert_eq!(built.status.code(), Some(1), "{shown}");
    assert!(shown.contains("Main returned an error"), "{shown}");
}
