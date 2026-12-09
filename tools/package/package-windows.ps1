# Build and package a portable Windows x64 zip containing ballance-player.exe,
# ballance-tas-gui.exe, README.md, and self-contained native assets (~35 MiB).
param(
    [switch]$SkipBuild,
    [string]$Arch = "x64"
)

$ErrorActionPreference = "Stop"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..\..")
Set-Location $Root

if (-not $SkipBuild) {
    Write-Host "==> Building dist binaries (ballance-player, ballance-tas-gui)..."
    cargo build --profile dist -p ballance-player --bin ballance-player
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    cargo build --profile dist -p ballance-tas --features gui --bin ballance-tas-gui
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if (-not (Test-Path "assets\runtime\resource.pack")) {
    throw "assets\runtime\resource.pack not found"
}

$DistDir = Join-Path $Root "dist"
$Stage = Join-Path $DistDir "Ballance-Windows-$Arch"
$ZipPath = Join-Path $DistDir "Ballance-Windows-$Arch.zip"

if (Test-Path $Stage) { Remove-Item -Recurse -Force $Stage }
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }

New-Item -ItemType Directory -Force -Path (Join-Path $Stage "assets\runtime") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $Stage "assets\player") | Out-Null

Copy-Item "target\dist\ballance-player.exe" $Stage
Copy-Item "target\dist\ballance-tas-gui.exe" $Stage
Copy-Item "README.md" $Stage

Copy-Item "assets\runtime\shared.pack" (Join-Path $Stage "assets\runtime")
Copy-Item "assets\runtime\resource.pack" (Join-Path $Stage "assets\runtime")
Copy-Item "assets\runtime\Level_*.pack" (Join-Path $Stage "assets\runtime")
Copy-Item "assets\player\Menu.scene.json.gz" (Join-Path $Stage "assets\player")
Copy-Item "assets\player\menu.json" (Join-Path $Stage "assets\player")
Copy-Item -Recurse "assets\player\player_locales" (Join-Path $Stage "assets\player\player_locales")

Compress-Archive -Path $Stage -DestinationPath $ZipPath -CompressionLevel Optimal
Remove-Item -Recurse -Force $Stage
$SizeMB = [Math]::Round((Get-Item $ZipPath).Length / 1MB, 2)
Write-Host "==> Created $ZipPath ($SizeMB MiB)"
