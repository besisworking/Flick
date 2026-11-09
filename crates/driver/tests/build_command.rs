//! `flick build`: исполняемый файл с программой внутри запускается сам — без компилятора
//! и без исходников — и ведёт себя как `flick run` той же программы.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Временная папка теста с программой `main.flick`.
fn program_folder(test_name: &str, source_lines: &[&str]) -> PathBuf {
    let folder =
        std::env::temp_dir().join(format!("flick-build-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let text = format!("module game\n\n{}\n", source_lines.join("\n"));
    std::fs::write(folder.join("main.flick"), text).expect("файл программы пишется");
    folder
}

fn build(folder: &Path) -> PathBuf {
    let executable = folder.join(format!("game{}", std::env::consts::EXE_SUFFIX));
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(folder.join("main.flick"))
        .output()
        .expect("flick запускается");
    assert!(
        output.status.success(),
        "flick build: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    executable
}

#[test]
fn built_programs_run_with_their_command_line() {
    if !native_execution::own_code_runs_here() {
        return;
    }
    let folder = program_folder(
        "arguments",
        &[
            "public may_block function int32 Main(Array<Text> arguments)",
            "{",
            "    mutable index letters = 0",
            "    for (let word in arguments)",
            "    {",
            "        letters = letters + word.Bytes().count",
            "    }",
            "    Console.Print(\"words: \")",
            "    Console.Print(arguments.count)",
            "    Console.Print(\", letters: \")",
            "    Console.PrintLine(letters)",
            "    return int32.FromWrapping(arguments.count) + 40",
            "}",
        ],
    );
    let executable = build(&folder);
    // Основа — маленький `flick_runtime` (его собирает Cargo вместе с `flick`), а не
    // компилятор целиком.
    let size = std::fs::metadata(&executable).expect("файл есть").len();
    let compiler_size = std::fs::metadata(env!("CARGO_BIN_EXE_flick"))
        .expect("flick есть")
        .len();
    assert!(
        size < compiler_size,
        "the built program ({size} bytes) is not smaller than flick ({compiler_size})"
    );
    // В отладочной сборке файлы огромны из-за отладочных сведений; в выпускной — ~1,5 МБ.
    if !cfg!(debug_assertions) {
        assert!(
            size < 4 * 1024 * 1024,
            "the built program weighs {size} bytes"
        );
    }
    // Исходники больше не нужны: файл несёт программу в себе.
    std::fs::remove_file(folder.join("main.flick")).expect("исходник удаляется");
    let output = Command::new(&executable)
        .args(["one", "two", "three"])
        .output()
        .expect("программа запускается");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "words: 3, letters: 11\n"
    );
    assert_eq!(output.status.code(), Some(43));
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn built_programs_report_where_they_stopped() {
    if !native_execution::own_code_runs_here() {
        return;
    }
    let folder = program_folder(
        "trap",
        &[
            "public may_block function int32 Main(Array<Text> arguments)",
            "{",
            "    let numbers = [1, 2, 3]",
            "    return numbers[arguments.count + 5]",
            "}",
        ],
    );
    let executable = build(&folder);
    let output = Command::new(&executable)
        .output()
        .expect("программа запускается");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(101), "{errors}");
    // Строки программы начинаются с третьей (`module game` и пустая строка).
    assert!(errors.contains("main.flick:6"), "{errors}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn only_programs_with_a_main_are_built() {
    let folder = program_folder("no-main", &["function int32 Seven() { return 7 }"]);
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("build")
        .arg(folder.join("main.flick"))
        .current_dir(&folder)
        .output()
        .expect("flick запускается");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no `Main`"));
    let _ = std::fs::remove_dir_all(&folder);
}

/// Ядро видеокарты в готовой программе: на видеокарте (если она есть) или на процессоре —
/// ответ один и тот же.
#[test]
fn built_programs_run_their_kernels() {
    if !native_execution::own_code_runs_here() {
        return;
    }
    let folder = program_folder(
        "kernel",
        &[
            "kernel(64) function void Square(GpuThread thread, exclusive GpuArray<uint32> values)",
            "{",
            "    values[thread.index] = thread.x * thread.x",
            "}",
            "",
            "may_block function Result<uint64, GpuError> Total()",
            "{",
            "    uint32 zero = 0",
            "    uint32 count = 256",
            "    var values = try Gpu.NewArray(count, zero)",
            "    try Gpu.Run(Square, count, values)",
            "    mutable uint64 total = 0",
            "    for (let i in 0..count)",
            "    {",
            "        total = total + uint64.From(values.Read(i))",
            "    }",
            "    return ok(total)",
            "}",
            "",
            "public may_block function int32 Main()",
            "{",
            "    match (Total())",
            "    {",
            "        Ok(total) => Console.PrintLine(total)",
            "        Error(_) => Console.PrintLine(\"no video card\")",
            "    }",
            "    return 0",
            "}",
        ],
    );
    let executable = build(&folder);
    let output = Command::new(&executable)
        .output()
        .expect("программа запускается");
    // 0² + 1² + … + 255² = 255·256·511/6.
    assert_eq!(String::from_utf8_lossy(&output.stdout), "5559680\n");
    assert_eq!(output.status.code(), Some(0));
    let _ = std::fs::remove_dir_all(&folder);
}
