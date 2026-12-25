@echo off
rem Double-click to run. The real work is in scripts\build-android.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\build-android.ps1"
echo.
pause
