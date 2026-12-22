@echo off
setlocal
cd /d "%~dp0"
powershell.exe -NoProfile -File "%~dp0tools\release.ps1"
set "rc=%errorlevel%"
if "%rc%"=="1" echo Release command stopped. Check the message above.
if not defined CI pause
exit /b %rc%
