# Packages `sidecar/wechat_bridge.py` as a Tauri 2 externalBin executable on Windows.
# Run from the repository root on Windows after installing `sidecar/requirements.txt`:
#   pwsh sidecar/build_sidecar.ps1
$ErrorActionPreference = "Stop"

$TargetTriple = (& rustc -vV | Select-String "^host:" | ForEach-Object { $_.ToString().Split(" ")[1].Trim() })
if (-not $TargetTriple) {
    throw "Could not determine Rust host target triple via rustc -vV"
}

$OutDir = Join-Path $PSScriptRoot "..\src-tauri\binaries"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

python -m PyInstaller `
    --onefile `
    --console `
    --name "wechat-bridge-$TargetTriple" `
    --distpath $OutDir `
    --workpath (Join-Path $PSScriptRoot "build") `
    --specpath (Join-Path $PSScriptRoot "build") `
    (Join-Path $PSScriptRoot "wechat_bridge.py")

Write-Host "Built sidecar: $(Join-Path $OutDir "wechat-bridge-$TargetTriple.exe")"
