# Устанавливает готовый flick.exe (собранный GitHub, ветка windows-build) в
# %LOCALAPPDATA%\Flick\bin и добавляет эту папку в PATH. Rust не нужен — только git с
# доступом к репозиторию. Потом: `flick run examples/table`, обновление — `flick update`.
$ErrorActionPreference = "Stop"
$repository = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$bin = Join-Path $env:LOCALAPPDATA "Flick\bin"
New-Item -ItemType Directory -Force $bin | Out-Null

Write-Host "fetching the built compiler..."
git -C $repository fetch --quiet origin "+windows-build:refs/remotes/origin/windows-build"
if ($LASTEXITCODE -ne 0) { throw "cannot fetch the windows-build branch (GitHub may still be building it)" }
$archive = Join-Path $env:TEMP "flick-windows-build.zip"
git -C $repository archive --format=zip -o $archive origin/windows-build
if ($LASTEXITCODE -ne 0) { throw "cannot unpack the windows-build branch" }
$unpacked = Join-Path $env:TEMP "flick-windows-build"
Remove-Item -Recurse -Force $unpacked -ErrorAction SilentlyContinue
Expand-Archive -Path $archive -DestinationPath $unpacked
Copy-Item (Join-Path $unpacked "flick.exe") (Join-Path $bin "flick.exe") -Force
Set-Content -Path (Join-Path $bin "repository.txt") -Value $repository
Remove-Item -Force $archive
Remove-Item -Recurse -Force $unpacked

$path = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not ($path -split ";" | Where-Object { $_ -eq $bin })) {
    [Environment]::SetEnvironmentVariable("Path", ($path.TrimEnd(";") + ";" + $bin), "User")
    Write-Host "added $bin to PATH: open a new terminal window"
}
& (Join-Path $bin "flick.exe") version
Write-Host "done: flick run examples/table   (update: flick update)"
