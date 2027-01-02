//! `flick trace`: значения в точке программы без правки кода. Драйвер вставляет отметки
//! перед выбранной строкой, интерпретатор выполняет неоптимизированную программу и
//! сообщает проходы: локальные переменные (или выражения `--print`), условие `--when`,
//! предел `--limit`, отчёт `--json`. Отметки не меняют вывод программы в машинном коде.

use std::path::PathBuf;
use std::process::Command;

/// Временная папка теста с файлами программы.
fn program_folder(test_name: &str, files: &[(&str, &str)]) -> PathBuf {
    let folder =
        std::env::temp_dir().join(format!("flick-trace-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    for (name, text) in files {
        std::fs::write(folder.join(name), text).expect("файл пишется");
    }
    folder
}

/// Запускает `flick` с полными аргументами (путь программы — внутри списка).
fn run_flick(arguments: &[String]) -> (String, String, i32) {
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

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|word| (*word).to_string()).collect()
}

/// Строки программы: 5 — `var total`, 6 — заголовок `for`, 8 — `total += number`,
/// 9 — печать.
const LOOP: &str = "module game\n\npublic may_block function int32 Main()\n{\n    var total = 0\n    for (let number in 1..5)\n    {\n        total += number\n        Console.PrintLine(total)\n    }\n    return 0\n}\n";

#[test]
fn shows_local_variables_at_a_line_with_a_limit() {
    let folder = program_folder("locals", &[("main.flick", LOOP)]);
    let path = folder.to_str().expect("путь");
    let (output, errors, status) = run_flick(&words(&[
        "trace",
        path,
        "--at",
        "main.flick:8",
        "--limit",
        "3",
    ]));
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 0, "отчёт напечатан: {output}\n{errors}");
    for expected in [
        "main.flick:8: total = 0, number = 1",
        "main.flick:8: total = 1, number = 2",
        "main.flick:8: total = 3, number = 3",
        "3 hit(s), stopped: limit",
        "--- program output ---",
    ] {
        assert!(
            output.contains(expected),
            "в отчёте есть `{expected}`: {output}"
        );
    }
    // Программа исполнилась ровно до предела отметок: три суммы напечатаны.
    assert!(output.ends_with("1\n3\n6\n"), "вывод программы: {output}");
}

#[test]
fn print_expressions_and_when_filter_the_passes() {
    let folder = program_folder("when", &[("main.flick", LOOP)]);
    let path = folder.to_str().expect("путь");
    let (output, errors, status) = run_flick(&words(&[
        "trace",
        path,
        "--at",
        "main.flick:8",
        "--print",
        "total * 2; number",
        "--when",
        "number >= 3",
        "--limit",
        "10",
    ]));
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 0, "отчёт напечатан: {output}\n{errors}");
    assert!(
        output.contains("total * 2 = 6, number = 3"),
        "первый проход: {output}"
    );
    assert!(
        output.contains("total * 2 = 12, number = 4"),
        "второй проход: {output}"
    );
    assert!(
        output.contains("2 hit(s), stopped: end"),
        "предел не достигнут: {output}"
    );
    assert!(
        !output.contains("number = 1"),
        "ранние проходы отфильтрованы: {output}"
    );
}

#[test]
fn json_report_has_hits_values_and_stop_reason() {
    let folder = program_folder("json", &[("main.flick", LOOP)]);
    let path = folder.to_str().expect("путь");
    let (output, errors, status) = run_flick(&words(&[
        "trace",
        path,
        "--at",
        "main.flick:9",
        "--limit",
        "1",
        "--json",
    ]));
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 0, "отчёт напечатан: {output}\n{errors}");
    for expected in [
        "\"at\":\"main.flick:9\"",
        "\"label\":\"total\",\"value\":\"1\"",
        "\"label\":\"number\",\"value\":\"1\"",
        "\"stopped\":\"limit\"",
        "\"program_output\":\"1\\n\"",
    ] {
        assert!(
            output.contains(expected),
            "в JSON есть `{expected}`: {output}"
        );
    }
}

#[test]
fn a_loop_header_line_points_at_its_body() {
    let folder = program_folder("header", &[("main.flick", LOOP)]);
    let path = folder.to_str().expect("путь");
    let (output, errors, status) = run_flick(&words(&[
        "trace",
        path,
        "--at",
        "main.flick:6",
        "--limit",
        "1",
    ]));
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 0, "отчёт напечатан: {output}\n{errors}");
    assert!(
        output.contains("main.flick:6: total = 0, number = 1"),
        "значения первого прохода тела: {output}"
    );
}

