@echo off
call "%~dp0_common.bat" || exit /b 1
echo Таблица в консоли.
"%FLICK%" run examples/table
pause
