@echo off
call "%~dp0_common.bat" || exit /b 1
echo Игра в окне: шар летит стрелками или WASD, щелчок мыши переносит цель,
echo пробел — рывок со звуком, колесо — размер шара, C — захват мыши,
echo Enter — чат, Escape — выход. Частота кадров — в углу окна.
"%FLICK%" run examples/screen
pause
