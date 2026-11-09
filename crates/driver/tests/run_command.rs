//! `flick run` в отдельном процессе: так проверяются остановки машинного кода (они
//! завершают процесс) и совпадение ответа с интерпретатором.

use std::path::PathBuf;
use std::process::{Command, Output};

/// Пишет программу во временную папку теста и запускает `flick run` с её функцией.
fn run(
    test_name: &str,
    source_lines: &[&str],
    options: &[&str],
    function: &str,
    arguments: &[&str],
) -> Output {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-run-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let file = folder.join("main.flick");
    let text = format!("module game\n\n{}\n", source_lines.join("\n"));
    std::fs::write(&file, text).expect("файл программы пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("run")
        .args(options)
        .arg(&file)
        .arg(function)
        .args(arguments)
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    output
}

const PROGRAM: [&str; 30] = [
    "function int8 Add(int8 first, int8 second)",
    "{",
    "    return first + second",
    "}",
    "",
    "function int32 Pick(int32 position)",
    "{",
    "    return match (position)",
    "    {",
    "        0 => 10",
    "        _ => 100 / position",
    "    }",
    "}",
    "",
    "function int32 Spin(int32 limit)",
    "{",
    "    mutable int32 count = 0",
    "    while (count < limit) maximum_iterations 5",
    "    {",
    "        count = count + 1",
    "    }",
    "    return count",
    "}",
    "",
    "constant Array<int32> Primes = [2, 3, 5]",
    "",
    "function index Window(index start, index end)",
    "{",
    "    return Primes[start..end].count",
    "}",
];

fn standard_output(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn standard_error(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

#[test]
fn machine_code_and_interpreter_give_the_same_answer() {
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run("same-answer", &PROGRAM, options, "game.Add", &["100", "27"]);
        assert!(output.status.success(), "{}", standard_error(&output));
        assert_eq!(standard_output(&output), "127");
        let output = run("same-answer", &PROGRAM, options, "game.Pick", &["-7"]);
        assert_eq!(standard_output(&output), "-14");
    }
}

#[test]
fn stops_have_their_own_exit_code_and_reason() {
    let cases: [(&str, &[&str], &str); 4] = [
        ("game.Add", &["100", "28"], "overflow"),
        ("game.Window", &["2", "4"], "slice"),
        ("game.Pick", &["0"], ""),
        ("game.Spin", &["6"], "maximum_iterations"),
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        for (function, arguments, reason) in cases {
            let output = run("stops", &PROGRAM, options, function, arguments);
            if reason.is_empty() {
                // Не остановка: `0` выбирает первую ветку, деления на ноль нет.
                assert_eq!(standard_output(&output), "10");
                continue;
            }
            assert_eq!(output.status.code(), Some(101), "{function} {options:?}");
            let message = standard_error(&output);
            assert!(message.contains("the program stopped"), "{message}");
            if options.is_empty() {
                assert!(message.contains(reason), "{message}");
            }
        }
    }
}

#[test]
fn time_is_reported_on_request() {
    let output = run("time", &PROGRAM, &["--time"], "game.Spin", &["3"]);
    assert_eq!(standard_output(&output), "3");
    assert!(standard_error(&output).contains("machine code: compiled in"));
}

#[test]
fn texts_pass_in_and_out_unquoted() {
    let program = [
        "function Text Answer(Text question)",
        "{",
        "    return match (question)",
        "    {",
        "        \"ping\" => \"pong\"",
        "        _ => \"неизвестно\"",
        "    }",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run("texts", &program, options, "game.Answer", &["ping"]);
        assert!(output.status.success(), "{}", standard_error(&output));
        assert_eq!(standard_output(&output), "pong");
        let output = run("texts", &program, options, "game.Answer", &["pong"]);
        assert_eq!(standard_output(&output), "неизвестно");
    }
}

#[test]
fn tests_run_with_both_engines_and_report_failures() {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-test-command-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let file = folder.join("main.flick");
    let text = [
        "module game",
        "",
        "function int32 Square(int32 value)",
        "{",
        "    return value * value",
        "}",
        "",
        "test SquaresAreRight",
        "{",
        "    Console.PrintLine(\"вывод проверки\")",
        "    Test.ExpectEqual(Square(4), 16)",
        "}",
        "",
        "test WrongOnPurpose",
        "{",
        "    Test.ExpectEqual(Square(3), 10)",
        "}",
        "",
        "test StopsOnOverflow",
        "{",
        "    Test.Expect(Square(50000) > 0)",
        "}",
        "",
    ]
    .join("\n");
    std::fs::write(&file, text).expect("файл программы пишется");
    for options in [&[][..], &["--interpreter"][..]] {
        let output = Command::new(env!("CARGO_BIN_EXE_flick"))
            .arg("test")
            .args(options)
            .arg(&file)
            .output()
            .expect("flick запускается");
        let report = standard_output(&output);
        assert!(!output.status.success(), "{report}");
        assert!(
            report.contains("test game.SquaresAreRight ... ok"),
            "{report}"
        );
        assert!(
            report.contains("test game.WrongOnPurpose ... FAILED"),
            "{report}"
        );
        assert!(
            report.contains("main.flick:16: `Test.ExpectEqual` failed: expected 10, found 9"),
            "{report}"
        );
        assert!(
            report.contains("the test stopped: integer overflow"),
            "{report}"
        );
        assert!(report.ends_with("3 tests: 1 passed, 2 failed"), "{report}");
    }
    let _ = std::fs::remove_dir_all(&folder);
}

/// `flick test` выполняет проверки машинным кодом одним процессом `flick native-tests`:
/// записи идут по порядку, вывод каждой проверки отдельно; остановка машинного кода
/// завершает процесс посреди своей проверки (и `flick test` продолжает с новым процессом).
#[test]
fn native_tests_report_each_test_and_stop_where_it_stops() {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-native-tests-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let file = folder.join("main.flick");
    let text = [
        "module game",
        "",
        "test First",
        "{",
        "    Console.PrintLine(\"один\")",
        "}",
        "",
        "test Boom",
        "{",
        "    let values = [1, 2]",
        "    let place = values.count",
        "    Console.PrintLine(values[place])",
        "}",
        "",
        "test Third",
        "{",
        "    Console.PrintLine(\"три\")",
        "}",
        "",
    ]
    .join("\n");
    std::fs::write(&file, text).expect("файл программы пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("native-tests")
        .arg(&file)
        .args(["game.First", "game.Boom", "game.Third"])
        .output()
        .expect("flick запускается");
    let records = standard_output(&output);
    let mark = "\u{1e}flick-test ";
    assert_eq!(output.status.code(), Some(101), "{records}");
    assert!(
        records.contains(&format!(
            "{mark}start game.First\n{mark}output game.First 9\nодин\n"
        )),
        "{records:?}"
    );
    assert!(
        records.ends_with(&format!("{mark}start game.Boom")),
        "{records:?}"
    );
    // Без остановки — до конца (длина вывода — в байтах UTF-8).
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("native-tests")
        .arg(&file)
        .args(["game.First", "game.Third"])
        .output()
        .expect("flick запускается");
    let records = standard_output(&output);
    assert!(output.status.success(), "{records:?}");
    assert!(
        records.ends_with(&format!(
            "{mark}start game.Third\n{mark}output game.Third 7\nтри"
        )),
        "{records:?}"
    );
    let _ = std::fs::remove_dir_all(&folder);
}

/// Проверки стандартной библиотеки: интерпретатор и машинный код должны пройти их все.
#[test]
fn the_standard_library_passes_its_tests() {
    let library = concat!(env!("CARGO_MANIFEST_DIR"), "/../../library/standard");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(["test", library])
        .output()
        .expect("flick запускается");
    let report = standard_output(&output);
    assert!(
        output.status.success(),
        "{report}\n{}",
        standard_error(&output)
    );
    assert!(report.ends_with("0 failed"), "{report}");
}

/// `flick test <путь> <часть имени>`: только проверки с этой частью в полном имени.
#[test]
fn tests_are_chosen_by_name() {
    let library = concat!(env!("CARGO_MANIFEST_DIR"), "/../../library/standard");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(["test", "--interpreter", library, "text.Builder"])
        .output()
        .expect("flick запускается");
    let report = standard_output(&output);
    assert!(output.status.success(), "{report}");
    assert!(report.ends_with("4 tests: 4 passed, 0 failed"), "{report}");
    assert!(report.contains("BuilderRefusesWhatDoesNotFit"), "{report}");
    assert!(!report.contains("DecimalsThatDoNotFit"), "{report}");
}

/// Программа пользуется библиотекой через `import`, библиотека добавляется сама.
#[test]
fn programs_use_the_standard_library() {
    let lines = [
        "import standard.collections.FixedList",
        "import standard.math.Clamp",
        "",
        "function int32 SumOfClamped(int32 limit)",
        "{",
        "    mutable int32 total = 0",
        "    region frame capacity 4096",
        "    {",
        "        match (FixedList.Create(frame, 16, 0))",
        "        {",
        "            Ok(created) =>",
        "            {",
        "                var list = created",
        "                for (let value in 0..16)",
        "                {",
        "                    let added = list.Add(Clamp(value, 0, limit))",
        "                }",
        "                for (let value in list.Items())",
        "                {",
        "                    total = total + value",
        "                }",
        "            }",
        "            Error(_) =>",
        "            {",
        "                total = -1",
        "            }",
        "        }",
        "    }",
        "    return total",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run("library", &lines, options, "game.SumOfClamped", &["5"]);
        assert!(output.status.success(), "{}", standard_error(&output));
        // 0+1+2+3+4 и одиннадцать пятёрок.
        assert_eq!(standard_output(&output), "65");
    }
}

/// `flick benchmark`: каждый замер переводится в машинный код и выполняется много раз.
#[test]
fn benchmarks_report_their_times() {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-benchmark-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let text = [
        "module game",
        "",
        "benchmark SumOfSquares",
        "{",
        "    mutable uint64 sum = 0",
        "    for (uint64 value in 0..1000)",
        "    {",
        "        sum = sum.AddWrapping(value * value)",
        "    }",
        "    Benchmark.Keep(sum)",
        "}",
        "",
        "benchmark Nothing",
        "{",
        "    Benchmark.Keep(true)",
        "}",
        "",
    ]
    .join("\n");
    std::fs::write(folder.join("main.flick"), text).expect("файл программы пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(["benchmark"])
        .arg(&folder)
        .arg("Squares")
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    let report = standard_output(&output);
    assert!(output.status.success(), "{}", standard_error(&output));
    assert!(
        report.starts_with("benchmark game.SumOfSquares ... best "),
        "{report}"
    );
    assert!(report.contains("median"), "{report}");
    assert!(!report.contains("Nothing"), "{report}");
}

/// `flick format`: файл приводится к одному виду, `--check` только сообщает.
#[test]
fn format_rewrites_files_and_check_reports_them() {
    let folder: PathBuf = std::env::temp_dir().join(format!("flick-format-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let file = folder.join("main.flick");
    std::fs::write(
        &file,
        "module game\n\n\nfunction int32 One( )\n{\n  return 1 // один\n}",
    )
    .expect("файл программы пишется");
    let check = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(["format", "--check"])
        .arg(&folder)
        .output()
        .expect("flick запускается");
    assert!(!check.status.success());
    assert!(standard_output(&check).ends_with("1 of 1 file(s) would change"));
    let format = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("format")
        .arg(&folder)
        .output()
        .expect("flick запускается");
    assert!(format.status.success(), "{}", standard_error(&format));
    let formatted = std::fs::read_to_string(&file).expect("файл читается");
    let again = Command::new(env!("CARGO_BIN_EXE_flick"))
        .args(["format", "--check"])
        .arg(&folder)
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(
        formatted,
        "module game\n\nfunction int32 One()\n{\n    return 1 // один\n}\n"
    );
    assert!(again.status.success());
}

/// `flick run путь -- аргументы`: единственная `Main` модуля получает аргументы
/// командной строки, её целый ответ — код завершения процесса.
#[test]
fn main_receives_arguments_and_returns_the_exit_code() {
    let program: [&str; 10] = [
        "may_block function int32 Main(Array<Text> arguments)",
        "{",
        "    mutable int32 count = 0",
        "    for (let argument in arguments)",
        "    {",
        "        Console.Print(argument)",
        "        count = count + 1",
        "    }",
        "    return count",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run(
            "main_arguments",
            &program,
            options,
            "--",
            &["один", "два", "три"],
        );
        assert_eq!(output.status.code(), Some(3), "{}", standard_error(&output));
        assert_eq!(standard_output(&output), "одиндватри");
    }
}

/// Ресурс с методом `cleanup` освобождается сам, когда кончается владелец: в конце блока,
/// при `continue`, на пути ошибки `try`, при перезаписи и сразу, если значение выброшено.
/// Поля освобождаются в порядке объявления, владельцы — с последнего объявленного.
/// Порядок одинаков в машинном коде и в интерпретаторе.
#[test]
fn resources_are_released_when_their_owner_ends() {
    let program: [&str; 63] = [
        "resource struct Handle",
        "{",
        "    int32 id",
        "}",
        "",
        "extend Handle",
        "{",
        "    may_block cleanup function void Close(owned this)",
        "    {",
        "        Console.Print(this.id)",
        "        Console.Print(\" \")",
        "    }",
        "}",
        "",
        "resource struct Pair",
        "{",
        "    Handle first",
        "    Handle second",
        "}",
        "",
        "function Handle Open(int32 id) { return Handle{id: id} }",
        "",
        "may_block function void Keep(owned Handle handle) { }",
        "",
        "function Result<int32, MemoryError> MayFail(boolean fail)",
        "{",
        "    if (fail)",
        "    {",
        "        return error(MemoryError.RegionFull)",
        "    }",
        "    return ok(5)",
        "}",
        "",
        "may_block function Result<int32, MemoryError> Work(boolean fail)",
        "{",
        "    let first = Open(1)",
        "    let second = Open(2)",
        "    let number = try MayFail(fail)",
        "    Keep(second)",
        "    return ok(number)",
        "}",
        "",
        "may_block function int32 Main()",
        "{",
        "    let first = Open(10)",
        "    Open(11)",
        "    var changed = Open(12)",
        "    changed = Open(13)",
        "    let pair = Pair{first: Open(20), second: Open(21)}",
        "    match (Option.Some(Open(30)))",
        "    {",
        "        Some(_) => Console.Print(\"some \")",
        "        None => Console.Print(\"none \")",
        "    }",
        "    for (let step in 0..2)",
        "    {",
        "        let inner = Open(40)",
        "        if (step == 0) { continue }",
        "    }",
        "    let failed = Work(true)",
        "    let worked = Work(false)",
        "    return 0",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run("cleanup_order", &program, options, "--", &[]);
        assert_eq!(output.status.code(), Some(0), "{}", standard_error(&output));
        assert_eq!(
            standard_output(&output),
            "11 12 30 some 40 40 2 1 2 1 20 21 13 10"
        );
    }
}

#[test]
fn dynamic_values_of_resource_contracts_release_what_they_hold() {
    let program = [
        "resource contract Device",
        "{",
        "    function int32 Number(this)",
        "}",
        "",
        "resource struct Lamp",
        "{",
        "    int32 id",
        "}",
        "",
        "extend Lamp fulfills Device",
        "{",
        "    function int32 Number(this) { return this.id }",
        "",
        "    may_block cleanup function void Off(owned this)",
        "    {",
        "        Console.Print(this.id)",
        "        Console.Print(\" \")",
        "    }",
        "}",
        "",
        "struct Plain",
        "{",
        "    int32 id",
        "}",
        "",
        "extend Plain fulfills Device",
        "{",
        "    function int32 Number(this) { return this.id }",
        "}",
        "",
        "may_block function void Keep(owned dynamic Device device)",
        "{",
        "    Console.Print(device.Number() * 10)",
        "    Console.Print(\" \")",
        "}",
        "",
        "may_block function int32 Main()",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        match (frame.NewDynamic<dynamic Device>(Lamp{id: 1}))",
        "        {",
        "            Ok(device) =>",
        "            {",
        "                let moved = device",
        "                Console.Print(moved.Number() * 100)",
        "                Console.Print(\" \")",
        "            }",
        "            Error(_) => return 1",
        "        }",
        "        match (frame.NewDynamic<dynamic Device>(Lamp{id: 2}))",
        "        {",
        "            Ok(device) => Keep(device)",
        "            Error(_) => return 2",
        "        }",
        "        match (frame.NewDynamic<dynamic Device>(Plain{id: 3}))",
        "        {",
        "            Ok(device) => Keep(device)",
        "            Error(_) => return 3",
        "        }",
        "    }",
        "    return 0",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..], &["--cranelift"][..]] {
        let output = run("dynamic_resources", &program, options, "--", &[]);
        assert_eq!(output.status.code(), Some(0), "{}", standard_error(&output));
        // Лампа 1 гаснет в конце ветки (у нового владельца), лампа 2 — в конце `Keep`, у
        // простого значения освобождать нечего.
        assert_eq!(standard_output(&output), "100 1 20 2 30");
    }
}

#[test]
fn arrays_of_resources_release_what_they_hold() {
    let program = [
        "resource struct Handle",
        "{",
        "    int32 number",
        "}",
        "",
        "extend Handle",
        "{",
        "    may_block cleanup function void Close(owned this)",
        "    {",
        "        Console.Print(this.number)",
        "        Console.Print(\" \")",
        "    }",
        "",
        "    function int32 Number(this)",
        "    {",
        "        return this.number",
        "    }",
        "}",
        "",
        "may_block function int32 Main(Array<Text> arguments)",
        "{",
        "    region frame capacity 4096",
        "    {",
        "        var slots = match (frame.NewArray<Option<Handle>>(4, Option.None))",
        "        {",
        "            Ok(created) => created",
        "            Error(_) => return 1",
        "        }",
        "        slots[0] = Option.Some(Handle{number: 10})",
        "        slots[2] = Option.Some(Handle{number: 12})",
        "        slots[2] = Option.Some(Handle{number: 22})",
        "        mutable int32 total = 0",
        "        for (let i in 0..slots.count)",
        "        {",
        "            match (slots[i])",
        "            {",
        "                Some(handle) => total = total + handle.Number()",
        "                None => {}",
        "            }",
        "        }",
        "        Console.Print(total)",
        "        Console.Print(\" \")",
        "        let taken = slots.Take(0)",
        "        Console.Print(slots[0].IsNone())",
        "        Console.Print(\" \")",
        "    }",
        "    return 0",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run("resource_arrays", &program, options, "--", &[]);
        assert_eq!(output.status.code(), Some(0), "{}", standard_error(&output));
        // 12 — при перезаписи, 10 — владелец `taken`, 22 — сам массив в конце блока.
        assert_eq!(standard_output(&output), "12 32 true 10 22");
    }
}

#[test]
fn documentation_lists_public_declarations_with_their_comments() {
    let folder: PathBuf = std::env::temp_dir().join(format!("flick-doc-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let source = "module game.parts\n\n/// Деталь машины.\npublic struct Part\n{\n    /// Масса в килограммах.\n    public float32 mass\n    int32 secret\n}\n\nextend Part\n{\n    /// Вес на Земле.\n    public function float32 Weight(this)\n    {\n        return this.mass * 9.8\n    }\n\n    function float32 Hidden(this)\n    {\n        return 0.0\n    }\n}\n\n/// Сколько деталей влезает в ящик: `count < 10`.\npublic constant int32 BoxSize = 10\n\nfunction int32 Private()\n{\n    return 1\n}\n";
    std::fs::write(folder.join("parts.flick"), source).expect("файл пишется");
    let page_path = folder.join("api.html");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("doc")
        .arg(&folder)
        .arg(&page_path)
        .output()
        .expect("flick запускается");
    assert_eq!(output.status.code(), Some(0), "{}", standard_error(&output));
    let page = std::fs::read_to_string(&page_path).expect("справочник записан");
    let _ = std::fs::remove_dir_all(&folder);
    for expected in [
        "game.parts",
        "public struct Part",
        "Деталь машины.",
        "public float32 mass",
        "Масса в килограммах.",
        "public function float32 Weight(this)",
        "Вес на Земле.",
        "public constant int32 BoxSize = 10",
        "<code>count &lt; 10</code>",
    ] {
        assert!(page.contains(expected), "{expected} is missing");
    }
    for hidden in ["secret", "Hidden", "Private", "standard.math"] {
        assert!(!page.contains(hidden), "{hidden} must not be listed");
    }
}

#[test]
fn stops_say_where_they_happened() {
    // В файле перед программой — `module game` и пустая строка: строки сдвинуты на 2.
    let program = [
        "function int32 Pick(index position)",
        "{",
        "    let values = [1, 2, 3]",
        "    return values[position]",
        "}",
        "",
        "function int32 Divide(int32 by)",
        "{",
        "    return 100 / by",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run("stop_places", &program, options, "game.Pick", &["7"]);
        let message = standard_error(&output);
        assert!(message.contains("main.flick:6:12"), "{message}");
        let output = run("stop_places", &program, options, "game.Divide", &["0"]);
        let message = standard_error(&output);
        assert!(message.contains("division by zero at "), "{message}");
        assert!(message.contains("main.flick:11:12"), "{message}");
    }
    // Интерпретатор показывает и цепочку вызовов (рекурсия — одной строкой с числом).
    let recursive = [
        "function int32 Factorial(int32 value)",
        "{",
        "    if (value <= 1)",
        "    {",
        "        return 1",
        "    }",
        "    return value * Factorial(value - 1)",
        "}",
    ];
    // И машинный код — по указателям кадров.
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run(
            "stop_callers",
            &recursive,
            options,
            "game.Factorial",
            &["20"],
        );
        let message = standard_error(&output);
        assert!(
            message.contains("integer overflow") && message.contains("main.flick:9:12"),
            "{message}"
        );
        assert!(
            message.contains("called from ") && message.contains("main.flick:9:20 (7 times)"),
            "{message}"
        );
    }
}

#[test]
fn inner_regions_return_their_memory() {
    // 1000 «кадров» по 64 КБ в регионе на 1 МБ: без возврата памяти не хватило бы на 16-й.
    let program = [
        "realtime function uint64 Frame(shared Region frame, uint64 seed)",
        "{",
        "    region scratch capacity 65536 in frame",
        "    {",
        "        uint64 zero = 0",
        "        match (scratch.NewArray(4000, zero))",
        "        {",
        "            Ok(made) =>",
        "            {",
        "                var values = made",
        "                for (let i in 0..values.count)",
        "                {",
        "                    values[i] = seed.MultiplyWrapping(uint64.FromWrapping(i) + 1)",
        "                }",
        "                return values[3999]",
        "            }",
        "            Error(_) => return 0",
        "        }",
        "    }",
        "}",
        "",
        "may_block function uint64 Run(uint64 frames)",
        "{",
        "    region frame capacity 1048576",
        "    {",
        "        mutable uint64 total = 0",
        "        for (let index in 0..frames) maximum_iterations 100000",
        "        {",
        "            total = total.AddWrapping(Frame(frame, index))",
        "        }",
        "        return total",
        "    }",
        "}",
        "",
        "function uint64 TooBig()",
        "{",
        "    region frame capacity 1000",
        "    {",
        "        region scratch capacity 5000 in frame",
        "        {",
        "            uint64 zero = 0",
        "            match (scratch.NewArray(1, zero))",
        "            {",
        "                Ok(values) => return values[0]",
        "                Error(_) => return 1",
        "            }",
        "        }",
        "    }",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let output = run("inner_regions", &program, options, "game.Run", &["1000"]);
        assert_eq!(output.status.code(), Some(0), "{}", standard_error(&output));
        assert_eq!(standard_output(&output).trim(), "1998000000");
        let output = run("inner_regions", &program, options, "game.TooBig", &[]);
        let message = standard_error(&output);
        assert!(
            message.contains("an inner region does not fit into the rest of its parent region"),
            "{message}"
        );
    }
}

#[test]
fn split_tasks_give_the_same_answer_on_all_cores() {
    let program = [
        "realtime task void Move(",
        "    exclusive Array<vector3_float32> positions,",
        "    exclusive Array<vector3_float32> velocities,",
        "    shared Array<float32> settings",
        ")",
        "{",
        "    let gravity = vector3_float32{x: 0.0, y: settings[0], z: 0.0}",
        "    let step = settings[1]",
        "    for (let i in 0..positions.count)",
        "    {",
        "        // Немного работы на тело: несколько шагов интегрирования.",
        "        for (let _ in 0..8)",
        "        {",
        "            velocities[i] = velocities[i] + gravity.Scaled(step)",
        "            positions[i] = positions[i] + velocities[i].Scaled(step)",
        "            if (positions[i].y < 0.0)",
        "            {",
        "                positions[i] = vector3_float32{x: positions[i].x, y: -positions[i].y, z: positions[i].z}",
        "                velocities[i] = vector3_float32{x: velocities[i].x, y: velocities[i].y * -0.8, z: velocities[i].z}",
        "            }",
        "        }",
        "    }",
        "}",
        "",
        "may_block function float64 Run(index count, uint32 frames, boolean split)",
        "{",
        "    region world capacity 100000000",
        "    {",
        "        let zero = vector3_float32{x: 0.0, y: 0.0, z: 0.0}",
        "        float32 none = 0.0",
        "        match (world.NewArray(count, zero))",
        "        {",
        "            Ok(madePositions) =>",
        "            {",
        "                var positions = madePositions",
        "                var velocities = match (world.NewArray(count, zero))",
        "                {",
        "                    Ok(made) => made",
        "                    Error(_) => return -1.0",
        "                }",
        "                var settings = match (world.NewArray(2, none))",
        "                {",
        "                    Ok(made) => made",
        "                    Error(_) => return -1.0",
        "                }",
        "                settings[0] = -9.8",
        "                settings[1] = 0.002",
        "                for (let i in 0..count)",
        "                {",
        "                    let f = float32.FromNearest(i % 1000)",
        "                    positions[i] = vector3_float32{x: f, y: 10.0 + f * 0.01, z: 0.0}",
        "                    velocities[i] = vector3_float32{x: 1.0, y: f * 0.001, z: 0.0}",
        "                }",
        "                for (let _ in 0..frames)",
        "                {",
        "                    if (split)",
        "                    {",
        "                        parallel",
        "                        {",
        "                            Move(split positions, split velocities, settings)",
        "                        }",
        "                    }",
        "                    else",
        "                    {",
        "                        Move(positions, velocities, settings)",
        "                    }",
        "                }",
        "                mutable float64 sum = 0.0",
        "                for (let i in 0..count)",
        "                {",
        "                    sum = sum + float64.From(positions[i].y)",
        "                }",
        "                return sum",
        "            }",
        "            Error(_) => return -1.0",
        "        }",
        "    }",
        "}",
        "",
        "may_block function int32 Mismatch()",
        "{",
        "    region world capacity 1000000",
        "    {",
        "        let zero = vector3_float32{x: 0.0, y: 0.0, z: 0.0}",
        "        float32 none = 0.0",
        "        var positions = match (world.NewArray(5000, zero))",
        "        {",
        "            Ok(made) => made",
        "            Error(_) => return 1",
        "        }",
        "        var velocities = match (world.NewArray(4000, zero))",
        "        {",
        "            Ok(made) => made",
        "            Error(_) => return 1",
        "        }",
        "        let settings = match (world.NewArray(2, none))",
        "        {",
        "            Ok(made) => made",
        "            Error(_) => return 1",
        "        }",
        "        parallel",
        "        {",
        "            Move(split positions, split velocities, settings)",
        "        }",
        "        return 0",
        "    }",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let together = run(
            "split_tasks",
            &program,
            options,
            "game.Run",
            &["5000", "2", "true"],
        );
        let alone = run(
            "split_tasks",
            &program,
            options,
            "game.Run",
            &["5000", "2", "false"],
        );
        assert_eq!(
            together.status.code(),
            Some(0),
            "{}",
            standard_error(&together)
        );
        assert_eq!(standard_output(&together), standard_output(&alone));
        let mismatch = run("split_tasks", &program, options, "game.Mismatch", &[]);
        assert!(
            standard_error(&mismatch).contains("have different lengths"),
            "{}",
            standard_error(&mismatch)
        );
    }
}

#[test]
fn split_columns_give_the_same_answer() {
    let program = [
        "struct Body",
        "{",
        "    public vector3_float32 position",
        "    public vector3_float32 velocity",
        "    public float32 mass",
        "}",
        "",
        "realtime task void Move(exclusive Columns<Body> bodies, shared Array<float32> settings)",
        "{",
        "    let gravity = vector3_float32{x: 0.0, y: settings[0], z: 0.0}",
        "    let step = settings[1]",
        "    for (let i in 0..bodies.count)",
        "    {",
        "        for (let _ in 0..8)",
        "        {",
        "            bodies[i].velocity = bodies[i].velocity + gravity.Scaled(step * bodies[i].mass)",
        "            bodies[i].position = bodies[i].position + bodies[i].velocity.Scaled(step)",
        "        }",
        "    }",
        "}",
        "",
        "may_block function float64 Run(index count, uint32 frames, boolean split)",
        "{",
        "    region world capacity 100000000",
        "    {",
        "        let zero = vector3_float32{x: 0.0, y: 0.0, z: 0.0}",
        "        float32 none = 0.0",
        "        var bodies = match (world.NewColumns(count, Body{position: zero, velocity: zero, mass: 1.0}))",
        "        {",
        "            Ok(made) => made",
        "            Error(_) => return -1.0",
        "        }",
        "        var settings = match (world.NewArray(2, none))",
        "        {",
        "            Ok(made) => made",
        "            Error(_) => return -1.0",
        "        }",
        "        settings[0] = -9.8",
        "        settings[1] = 0.002",
        "        for (let i in 0..count)",
        "        {",
        "            let f = float32.FromNearest(i % 1000)",
        "            bodies[i] = Body{",
        "                position: vector3_float32{x: f, y: 10.0, z: 0.0},",
        "                velocity: vector3_float32{x: 1.0, y: f * 0.001, z: 0.0},",
        "                mass: 1.0 + f * 0.001",
        "            }",
        "        }",
        "        for (let _ in 0..frames)",
        "        {",
        "            if (split)",
        "            {",
        "                parallel",
        "                {",
        "                    Move(split bodies, settings)",
        "                }",
        "            }",
        "            else",
        "            {",
        "                Move(bodies, settings)",
        "            }",
        "        }",
        "        mutable float64 sum = 0.0",
        "        for (let i in 0..count)",
        "        {",
        "            sum = sum + float64.From(bodies[i].position.y) + float64.From(bodies[i].velocity.x)",
        "        }",
        "        return sum",
        "    }",
        "}",
    ];
    for options in [&[][..], &["--interpreter"][..]] {
        let together = run(
            "split_columns",
            &program,
            options,
            "game.Run",
            &["5000", "2", "true"],
        );
        let alone = run(
            "split_columns",
            &program,
            options,
            "game.Run",
            &["5000", "2", "false"],
        );
        assert_eq!(
            together.status.code(),
            Some(0),
            "{}",
            standard_error(&together)
        );
        assert_eq!(standard_output(&together), standard_output(&alone));
    }
}

#[test]
fn a_screen_without_a_window_shows_frames_and_closes() {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-run-screen-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let source = [
        "module game",
        "",
        "may_block function int32 Main()",
        "{",
        "    match (Screen.Open(4, 2, \"проверка\"))",
        "    {",
        "        Ok(_) => {}",
        "        Error(_) => { return 1 }",
        "    }",
        "    match (Screen.Open(4, 2, \"второй\"))",
        "    {",
        "        Error(AlreadyOpen) => {}",
        "        _ => { return 2 }",
        "    }",
        "    var frame = match (Gpu.NewTexture(4, 2, vector4_float32{x: 1.0, y: 0.5, z: 0.0, w: 1.0}))",
        "    {",
        "        Ok(texture) => texture",
        "        Error(_) => { return 3 }",
        "    }",
        "    mutable int32 frames = 0",
        "    while (Screen.IsOpen())",
        "    {",
        "        if (Screen.IsKeyDown(Key.Escape) || Screen.WasKeyPressed(Key.MouseLeft))",
        "        {",
        "            return 4",
        "        }",
        "        match (Screen.Show(frame))",
        "        {",
        "            Ok(_) => {}",
        "            Error(_) => { return 5 }",
        "        }",
        "        frames = frames + 1",
        "    }",
        "    Screen.Close()",
        "    match (Screen.Show(frame))",
        "    {",
        "        Error(NotOpen) => {}",
        "        _ => { return 6 }",
        "    }",
        "    Console.PrintLine(frames)",
        "    return 0",
        "}",
    ];
    std::fs::write(folder.join("main.flick"), source.join("\n")).expect("файл пишется");
    for options in [&[][..], &["--interpreter"][..]] {
        let capture = folder.join("frame.bmp");
        let output = Command::new(env!("CARGO_BIN_EXE_flick"))
            .arg("run")
            .args(options)
            .arg(&folder)
            .env("FLICK_SCREEN", "headless")
            .env("FLICK_SCREEN_FRAMES", "3")
            .env("FLICK_SCREEN_CAPTURE", &capture)
            .output()
            .expect("flick запускается");
        assert_eq!(
            standard_output(&output),
            "3",
            "{options:?}: {}",
            standard_error(&output)
        );
        let bitmap = std::fs::read(&capture).expect("кадр записан");
        assert_eq!(bitmap.len(), 54 + 4 * 2 * 4);
        // Линейная яркость 0.5 (ступень 128) кодируется в sRGB (188); порядок — BGRA.
        assert_eq!(&bitmap[54..58], &[0, 188, 255, 255]);
        let _ = std::fs::remove_file(&capture);
    }
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn sound_without_a_sound_card_is_written_to_a_file() {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-run-audio-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let source = [
        "module game",
        "",
        "may_block function int32 Main()",
        "{",
        "    if (AudioOutput.Open(48000).IsError())",
        "    {",
        "        return 1",
        "    }",
        "    match (AudioOutput.Open(48000))",
        "    {",
        "        Error(AlreadyOpen) => {}",
        "        _ => { return 2 }",
        "    }",
        "    region frame capacity 100000",
        "    {",
        "        float32 half = 0.5",
        "        let samples = match (frame.NewArray(2000, half))",
        "        {",
        "            Ok(made) => made",
        "            Error(_) => { return 3 }",
        "        }",
        "        let wanted = AudioOutput.FramesWanted()",
        "        if (wanted < 2000 || wanted > 2400)",
        "        {",
        "            return 4",
        "        }",
        "        Console.PrintLine(AudioOutput.Write(samples))",
        "    }",
        "    AudioOutput.Close()",
        "    Console.PrintLine(AudioOutput.IsOpen())",
        "    return 0",
        "}",
    ];
    std::fs::write(folder.join("main.flick"), source.join("\n")).expect("файл пишется");
    for options in [&[][..], &["--interpreter"][..]] {
        let capture = folder.join("sound.wav");
        let output = Command::new(env!("CARGO_BIN_EXE_flick"))
            .arg("run")
            .args(options)
            .arg(&folder)
            .env("FLICK_AUDIO", "silent")
            .env("FLICK_AUDIO_CAPTURE", &capture)
            .output()
            .expect("flick запускается");
        assert_eq!(
            standard_output(&output),
            "1000\nfalse",
            "{options:?}: {}",
            standard_error(&output)
        );
        let wave = std::fs::read(&capture).expect("звук записан");
        assert_eq!(wave.len(), 44 + 2000 * 2);
        assert_eq!(i16::from_le_bytes([wave[44], wave[45]]), 16384);
        let _ = std::fs::remove_file(&capture);
    }
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn typed_text_reaches_the_program_in_its_region() {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-run-typing-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let source = [
        "module game",
        "",
        "may_block function int32 Main()",
        "{",
        "    if (Screen.Open(2, 2, \"текст\").IsError())",
        "    {",
        "        return 1",
        "    }",
        "    region frame capacity 4096",
        "    {",
        "        match (Screen.TypedText(frame))",
        "        {",
        "            Ok(typed) => Console.PrintLine(typed)",
        "            Error(_) => { return 2 }",
        "        }",
        "    }",
        "    Screen.Close()",
        "    return 0",
        "}",
    ];
    std::fs::write(folder.join("main.flick"), source.join("\n")).expect("файл пишется");
    for options in [&[][..], &["--interpreter"][..]] {
        let output = Command::new(env!("CARGO_BIN_EXE_flick"))
            .arg("run")
            .args(options)
            .arg(&folder)
            .env("FLICK_SCREEN", "headless")
            .env("FLICK_SCREEN_TYPING", "Ник: Ёжик 🎮\u{8}")
            .output()
            .expect("flick запускается");
        assert_eq!(
            standard_output(&output),
            "Ник: Ёжик 🎮",
            "{options:?}: {}",
            standard_error(&output)
        );
    }
    let _ = std::fs::remove_dir_all(&folder);
}
