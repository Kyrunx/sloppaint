#!/usr/bin/env bash
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="1.0.0"
DIST_DIR="$ROOT_DIR/target/dist"
WIN_LIBS="/home/kyrunx/.gemini/antigravity/brain/444d5a6d-1f16-4e3a-aacf-b364215885c5/scratch/win_msvc_libs"

rm -rf "$DIST_DIR"
mkdir -p "$DIST_DIR"

echo "==> Packaging Linux x86_64 release bundle..."
(cd "$ROOT_DIR" && cargo build --release --offline -p app_shell --bin app_shell)
LINUX_STAGE="$DIST_DIR/stage_linux/sloppaint-v$VERSION-linux-x86_64"
mkdir -p "$LINUX_STAGE"
cp "$ROOT_DIR/target/release/app_shell" "$LINUX_STAGE/sloppaint"
chmod +x "$LINUX_STAGE/sloppaint"
cp "$ROOT_DIR/packaging/sloppaint.desktop" "$LINUX_STAGE/"
cp "$ROOT_DIR/packaging/sloppaint.png" "$LINUX_STAGE/"
cp "$ROOT_DIR/LICENSE-MIT" "$ROOT_DIR/LICENSE-APACHE" "$ROOT_DIR/THIRD_PARTY_LICENSES.md" "$LINUX_STAGE/"
tar -C "$DIST_DIR/stage_linux" -czf "$DIST_DIR/sloppaint-v$VERSION-linux-x86_64.tar.gz" "sloppaint-v$VERSION-linux-x86_64"
rm -rf "$DIST_DIR/stage_linux"

if command -v lld-link >/dev/null 2>&1 && [[ -d "$WIN_LIBS" ]]; then
    echo "==> Packaging Windows x86_64 MSVC release bundle..."
    (
        cd "$ROOT_DIR" && \
        CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=/usr/bin/lld-link \
        RUSTFLAGS="-L native=$WIN_LIBS -C link-arg=/DEFAULTLIB:msvcrt.lib -C link-arg=/DEFAULTLIB:ucrtbase.lib -C link-arg=/DEFAULTLIB:crt_shim.lib" \
        cargo build --release --offline --target x86_64-pc-windows-msvc -p app_shell --bin app_shell
    )
    WIN_STAGE="$DIST_DIR/stage_win/sloppaint-v$VERSION-windows-x86_64"
    mkdir -p "$WIN_STAGE"
    cp "$ROOT_DIR/target/x86_64-pc-windows-msvc/release/app_shell.exe" "$WIN_STAGE/sloppaint.exe"
    cp "$ROOT_DIR/packaging/sloppaint.ico" "$WIN_STAGE/sloppaint.ico"
    cp "$ROOT_DIR/LICENSE-MIT" "$ROOT_DIR/LICENSE-APACHE" "$ROOT_DIR/THIRD_PARTY_LICENSES.md" "$WIN_STAGE/"
    python3 -c '
import os, sys, zipfile
root = sys.argv[1]
out_zip = sys.argv[2]
base = os.path.dirname(root)
with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
    for dirpath, _, filenames in os.walk(root):
        for name in sorted(filenames):
            full = os.path.join(dirpath, name)
            zf.write(full, os.path.relpath(full, base))
' "$WIN_STAGE" "$DIST_DIR/sloppaint-v$VERSION-windows-x86_64.zip"
    rm -rf "$DIST_DIR/stage_win"
else
    echo "Skipping Windows MSVC build (lld-link or win_msvc_libs not found)."
fi

if command -v cargo-ndk >/dev/null 2>&1; then
    echo "==> Packaging Android arm64-v8a release APK..."
    "$ROOT_DIR/scripts/build_android_apk.sh"
    cp "$ROOT_DIR/target/android/sloppaint.apk" "$DIST_DIR/sloppaint-v$VERSION-android-arm64-v8a.apk"
fi

echo "==> Packaging Apple (.app/.ipa) bundle template & release manifests..."
APPLE_STAGE="$DIST_DIR/stage_apple/sloppaint-v$VERSION-apple-bundle"
mkdir -p "$APPLE_STAGE/sloppaint.app/Contents/MacOS"
cp "$ROOT_DIR/packaging/Info.plist" "$APPLE_STAGE/sloppaint.app/Contents/Info.plist"
cp "$ROOT_DIR/LICENSE-MIT" "$ROOT_DIR/LICENSE-APACHE" "$ROOT_DIR/THIRD_PARTY_LICENSES.md" "$APPLE_STAGE/"
tar -C "$DIST_DIR/stage_apple" -czf "$DIST_DIR/sloppaint-v$VERSION-apple-bundle-template.tar.gz" "sloppaint-v$VERSION-apple-bundle"
rm -rf "$DIST_DIR/stage_apple"

echo "==> Writing SHA256SUMS.txt..."
(cd "$DIST_DIR" && sha256sum sloppaint-* | sort > SHA256SUMS.txt)
cat "$DIST_DIR/SHA256SUMS.txt"
