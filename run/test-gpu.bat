@echo off
call "%~dp0_common.bat" || exit /b 1
echo Проверки видеокарты (Vulkan): обновляет рабочую копию (git pull), гоняет тесты GPU,
echo пишет отчёт gpu-report.txt в корне проекта. Нужен Vulkan SDK для spirv-val и слоя проверки.
if not exist "%CD%\check-gpu.bat" (
    echo Нет check-gpu.bat в корне проекта: он живёт только на машине автора.
    pause
    exit /b 1
)
call "%CD%\check-gpu.bat"
