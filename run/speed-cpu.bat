@echo off
call "%~dp0_common.bat" || exit /b 1
echo Замеры скорости машинного кода: Мандельброт, снаряды, сортировка, сжатие,
echo контрольные суммы, запись текстур (лучшее и медианное время).
"%FLICK%" benchmark examples/speed
pause
