//! `flick update` и `flick version`. `flick` ставится в `%LOCALAPPDATA%\Flick\bin`
//! (`tools\install.bat`), а `flick update` забирает свежий код (`git pull`), собирает
//! компилятор (`cargo build --release`, после первой сборки — секунды) и ставит его на
//! место запущенного.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Коммит, из которого собран этот `flick` (`build.rs`).
pub(crate) fn built_commit() -> Option<&'static str> {
    option_env!("FLICK_COMMIT").filter(|commit| !commit.is_empty())
}

pub(crate) fn show_version() -> ExitCode {
    match built_commit() {
        Some(commit) => println!("flick {}", short(commit)),
        None => println!("flick (commit unknown)"),
    }
    ExitCode::SUCCESS
}

/// Обновляет код в репозитории (`git pull`), собирает `flick` и заменяет им запущенный.
pub(crate) fn update() -> ExitCode {
    let Some(repository) = repository() else {
        eprintln!(
            "error: cannot find the Flick repository; run `tools/install.bat` from it once, or run `flick update` inside it"
        );
        return ExitCode::from(2);
    };
    println!("repository: {}", repository.display());
    if !run(Command::new("git")
        .arg("-C")
        .arg(&repository)
        .args(["pull", "--ff-only"]))
    {
        eprintln!("error: `git pull` failed; the compiler was not changed");
        return ExitCode::from(1);
    }
    let built = repository
        .join("target")
        .join("release")
        .join(executable_name());
    if !run(Command::new("cargo")
        .current_dir(&repository)
        .args(["build", "--release", "--bin", "flick"])
        .env_remove("CARGO_TARGET_DIR"))
    {
        eprintln!("error: the build failed; the compiler was not changed");
        return ExitCode::from(1);
    }
    let Ok(installed) = std::env::current_exe() else {
        eprintln!("error: cannot find the running flick");
        return ExitCode::from(1);
    };
    if same_file(&installed, &built) {
        println!("flick is built: {}", built.display());
        return ExitCode::SUCCESS;
    }
    match replace_running_executable(&installed, &built) {
        Ok(()) => {
            println!("flick updated: {}", installed.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: cannot replace flick: {error}");
            ExitCode::from(1)
        }
    }
}

fn executable_name() -> &'static str {
    if cfg!(windows) { "flick.exe" } else { "flick" }
}

/// Репозиторий: записанный установкой рядом с `flick` (`repository.txt`) или текущая
/// папка (и выше), если это он.
fn repository() -> Option<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|executable| {
            executable
                .parent()
                .map(|folder| folder.join("repository.txt"))
        })
        .and_then(|file| std::fs::read_to_string(file).ok())
        .map(|text| PathBuf::from(text.trim()));
    if let Some(path) = beside
        && is_repository(&path)
    {
        return Some(path);
    }
    let current = std::env::current_dir().ok()?;
    current
        .ancestors()
        .find(|folder| is_repository(folder))
        .map(Path::to_path_buf)
}

fn is_repository(folder: &Path) -> bool {
    folder.join(".git").exists() && folder.join("crates").join("driver").exists()
}

/// Команда с выводом в консоль; ответ — удалась ли.
fn run(command: &mut Command) -> bool {
    command.status().is_ok_and(|status| status.success())
}

fn same_file(first: &Path, second: &Path) -> bool {
    match (first.canonicalize(), second.canonicalize()) {
        (Ok(first), Ok(second)) => first == second,
        _ => false,
    }
}

/// Windows не даёт перезаписать запущенный файл, но даёт переименовать: старый
/// становится `flick.old.exe` (удаляется при следующем обновлении), новый ложится на его
/// место.
fn replace_running_executable(installed: &Path, built: &Path) -> std::io::Result<()> {
    let old = installed.with_extension("old.exe");
    let fresh = installed.with_extension("new.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::copy(built, &fresh)?;
    std::fs::rename(installed, &old)?;
    if let Err(error) = std::fs::rename(&fresh, installed) {
        let _ = std::fs::rename(&old, installed);
        return Err(error);
    }
    Ok(())
}

/// Первые 7 знаков коммита, как у `git log --oneline`.
fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}
