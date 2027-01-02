//! Фронтенд лямбд (пакет 3.2, этап): `flick check` принимает лямбду аргументом
//! параметра-функции и отклоняет её вне вызова; типы параметров — из типа параметра-функции.
//! Перевод в IR (разворачивание) — продолжение пакета 3.2, пока понятная ошибка.

use std::path::{Path, PathBuf};
use std::process::Command;

fn program_folder(test_name: &str, text: &str) -> PathBuf {
    let folder =
        std::env::temp_dir().join(format!("flick-lambda-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    std::fs::write(folder.join("main.flick"), text).expect("файл пишется");
    folder
}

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
fn lambda_as_a_function_argument_passes_check() {
    let program = "module lam\n\nimport standard.collections.SortBy\n\npublic function void SortThem(exclusive Array<int32> values)\n{\n    SortBy(values, (a, b) => a < b)\n}\n\npublic function void Near(exclusive Array<int32> values, int32 limit)\n{\n    SortBy(values, (a, b) => a + b < limit)\n}\n";
    let folder = program_folder("arg", program);
    let (output, errors, status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(
        status, 0,
        "лямбда аргументом проходит проверку: {output}\n{errors}"
    );
}

#[test]
fn lambda_outside_a_call_is_rejected() {
    let program =
        "module bad\n\npublic function int32 F()\n{\n    let f = (a) => a\n    return 0\n}\n";
    let folder = program_folder("outside", program);
    let (_, errors, status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 1);
    assert!(
        errors.contains("a lambda is only an argument to a function parameter"),
        "{errors}"
    );
}

#[test]
fn capturing_lambda_lowering_is_a_clear_not_yet() {
    // Лямбда без захвата уже исполняется; захватывающая требует разворачивания (продолжение).
    let program = "module lam\n\nimport standard.collections.SortBy\n\npublic function void Near(exclusive Array<int32> values, int32 limit)\n{\n    SortBy(values, (a, b) => a + b < limit)\n}\n";
    let folder = program_folder("lower", program);
    let (_, errors, status) = run_flick(&folder, &["ir"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_ne!(status, 0);
    assert!(
        errors.contains("capturing lambda lowering is not implemented yet"),
        "{errors}"
    );
}

#[test]
fn lambda_without_capture_lowers_and_runs() {
    let program = "module lam\n\nrealtime function int32 Apply(int32 x, realtime function int32(int32) f)\n{\n    return f(x)\n}\n\npublic function int32 Check()\n{\n    return Apply(5, (a) => a * 2)\n}\n";
    let folder = program_folder("run", program);
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(["run"])
        .arg(&folder)
        .arg("lam.Check")
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(0), "{shown}");
    assert!(shown.contains("10"), "{shown}");
}
