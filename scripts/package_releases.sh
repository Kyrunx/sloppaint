#!/usr/bin/env bash
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
source "$ROOT_DIR/scripts/release_common.sh"

VERSION="$(read_workspace_version "$ROOT_DIR")"
VERSION_CODE="$(version_to_code "$VERSION")"
DIST_DIR="$ROOT_DIR/target/dist"

TARGETS="linux,windows,android,ios"
IOS_MODE="ipa"
ANDROID_ARGS=(--release)
SIGN_MODE=""
PUBLISH_GH=0
KEEP_DIST=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --targets)
            TARGETS="${2:-}"
            shift 2
            ;;
        --ios-mode)
            IOS_MODE="${2:-}"
            shift 2
            ;;
        --keep-dist)
            KEEP_DIST=1
            shift
            ;;
        --allow-debug-android-keystore)
            ANDROID_ARGS+=(--allow-debug-keystore)
            shift
            ;;
        --sign-gpg)
            SIGN_MODE="gpg"
            shift
            ;;
        --sign-minisign)
            SIGN_MODE="minisign"
            shift
            ;;
        --publish)
            PUBLISH_GH=1
            shift
            ;;
        -h|--help)
            cat <<EOF
Usage: $0 [options]
  --targets <csv>                  Comma-separated targets (default: linux,windows,android,ios)
  --ios-mode <ipa|xcframework>     Build full .ipa via xtool or xcframework tarball (default: ipa)
  --keep-dist                      Preserve existing artifacts in target/dist/ when rebuilding a subset
  --allow-debug-android-keystore   Permit debug keystore fallback for local Android test builds
  --sign-gpg                       Create detached SHA256SUMS.txt.asc signature via gpg
  --sign-minisign                  Create detached SHA256SUMS.txt.minisig signature via minisign
  --publish                        Upload artifacts via 'gh release create v$VERSION'
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 1
            ;;
    esac
done

verify_or_sync_versions "$ROOT_DIR" "$VERSION" "$VERSION_CODE" --check

if [[ "$KEEP_DIST" -ne 1 ]]; then
    rm -rf "$DIST_DIR"
fi
mkdir -p "$DIST_DIR"

has_target() {
    case ",$TARGETS," in
        *,"$1",*) return 0 ;;
        *) return 1 ;;
    esac
}

if has_target linux; then
    echo "==> Packaging Linux x86_64 release bundle (v$VERSION)..."
    (cd "$ROOT_DIR" && cargo build --release --offline -p app_shell --bin app_shell)
    LINUX_STAGE="$DIST_DIR/stage_linux/sloppaint-v$VERSION-linux-x86_64"
    mkdir -p "$LINUX_STAGE"
    cp "$ROOT_DIR/target/release/app_shell" "$LINUX_STAGE/sloppaint"
    chmod +x "$LINUX_STAGE/sloppaint"
    cp "$ROOT_DIR/packaging/sloppaint.desktop" "$LINUX_STAGE/"
    cp "$ROOT_DIR/packaging/sloppaint.png" "$LINUX_STAGE/"
    copy_license_notices "$ROOT_DIR" "$LINUX_STAGE"
    tar -C "$DIST_DIR/stage_linux" -czf "$DIST_DIR/sloppaint-v$VERSION-linux-x86_64.tar.gz" "sloppaint-v$VERSION-linux-x86_64"
    rm -rf "$DIST_DIR/stage_linux"
fi

if has_target windows; then
    echo "==> Packaging Windows x86_64 MSVC release bundle (v$VERSION)..."
    if command -v cargo-xwin >/dev/null 2>&1; then
        (
            cd "$ROOT_DIR" && \
            cargo xwin build --release --target x86_64-pc-windows-msvc -p app_shell --bin app_shell
        )
    else
        WIN_LIBS="${SLOPPAINT_WIN_LIBS:-$ROOT_DIR/packaging/win_libs}"
        if ! command -v lld-link >/dev/null 2>&1; then
            echo "Error: 'cargo-xwin' or 'lld-link' is required to cross-compile the Windows MSVC release artifact." >&2
            exit 1
        fi
        if [[ ! -d "$WIN_LIBS" ]]; then
            echo "Error: Windows MSVC import libraries not found at '$WIN_LIBS'. Install cargo-xwin, set SLOPPAINT_WIN_LIBS, or vendor them into packaging/win_libs/." >&2
            exit 1
        fi
        (
            cd "$ROOT_DIR" && \
            CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=/usr/bin/lld-link \
            RUSTFLAGS="-L native=$WIN_LIBS -C link-arg=/DEFAULTLIB:msvcrt.lib -C link-arg=/DEFAULTLIB:ucrtbase.lib -C link-arg=/DEFAULTLIB:crt_shim.lib" \
            cargo build --release --offline --target x86_64-pc-windows-msvc -p app_shell --bin app_shell
        )
    fi
    WIN_STAGE="$DIST_DIR/stage_win/sloppaint-v$VERSION-windows-x86_64"
    mkdir -p "$WIN_STAGE"
    cp "$ROOT_DIR/target/x86_64-pc-windows-msvc/release/app_shell.exe" "$WIN_STAGE/sloppaint.exe"
    cp "$ROOT_DIR/packaging/sloppaint.ico" "$WIN_STAGE/sloppaint.ico"
    copy_license_notices "$ROOT_DIR" "$WIN_STAGE"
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
fi

