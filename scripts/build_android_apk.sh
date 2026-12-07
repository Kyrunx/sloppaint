#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SDK_DIR="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"

export PATH="$HOME/.cargo/bin:$PATH"

if ! command -v cargo-ndk >/dev/null 2>&1; then
    echo "Error: cargo-ndk not found on PATH or in ~/.cargo/bin" >&2
    exit 1
fi

NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [[ -z "$NDK_DIR" ]] && [[ -d "$SDK_DIR/ndk" ]]; then
    NDK_DIR="$(ls -1d "$SDK_DIR/ndk"/* 2>/dev/null | sort -V | tail -n 1 || true)"
fi
if [[ -z "$NDK_DIR" ]] || [[ ! -d "$NDK_DIR" ]]; then
    echo "Error: Android NDK not installed. Set ANDROID_NDK_HOME or install NDK inside $SDK_DIR/ndk (e.g. Android Studio -> SDK Manager -> SDK Tools -> NDK)." >&2
    exit 1
fi
export ANDROID_NDK_HOME="$NDK_DIR"

BUILD_TOOLS_DIR="$(ls -1d "$SDK_DIR/build-tools"/* 2>/dev/null | sort -V | tail -n 1 || true)"
PLATFORM_JAR="$(ls -1d "$SDK_DIR/platforms"/android-*/android.jar 2>/dev/null | sort -V | tail -n 1 || true)"
if [[ -z "$BUILD_TOOLS_DIR" ]] || [[ -z "$PLATFORM_JAR" ]]; then
    echo "Error: Missing Android build-tools or platform android.jar in $SDK_DIR" >&2
    exit 1
fi

AAPT2="$BUILD_TOOLS_DIR/aapt2"
D8="$BUILD_TOOLS_DIR/d8"
ZIPALIGN="$BUILD_TOOLS_DIR/zipalign"
APKSIGNER="$BUILD_TOOLS_DIR/apksigner"

STAGE="$ROOT_DIR/target/android/stage"
OUT_APK="$ROOT_DIR/target/android/sloppaint.apk"
rm -rf "$STAGE"
mkdir -p "$STAGE/jniLibs" "$STAGE/compiled_res" "$STAGE/java_classes" "$STAGE/apk_contents/lib/arm64-v8a"

echo "==> Compiling Android Java activity bridge..."
javac -source 11 -target 11 -Xlint:-options -classpath "$PLATFORM_JAR" -d "$STAGE/java_classes" \
    "$ROOT_DIR/android/src/com/sloppaint/app/SlopPaintActivity.java"
CLASS_FILES=()
while IFS= read -r -d '' f; do
    CLASS_FILES+=("$f")
done < <(find "$STAGE/java_classes" -name '*.class' -print0)
"$D8" --min-api 26 --lib "$PLATFORM_JAR" --output "$STAGE/apk_contents" "${CLASS_FILES[@]}"

echo "==> Building libapp_shell.so (arm64-v8a) via cargo-ndk..."
(cd "$ROOT_DIR" && cargo ndk -t arm64-v8a -P 26 -o "$STAGE/jniLibs" build --release -p app_shell)

echo "==> Compiling resources and manifest with aapt2..."
"$AAPT2" compile --dir "$ROOT_DIR/android/res" -o "$STAGE/res.flata"
"$AAPT2" link \
    -o "$STAGE/base.apk" \
    --manifest "$ROOT_DIR/android/AndroidManifest.xml" \
    -I "$PLATFORM_JAR" \
    -R "$STAGE/res.flata" \
    --auto-add-overlay

echo "==> Packaging dex and native library into APK..."
cp "$STAGE/jniLibs/arm64-v8a/libapp_shell.so" "$STAGE/apk_contents/lib/arm64-v8a/"
cp "$STAGE/base.apk" "$STAGE/unaligned.apk"
(cd "$STAGE/apk_contents" && python3 -c '
import zipfile
with zipfile.ZipFile("../unaligned.apk", "a", compression=zipfile.ZIP_STORED) as zf:
    zf.write("lib/arm64-v8a/libapp_shell.so")
with zipfile.ZipFile("../unaligned.apk", "a", compression=zipfile.ZIP_DEFLATED) as zf:
    zf.write("classes.dex")
')

echo "==> Aligning and signing APK..."
"$ZIPALIGN" -f 4 "$STAGE/unaligned.apk" "$STAGE/aligned.apk"

KEYSTORE="${ANDROID_KEYSTORE:-$ROOT_DIR/target/android/debug.keystore}"
KEY_PASS="${ANDROID_KEY_PASS:-android}"
KEY_ALIAS="${ANDROID_KEY_ALIAS:-}"
if [[ ! -f "$KEYSTORE" ]]; then
    mkdir -p "$(dirname "$KEYSTORE")"
    keytool -genkey -v -keystore "$KEYSTORE" -storepass android -alias androiddebugkey -keypass android -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug,O=Android,C=US"
fi

SIGN_ARGS=(sign --ks "$KEYSTORE" --ks-pass "pass:$KEY_PASS" --out "$OUT_APK")
if [[ -n "$KEY_ALIAS" ]]; then
    SIGN_ARGS+=(--ks-key-alias "$KEY_ALIAS")
fi
"$APKSIGNER" "${SIGN_ARGS[@]}" "$STAGE/aligned.apk"

echo "Built APK: $OUT_APK"
