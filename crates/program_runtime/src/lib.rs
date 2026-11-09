//! Запуск готовой программы (`flick build`): машинный код программы лежит в самом
//! исполняемом файле (`executable_image`), здесь он загружается и выполняется.
//!
//! Этим пользуются два файла: маленький `flick_runtime` (основа готовых программ, без
//! компилятора) и сам `flick` (если `flick_runtime` рядом нет, программа собирается на нём).

use std::process::ExitCode;

use native_execution::{CompiledProgram, GpuRunner, NativeValue};

/// Стек потока программы: у главного потока Windows лишь 1 МБ (у Linux — 8), а программам
/// Flick нужно больше.
const PROGRAM_STACK_SIZE: usize = 64 * 1024 * 1024;

/// Выполняет `work` на потоке с большим стеком. Окно, ввод и звук живут в этом потоке
/// целиком, так что им всё равно, какой он.
pub fn run_on_a_large_stack(work: fn() -> ExitCode) -> ExitCode {
    let worker = std::thread::Builder::new()
        .name("flick".to_string())
        .stack_size(PROGRAM_STACK_SIZE)
        .spawn(work);
    match worker {
        Ok(worker) => worker.join().unwrap_or(ExitCode::FAILURE),
        Err(_) => work(),
    }
}

/// Если в этом исполняемом файле есть машинный код программы (`flick build`), выполняет
/// его со словами командной строки. `None` — программы в файле нет.
pub fn run_built_program() -> Option<ExitCode> {
    let path = std::env::current_exe().ok()?;
    let image = executable_image::find_in_file(&path).ok()??;
    screen::enable_console_colors();
    if !native_execution::own_code_runs_here() {
        eprintln!("error: this program needs an x86-64 processor with AVX2 (x86-64-v3)");
        return Some(ExitCode::FAILURE);
    }
    let (program, gpu_setup) = match CompiledProgram::from_image(&image) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("error: the program inside this file cannot be loaded: {error}");
            return Some(ExitCode::FAILURE);
        }
    };
    // Видеокарта, если программа с ней работает и она есть; иначе ядра и рисование идут на
    // процессоре (тот же ответ, медленнее).
    if let Some(setup) = gpu_setup {
        match gpu_device::GpuDevice::open() {
            Ok(device) => native_execution::attach_gpu(GpuRunner::with_setup(device, setup)),
            Err(error) => {
                eprintln!(
                    "warning: kernels and drawing run on the processor: no video card: {error}"
                );
            }
        }
    }
    let arguments: Vec<NativeValue> = if program.takes_texts() {
        vec![NativeValue::Texts(std::env::args().skip(1).collect())]
    } else {
        Vec::new()
    };
    match program.run(&arguments) {
        Ok(NativeValue::Integer(code)) => Some(ExitCode::from((code & 0xFF) as u8)),
        Ok(_) => Some(ExitCode::SUCCESS),
        Err(error) => {
            eprintln!("error: {error}");
            Some(ExitCode::FAILURE)
        }
    }
}
