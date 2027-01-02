@echo off
call "%~dp0_common.bat" || exit /b 1
echo 3D-модель glTF в окне: свет, буфер глубины, вращение мышью. Escape — выход.
"%FLICK%" run examples/model -- examples/model/tube.glb
pause
