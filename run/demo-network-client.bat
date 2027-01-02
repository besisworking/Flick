@echo off
call "%~dp0_common.bat" || exit /b 1
echo Эхо-клиент UDP: шлёт приветствие на 127.0.0.1:27015 и меряет время ответа.
echo Сначала запусти demo-network-server.bat (можно на другой машине — адрес внутри файла).
"%FLICK%" run examples/network -- client 127.0.0.1:27015 привет
pause
