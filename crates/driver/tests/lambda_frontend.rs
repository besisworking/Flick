//! Фронтенд и исполнение лямбд (пакет 3.2): `flick check` принимает лямбду аргументом
//! параметра-функции и отклоняет её вне вызова; типы параметров — из типа параметра-функции.
//! Лямбды без захвата и с захватом исполняются; изменение захваченного пока запрещено.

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
fn capturing_lambda_lowers_and_runs() {
    // Захватывающая лямбда: вызываемый разворачивается под неё, `limit` — скрытый параметр.
    let program = "module lam\n\nrealtime function int32 Apply(int32 x, realtime function int32(int32) f)\n{\n    return f(x)\n}\n\npublic function int32 Check()\n{\n    let limit = 7\n    return Apply(5, (a) => a + limit)\n}\n";
    let folder = program_folder("capture-run", program);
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
    assert!(shown.contains("12"), "{shown}");
}

#[test]
fn capturing_lambda_with_library_sort_runs() {
    // Библиотечный SortBy передаёт свой параметр-функцию дальше (SiftDownBy) —
    // специализация распространяется по цепочке, захват `bias` доезжает до сравнения.
    let program = "module lam\n\nimport standard.collections.SortBy\n\npublic function int32 Check()\n{\n    region frame capacity 4096\n    {\n        var values = match (frame.NewArray<int32>(4))\n        {\n            Ok(created) => created\n            Error(_) => return -1\n        }\n        values[0] = 40\n        values[1] = 10\n        values[2] = 30\n        values[3] = 20\n        let bias = 5\n        SortBy(values, (a, b) => a + bias < b + bias)\n        return values[0] * 1000 + values[1] * 100 + values[2] * 10 + values[3]\n    }\n}\n";
    let folder = program_folder("library-sort", program);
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
    assert!(shown.contains("12340"), "{shown}");
}

#[test]
fn changing_a_captured_variable_reaches_the_caller() {
    // Изменяемый захват передаётся указателем: изменение внутри лямбды видит вызывающий.
    let program = "module lam\n\nrealtime function int32 Apply(int32 x, realtime function int32(int32) f)\n{\n    return f(x)\n}\n\npublic function int32 Check()\n{\n    var count = 0\n    let value = Apply(5, (a) => {\n        count += 1\n        return a\n    })\n    return count * 100 + value\n}\n";
    let folder = program_folder("capture-write", program);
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
    assert!(shown.contains("105"), "{shown}");
}

#[test]
fn changing_a_let_capture_is_rejected() {
    // Неизменяемая переменная не может стать изменяемым захватом: ошибка с её причиной.
    let program = "module lam\n\nrealtime function int32 Apply(int32 x, realtime function int32(int32) f)\n{\n    return f(x)\n}\n\npublic function int32 Bad()\n{\n    let count = 0\n    let value = Apply(5, (a) => {\n        count += 1\n        return a\n    })\n    return value + count\n}\n";
    let folder = program_folder("capture-let", program);
    let (_, errors, status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 1);
    assert!(errors.contains("declared with `let`"), "{errors}");
}

#[test]
fn capture_conflict_with_another_argument_is_rejected() {
    // Изменяемый захват — exclusive-аргумент: те же данные нельзя передать в вызов ещё раз
    // (правило C, проверка памяти захвата).
    let program = "module lam\n\nrealtime function int32 First(exclusive Array<int32> values, realtime function int32(int32) f)\n{\n    return f(values[0])\n}\n\npublic function int32 Bad(exclusive Array<int32> values)\n{\n    return First(values, (a) => {\n        values[0] = a + 1\n        return a\n    })\n}\n";
    let folder = program_folder("capture-conflict", program);
    let (_, errors, status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 1);
    assert!(
        errors.contains("is passed as `exclusive` and also as another argument of the same call"),
        "{errors}"
    );
}

#[test]
fn number_copy_alongside_mutating_capture_is_allowed() {
    // Число, переданное по значению, — копия в регистре: изменение захвата его не задевает
    // (правило C не касается копий чисел, как у обычных аргументов).
    let program = "module lam\n\nrealtime function int32 Apply(int32 x, realtime function int32(int32) f)\n{\n    return f(x)\n}\n\npublic function int32 Check()\n{\n    var count = 5\n    let value = Apply(count, (a) => {\n        count += 1\n        return a + count\n    })\n    return value * 10 + count\n}\n";
    let folder = program_folder("capture-copy", program);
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
    assert!(shown.contains("116"), "{shown}");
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
