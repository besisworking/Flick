//! `flick update` и `flick version`: готовый `flick.exe` собирает GitHub (ветка
//! `windows-build`, `.github/workflows/windows-build.yml`), а `flick update` забирает его
//! через git того же репозитория — с теми же правами, что `git pull`. Rust на компьютере
//! не нужен.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Ветка с готовым `flick.exe` и файлом `commit.txt` (из какого коммита он собран).
const BUILD_BRANCH: &str = "windows-build";

/// Коммит, из которого собран этот `flick` (сборка GitHub задаёт `FLICK_COMMIT`).
pub(crate) fn built_commit() -> Option<&'static str> {
    option_env!("FLICK_COMMIT").filter(|commit| !commit.is_empty())
}

pub(crate) fn show_version() -> ExitCode {
    match built_commit() {
        Some(commit) => println!("flick {}", short(commit)),
        None => println!("flick (built locally)"),
    }
    ExitCode::SUCCESS
}

/// Обновляет код в репозитории (`git pull`) и сам `flick` — до последней сборки GitHub.
pub(crate) fn update() -> ExitCode {
    if !cfg!(windows) {
        eprintln!(
            "error: GitHub builds flick only for Windows; elsewhere build it with `cargo build --release --bin flick`"
        );
        return ExitCode::from(2);
    }
    let Some(repository) = repository() else {
        eprintln!(
            "error: cannot find the Flick repository; run `tools\\install.bat` from it once, or run `flick update` inside it"
        );
        return ExitCode::from(2);
    };
    println!("repository: {}", repository.display());
    if !git(&repository, &["pull", "--ff-only"]) {
        eprintln!("error: `git pull` failed; the compiler was not changed");
        return ExitCode::from(1);
    }
    // Явная ссылка: в клоне только с master `git fetch origin windows-build` не обновил бы
    // `origin/windows-build`.
    let refspec = format!("+{BUILD_BRANCH}:refs/remotes/origin/{BUILD_BRANCH}");
    if !git(&repository, &["fetch", "--quiet", "origin", &refspec]) {
        eprintln!("error: cannot fetch the `{BUILD_BRANCH}` branch with the built compiler");
        return ExitCode::from(1);
    }
    let remote = format!("origin/{BUILD_BRANCH}");
    let built = git_output(&repository, &["show", &format!("{remote}:commit.txt")])
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
        .unwrap_or_default();
    let head = git_output(&repository, &["rev-parse", "HEAD"])
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
        .unwrap_or_default();
    if built != head {
        println!(
            "note: the newest code is {}, but the compiler is built for {} yet; GitHub needs a few minutes after a commit, run `flick update` again later",
            short(&head),
            short(&built)
        );
    }
    if built_commit() == Some(built.as_str()) {
        println!("flick is up to date ({})", short(&built));
        return ExitCode::SUCCESS;
    }
    let Some(bytes) = git_output(&repository, &["show", &format!("{remote}:flick.exe")]) else {
        eprintln!("error: the `{BUILD_BRANCH}` branch has no flick.exe");
        return ExitCode::from(1);
    };
    match replace_running_executable(&bytes) {
        Ok(path) => {
            println!("flick updated to {}: {}", short(&built), path.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: cannot replace flick: {error}");
            ExitCode::from(1)
        }
    }
}

/// Репозиторий: записанный установкой рядом с `flick.exe` (`repository.txt`) или текущая
/// папка, если это он.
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
        && path.join(".git").exists()
    {
        return Some(path);
    }
    let current = std::env::current_dir().ok()?;
    current
        .ancestors()
        .find(|folder| folder.join(".git").exists() && folder.join("crates").exists())
        .map(Path::to_path_buf)
}

/// Команда git с выводом в консоль; ответ — удалась ли.
fn git(repository: &Path, arguments: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .status()
        .is_ok_and(|status| status.success())
}

/// Вывод команды git байтами (файлы из ветки — без перекодировки).
fn git_output(repository: &Path, arguments: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// Windows не даёт перезаписать запущенный файл, но даёт переименовать: старый `flick.exe`
/// становится `flick.old.exe` (удаляется при следующем обновлении), новый ложится на его
/// место.
fn replace_running_executable(bytes: &[u8]) -> std::io::Result<PathBuf> {
    let executable = std::env::current_exe()?;
    let old = executable.with_extension("old.exe");
    let fresh = executable.with_extension("new.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::write(&fresh, bytes)?;
    std::fs::rename(&executable, &old)?;
    if let Err(error) = std::fs::rename(&fresh, &executable) {
        let _ = std::fs::rename(&old, &executable);
        return Err(error);
    }
    Ok(executable)
}

/// Первые 7 знаков коммита, как у `git log --oneline`.
fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}
