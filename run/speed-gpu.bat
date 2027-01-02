@echo off
call "%~dp0_common.bat" || exit /b 1
echo Мандельброт 1024x1024: одно ядро на процессоре, затем на видеокарте (лучшее из 5).
echo Суммы должны совпадать бит в бит. Для видеокарты нужен драйвер Vulkan.
"%FLICK%" run --time --repeat 5 --cpu examples/gpu_speed speed.Checksum 1024
"%FLICK%" run --time --repeat 5 --gpu examples/gpu_speed speed.Checksum 1024
pause
