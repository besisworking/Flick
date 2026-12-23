//! Справка из командной строки (пакет 1.5): `flick describe` показывает подпись, описание
//! из `///` и место объявления программы или библиотеки (текстом и `--json`); `flick search`
//! ищет по словам в именах и описаниях; `flick eval` вычисляет выражение интерпретатором.

use std::path::{Path, PathBuf};
use std::process::Command;

use language_server::json::{self, Json};

/// Запускает `flick` с аргументами из папки проекта.
fn run_flick(arguments: &[&str]) -> (String, String, i32) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(arguments)
        .current_dir(root)
        .output()
        .expect("flick запускается");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().unwrap_or(-1),
    )
}

/// Временная папка с программой.
fn program_folder(test_name: &str, text: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!(
        "flick-reference-{test_name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    std::fs::write(folder.join("main.flick"), text).expect("файл пишется");
    folder
}

#[test]
fn describe_shows_signature_documentation_and_place() {
    let (output, errors, status) = run_flick(&["describe", "library/standard", "RingQueue.Push"]);
    assert_eq!(status, 0, "{errors}");
    assert!(
        output.contains("standard.collections.RingQueue.Push"),
        "{output}"
    );
    assert!(
        output.contains("public realtime function boolean Push(exclusive this, T value)"),
        "{output}"
    );
    assert!(output.contains("ring_queue.flick:55"), "{output}");
    assert!(output.contains("Кладёт значение в конец"), "{output}");

    let (_, _, status) = run_flick(&["describe", "library/standard", "NoSuchName"]);
    assert_eq!(status, 2, "неизвестное имя — отказ");
}

#[test]
fn describe_json_has_name_signature_place_and_members() {
    let (output, errors, status) =
        run_flick(&["describe", "--json", "library/standard", "RingQueue"]);
    assert_eq!(status, 0, "{errors}");
    let report = json::parse(&output).expect("вывод — JSON");
    let Json::Array(list) = &report else {
        panic!("ожидался массив: {report:?}");
    };
    let first = &list[0];
    assert_eq!(
        first.at(&["name"]).and_then(Json::as_text),
        Some("standard.collections.RingQueue")
    );
    assert_eq!(first.at(&["kind"]).and_then(Json::as_text), Some("struct"));
    assert!(
        first
            .at(&["signature"])
            .and_then(Json::as_text)
            .unwrap()
            .contains("RingQueue"),
        "{first:?}"
    );
    assert_eq!(first.at(&["line"]).and_then(Json::as_index), Some(11));
    let Some(Json::Array(members)) = first.get("members") else {
        panic!("члены: {first:?}");
    };
    assert!(
        members
            .iter()
            .any(|member| { member.at(&["name"]).and_then(Json::as_text) == Some("Push") })
    );
}

#[test]
fn describe_finds_a_program_declaration_by_short_and_full_name() {
    let folder = program_folder(
        "program",
        "module sample\n\n/// Ответ на главный вопрос.\npublic function int32 Answer()\n{\n    return 42\n}\n",
    );
    let folder_text = folder.to_string_lossy().to_string();
    for name in ["Answer", "sample.Answer"] {
        let (output, errors, status) = run_flick(&["describe", &folder_text, name]);
        assert_eq!(status, 0, "{errors}");
        assert!(output.contains("sample.Answer (function)"), "{output}");
        assert!(output.contains("Ответ на главный вопрос."), "{output}");
        assert!(output.contains("main.flick:"), "{output}");
    }
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn search_finds_by_words_in_names_and_descriptions() {
    let (output, errors, status) = run_flick(&["search", "library/standard", "Sort"]);
    assert_eq!(status, 0, "{errors}");
    assert!(
        output.contains("standard.collections.Sort (function)"),
        "{output}"
    );

    let (output, _, status) = run_flick(&["search", "library/standard", "очередь", "полна"]);
    assert_eq!(status, 0);
    assert!(output.contains("RingQueue.Push"), "{output}");
    assert!(output.contains("PriorityQueue.Add"), "{output}");

    let (_, errors, status) = run_flick(&["search", "library/standard", "несуществующееслово"]);
    assert_eq!(status, 1);
    assert!(errors.contains("nothing found"), "{errors}");
}

#[test]
fn eval_prints_the_value_of_an_expression() {
    for (expression, expected) in [
        ("2 + 3 * 4", "14\n"),
        ("1.5 + 2.5", "4.0\n"),
        ("true && false", "false\n"),
        ("\"привет\"", "привет\n"),
        ("int64.From(7) * 6", "42\n"),
    ] {
        let (output, errors, status) = run_flick(&["eval", expression]);
        assert_eq!(status, 0, "{expression}: {errors}");
        assert_eq!(output, expected, "{expression}");
    }
}

#[test]
fn eval_reports_type_errors_and_stops() {
    let (_, errors, status) = run_flick(&["eval", "1 + true"]);
    assert_eq!(status, 1);
    assert!(errors.contains("error["), "{errors}");

    let (_, errors, status) = run_flick(&["eval", "2147483647 + 1"]);
    assert_eq!(status, 101, "остановка — код 101: {errors}");
    assert!(errors.contains("integer overflow"), "{errors}");
    assert!(errors.contains("<eval>"), "{errors}");
}
