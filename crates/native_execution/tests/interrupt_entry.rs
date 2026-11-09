//! Вход обработчика прерывания (`interrupt_handler`) своим генератором: процессор кладёт
//! на стек рамку (`ss, rsp, rflags, cs, rip`) и код ошибки и переходит на вход; вход
//! сохраняет регистры, вызывает тело Flick и возвращается `iretq`.
//!
//! Настоящее прерывание в обычном процессе не устроить, но `iretq` в пределах одного уровня
//! защиты разрешён и здесь: тест сам кладёт такую же рамку и прыгает на вход — как
//! процессор, — а `iretq` возвращает его обратно.

// Нужен перевод в машинный код (возможность `compiler`, она включена по умолчанию).
#![cfg(all(
    feature = "compiler",
    target_arch = "x86_64",
    any(target_os = "linux", target_os = "windows")
))]
// Изобразить прерывание можно только командами процессора.
#![allow(unsafe_code)]

use intermediate_representation::Module;
use name_resolution::{ProgramFile, resolve_names};
use native_execution::{CodeGenerator, CompiledProgram, NativeValue};
use source_files::SourceFile;
use type_checking::check_types;

const PROGRAM: &str = "module kernel

hardware_permissions
{
    map_device_registers
    cpu_special_registers
}

registers Report
{
    uint64 stackPointer at 0
    uint64 codeSegment at 8
    uint64 flags at 16
}

/// Код ошибки здесь — адрес, куда обработчик пишет, что получил от «процессора».
interrupt_handler touches_hardware function void OnFault(InterruptFrame frame, uint64 errorCode)
{
    hardware
    {
        let report = Report.At(errorCode)
        report.stackPointer.WriteValue(frame.stackPointer)
        report.codeSegment.WriteValue(frame.codeSegment)
        report.flags.WriteValue(frame.flags)
    }
}

public touches_hardware function uint64 EntryAddress()
{
    mutable uint64 address = 0
    hardware
    {
        address = Processor.InterruptEntryAddress(OnFault)
    }
    return address
}
";

fn compile() -> Module {
    let source_file = SourceFile::new("kernel.flick", PROGRAM);
    let parsed = parser::parse(&source_file);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let program_files = [ProgramFile {
        source_file: &source_file,
        tree: &parsed.tree,
    }];
    let program = resolve_names(&program_files);
    let typed = check_types(&program_files, &program);
    let errors: Vec<String> = program
        .diagnostics
        .iter()
        .chain(&typed.diagnostics)
        .flatten()
        .filter(|diagnostic| diagnostic.severity == diagnostics::Severity::Error)
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    let lowered = lowering::lower_program(&program_files, &program, &typed);
    assert!(
        lowered.diagnostics.iter().all(Vec::is_empty),
        "lowering failed"
    );
    let mut module = lowered.module;
    optimization::optimize_module(&mut module);
    module
}

/// Что увидел тест вокруг «прерывания».
struct Observed {
    stack_pointer: u64,
    code_segment: u64,
    flags: u64,
    kept: [u64; 4],
}

/// Кладёт рамку прерывания с кодом ошибки `error_code` и переходит на `entry`; `iretq`
/// возвращает сюда. В `r12`–`r15` — числа, которые вход обязан сохранить.
fn simulate_interrupt(entry: u64, error_code: u64) -> Observed {
    let stack_pointer: u64;
    let code_segment: u64;
    let flags: u64;
    let mut kept = [0x1111_u64, 0x2222, 0x3333, 0x4444];
    // SAFETY: рамка — та же, что кладёт процессор; `iretq` входа снимает её и возвращает
    // `rsp`, `rflags` и место продолжения (`2:`). Ниже `rsp` ничего не трогается: сначала
    // отступ на 256 байт (красная зона System V). Вход сохраняет все регистры.
    unsafe {
        std::arch::asm!(
            "mov {saved}, rsp",
            "sub rsp, 256",
            "and rsp, -16",
            "mov {scratch:e}, ss",
            "push {scratch}",
            "push {saved}",
            "pushfq",
            "mov {flags}, [rsp]",
            "mov {segment:e}, cs",
            "push {segment}",
            "lea {scratch}, [rip + 2f]",
            "push {scratch}",
            "push {code}",
            "jmp {entry}",
            "2:",
            entry = in(reg) entry,
            code = in(reg) error_code,
            saved = out(reg) stack_pointer,
            segment = out(reg) code_segment,
            flags = out(reg) flags,
            scratch = out(reg) _,
            inout("r12") kept[0],
            inout("r13") kept[1],
            inout("r14") kept[2],
            inout("r15") kept[3],
        );
    }
    Observed {
        stack_pointer,
        code_segment,
        flags,
        kept,
    }
}

#[test]
fn interrupt_entries_save_everything_and_return_with_iretq() {
    if !native_execution::own_code_runs_here() {
        return;
    }
    let module = compile();
    let entry = module
        .function_by_name("kernel.EntryAddress")
        .expect("функция есть");
    let program =
        CompiledProgram::compile_with(&module, entry, CodeGenerator::Own).expect("переводится");
    let NativeValue::Integer(address) = program.run(&[]).expect("выполняется") else {
        panic!("адрес — число");
    };
    let mut report = [0u64; 3];
    let observed = simulate_interrupt(address as u64, report.as_mut_ptr() as u64);
    // Тело получило рамку как есть: `rsp` и `cs` прерванного кода, его флаги.
    let report = std::hint::black_box(report);
    assert_eq!(report[0], observed.stack_pointer);
    assert_eq!(report[1], observed.code_segment);
    assert_eq!(report[2], observed.flags);
    assert_eq!(observed.kept, [0x1111, 0x2222, 0x3333, 0x4444]);
}
