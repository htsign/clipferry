@echo off
rem Double-click to run. The real work is in scripts\deploy-relay.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\deploy-relay.ps1"
echo.
pause
