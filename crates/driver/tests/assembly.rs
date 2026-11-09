//! Ассемблерные вставки (`assembly`) в машинном коде своего генератора: входы, команды,
//! выходы; значения компилятора в регистрах переживают вставку, которая портит те же
//! регистры. Cranelift и интерпретатор вставку не выполняют и говорят об этом.

use std::process::{Command, Output};

const PROGRAM: &str = r#"module cpu

hardware_permissions
{
    inline_assembly
}

/// Имя производителя процессора из `cpuid` (лист 0): 12 букв в ebx, edx, ecx.
public touches_hardware function uint64 VendorFirstWord()
{
    mutable uint64 vendor = 0
    hardware
    {
        assembly (in rax = 0, out rbx = vendor, clobber rcx, clobber rdx)
        {
            "xor ecx, ecx"
            "cpuid"
        }
    }
    return vendor
}

/// Арифметика во вставке, когда вокруг живут значения в регистрах.
public touches_hardware function uint64 Mixed(uint64 a, uint64 b)
{
    mutable uint64 total = 0
    mutable uint64 i = 0
    while (i < 10)
    {
        let before = a * i + b
        mutable uint64 result = 0
        mutable uint32 narrow = 0
        hardware
        {
            assembly (in rax = before, in r12 = i, out rdx = result, out r13 = narrow, clobber rbx, clobber r14, clobber r15)
            {
                "mov rdx, rax"
                "shl rdx, 3"
                "add rdx, r12"
                "mov rbx, 1"
                "mov r14, 2"
                "mov r15, 3"
                "lea r13, [rdx + 7]"
            }
        }
        total = total + result + uint64.From(narrow) + before + i
        i = i + 1
    }
    return total
}
"#;

fn run(test_name: &str, flags: &[&str], arguments: &[&str]) -> Output {
    let folder =
        std::env::temp_dir().join(format!("flick-assembly-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    std::fs::write(folder.join("cpu.flick"), PROGRAM).expect("файл программы пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("run")
        .args(flags)
        .arg(&folder)
        .args(arguments)
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    output
}

#[test]
fn assembly_moves_values_through_registers() {
    if !native_execution::own_code_runs_here() {
        return;
    }
    let output = run("mixed", &[], &["cpu.Mixed", "5", "3"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Σ по i < 10: r = 8·(5i + 3) + i, выход `narrow` = r + 7 (32 бита), плюс `before` и i.
    let expected: u64 = (0..10u64)
        .map(|i| {
            let before = 5 * i + 3;
            let result = before * 8 + i;
            result + (result + 7) + before + i
        })
        .sum();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{expected}\n")
    );
}

#[test]
fn assembly_runs_processor_commands() {
    if !native_execution::own_code_runs_here() {
        return;
    }
    let output = run("cpuid", &[], &["cpu.VendorFirstWord"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Первые четыре буквы имени производителя («Genu», «Auth»…): печатные ASCII.
    let vendor: u64 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .expect("число");
    assert!(
        vendor.to_le_bytes()[..4]
            .iter()
            .all(u8::is_ascii_alphanumeric),
        "{vendor:#x}"
    );
}

#[test]
fn other_ways_of_running_refuse_assembly() {
    let cranelift = run("cranelift", &["--cranelift"], &["cpu.Mixed", "5", "3"]);
    assert!(
        String::from_utf8_lossy(&cranelift.stderr)
            .contains("`assembly` runs only in our own code generator"),
        "{}",
        String::from_utf8_lossy(&cranelift.stderr)
    );
    let interpreter = run("interpreter", &["--interpreter"], &["cpu.Mixed", "5", "3"]);
    assert!(
        String::from_utf8_lossy(&interpreter.stderr)
            .contains("`assembly` runs only in machine code"),
        "{}",
        String::from_utf8_lossy(&interpreter.stderr)
    );
}
