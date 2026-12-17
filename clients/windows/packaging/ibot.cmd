@echo off
rem iBot (the Start menu entry): start the bundled brain in its own window
rem unless one already answers, then ask for tasks and run each one with the
rem Windows client in its default mode, dry-run: nothing is clicked or typed.
rem No program of its own: cmd.exe runs this, and the brain runs through
rem ibot-brain.cmd (python.exe -I -B).
setlocal EnableExtensions DisableDelayedExpansion
title iBot
set "HERE=%~dp0"
set "CLIENT=%HERE%bin\ibot.exe"

echo Windows preview: iBot plans each task and shows what it would do.
echo It does not click or type yet.
echo.

rem Is a brain answering? --fake: fake backends, so the check installs no
rem input hooks and captures nothing from the screen; without --text it only
rem connects, and exits 0 when the brain answers.
"%CLIENT%" --fake >nul 2>&1
if not errorlevel 1 goto ready
echo Starting the iBot brain in its own window...
start "iBot brain" /min "%HERE%ibot-brain.cmd"
for /l %%i in (1,1,60) do (
  timeout /t 1 /nobreak >nul
  "%CLIENT%" --fake >nul 2>&1 && goto ready
)
echo The brain did not answer within a minute. Open the "iBot brain"
echo window on the taskbar to see why.
pause
exit /b 1

:ready
echo iBot is ready. Esc twice stops a task.
echo The brain keeps running in its own window; close that window to stop it.
echo.

:ask
set "TASK="
set /p "TASK=What should iBot do? "
if not defined TASK goto ask
rem Delayed expansion keeps & | < > ^ in the task as text; quotes are dropped
rem so the task stays one argument.
setlocal EnableDelayedExpansion
set "TASK=!TASK:"=!"
"!CLIENT!" --text "!TASK!"
endlocal
echo.
goto ask
