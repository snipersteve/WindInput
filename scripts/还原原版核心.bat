@echo off
chcp 65001 >nul
powershell -NoProfile -Command "Start-Process powershell.exe -ArgumentList '-NoProfile -ExecutionPolicy Bypass -Command \"Get-Process wind_input -EA SilentlyContinue | Stop-Process -Force; Start-Sleep -Ms 500; Copy-Item ''C:\Program Files\WindInput\wind_input.exe.orig'' ''C:\Program Files\WindInput\wind_input.exe'' -Force; Start-Process explorer.exe ''C:\Program Files\WindInput\wind_input.exe''\"' -Verb RunAs -Wait"
echo 已还原原版 wind_input.exe。
pause
