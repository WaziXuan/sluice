@echo off
rem Installs Sluice: open this file, or run it with the options of install.ps1.
setlocal
set "PS=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
rem Started from PowerShell 7, its module folders would not suit this one.
set "PSModulePath="
if exist "%~dp0install.ps1" goto install
rem Opened inside the zip, Windows takes out this file alone.
"%PS%" -NoProfile -Command "$l = $env:SLUICE_LANG; if (-not $l) { $l = (Get-UICulture).Name }; if ($l -like 'zh*') { [regex]::Unescape('\u627e\u4e0d\u5230 install.ps1\u3002\u8bf7\u5148\u628a\u6574\u4e2a\u538b\u7f29\u5305\u89e3\u538b\uff0c\u518d\u6253\u5f00\u89e3\u538b\u51fa\u6765\u7684 Install.cmd\u3002') } else { 'There is no install.ps1 here. Extract the whole zip first, then open the extracted Install.cmd.' }"
set "RESULT=1"
goto end
:install
"%PS%" -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
set "RESULT=%ERRORLEVEL%"
:end
pause
exit /b %RESULT%
