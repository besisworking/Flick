@echo off
call "%~dp0_common.bat" || exit /b 1
echo Компилятор, написанный на Flick: его лексер разбирает приветствие на токены.
"%FLICK%" run compiler -- tokens examples/hello/hello.flick
pause
