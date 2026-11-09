//! Находки `tools/fuzz/fuzz.py` (случайные программы тремя способами), уменьшенные до
//! сути: каждая программа из `tools/fuzz/found` печатает одно и то же интерпретатором,
//! через Cranelift и своим генератором — ровно то, что записано в её файле `.expected`.

use std::path::Path;
use std::process::Command;

#[test]
fn found_programs_answer_the_same_three_ways() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/fuzz/found");
    let mut programs: Vec<_> = std::fs::read_dir(&folder)
        .expect("папка читается")
        .map(|entry| entry.expect("запись папки").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "flick")
        })
        .collect();
    programs.sort();
    assert!(!programs.is_empty());
    for program in &programs {
        let expected = std::fs::read_to_string(program.with_extension("expected"))
            .expect("у программы есть ожидаемый вывод");
        for mode in ["--interpreter", "--cranelift", "--own"] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_flick"));
            command.arg("run");
            if mode != "--own" {
                command.arg(mode);
            }
            let output = command.arg(program).output().expect("flick запускается");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
                expected,
                "{} {mode}: {}",
                program.display(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
