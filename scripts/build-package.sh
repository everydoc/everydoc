#!/usr/bin/env bash
# EveryDoc packaging script
# Usage: bash scripts/build-package.sh [version]
# Default version: 0.1.0
# Output: dist/EveryDoc-v<version>-beta-win64.zip

set -e

VERSION="${1:-0.1.0}"
PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$PROJECT_ROOT"

PKG_NAME="EveryDoc-v${VERSION}-beta-win64"
PKG_DIR="dist/${PKG_NAME}"
ZIP_FILE="dist/${PKG_NAME}.zip"

echo "=========================================="
echo "  EveryDoc v${VERSION} Beta Packaging"
echo "=========================================="

# 0. Kill any running old process (avoid file locks)
echo ""
echo "[0/5] Killing old processes..."
tasklist 2>/dev/null | grep -i EveryDoc && taskkill /F /IM EveryDoc.exe 2>/dev/null || true
echo "  done"

# 1. Release build of the main program
echo ""
echo "[1/5] Building main program (release)..."
cargo build --release
echo "  [OK] EveryDoc.exe"

# 2. Release build of the helper subprocess
echo ""
echo "[2/5] Building helper (release)..."
cargo build --release -p everydoc_extractous
echo "  [OK] everydoc_extractous.exe"

# 3. Copy Tika/GraalVM dlls into the release dir
echo ""
echo "[3/5] Syncing Tika/GraalVM dlls..."
EXTRACTOUS_LIBS=$(ls -d target/release/build/extractous-*/out/libs 2>/dev/null | head -1)
if [ -n "$EXTRACTOUS_LIBS" ] && [ -d "$EXTRACTOUS_LIBS" ]; then
    cp "$EXTRACTOUS_LIBS"/*.dll target/release/
    echo "  [OK] dlls synced to target/release/"
else
    echo "  [WARN] extractous libs directory not found, skipping (may already exist)"
fi

# 4. Prepare the packaging directory
echo ""
echo "[4/5] Preparing packaging directory..."
rm -rf "$PKG_DIR"
mkdir -p "$PKG_DIR"

# Copy main program + helper subprocess
cp target/release/EveryDoc.exe "$PKG_DIR/"
cp target/release/everydoc_extractous.exe "$PKG_DIR/"

# Copy Everything SDK (64-bit only)
cp target/release/Everything64.dll "$PKG_DIR/"

# Copy i18n language packs (next to exe, so <exe_dir>/lang is resolvable at runtime)
echo "  Copying language packs lang/..."
if [ -d "lang" ]; then
    mkdir -p "$PKG_DIR/lang"
    cp lang/*.json "$PKG_DIR/lang/"
    LANG_COUNT=$(ls "$PKG_DIR/lang/" | wc -l)
    echo "  [OK] lang/ (${LANG_COUNT} language files)"
else
    echo "  [WARN] lang/ directory not found, skipping (language packs will be missing)"
fi

# Copy Tika native
cp target/release/libtika_native.dll "$PKG_DIR/"

# Copy GraalVM runtime dlls
GRAALVM_DLLS="awt fontmanager freetype java javaaccessbridge javajpeg jawt jsound jvm lcms mlib_image"
for dll in $GRAALVM_DLLS; do
    if [ -f "target/release/${dll}.dll" ]; then
        cp "target/release/${dll}.dll" "$PKG_DIR/"
    fi
done

# Copy portable tesseract (OCR support, extract-and-run)
echo "  Copying tesseract OCR engine..."
TESSERACT_SRC="/c/Program Files/Tesseract-OCR"
TESSERACT_DST="$PKG_DIR/tesseract"
if [ -d "$TESSERACT_SRC" ]; then
    mkdir -p "$TESSERACT_DST/tessdata"

    # Copy tesseract.exe and all dlls (OCR runtime deps)
    cp "$TESSERACT_SRC/tesseract.exe" "$TESSERACT_DST/"
    cp "$TESSERACT_SRC"/*.dll "$TESSERACT_DST/"

    # Copy tessdata language data (OCR-only; exclude jar files)
    for item in "$TESSERACT_SRC/tessdata/"*; do
        base=$(basename "$item")
        case "$base" in
            *.jar)
                # Skip jar files (ScrollView/piccolo2d, not needed for OCR)
                ;;
            *)
                cp -r "$item" "$TESSERACT_DST/tessdata/"
                ;;
        esac
    done

    TESS_SIZE=$(du -sh "$TESSERACT_DST" | awk '{print $1}')
    echo "  [OK] tesseract/ (${TESS_SIZE})"
else
    echo "  [WARN] $TESSERACT_SRC not found, skipping tesseract (OCR unavailable)"
fi

# Generate README.txt
if [ -f "scripts/README-template.txt" ]; then
    BUILD_TIME=$(date '+%Y-%m-%d %H:%M:%S')
    sed "s/__BUILD_TIME__/${BUILD_TIME}/g; s/__VERSION__/${VERSION}/g" \
        scripts/README-template.txt > "$PKG_DIR/README.txt"
fi

# Copy license + third-party notices (required for redistribution)
if [ -f "LICENSE" ]; then
    cp LICENSE "$PKG_DIR/"
fi
if [ -f "THIRD_PARTY_NOTICES.txt" ]; then
    cp THIRD_PARTY_NOTICES.txt "$PKG_DIR/"
fi

FILE_COUNT=$(find "$PKG_DIR" -type f | wc -l)
PKG_SIZE=$(du -sh "$PKG_DIR" | awk '{print $1}')
echo "  [OK] ${PKG_DIR}/ (${FILE_COUNT} files, ${PKG_SIZE})"

# 5. Compress into zip
echo ""
echo "[5/5] Compressing into zip..."
rm -f "$ZIP_FILE"
powershell -Command "Compress-Archive -Path '${PKG_DIR}/*' -DestinationPath '${ZIP_FILE}' -CompressionLevel Optimal"

ZIP_SIZE=$(du -sh "$ZIP_FILE" | awk '{print $1}')
echo "  [OK] ${ZIP_FILE} (${ZIP_SIZE})"

# Summary
echo ""
echo "=========================================="
echo "  Packaging complete!"
echo "=========================================="
echo "  Version: v${VERSION} Beta"
echo "  ZIP:  ${ZIP_FILE} (${ZIP_SIZE})"
echo "  Dir:  ${PKG_DIR}/"
echo ""
echo "  Files:"
ls -la "$PKG_DIR/" | awk 'NR>1 && $9!="." && $9!=".." {printf "    %8.1fKB  %s\n", $5/1024, $9}'
