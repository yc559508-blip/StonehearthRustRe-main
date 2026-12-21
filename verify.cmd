@echo off
setlocal
cd /d "%~dp0"
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0verify-integration.ps1"
set "CODE=%ERRORLEVEL%"
echo.
if "%CODE%"=="0" (echo Integration files: OK) else (echo Integration files: FAILED)
exit /b %CODE%