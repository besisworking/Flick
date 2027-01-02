@echo off
call "%~dp0_common.bat" || exit /b 1
echo Все тесты компилятора на Rust (694): это надолго, минуты. Нужен установленный Rust.
cargo test --workspace
pause
