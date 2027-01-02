@echo off
call "%~dp0_common.bat" || exit /b 1
echo Массив структур по строкам против по столбцам: шаг движения 262144 тел, 16 раз.
"%FLICK%" benchmark examples/columns
pause
