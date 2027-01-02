@echo off
call "%~dp0_common.bat" || exit /b 1
echo Первая программа: приветствие и сумма чисел.
"%FLICK%" run examples/hello
pause
