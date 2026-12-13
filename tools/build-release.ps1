# Builds the release exe, embeds the app icon and copies it to dist\.
# Usage: powershell -ExecutionPolicy Bypass -File tools\build-release.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root


cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

$dist = Join-Path $root 'dist'
$exe = Join-Path $dist 'mars.exe'
New-Item -ItemType Directory -Force $dist | Out-Null
Copy-Item (Join-Path $root 'target\release\mars.exe') $exe -Force
# Absolute paths: the resource-update API does not resolve PowerShell's location.
python (Join-Path $root 'tools\set_icon.py') $exe (Join-Path $root 'assets\icon\mars.ico')
if ($LASTEXITCODE -ne 0) { throw 'icon embedding failed' }
Write-Host "dist\mars.exe ready"
