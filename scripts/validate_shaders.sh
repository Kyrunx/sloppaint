#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
SHADER_DIR="$ROOT_DIR/crates/app_shell/shaders"

if ! command -v naga >/dev/null 2>&1; then
  echo "error: 'naga' CLI not found on PATH (install with: cargo install naga-cli)" >&2
  exit 1
fi

count=0
for wgsl in "$SHADER_DIR"/*.wgsl; do
  [ -e "$wgsl" ] || continue
  echo "Validating $(basename "$wgsl")..."
  naga "$wgsl"
  count=$((count + 1))
done

if [ "$count" -eq 0 ]; then
  echo "error: no .wgsl files found in $SHADER_DIR" >&2
  exit 1
fi

echo "All $count WGSL shader(s) validated cleanly."
