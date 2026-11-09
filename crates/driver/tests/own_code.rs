//! `flick run --own-code` (основной) и `--cranelift`: программа идёт через свой генератор машинного кода (`x86_code`)
//! и отвечает так же, как через Cranelift, — и ответом, и остановкой с цепочкой вызовов.

use std::process::{Command, Output};

const PROGRAM: &str = "module game

function int64 Factorial(int64 value)
{
    if (value <= 1)
    {
        return 1
    }
    return value * Factorial(value - 1)
}

function uint8 Average(uint8 first, uint8 second)
{
    return uint8.FromWrapping((uint16.From(first) + uint16.From(second)) / 2)
}
";

/// Запускает функцию программы обоими генераторами.
fn run_both(test_name: &str, arguments: &[&str]) -> (Output, Output) {
    let folder =
        std::env::temp_dir().join(format!("flick-own-code-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    std::fs::write(folder.join("main.flick"), PROGRAM).expect("файл программы пишется");
    let run = |own: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flick"));
        command
            .arg("run")
            .arg(if own { "--own-code" } else { "--cranelift" });
        command
            .arg(&folder)
            .args(arguments)
            .output()
            .expect("flick запускается")
    };
    let outputs = (run(false), run(true));
    let _ = std::fs::remove_dir_all(&folder);
    outputs
}

#[test]
fn answers_match_cranelift() {
    for arguments in [
        &["game.Factorial", "20"][..],
        &["game.Factorial", "-3"],
        &["game.Average", "255", "253"],
    ] {
        let (cranelift, own) = run_both("answers", arguments);
        assert!(
            own.status.success(),
            "{}",
            String::from_utf8_lossy(&own.stderr)
        );
        assert_eq!(cranelift.stdout, own.stdout, "{arguments:?}");
    }
}

#[test]
fn overflow_stops_with_the_same_place_and_calls() {
    let (cranelift, own) = run_both("overflow", &["game.Factorial", "25"]);
    assert_eq!(own.status.code(), Some(101));
    let stderr = String::from_utf8_lossy(&own.stderr);
    assert!(stderr.contains("integer overflow at"), "{stderr}");
    assert!(stderr.contains("called from"), "{stderr}");
    assert_eq!(cranelift.stderr, own.stderr);
}
