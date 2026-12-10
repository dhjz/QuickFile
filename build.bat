@echo off
setlocal

cd /d "%~dp0"

if not defined RUSTUP_HOME set "RUSTUP_HOME=D:\rust\.rustup"
if not defined CARGO_HOME set "CARGO_HOME=D:\rust\.cargo"
set "PATH=%CARGO_HOME%\bin;%CARGO_HOME%\..\w64devkit\bin;%PATH%"

echo [1/2] Building release CPUI binary...
cargo build --release
if %errorlevel% neq 0 (
    echo [ERROR] Build failed with exit code %errorlevel%
    pause
    exit /b %errorlevel%
)

echo [2/2] Build succeeded!
if exist "%~dp0config\config.toml" (
    copy /y "%~dp0config\config.toml" "%~dp0target\release\config.toml" >nul
)
echo Output: "%~dp0target\release\QuickFile.exe"
pause
endlocal
