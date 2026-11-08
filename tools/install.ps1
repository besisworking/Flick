# Ставит flick в %LOCALAPPDATA%\Flick\bin и добавляет эту папку в PATH: дальше
# `flick run examples/table` из любой папки, обновление — `flick update` (git pull и сборка).
$ErrorActionPreference = "Stop"
$repository = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$bin = Join-Path $env:LOCALAPPDATA "Flick\bin"
New-Item -ItemType Directory -Force $bin | Out-Null

Write-Host "building flick..."
Push-Location $repository
Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
cargo build --release --bin flick
$built = $LASTEXITCODE
Pop-Location
if ($built -ne 0) { throw "the build failed" }

Copy-Item (Join-Path $repository "target\release\flick.exe") (Join-Path $bin "flick.exe") -Force
Set-Content -Path (Join-Path $bin "repository.txt") -Value $repository

$path = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not ($path -split ";" | Where-Object { $_ -eq $bin })) {
    [Environment]::SetEnvironmentVariable("Path", ($path.TrimEnd(";") + ";" + $bin), "User")
    Write-Host "added $bin to PATH: open a new terminal window"
}
& (Join-Path $bin "flick.exe") version
Write-Host "done: flick run examples/table   (update: flick update)"
