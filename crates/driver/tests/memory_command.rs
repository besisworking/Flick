//! `flick memory`: сколько памяти займёт каждый регион программы.

use std::process::Command;

/// Пишет программу во временную папку и печатает вывод `flick memory`.
fn memory_report(test_name: &str, source: &str) -> String {
    let folder =
        std::env::temp_dir().join(format!("flick-memory-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let file = folder.join("main.flick");
    std::fs::write(&file, source).expect("файл программы пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("memory")
        .arg(&file)
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).replace(&file.display().to_string(), "main.flick")
}

#[test]
fn regions_are_counted_through_calls_and_texts() {
    let report = memory_report(
        "counted",
        r#"module game

struct Pair
{
    int64 first
    int32 second
}

function Result<Array<Pair>, MemoryError> Pairs(shared Region frame, index count)
{
    return frame.NewArray(count, Pair{first: 0, second: 0})
}

function Result<Text, MemoryError> Label(shared Region frame, int32 score, float64 time)
{
    return frame.TextOf($"Счёт: {score}, время {time:2}")
}

may_block function int32 Main()
{
    region frame capacity 1024
    {
        int32 zero = 0
        let numbers = frame.NewArray(100, zero)
        let pairs = Pairs(frame, 10)
        let label = Label(frame, 7, 1.5)
        let joined = frame.Concatenate("ab", "cde")
    }
    region small capacity 64
    {
        let more = Pairs(small, 8)
    }
    return 0
}
"#,
    );
    // 100 × 4 + 3 на выравнивание; 10 × 16 + 7; «Счёт: » (10 байтов), int32 (11),
    // «, время » (13), float64 с двумя цифрами (313); «ab» + «cde».
    let first = 400 + 3 + 160 + 7 + 10 + 11 + 13 + 313 + 5;
    assert!(
        report.contains(&format!("takes at most {first} bytes -- ")),
        "{report}"
    );
    // 8 × 16 + 7 = 135 > 64: ёмкость мала.
    assert!(
        report
            .contains("takes at most 135 bytes -- MORE than the capacity: set it to at least 135"),
        "{report}"
    );
}

#[test]
fn data_and_loops_make_the_count_unknown() {
    let report = memory_report(
        "unknown",
        r#"module game

function index Sizes(Array<Text> arguments)
{
    return arguments.count
}

may_block function int32 Main(Array<Text> arguments)
{
    region frame capacity 4096
    {
        uint8 zero = 0
        let sized = frame.NewArray(Sizes(arguments), zero)
        for (let round in 0..10)
        {
            let repeated = frame.NewArray(4, zero)
        }
    }
    region each capacity 256
    {
        for (let round in 0..10)
        {
            region scratch capacity 64 in each
            {
                uint8 nothing = 0
                let inside = scratch.NewArray(16, nothing)
            }
        }
    }
    return 0
}
"#,
    );
    assert!(
        report
            .contains("main.flick:13: the number of elements is known only when the program runs"),
        "{report}"
    );
    assert!(
        report.contains("main.flick:16: it repeats in a loop"),
        "{report}"
    );
    // Регион внутри региона в цикле возвращает внешний к отметке: внешний берёт одну
    // итерацию — 64 байта и 94 на заголовок и выравнивание; внутренний — 16 байтов.
    assert!(report.contains("takes at most 158 bytes"), "{report}");
    assert!(report.contains("takes at most 16 bytes"), "{report}");
}
