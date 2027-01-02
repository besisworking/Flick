@echo off
call "%~dp0_common.bat" || exit /b 1
echo Проверки стандартной библиотеки (184): каждая идёт и интерпретатором, и машинным кодом.
"%FLICK%" test library/standard
pause
