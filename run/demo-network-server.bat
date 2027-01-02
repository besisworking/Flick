@echo off
call "%~dp0_common.bat" || exit /b 1
echo Эхо-сервер UDP на порту 27015: отвечает на каждый пакет тем же текстом.
echo Запусти рядом demo-network-client.bat. Windows может спросить разрешение на сеть.
"%FLICK%" run examples/network -- server 27015
pause
