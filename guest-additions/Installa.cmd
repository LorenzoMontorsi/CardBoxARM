@echo off
rem CardBox ARM Guest Additions for Windows 11 ARM64: signed virtio drivers,
rem the agent for clipboard and dropped files, and the shared folders.
rem "Installa.cmd /q" does not wait for a key at the end.
setlocal
cd /d "%~dp0"
net session >nul 2>&1
if errorlevel 1 (
    echo Servono i permessi di amministratore: conferma la richiesta di Windows.
    if "%~1"=="" powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
    if not "%~1"=="" powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -ArgumentList '%~1' -Verb RunAs"
    exit /b
)
if /i not "%PROCESSOR_ARCHITECTURE%"=="ARM64" (
    echo Questo CD e' per Windows ARM64.
    if /i not "%~1"=="/q" pause
    exit /b 1
)
set FAILED=0
set TO=%ProgramFiles%\CardBox

echo [1/4] Driver VirtIO...
pnputil /add-driver "windows\*.inf" /subdirs /install
call :check pnputil

echo [2/4] Schermo...
if not exist "%TO%" mkdir "%TO%"
if exist "%TO%\vgpusrv.exe" "%TO%\vgpusrv.exe" -u >nul 2>&1
taskkill /f /im viogpuap.exe >nul 2>&1
copy /y windows\viogpudo\vgpusrv.exe "%TO%" >nul
call :check vgpusrv
copy /y windows\viogpudo\viogpuap.exe "%TO%" >nul
call :check viogpuap
"%TO%\vgpusrv.exe" -i
call :check "vgpusrv -i"
rem Windows would also use the screen of the firmware, which nobody sees.
timeout /t 5 /nobreak >nul
DisplaySwitch.exe /internal

echo [3/4] Appunti e file trascinati...
msiexec /i "%CD%\windows\spice-vdagent-x64-0.13.0.msi" /qn /norestart
call :check spice-vdagent

echo [4/4] Cartelle condivise...
sc stop VirtioFsSvc >nul 2>&1
msiexec /i "%CD%\windows\winfsp-2.2.26323.msi" /qn /norestart
call :check winfsp
copy /y windows\viofs\virtiofs.exe "%TO%" >nul
call :check virtiofs
rem Names of Windows programs come in any case.
reg add HKLM\SOFTWARE\VirtIO-FS /v CaseInsensitive /t REG_DWORD /d 1 /f >nul
sc create VirtioFsSvc binPath= "\"%TO%\virtiofs.exe\"" start= auto depend= WinFsp.Launcher DisplayName= "CardBox - Cartelle condivise" >nul
if errorlevel 1 if not errorlevel 1073 call :check "sc create"
sc start VirtioFsSvc >nul

echo.
if %FAILED%==0 (
    echo Fatto. Riavvia Windows per finire. / Done. Restart Windows to finish.
) else (
    echo Qualcosa non e' riuscito: guarda i messaggi qui sopra.
)
if /i not "%~1"=="/q" pause
exit /b %FAILED%

rem 259: nothing to do; 3010 and 1641: done, after a restart.
:check
set CODE=%errorlevel%
if %CODE%==0 exit /b 0
if %CODE%==259 exit /b 0
if %CODE%==3010 exit /b 0
if %CODE%==1641 exit /b 0
echo   %~1: errore %CODE%
set FAILED=1
exit /b 0
