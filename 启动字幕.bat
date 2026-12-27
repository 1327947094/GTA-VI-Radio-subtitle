@echo off
setlocal
if not exist "%~dp0VeyraSub.exe" (
    echo VeyraSub.exe is missing. Extract the complete package or run build.ps1.
    pause
    exit /b 2
)
"%~dp0VeyraSub.exe" %*
exit /b %errorlevel%
