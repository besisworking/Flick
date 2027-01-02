//! `flick fix`: программа с ошибками, у которых есть готовые правки (стиль имён,
//! недостающий и неиспользуемый `import`, недостающие эффекты, `;`), после правок
//! проходит `flick check`. `--dry-run` только печатает; неоднозначные правки не применяются.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Временная папка теста с файлами программы.
fn program_folder(test_name: &str, files: &[(&str, &str)]) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("flick-fix-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    for (name, text) in files {
        std::fs::write(folder.join(name), text).expect("файл пишется");
    }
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

const MATH: &str = "module game.math\n\npublic function int32 Triple(int32 value)\n{\n    return value * 3\n}\n\npublic function int32 Quadruple(int32 value)\n{\n    return value * 4\n}\n";

#[test]
fn a_program_with_ready_errors_passes_check_after_fix() {
    let main = "module game\n\nimport game.math.Triple\n\nfunction int32 tick(int32 Count)\n{\n    let total = Count + 1;\n    return total\n}\n\nfunction int32 Main()\n{\n    return tick(3) + Quadruple(2)\n}\n";
    let effects = "module game.effects\n\nimport standard.time.DateTime\nimport standard.time.LocalNow\n\nfunction DateTime Inner()\n{\n    return LocalNow()\n}\n\nfunction DateTime Outer()\n{\n    return Inner()\n}\n";
    let folder = program_folder(
        "acceptance",
        &[
            ("math.flick", MATH),
            ("main.flick", main),
            ("effects.flick", effects),
        ],
    );
    let (output, errors, status) = run_flick(&folder, &["fix"]);
    assert_eq!(status, 0, "правки применены: {output}\n{errors}");
    for expected in [
        "remove the `;`",
        "remove the unused import",
        "rename `tick` to `Tick`",
        "rename `Count` to `count`",
        "add `import game.math.Quadruple`",
        "add `may_block` to `Inner`",
        "add `may_block` to `Outer`",
    ] {
        assert!(
            output.contains(expected),
            "в отчёте есть `{expected}`: {output}"
        );
    }
    let (output, errors, status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(
        status, 0,
        "после правок проверка проходит: {output}\n{errors}"
    );
}

#[test]
fn upgrade_inlines_a_single_use_function_value_as_a_lambda() {
    let main = "module game\n\npublic function int32 Apply(function int32(int32) f, int32 x)\n{\n    return f(x)\n}\n\nfunction int32 Double(int32 value)\n{\n    return value * 2\n}\n\nfunction int32 Main()\n{\n    return Apply(Double, 21)\n}\n";
    let folder = program_folder("upgrade-lambda", &[("main.flick", main)]);
    let (_, errors, status) = run_flick(&folder, &["fix", "--upgrade"]);
    assert_eq!(status, 0, "{errors}");
    let text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let (_, errors, check_status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        text.contains("Apply((value) => value * 2, 21)"),
        "функция-значение стала лямбдой: {text}"
    );
    assert!(
        !text.contains("function int32 Double"),
        "объявление удалено: {text}"
    );
    assert_eq!(check_status, 0, "после кодмода проверка проходит: {errors}");
}

#[test]
fn upgrade_keeps_a_function_that_is_also_called_directly() {
    let main = "module game\n\npublic function int32 Apply(function int32(int32) f, int32 x)\n{\n    return f(x)\n}\n\nfunction int32 Double(int32 value)\n{\n    return value * 2\n}\n\nfunction int32 Main()\n{\n    return Apply(Double, 21) + Double(2)\n}\n";
    let folder = program_folder("upgrade-lambda-mixed", &[("main.flick", main)]);
    let (_, errors, status) = run_flick(&folder, &["fix", "--upgrade"]);
    assert_eq!(status, 0, "{errors}");
    let text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        text.contains("Apply(Double, 21)") && text.contains("function int32 Double"),
        "функцию с прямыми вызовами не трогаем: {text}"
    );
}

#[test]
fn upgrade_keeps_a_function_whose_body_uses_more_than_parameters() {
    let main = "module game\n\nconstant int32 Factor = 3\n\npublic function int32 Apply(function int32(int32) f, int32 x)\n{\n    return f(x)\n}\n\nfunction int32 Scale(int32 value)\n{\n    return value * Factor\n}\n\nfunction int32 Main()\n{\n    return Apply(Scale, 7)\n}\n";
    let folder = program_folder("upgrade-lambda-capture", &[("main.flick", main)]);
    let (_, errors, status) = run_flick(&folder, &["fix", "--upgrade"]);
    assert_eq!(status, 0, "{errors}");
    let text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        text.contains("Apply(Scale, 7)") && text.contains("function int32 Scale"),
        "тело не над одними параметрами — не трогаем: {text}"
    );
}