if has_target android; then
    echo "==> Packaging Android arm64-v8a release APK (v$VERSION)..."
    "$ROOT_DIR/scripts/build_android_apk.sh" "${ANDROID_ARGS[@]}"
    cp "$ROOT_DIR/target/android/sloppaint.apk" "$DIST_DIR/sloppaint-v$VERSION-android-arm64-v8a.apk"
fi

if has_target ios; then
    case "$IOS_MODE" in
        xcframework)
            echo "==> Packaging iOS aarch64 XCFramework archive (v$VERSION)..."
            "$ROOT_DIR/scripts/build_ios_ipa.sh" --xcframework-only --with-sim
            IOS_STAGE="$DIST_DIR/stage_ios/sloppaint-v$VERSION-ios-xcframework"
            mkdir -p "$IOS_STAGE"
            cp -R "$ROOT_DIR/ios/Frameworks/AppShellFFI.xcframework" "$IOS_STAGE/"
            cp "$ROOT_DIR/ios/Info.plist" "$ROOT_DIR/ios/Package.swift" "$ROOT_DIR/ios/xtool.yml" "$ROOT_DIR/ios/README.md" "$IOS_STAGE/"
            copy_license_notices "$ROOT_DIR" "$IOS_STAGE"
            tar -C "$DIST_DIR/stage_ios" -czf "$DIST_DIR/sloppaint-v$VERSION-ios-xcframework.tar.gz" "sloppaint-v$VERSION-ios-xcframework"
            rm -rf "$DIST_DIR/stage_ios"
            ;;
        ipa)
            echo "==> Packaging iOS release .ipa via build_ios_ipa.sh (v$VERSION)..."
            rm -f "$ROOT_DIR"/ios/xtool/*.ipa
            "$ROOT_DIR/scripts/build_ios_ipa.sh" --with-sim
            IPA_PATH="$(find "$ROOT_DIR/ios" -maxdepth 6 -name '*.ipa' | sort | head -n 1 || true)"
            if [[ -z "$IPA_PATH" ]] || [[ ! -f "$IPA_PATH" ]]; then
                echo "Error: build_ios_ipa.sh finished without producing an .ipa under ios/." >&2
                exit 1
            fi
            cp "$IPA_PATH" "$DIST_DIR/sloppaint-v$VERSION-ios-arm64.ipa"
            ;;
        *)
            echo "Error: invalid --ios-mode '$IOS_MODE' (expected 'ipa' or 'xcframework')." >&2
            exit 1
            ;;
    esac
fi

ARTIFACTS=("$DIST_DIR"/sloppaint-*)
if [[ "${#ARTIFACTS[@]}" -eq 0 ]] || [[ ! -e "${ARTIFACTS[0]}" ]]; then
    echo "Error: No release artifacts were produced in $DIST_DIR." >&2
    exit 1
fi

echo "==> Writing and verifying SHA256SUMS.txt..."
(cd "$DIST_DIR" && sha256sum sloppaint-* | sort > SHA256SUMS.txt)
(cd "$DIST_DIR" && sha256sum -c SHA256SUMS.txt)
cat "$DIST_DIR/SHA256SUMS.txt"

case "$SIGN_MODE" in
    gpg)
        gpg --armor --detach-sign -o "$DIST_DIR/SHA256SUMS.txt.asc" "$DIST_DIR/SHA256SUMS.txt"
        ;;
    minisign)
        minisign -Sm "$DIST_DIR/SHA256SUMS.txt"
        ;;
esac

if [[ "$PUBLISH_GH" -eq 1 ]]; then
    echo "==> Publishing GitHub release v$VERSION..."
    gh release create "v$VERSION" "$DIST_DIR"/* --title "sloppaint v$VERSION" --generate-notes
fi
