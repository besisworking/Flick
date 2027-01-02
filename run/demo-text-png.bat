@echo off
call "%~dp0_common.bat" || exit /b 1
echo Строка текста шрифтом TrueType — в картинку run\hello.png (чёрным по белому).
"%FLICK%" run examples/text -- C:\Windows\Fonts\arial.ttf "Привет, Flick!" "%~dp0hello.png" 48
pause
