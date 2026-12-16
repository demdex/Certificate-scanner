#!/usr/bin/env bash
# Builds a portable "Certificate Scanner" folder on macOS or Linux.
# Run from the cert2csv folder:  bash scripts/make-portable.sh
set -euo pipefail
cd "$(dirname "$0")/.."

OUT="dist/CertificateScanner"
ENGINE="$OUT/engine"
TOOLS="dist/_tools"

echo "1/4  Building the app..."
cargo build --release

echo "2/4  Building the LiteParse OCR engine (first time takes a while)..."
# Pinned so every build reads certificates the same way; change deliberately.
cargo install liteparse --version 2.25.0 --locked --root "$TOOLS"

rm -rf "$OUT"
mkdir -p "$ENGINE/models"
cp target/release/cert2csv "$OUT/CertificateScanner"
cp fields.toml README.md "$OUT/"
cp "$TOOLS/bin/lit" "$ENGINE/"
# pdfium: the PDF/image renderer the engine loads at runtime
PDFIUM=$(find "${XDG_CACHE_HOME:-$HOME/.cache}/pdfium-rs" "$HOME/Library/Caches/pdfium-rs" \( -name 'libpdfium.so' -o -name 'libpdfium.dylib' \) 2>/dev/null | head -1)
[ -n "$PDFIUM" ] || { echo "libpdfium not found after building LiteParse"; exit 1; }
cp "$PDFIUM" "$ENGINE/"

echo "3/4  Downloading OCRia-nano-1.5 models + ONNX Runtime..."
LITEPARSE_MODEL_DIR="$(pwd)/$ENGINE/models" "$ENGINE/lit" models pull ocria-nano

echo "4/4  Zipping..."
PLATFORM="$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
(cd dist && rm -f "CertificateScanner-$PLATFORM.zip" && zip -qr "CertificateScanner-$PLATFORM.zip" CertificateScanner)

echo
echo "Done. Portable folder: $OUT"
echo "Run ./CertificateScanner inside it."
