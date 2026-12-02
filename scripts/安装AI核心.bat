@echo off
chcp 65001 >nul
powershell -NoProfile -Command "Start-Process powershell.exe -ArgumentList '-NoProfile -ExecutionPolicy Bypass -File \"D:\git\WindInput\scripts\deploy-to-installed.ps1\"' -Verb RunAs -Wait"
echo.
if exist "D:\tmp\windinput-deploy.log" type "D:\tmp\windinput-deploy.log" | findstr /C:"SUCCESS" /C:"ERROR" /C:"Backing up" /C:"Replacing"
pause
