$ErrorActionPreference = "Stop"
$DllTool = "D:\git\rime-ai\bin\llvm-dlltool.exe"
if (-not (Test-Path $DllTool)) {
    $tb = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\llvm-ar.exe"
    Copy-Item $tb $DllTool -Force
}

$Tb = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin"
$RustLld = "$Tb\rust-lld.exe".Replace("\", "/")
$DllToolNorm = $DllTool.Replace("\", "/")
$env:RUSTFLAGS = "-C dlltool=$DllToolNorm -C linker=$RustLld"
Set-Location "D:\git\WindInput\wind_input"
cargo build --profile dev-variant -p wind_service
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$BuiltExe = "D:\git\WindInput\wind_input\target\dev-variant\wind_input.exe"
$PortExe = "D:\git\WindInput-Portable\WindInput-0.134.0\wind_input.exe"

Get-Process -Name "wind_input" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300
Copy-Item $BuiltExe $PortExe -Force
$Strip = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\llvm-strip.exe"
if (Test-Path $Strip) {
    & $Strip --strip-debug $PortExe
}
Write-Host "Deployed AI-enhanced wind_input.exe -> $PortExe"
