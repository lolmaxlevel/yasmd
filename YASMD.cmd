@echo off
cd /d "%~dp0"
if not exist "target\debug\yasmd.exe" (
  echo Build the project with cargo build first.
  pause
  exit /b 1
)
start "" "target\debug\yasmd.exe"
