@echo off
call "%~dp0_common.bat" || exit /b 1
echo Текстуры видеокарты: ядро рисует шахматную доску, второе её смягчает.
echo Проверки идут на видеокарте, если она есть, иначе на процессоре.
"%FLICK%" test examples/gpu
pause
