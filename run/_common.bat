@echo off
rem Общая часть запускалок: UTF-8 в консоли, корень проекта, поиск flick.exe.
rem Если компилятор не собран — собирает release-версию сам.
chcp 65001 >nul
cd /d "%~dp0.."
set "FLICK=%CD%\target\release\flick.exe"
if not exist "%FLICK%" set "FLICK=%CD%\target\debug\flick.exe"
if not exist "%FLICK%" (
    echo Компилятор не собран: собираю release-версию, это несколько минут...
    cargo build --release -p driver
    if errorlevel 1 (
        echo Сборка не удалась.
        pause
        exit /b 1
    )
    set "FLICK=%CD%\target\release\flick.exe"
)
exit /b 0
