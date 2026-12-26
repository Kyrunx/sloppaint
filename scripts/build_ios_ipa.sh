#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
source "$ROOT_DIR/scripts/release_common.sh"

VERSION="$(read_workspace_version "$ROOT_DIR")"
VERSION_CODE="$(version_to_code "$VERSION")"
verify_or_sync_versions "$ROOT_DIR" "$VERSION" "$VERSION_CODE" --check

IOS_DIR="$ROOT_DIR/ios"
XCFW_DIR="$IOS_DIR/Frameworks/AppShellFFI.xcframework"
MODE="build"
WITH_SIM=0

for arg in "$@"; do
    case "$arg" in
        --dev|dev) MODE="dev" ;;
        --xcframework-only) MODE="xcframework" ;;
        --with-sim) WITH_SIM=1 ;;
        -h|--help)
            echo "Usage: $0 [--dev] [--xcframework-only] [--with-sim]"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

export PATH="$HOME/.cargo/bin:$PATH"

# Locate an extracted iPhoneOS SDK from xtool or Xcode when cross-compiling from Linux.
find_iphoneos_sdk() {
    for candidate in \
        "${XTOOL_SDK_PATH:-}" \
        "${SDKROOT:-}" \
        "$HOME"/.xtool/sdk/*/iPhoneOS*.sdk \
        "$HOME"/.xtool/sdk/*/*iPhoneOS*.sdk \
        "$HOME"/.swiftpm/swift-sdks/*.artifactbundle/Developer/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS*.sdk \
        "$HOME"/.swiftpm/swift-sdks/*/iPhoneOS*.sdk \
        /Applications/Xcode.app/Contents/Developer/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk
    do
        if [[ -n "$candidate" ]] && [[ -d "$candidate" ]]; then
            echo "$candidate"
            return 0
        fi
    done
    return 1
}

find_iphonesim_sdk() {
    for candidate in \
        "$HOME"/.xtool/sdk/*/iPhoneSimulator*.sdk \
        "$HOME"/.xtool/sdk/*/*iPhoneSimulator*.sdk \
        "$HOME"/.swiftpm/swift-sdks/*.artifactbundle/Developer/Platforms/iPhoneSimulator.platform/Developer/SDKs/iPhoneSimulator*.sdk \
        "$HOME"/.swiftpm/swift-sdks/*/iPhoneSimulator*.sdk \
        /Applications/Xcode.app/Contents/Developer/Platforms/iPhoneSimulator.platform/Developer/SDKs/iPhoneSimulator.sdk
    do
        if [[ -n "$candidate" ]] && [[ -d "$candidate" ]]; then
            echo "$candidate"
            return 0
        fi
    done
    return 1
}

if [[ "$(uname -s)" == "Linux" ]]; then
    if ! command -v fusermount >/dev/null 2>&1 || [[ ! -e /dev/fuse ]]; then
        export APPIMAGE_EXTRACT_AND_RUN="${APPIMAGE_EXTRACT_AND_RUN:-1}"
    fi
    IOS_SDK="$(find_iphoneos_sdk || true)"
    if [[ -n "$IOS_SDK" ]]; then
        export SDKROOT="$IOS_SDK"
        export CC_aarch64_apple_ios="${CC_aarch64_apple_ios:-clang}"
        export AR_aarch64_apple_ios="${AR_aarch64_apple_ios:-llvm-ar}"
        export CFLAGS_aarch64_apple_ios="${CFLAGS_aarch64_apple_ios:-} --target=aarch64-apple-ios -isysroot $IOS_SDK"
        echo "==> Using iPhoneOS SDK: $IOS_SDK"
    else
        echo "Note: No iPhoneOS C SDK found locally; pure-Rust staticlib build can still run (--xcframework-only)." >&2
    fi
    IOS_SIM_SDK="$(find_iphonesim_sdk || true)"
    if [[ -n "$IOS_SIM_SDK" ]]; then
        export CC_aarch64_apple_ios_sim="${CC_aarch64_apple_ios_sim:-clang}"
        export AR_aarch64_apple_ios_sim="${AR_aarch64_apple_ios_sim:-llvm-ar}"
        export CFLAGS_aarch64_apple_ios_sim="${CFLAGS_aarch64_apple_ios_sim:-} --target=aarch64-apple-ios-simulator -isysroot $IOS_SIM_SDK"
        echo "==> Using iPhoneSimulator SDK: $IOS_SIM_SDK"
    fi
fi

echo "==> Building libapp_shell.a (aarch64-apple-ios) for v$VERSION ($VERSION_CODE)..."
(cd "$ROOT_DIR" && cargo rustc --release --offline -p app_shell --lib --target aarch64-apple-ios --crate-type staticlib)

