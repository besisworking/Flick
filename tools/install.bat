@echo off
rem Установка flick: сборка и копия в PATH, один раз.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1"
pause
