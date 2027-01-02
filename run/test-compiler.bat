@echo off
call "%~dp0_common.bat" || exit /b 1
echo Компилятор на Flick (лексер, парсер, печать): проверка целиком, 0 ошибок.
echo Сверка с Rust-компилятором идёт в test-rust.bat; лексер вживую — demo-compiler.bat.
"%FLICK%" check compiler
pause
