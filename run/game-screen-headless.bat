@echo off
call "%~dp0_common.bat" || exit /b 1
echo Та же игра без окна и звука: 120 кадров, замер времени (проверка на любой машине).
set FLICK_SCREEN=headless
set FLICK_SCREEN_FRAMES=120
set FLICK_AUDIO=silent
"%FLICK%" run --time examples/screen
pause
