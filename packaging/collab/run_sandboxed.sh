#!/usr/bin/env bash
set -euo pipefail

# Runs sloppaint collab_server in a rootless, read-only, zero-mount container sandbox.
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
RUNTIME="${CONTAINER_RUNTIME:-$(command -v podman || command -v docker || true)}"
if [[ -z "$RUNTIME" ]]; then
    echo "Error: neither podman nor docker is installed." >&2
    exit 1
fi

PORT="${COLLAB_PORT:-8443}"
UI_PORT="${COLLAB_UI_PORT:-8444}"
LAN_FLAG=""
NET_ARGS=(-p "127.0.0.1:${PORT}:8443" -p "127.0.0.1:${UI_PORT}:8444")
EXTRA_ARGS=(--ui-bind "0.0.0.0:8444")
if [[ "${1:-}" == "--lan" ]]; then
    LAN_FLAG="--lan-beacon"
    NET_ARGS=(--network=host)
    EXTRA_ARGS=(--bind "0.0.0.0:${PORT}" --ui-bind "127.0.0.1:${UI_PORT}" "$LAN_FLAG")
fi

echo "==> Building sloppaint-collab image with $RUNTIME..."
"$RUNTIME" build -t sloppaint-collab:latest -f "$ROOT_DIR/packaging/collab/Containerfile" "$ROOT_DIR"

echo "==> Starting sandboxed collab_server (read-only FS, no mounts, cap-drop=ALL)..."
exec "$RUNTIME" run --rm -it \
    --name sloppaint-collab \
    --read-only \
    --tmpfs /tmp:size=32m,noexec,nosuid \
    --cap-drop=ALL \
    --security-opt=no-new-privileges:true \
    --memory=512m \
    --cpus=2 \
    --pids-limit=64 \
    "${NET_ARGS[@]}" \
    sloppaint-collab:latest \
    "${EXTRA_ARGS[@]}"
