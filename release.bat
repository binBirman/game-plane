@echo off
setlocal
cd /d "%~dp0"
powershell.exe -NoProfile -File "%~dp0tools\release.ps1"
set "rc=%errorlevel%"
if not "%rc%"=="0" echo Release failed. See the error above.
if not defined CI pause
exit /b %rc%
