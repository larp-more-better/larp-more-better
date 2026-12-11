@echo off
setlocal
title larp - Play

if not exist "%~dp0play.ps1" (
    echo ====================================================================
    echo  ERROR: play.ps1 was not found next to PLAY.bat.
    echo ====================================================================
    echo.
    echo  If you opened PLAY.bat directly inside the ZIP archive, Windows only
    echo  extracted this single file.
    echo.
    echo  Please extract the ENTIRE ZIP to a normal folder first
    echo  (for example: C:\Larp\) and then double-click PLAY.bat there.
    echo.
    pause
    exit /b 1
)

powershell.exe -NoProfile -ExecutionPolicy Bypass -STA -File "%~dp0play.ps1" %*
set "RC=%ERRORLEVEL%"
if not "%RC%"=="0" (
    echo.
    pause
)
exit /b %RC%
