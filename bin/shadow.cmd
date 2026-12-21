@echo off
rem Shadowlang CLI for Windows: runs the shadow binary for this checkout's Rust workspace.
rem When rust\ has no local changes, it uses the binary CI built for this exact rust\ folder
rem (scripts\fetch-shadow.ps1, cached in %LOCALAPPDATA%\shadowlang\bin by rust\ tree hash), so
rem nothing compiles. Otherwise, or when no CI build exists yet, it builds with the quick profile
rem (optimized without link-time optimization, incremental; a no-op when the build is up to date).
rem   SHADOW_BUILD=1    always build from source
rem   SHADOW_NO_BUILD=1 never build: fail when there is no prebuilt binary
rem Or install shadow on your PATH instead: cargo install --path rust\crates\shadow-cli
setlocal
set "ROOT=%~dp0.."
if defined SHADOW_BUILD goto build
set "TREE="
for /f %%t in ('git -C "%ROOT%" rev-parse --verify --quiet HEAD:rust 2^>nul') do set "TREE=%%t"
if not defined TREE goto build
git -C "%ROOT%" diff --quiet HEAD -- rust >nul 2>nul || goto build
for /f %%f in ('git -C "%ROOT%" ls-files --others --exclude-standard -- rust 2^>nul') do goto build
if defined SHADOW_BIN_CACHE (set "CACHE=%SHADOW_BIN_CACHE%") else (set "CACHE=%LOCALAPPDATA%\shadowlang\bin")
set "PRE=%CACHE%\%TREE:~0,16%\shadow.exe"
if not exist "%PRE%" powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\scripts\fetch-shadow.ps1" -Quiet >nul
if exist "%PRE%" goto prebuilt

:build
if defined SHADOW_NO_BUILD (
  echo bin\shadow.cmd: no prebuilt shadow for this checkout, and SHADOW_NO_BUILD is set 1>&2
  exit /b 1
)
if defined CARGO_TARGET_DIR (set "BIN=%CARGO_TARGET_DIR%\quick\shadow.exe") else (set "BIN=%ROOT%\rust\target\quick\shadow.exe")
if not exist "%BIN%" echo bin\shadow.cmd: building shadow ^(cargo build --profile quick -p shadow-cli^)... 1>&2
cargo build --profile quick --locked --quiet --manifest-path "%ROOT%\rust\Cargo.toml" -p shadow-cli 1>&2 || exit /b 1
"%BIN%" %*
exit /b %ERRORLEVEL%

:prebuilt
"%PRE%" %*
exit /b %ERRORLEVEL%
