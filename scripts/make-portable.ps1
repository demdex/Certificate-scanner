# Builds a portable "Certificate Scanner" folder on Windows.
# Run from the cert2csv folder in PowerShell:
#   powershell -ExecutionPolicy Bypass -File scripts\make-portable.ps1
#
# Needs Rust (https://rustup.rs) and internet access, once, on the build PC.
# The resulting folder (and zip) runs on any 64-bit Windows 10/11 PC without installing anything.

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$out    = Join-Path $root "dist\CertificateScanner"
$engine = Join-Path $out "engine"
$models = Join-Path $engine "models"
$tools  = Join-Path $root "dist\_tools"

Write-Host "1/4  Building the app..." -ForegroundColor Cyan
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

Write-Host "2/4  Building the LiteParse OCR engine (first time takes a while)..." -ForegroundColor Cyan
cargo install liteparse --locked --root $tools
if ($LASTEXITCODE -ne 0) { throw "cargo install liteparse failed" }

if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item -ItemType Directory -Force -Path $models | Out-Null

Copy-Item "target\release\cert2csv.exe" (Join-Path $out "Certificate Scanner.exe")
Copy-Item "fields.toml" $out
Copy-Item "README.md" $out
Copy-Item (Join-Path $tools "bin\lit.exe") $engine
# Any DLLs the engine needs that were built alongside it
Get-ChildItem (Join-Path $tools "bin") -Filter *.dll -ErrorAction SilentlyContinue | Copy-Item -Destination $engine

Write-Host "3/4  Downloading OCRia-nano-1.5 models + ONNX Runtime into the portable folder..." -ForegroundColor Cyan
$env:LITEPARSE_MODEL_DIR = $models
& (Join-Path $engine "lit.exe") models pull ocria-nano
if ($LASTEXITCODE -ne 0) { throw "model download failed" }

Write-Host "4/4  Zipping..." -ForegroundColor Cyan
$zip = Join-Path $root "dist\CertificateScanner-windows-x64.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path $out -DestinationPath $zip

Write-Host ""
Write-Host "Done." -ForegroundColor Green
Write-Host "Portable folder: $out"
Write-Host "Zip:             $zip"
Write-Host "Copy the folder (or zip) to a USB stick or any PC and run 'Certificate Scanner.exe'."
