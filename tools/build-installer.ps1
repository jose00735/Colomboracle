# Builds dist\Colomboracle-Setup-<version>.exe: a single per-user installer that
# carries the desktop app (with the Chrome extension inside), the model manager
# CLI and the model catalog.
#   powershell -ExecutionPolicy Bypass -File tools\build-installer.ps1 [-SkipTests]
param([switch]$SkipTests)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { $env:Path = "$cargoBin;$env:Path" }

if (-not $SkipTests) {
    cargo test --workspace
    if ($LASTEXITCODE -ne 0) { throw 'tests failed' }
}

cargo build --release -p colomboracle -p colombo-models
if ($LASTEXITCODE -ne 0) { throw 'app build failed' }

$payload = Join-Path $root 'target\payload'
New-Item -ItemType Directory -Force $payload | Out-Null
Copy-Item target\release\Colomboracle.exe, target\release\colombo-models.exe, models.toml -Destination $payload -Force

$env:COLOMBO_PAYLOAD_DIR = $payload
cargo build --release -p colombo-setup
$code = $LASTEXITCODE
Remove-Item Env:COLOMBO_PAYLOAD_DIR
if ($code -ne 0) { throw 'setup build failed' }

$version = (Select-String -Path crates\colombo-setup\Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
New-Item -ItemType Directory -Force dist | Out-Null
$out = Join-Path $root "dist\Colomboracle-Setup-$version.exe"
Copy-Item target\release\colombo-setup.exe $out -Force
$hash = (Get-FileHash $out -Algorithm SHA256).Hash.ToLower()
"{0}  {1}" -f $hash, (Split-Path $out -Leaf) | Set-Content -Encoding ascii "$out.sha256"
Write-Host ("Built {0} ({1:N1} MB)  sha256 {2}" -f $out, ((Get-Item $out).Length / 1MB), $hash)
