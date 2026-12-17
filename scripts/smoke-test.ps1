# Checks the portable folder works on its own: OCRs a generated test image
# with the build machine's cached libraries hidden, using the same
# environment the app sets up.
$ErrorActionPreference = "Stop"
$root   = Split-Path -Parent $PSScriptRoot
$out    = Join-Path $root "dist\CertificateScanner"
$engine = Join-Path $out "engine"

Write-Host "Portable folder contents:"
Get-ChildItem $out -Recurse -File | ForEach-Object {
    "{0,12:N0}  {1}" -f $_.Length, $_.FullName.Substring($out.Length + 1)
}

foreach ($f in @("Certificate Scanner.exe", "engine\lit.exe", "engine\pdfium.dll")) {
    if (-not (Test-Path (Join-Path $out $f))) { throw "Missing from portable folder: $f" }
}
$ort = Get-ChildItem $engine -Recurse -Filter onnxruntime.dll | Select-Object -First 1
if (-not $ort) { throw "Missing from portable folder: onnxruntime.dll" }

# Hide the build machine's caches so only the portable copies can be used
$hidden = @()
foreach ($d in @("$env:LOCALAPPDATA\pdfium-rs", "$env:LOCALAPPDATA\liteparse", "$env:USERPROFILE\.cache\liteparse")) {
    if (Test-Path $d) { Rename-Item $d "$d.hidden"; $hidden += $d }
}

try {
    # Make a certificate-like test image
    Add-Type -AssemblyName System.Drawing
    $img = Join-Path $env:RUNNER_TEMP "smoke.png"
    $bmp = New-Object System.Drawing.Bitmap 1400, 500
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::White)
    $font = New-Object System.Drawing.Font("Courier New", 28)
    $g.DrawString("CARIBBEAN EXAMINATIONS COUNCIL", $font, [System.Drawing.Brushes]::Black, 40, 40)
    $g.DrawString("BIOLOGY       GENERAL    THREE", $font, [System.Drawing.Brushes]::Black, 40, 200)
    $g.DrawString("CHEMISTRY     GENERAL    TWO", $font, [System.Drawing.Brushes]::Black, 40, 300)
    $bmp.Save($img, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()

    $env:LITEPARSE_MODEL_DIR = Join-Path $engine "models"
    $env:ORT_DYLIB_PATH      = $ort.FullName
    $env:PDFIUM_LIB_PATH     = $engine
    $text = & (Join-Path $engine "lit.exe") parse $img --ocr-backend ocria-nano --format text -q 2>&1 | Out-String
    Write-Host "OCR output:"; Write-Host $text
    if ($LASTEXITCODE -ne 0) { throw "lit.exe failed (exit $LASTEXITCODE)" }
    if ($text -notmatch "BIOLOGY" -or $text -notmatch "CHEMISTRY") { throw "OCR output didn't contain the test words" }
    # The review screen draws PDFs with the engine's page renderer
    $pdf  = Join-Path $root "tests\fixtures\preview_test.pdf"
    $shot = Join-Path $env:RUNNER_TEMP "preview"
    & (Join-Path $engine "lit.exe") screenshot $pdf -o $shot --dpi 200 -q
    if ($LASTEXITCODE -ne 0) { throw "lit.exe screenshot failed (exit $LASTEXITCODE)" }
    foreach ($n in 1, 2) {
        $png = Join-Path $shot "page_$n.png"
        if (-not (Test-Path $png) -or (Get-Item $png).Length -lt 2000) { throw "PDF preview page $n wasn't drawn" }
    }
    Write-Host "PDF preview: 2 pages drawn."
    Write-Host "Smoke test passed." -ForegroundColor Green
}
finally {
    foreach ($d in $hidden) { Rename-Item "$d.hidden" (Split-Path $d -Leaf) }
}
