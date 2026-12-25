@echo off
rem Double-click to run. The real work is in scripts\build-windows.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\build-windows.ps1"
echo.
pause
