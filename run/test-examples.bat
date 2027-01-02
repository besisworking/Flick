@echo off
call "%~dp0_common.bat" || exit /b 1
echo Проверки всех примеров (examples): интерпретатор и машинный код должны совпадать.
"%FLICK%" test examples
pause
