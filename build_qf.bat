@echo off
setlocal EnableDelayedExpansion

cd /d "%~dp0"

if not defined RUSTUP_HOME set "RUSTUP_HOME=D:\rust\.rustup"
if not defined CARGO_HOME set "CARGO_HOME=D:\rust\.cargo"
set "PATH=%CARGO_HOME%\bin;%CARGO_HOME%\..\w64devkit\bin;%PATH%"

set "VER=1.2.12"
for /f "tokens=3 delims= " %%v in ('findstr /r /c:"^version = " "%~dp0Cargo.toml"') do (
    set "VER=%%~v"
    goto :got_ver
)
:got_ver

set "MODE=%~1"
if "%MODE%"=="" (
    echo Select build mode ^(version %VER%^):
    echo   0: Run ^(debug^)
    echo   1: QuickFile
    echo   2: QuickFile+plugins
    echo   9: Both ^(1 + 2^)
    choice /c 0129 /n /m "Enter choice [0/1/2/9]: "
    if errorlevel 4 (
        set "MODE=9"
    ) else if errorlevel 3 (
        set "MODE=2"
    ) else if errorlevel 2 (
        set "MODE=1"
    ) else (
        set "MODE=0"
    )
)

if "%MODE%"=="0" goto :do_run

if not exist "%~dp0dist" mkdir "%~dp0dist"

if "%MODE%"=="1" goto :do_plain
if "%MODE%"=="2" goto :do_plugins
if "%MODE%"=="9" goto :do_both
echo [ERROR] Invalid mode: %MODE%
pause
exit /b 1

:do_run
echo [QuickFile] Running debug build...
if not exist "%~dp0target\debug" mkdir "%~dp0target\debug"
if exist "%~dp0config\config.toml" copy /y "%~dp0config\config.toml" "%~dp0target\debug\config.toml" >nul
cargo run
if errorlevel 1 goto :fail
if "%~1"=="" pause
goto :eof

:do_plain
call :build_plain
if errorlevel 1 goto :fail
goto :done

:do_plugins
call :build_plugins
if errorlevel 1 goto :fail
goto :done

:do_both
call :build_plain
if errorlevel 1 goto :fail
call :build_plugins
if errorlevel 1 goto :fail
goto :done

:build_plain
echo [QuickFile] Building release binary...
cargo build --release
if errorlevel 1 exit /b %errorlevel%
if exist "%~dp0config\config.toml" copy /y "%~dp0config\config.toml" "%~dp0target\release\config.toml" >nul
copy /y "%~dp0target\release\QuickFile.exe" "%~dp0dist\QuickFile.exe" >nul
set "ZIP=%~dp0dist\QuickFile.%VER%.win_x64.zip"
echo [QuickFile] Packaging "!ZIP!"...
powershell -NoProfile -Command "Compress-Archive -Path '%~dp0target\release\QuickFile.exe','%~dp0config\config.toml' -DestinationPath '!ZIP!' -Force"
if errorlevel 1 exit /b %errorlevel%
call :write_manifest standard "QuickFile.%VER%.win_x64.zip" "!ZIP!"
exit /b %errorlevel%

:build_plugins
echo [QuickFile+plugins] Building release binary...
cargo build --release --features plugins
if errorlevel 1 exit /b %errorlevel%
if exist "%~dp0config\config.toml" copy /y "%~dp0config\config.toml" "%~dp0target\release\config.toml" >nul
if exist "%~dp0config\config-plugins.toml" if not exist "%~dp0target\release\config-plugins.toml" copy /y "%~dp0config\config-plugins.toml" "%~dp0target\release\config-plugins.toml" >nul
copy /y "%~dp0target\release\QuickFile.exe" "%~dp0dist\QuickFile.exe" >nul
set "ZIP=%~dp0dist\QuickFile.%VER%.plugins.win_x64.zip"
echo [QuickFile+plugins] Packaging "!ZIP!"...
powershell -NoProfile -Command "Compress-Archive -Path '%~dp0target\release\QuickFile.exe','%~dp0config\config.toml','%~dp0config\config-plugins.toml' -DestinationPath '!ZIP!' -Force"
if errorlevel 1 exit /b %errorlevel%
call :write_manifest plugins "QuickFile.%VER%.plugins.win_x64.zip" "!ZIP!"
exit /b %errorlevel%

:write_manifest
set "CH=%~1"
set "PKG_NAME=%~2"
set "PKG_PATH=%~3"
set "MANIFEST=%~dp0dist\latest.json"
set "NOTES_FILE=%~dp0dist\release_notes.txt"
echo [QuickFile] Updating "!MANIFEST!" (%CH%)...
powershell -NoProfile -Command "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $mPath='%MANIFEST%'; $nPath='%NOTES_FILE%'; $ver='%VER%'; $ch='%CH%'; $name='%PKG_NAME%'; $size=(Get-Item '%PKG_PATH%').Length; $notes=\"QuickFile $ver\"; if(Test-Path $nPath){ $notes=(Get-Content $nPath -Raw -Encoding UTF8).Trim() }; $commit=''; try{ $commit=(git log -1 --format='%%h %%s' 2>$null | Out-String).Trim() } catch{}; $data=$null; if(Test-Path $mPath){ try{ $raw=Get-Content $mPath -Raw -Encoding UTF8 | ConvertFrom-Json; if($raw.version -eq $ver){ $data=$raw } } catch{} }; $pkgs=@{}; if($data -and $data.packages){ foreach($p in $data.packages.PSObject.Properties){ $pkgs[$p.Name]=$p.Value } }; $pkgs[$ch]=[ordered]@{ name=$name; url=\"https://github.com/dhjz/QuickFile/releases/latest/download/$name\"; size=[int64]$size }; $out=[ordered]@{ version=$ver; notes=$notes; commit=$commit; packages=$pkgs }; $json=$out | ConvertTo-Json -Depth 4; [System.IO.File]::WriteAllText($mPath, $json, (New-Object System.Text.UTF8Encoding($false)))"
exit /b %errorlevel%

:fail
echo [ERROR] Build failed!
pause
exit /b 1

:done
echo Done! Output in "%~dp0dist\"
if "%~1"=="" pause
endlocal