IOS_LIB="$ROOT_DIR/target/aarch64-apple-ios/release/libapp_shell.a"
if [[ ! -f "$IOS_LIB" ]]; then
    echo "Error: Missing $IOS_LIB" >&2
    exit 1
fi

echo "==> Assembling AppShellFFI.xcframework..."
rm -rf "$XCFW_DIR"
mkdir -p "$XCFW_DIR/ios-arm64/Headers"
cp "$IOS_LIB" "$XCFW_DIR/ios-arm64/libapp_shell.a"
cp "$IOS_DIR/Headers/app_shell_ios.h" "$XCFW_DIR/ios-arm64/Headers/"
cp "$IOS_DIR/Headers/module.modulemap" "$XCFW_DIR/ios-arm64/Headers/"

SIM_PLIST_ENTRY=""
if [[ "$WITH_SIM" -eq 1 ]]; then
    echo "==> Building libapp_shell.a (aarch64-apple-ios-sim)..."
    (cd "$ROOT_DIR" && SDKROOT="${IOS_SIM_SDK:-${SDKROOT:-}}" cargo rustc --release --offline -p app_shell --lib --target aarch64-apple-ios-sim --crate-type staticlib)
    SIM_LIB="$ROOT_DIR/target/aarch64-apple-ios-sim/release/libapp_shell.a"
    mkdir -p "$XCFW_DIR/ios-arm64-simulator/Headers"
    cp "$SIM_LIB" "$XCFW_DIR/ios-arm64-simulator/libapp_shell.a"
    cp "$IOS_DIR/Headers/app_shell_ios.h" "$XCFW_DIR/ios-arm64-simulator/Headers/"
    cp "$IOS_DIR/Headers/module.modulemap" "$XCFW_DIR/ios-arm64-simulator/Headers/"
    SIM_PLIST_ENTRY='
        <dict>
            <key>BinaryPath</key>
            <string>libapp_shell.a</string>
            <key>HeadersPath</key>
            <string>Headers</string>
            <key>LibraryIdentifier</key>
            <string>ios-arm64-simulator</string>
            <key>LibraryPath</key>
            <string>libapp_shell.a</string>
            <key>SupportedArchitectures</key>
            <array>
                <string>arm64</string>
            </array>
            <key>SupportedPlatform</key>
            <string>ios</string>
            <key>SupportedPlatformVariant</key>
            <string>simulator</string>
        </dict>'
fi

cat > "$XCFW_DIR/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>AvailableLibraries</key>
    <array>
        <dict>
            <key>BinaryPath</key>
            <string>libapp_shell.a</string>
            <key>HeadersPath</key>
            <string>Headers</string>
            <key>LibraryIdentifier</key>
            <string>ios-arm64</string>
            <key>LibraryPath</key>
            <string>libapp_shell.a</string>
            <key>SupportedArchitectures</key>
            <array>
                <string>arm64</string>
            </array>
            <key>SupportedPlatform</key>
            <string>ios</string>
        </dict>${SIM_PLIST_ENTRY}
    </array>
    <key>CFBundlePackageType</key>
    <string>XFWK</string>
    <key>XCFrameworkFormatVersion</key>
    <string>1.0</string>
</dict>
</plist>
EOF

copy_license_notices "$ROOT_DIR" "$XCFW_DIR"

if [[ -f "$ROOT_DIR/packaging/sloppaint.png" ]]; then
    cp "$ROOT_DIR/packaging/sloppaint.png" "$IOS_DIR/AppIcon.png"
fi

echo "==> Staged XCFramework at: $XCFW_DIR"
if [[ "$MODE" == "xcframework" ]]; then
    exit 0
fi

if ! command -v xtool >/dev/null 2>&1; then
    echo "Error: 'xtool' is not installed on PATH. Install from https://xtool.sh and run 'xtool setup <Xcode.xip>'." >&2
    exit 1
fi

SHIMS_MAP="${SDKROOT:-}/usr/lib/swift/shims/module.modulemap"
if [[ -f "$SHIMS_MAP" ]] && [[ ! -s "$SHIMS_MAP" ]]; then
    echo "Error: Darwin SDK at '$SDKROOT' has empty (0-byte) module.modulemap files (incomplete SDK install/extraction). Reinstall with 'xtool sdk update' or 'xtool setup' after ensuring sufficient disk space." >&2
    exit 1
fi

cd "$IOS_DIR"
if [[ "$MODE" == "dev" ]]; then
    echo "==> Building, signing, and deploying via xtool dev..."
    exec xtool dev
else
    echo "==> Building .ipa via xtool dev build -c release --ipa..."
    exec xtool dev build -c release --ipa
fi
