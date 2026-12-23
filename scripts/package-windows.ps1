param()
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
if ($env:OS -ne 'Windows_NT') {
    throw 'Run this script on Windows. On macOS use scripts/package-desktop.sh.'
}

$nativeTarget = (& rustc --print host-tuple).Trim()
if ($LASTEXITCODE -ne 0 -or $nativeTarget -ne 'x86_64-pc-windows-msvc') {
    throw 'This installer configuration needs the x86_64-pc-windows-msvc Rust toolchain.'
}

& python scripts/prepare-desktop.py
if ($LASTEXITCODE -ne 0) { throw 'FFmpeg preparation failed.' }
& npm.cmd ci
if ($LASTEXITCODE -ne 0) { throw 'npm ci failed.' }
& npm.cmd run desktop:build -- --bundles nsis -- --locked
if ($LASTEXITCODE -ne 0) { throw 'Tauri Windows packaging failed.' }

New-Item -ItemType Directory -Force -Path 'dist' | Out-Null
$installers = @(Get-ChildItem 'target/release/bundle/nsis/*-setup.exe' -File)
if ($installers.Count -eq 0) { throw 'Build finished without an NSIS setup executable.' }
$installers | Copy-Item -Destination 'dist'
Write-Host 'Windows installers: dist/'
