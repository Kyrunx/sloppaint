#!/usr/bin/env bash
# Shared version derivation, manifest checking, and license bundling helpers.

read_workspace_version() {
    local root_dir="$1"
    python3 -c '
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    data = tomllib.load(f)
version = data.get("workspace", {}).get("package", {}).get("version")
if not version:
    raise SystemExit("Missing [workspace.package].version in Cargo.toml")
print(version)
' "$root_dir/Cargo.toml"
}

version_to_code() {
    local version="$1"
    python3 -c '
import re, sys
m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", sys.argv[1].strip())
if not m:
    raise SystemExit(f"Unsupported semantic version for versionCode: {sys.argv[1]!r}")
major, minor, patch = (int(x) for x in m.groups())
if minor >= 10 or patch >= 10:
    raise SystemExit(f"minor/patch >= 10 cannot encode unambiguously in 100-base versionCode: {sys.argv[1]!r}")
print(major * 100 + minor * 10 + patch)
' "$version"
}

verify_or_sync_versions() {
    local root_dir="$1"
    local version="$2"
    local version_code="$3"
    local mode="${4:-check}"
    python3 - "$root_dir" "$version" "$version_code" "$mode" <<'PY'
import os, plistlib, re, sys, xml.etree.ElementTree as ET

root_dir, version, version_code, mode = sys.argv[1:5]
sync = (mode == "--sync")
errors = []

# 1. android/AndroidManifest.xml
manifest_path = os.path.join(root_dir, "android", "AndroidManifest.xml")
with open(manifest_path, "r", encoding="utf-8") as f:
    manifest_text = f.read()
tree = ET.fromstring(manifest_text)
ns = "{http://schemas.android.com/apk/res/android}"
cur_code = tree.attrib.get(f"{ns}versionCode")
cur_name = tree.attrib.get(f"{ns}versionName")
if cur_code != version_code or cur_name != version:
    if sync:
        updated = re.sub(r'android:versionCode="[^"]+"', f'android:versionCode="{version_code}"', manifest_text, count=1)
        updated = re.sub(r'android:versionName="[^"]+"', f'android:versionName="{version}"', updated, count=1)
        with open(manifest_path, "w", encoding="utf-8") as f:
            f.write(updated)
    else:
        errors.append(f"android/AndroidManifest.xml versionCode={cur_code!r} versionName={cur_name!r} != expected {version_code}/{version}")

# 2. ios/Info.plist
plist_path = os.path.join(root_dir, "ios", "Info.plist")
with open(plist_path, "rb") as f:
    plist = plistlib.load(f)
if plist.get("CFBundleShortVersionString") != version or plist.get("CFBundleVersion") != version_code:
    if sync:
        plist["CFBundleShortVersionString"] = version
        plist["CFBundleVersion"] = version_code
        with open(plist_path, "wb") as f:
            plistlib.dump(plist, f, sort_keys=False)
    else:
        errors.append(
            f"ios/Info.plist CFBundleShortVersionString={plist.get('CFBundleShortVersionString')!r} "
            f"CFBundleVersion={plist.get('CFBundleVersion')!r} != expected {version}/{version_code}"
        )

# 3. Markdown release headers
for rel_path in ("THIRD_PARTY_LICENSES.md", os.path.join("packaging", "RELEASE_CHECKLIST.md")):
    p = os.path.join(root_dir, rel_path)
    with open(p, "r", encoding="utf-8") as f:
        text = f.read()
    first_line = text.splitlines()[0] if text else ""
    if f"(v{version})" not in first_line and f"(`v{version}`)" not in first_line:
        if sync:
            updated = re.sub(r"\((`?)v\d+\.\d+\.\d+\1\)", lambda m: f"({m.group(1)}v{version}{m.group(1)})", text, count=1)
            with open(p, "w", encoding="utf-8") as f:
                f.write(updated)
        else:
            errors.append(f"{rel_path} heading {first_line!r} does not reference (v{version})")

if errors:
    print("Version mismatch against Cargo.toml [workspace.package].version:", file=sys.stderr)
    for err in errors:
        print(f"  - {err}", file=sys.stderr)
    print("Run ./scripts/release_common.sh --sync to align checked-in manifests.", file=sys.stderr)
    sys.exit(1)
PY
}

copy_license_notices() {
    local root_dir="$1"
    local dest_dir="$2"
    mkdir -p "$dest_dir/licenses"
    cp "$root_dir/LICENSE-MIT" "$root_dir/LICENSE-APACHE" "$root_dir/THIRD_PARTY_LICENSES.md" "$dest_dir/"
    cp "$root_dir"/crates/app_shell/src/fonts/LICENSE-*.txt "$dest_dir/licenses/"
    cp "$root_dir"/packaging/licenses/*.txt "$dest_dir/licenses/"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    set -euo pipefail
    ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    VERSION="$(read_workspace_version "$ROOT_DIR")"
    VERSION_CODE="$(version_to_code "$VERSION")"
    case "${1:-}" in
        --print-version)
            echo "$VERSION"
            ;;
        --print-code)
            echo "$VERSION_CODE"
            ;;
        --sync)
            verify_or_sync_versions "$ROOT_DIR" "$VERSION" "$VERSION_CODE" --sync
            echo "Synchronized manifests to v$VERSION ($VERSION_CODE)."
            ;;
        --check|"")
            verify_or_sync_versions "$ROOT_DIR" "$VERSION" "$VERSION_CODE" --check
            echo "Verified manifests match Cargo.toml v$VERSION ($VERSION_CODE)."
            ;;
        *)
            echo "Usage: $0 [--print-version|--print-code|--check|--sync]" >&2
            exit 1
            ;;
    esac
fi