#[test]
fn upgrade_rewrites_self_assignment_to_compound() {
    let main = "module game\n\npublic function int32 F(int32 y)\n{\n    var x = 5\n    x = x + y\n    x = x * 2\n    var total = 0\n    total = total + 1\n    return x + total\n}\n";
    let folder = program_folder("upgrade", &[("main.flick", main)]);
    let (output, errors, status) = run_flick(&folder, &["fix", "--upgrade"]);
    assert_eq!(status, 0, "{output}\n{errors}");
    let text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let (_, errors, check_status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert!(text.contains("x += y"), "{text}");
    assert!(text.contains("x *= 2"), "{text}");
    assert!(text.contains("total += 1"), "{text}");
    assert!(!text.contains("x = x +"), "{text}");
    assert_eq!(check_status, 0, "после кодмода проверка проходит: {errors}");
}

#[test]
fn upgrade_rewrites_boolean_match_to_conditional() {
    let main = "module game\n\npublic function int32 Pick(boolean flag, int32 a, int32 b)\n{\n    return match (flag)\n    {\n        true => a\n        false => b\n    }\n}\n";
    let folder = program_folder("upgrade-match", &[("main.flick", main)]);
    let (_, errors, status) = run_flick(&folder, &["fix", "--upgrade"]);
    assert_eq!(status, 0, "{errors}");
    let text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let (_, errors, check_status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert!(text.contains("flag ? a : b"), "{text}");
    assert!(!text.contains("match"), "{text}");
    assert_eq!(check_status, 0, "после кодмода проверка проходит: {errors}");
}

#[test]
fn upgrade_leaves_side_effecting_places_alone() {
    // `values[Next()] = values[Next()] + 1`: место с вызовом — составное присваивание
    // вычислило бы его один раз вместо двух, поэтому кодмод его не трогает.
    let main = "module game\n\nfunction index Next(exclusive int32 calls)\n{\n    calls += 1\n    return 0\n}\n\npublic function int32 F()\n{\n    region frame capacity 1024\n    {\n        var values = match (frame.NewArray(2, 0))\n        {\n            Ok(created) => created\n            Error(_) => return -1\n        }\n        mutable int32 calls = 0\n        values[Next(calls)] = values[Next(calls)] + 1\n        return values[0]\n    }\n}\n";
    let folder = program_folder("upgrade-side", &[("main.flick", main)]);
    let (_, errors, status) = run_flick(&folder, &["fix", "--upgrade"]);
    assert_eq!(status, 0, "{errors}");
    let text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        text.contains("values[Next(calls)] = values[Next(calls)] + 1"),
        "{text}"
    );
}

#[test]
fn upgrade_removes_redundant_from_only_where_the_type_is_fixed() {
    // `return uint64.From(value)` в функции с результатом `uint64` — лишний (расширение
    // неявное); `let kept = uint64.From(value)` задаёт тип переменной — остаётся;
    // `total += uint64.From(value)` — правая часть составного присваивания пока не расширяется
    // неявно, поэтому `From` остаётся.
    let main = "module game\n\npublic function uint64 Wider(uint32 value)\n{\n    return uint64.From(value)\n}\n\npublic function uint64 Inferred(uint32 value)\n{\n    let kept = uint64.From(value)\n    return kept\n}\n\npublic function uint64 Compound(uint32 value)\n{\n    mutable uint64 total = 0\n    total += uint64.From(value)\n    return total\n}\n";
    let folder = program_folder("upgrade-from", &[("main.flick", main)]);
    let (_, errors, status) = run_flick(&folder, &["fix", "--upgrade"]);
    assert_eq!(status, 0, "{errors}");
    let text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let (_, errors, check_status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert!(!text.contains("return uint64.From(value)"), "{text}");
    assert!(text.contains("return value"), "{text}");
    assert!(text.contains("let kept = uint64.From(value)"), "{text}");
    assert!(text.contains("total += uint64.From(value)"), "{text}");
    assert_eq!(check_status, 0, "после кодмода проверка проходит: {errors}");
}

#[test]
fn dry_run_reports_without_touching_files() {
    let main = "module game\n\nfunction int32 tick()\n{\n    return 1\n}\n";
    let folder = program_folder("dry-run", &[("main.flick", main)]);
    let (output, errors, status) = run_flick(&folder, &["fix", "--dry-run"]);
    assert_eq!(status, 0, "{errors}");
    assert!(output.contains("would apply"), "{output}");
    assert!(output.contains("rename `tick` to `Tick`"), "{output}");
    let text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(text, main, "--dry-run файлы не трогает");
}

#[test]
fn an_ambiguous_import_is_left_to_the_person() {
    let one = "module game.one\n\npublic function int32 Same()\n{\n    return 1\n}\n";
    let two = "module game.two\n\npublic function int32 Same()\n{\n    return 2\n}\n";
    let main = "module game\n\nfunction int32 Main()\n{\n    return Same()\n}\n";
    let folder = program_folder(
        "ambiguous",
        &[("one.flick", one), ("two.flick", two), ("main.flick", main)],
    );
    let (output, _, status) = run_flick(&folder, &["fix"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(status, 1, "ошибка остаётся человеку: {output}");
    assert!(!output.contains("add `import"), "{output}");
}

#[test]
fn renaming_a_shared_name_follows_it_into_other_files() {
    let lib = "module game.lib\n\npublic function int32 triple(int32 value)\n{\n    return value * 3\n}\n";
    let main = "module game\n\nimport game.lib.triple\n\nfunction int32 Main()\n{\n    return triple(2)\n}\n";
    let folder = program_folder("shared", &[("lib.flick", lib), ("main.flick", main)]);
    let (_, errors, status) = run_flick(&folder, &["fix"]);
    assert_eq!(status, 0, "{errors}");
    let lib_text = std::fs::read_to_string(folder.join("lib.flick")).unwrap();
    let main_text = std::fs::read_to_string(folder.join("main.flick")).unwrap();
    let (_, errors, status) = run_flick(&folder, &["check"]);
    let _ = std::fs::remove_dir_all(&folder);
    assert!(lib_text.contains("Triple"), "{lib_text}");
    assert!(main_text.contains("import game.lib.Triple"), "{main_text}");
    assert!(main_text.contains("return Triple(2)"), "{main_text}");
    assert_eq!(status, 0, "{errors}");
}
