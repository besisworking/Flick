//! `flick_runtime`: основа готовых программ. `flick build` кладёт машинный код программы
//! в копию этого файла; сам по себе (без программы) файл ничего не выполняет.

use std::process::ExitCode;

fn main() -> ExitCode {
    program_runtime::run_on_a_large_stack(|| {
        program_runtime::run_built_program().unwrap_or_else(|| {
            eprintln!(
                "error: this is the Flick program runtime; `flick build` puts a program inside a copy of it"
            );
            ExitCode::from(2)
        })
    })
}