/// Строки: 17 — `total += point.x + point.y` (после `let point` на 16).
const SHAPES: &str = "module shapes\n\nstruct Point\n{\n    int32 x\n    int32 y\n}\n\nconstant Array<Point> Sample = [Point{x: 1, y: 2}, Point{x: 3, y: 4}]\n\npublic realtime function int32 Sum(index count)\n{\n    var total = 0\n    for (let position in index{0}..count)\n    {\n        let point = Sample[position]\n        total += point.x + point.y\n    }\n    return total\n}\n";

#[test]
fn named_function_arguments_and_composite_values() {
    let folder = program_folder("shapes", &[("shapes.flick", SHAPES)]);
    let path = folder.to_str().expect("путь");
    let (output, errors, status) = run_flick(&words(&[
        "trace",
        path,
        "--at",
        "shapes.flick:17",
        "--limit",
        "2",
        "shapes.Sum",
        "2",
    ]));
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 0, "отчёт напечатан: {output}\n{errors}");
    assert!(
        output.contains("point = Point{x: 1, y: 2}"),
        "структура видом литерала: {output}"
    );
    assert!(
        output.contains("point = Point{x: 3, y: 4}"),
        "вторая структура: {output}"
    );
    assert!(
        output.contains("count = 2, total = 0, position = 0"),
        "параметр виден: {output}"
    );
}

#[test]
fn a_point_that_is_never_reached_is_reported() {
    let program = "module game\n\npublic may_block function int32 Main()\n{\n    return 0\n}\n\npublic function int32 Unused()\n{\n    let value = 7\n    return value\n}\n";
    let folder = program_folder("never", &[("main.flick", program)]);
    let path = folder.to_str().expect("путь");
    let (output, errors, status) = run_flick(&words(&["trace", path, "--at", "main.flick:10"]));
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 0, "программа исполнилась: {output}\n{errors}");
    assert!(
        output.contains("the point was never reached"),
        "точка не достигнута: {output}"
    );
    assert!(output.contains("0 hit(s)"), "ноль проходов: {output}");
}

#[test]
fn bad_points_and_expressions_are_errors_with_help() {
    let folder = program_folder("errors", &[("main.flick", LOOP)]);
    let path = folder.to_str().expect("путь");
    // Строка 4 — скобка блока, не команда.
    let (output, errors, status) = run_flick(&words(&["trace", path, "--at", "main.flick:4"]));
    assert_eq!(status, 2, "строка не начинает команду: {output}\n{errors}");
    assert!(
        errors.contains("does not start a statement"),
        "подсказка: {errors}"
    );
    // Неизвестное имя в `--print` — ошибка проверки с местом вставленного выражения.
    let (output, errors, status) = run_flick(&words(&[
        "trace",
        path,
        "--at",
        "main.flick:8",
        "--print",
        "missing",
    ]));
    assert_eq!(status, 1, "неизвестное имя: {output}\n{errors}");
    assert!(errors.contains("unknown-name"), "код ошибки: {errors}");
    assert!(
        errors.contains("shifted down"),
        "пометка о сдвиге строк: {errors}"
    );
    // Чужой файл.
    let (output, errors, status) = run_flick(&words(&["trace", path, "--at", "other.flick:8"]));
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 2, "файл не найден: {output}\n{errors}");
    assert!(
        errors.contains("has no file `other.flick`"),
        "сообщение: {errors}"
    );
}

#[test]
fn machine_code_ignores_marks_and_gives_the_same_output() {
    let program = "module game\n\npublic may_block function int32 Main()\n{\n    var total = 0\n    for (let number in 1..4)\n    {\n        Trace.Hit()\n        Trace.Value(\"number\", number)\n        total += number\n    }\n    Console.PrintLine(total)\n    return 0\n}\n";
    let folder = program_folder("marks", &[("main.flick", program)]);
    let path = folder.to_str().expect("путь");
    for mode in [&[][..], &["--interpreter"][..], &["--cranelift"][..]] {
        let mut arguments = words(&["run"]);
        arguments.extend(mode.iter().map(|flag| (*flag).to_string()));
        arguments.push(path.to_string());
        let (output, errors, status) = run_flick(&arguments);
        assert_eq!(
            status, 0,
            "программа без остановок ({mode:?}): {output}\n{errors}"
        );
        assert_eq!(
            output, "6\n",
            "отметки не попали в вывод ({mode:?}): {output}"
        );
    }
    let _ = std::fs::remove_dir_all(&folder);
}
