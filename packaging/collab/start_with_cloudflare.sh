#!/usr/bin/env bash
set -euo pipefail

# Starts SlopPaint collab_server and a Cloudflare Quick Tunnel together, updates the WebUI
# public URL, prints the wss:// link, copies it to the system clipboard if available, and
# shuts both processes down cleanly on Ctrl+C.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WS_PORT="${COLLAB_PORT:-8443}"
UI_PORT="${COLLAB_UI_PORT:-8444}"
WS_BIND="${COLLAB_BIND:-0.0.0.0:${WS_PORT}}"
UI_BIND="${COLLAB_UI_BIND:-127.0.0.1:${UI_PORT}}"

if ! command -v cloudflared >/dev/null 2>&1; then
    echo "Error: 'cloudflared' is not installed on PATH." >&2
    echo "Install it from https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/" >&2
    exit 1
fi

SERVER_BIN="${COLLAB_BIN:-$ROOT_DIR/target/release/collab_server}"
if [[ ! -x "$SERVER_BIN" ]]; then
    echo "==> Building collab_server (release)..."
    (cd "$ROOT_DIR" && cargo build --release -p collab_server)
    SERVER_BIN="$ROOT_DIR/target/release/collab_server"
fi

CF_LOG="$(mktemp -t sloppaint-cloudflared.XXXXXX.log)"
SERVER_PID=""
CF_PID=""

cleanup() {
    local code=$?
    trap - INT TERM EXIT
    if [[ -n "$CF_PID" ]] && kill -0 "$CF_PID" 2>/dev/null; then
        kill "$CF_PID" 2>/dev/null || true
    fi
    if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
        kill "$SERVER_PID" 2>/dev/null || true
    fi
    wait "$CF_PID" "$SERVER_PID" 2>/dev/null || true
    rm -f "$CF_LOG"
    exit "$code"
}
trap cleanup INT TERM EXIT

copy_to_clipboard() {
    local text="$1"
    if command -v wl-copy >/dev/null 2>&1; then
        printf '%s' "$text" | wl-copy && echo "wl-copy" && return 0
    fi
    if command -v xclip >/dev/null 2>&1; then
        printf '%s' "$text" | xclip -selection clipboard && echo "xclip" && return 0
    fi
    if command -v xsel >/dev/null 2>&1; then
        printf '%s' "$text" | xsel --clipboard --input && echo "xsel" && return 0
    fi
    if command -v pbcopy >/dev/null 2>&1; then
        printf '%s' "$text" | pbcopy && echo "pbcopy" && return 0
    fi
    return 1
}

echo "==> Starting collab_server (${WS_BIND}, WebUI http://${UI_BIND})..."
"$SERVER_BIN" --bind "$WS_BIND" --ui-bind "$UI_BIND" --lan-beacon "$@" &
SERVER_PID=$!

sleep 0.4
if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    echo "Error: collab_server exited early." >&2
    exit 1
fi

echo "==> Starting cloudflared quick tunnel -> http://127.0.0.1:${WS_PORT}..."
cloudflared tunnel --url "http://127.0.0.1:${WS_PORT}" >"$CF_LOG" 2>&1 &
CF_PID=$!

HTTPS_URL=""
for _ in $(seq 1 120); do
    if ! kill -0 "$CF_PID" 2>/dev/null; then
        echo "Error: cloudflared exited early. Log:" >&2
        cat "$CF_LOG" >&2
        exit 1
    fi
    if match="$(grep -oE 'https://[a-zA-Z0-9-]+\.trycloudflare\.com' "$CF_LOG" | head -n 1)" && [[ -n "$match" ]]; then
        HTTPS_URL="$match"
        break
    fi
    sleep 0.25
done

if [[ -z "$HTTPS_URL" ]]; then
    echo "Error: Timed out waiting for trycloudflare.com URL. Log:" >&2
    cat "$CF_LOG" >&2
    exit 1
fi

WSS_URL="wss://${HTTPS_URL#https://}"

if command -v curl >/dev/null 2>&1; then
    curl -sS -X POST "http://${UI_BIND}/api/settings" \
        -H 'Content-Type: application/json' \
        -d "{\"public_url\":\"${WSS_URL}\"}" >/dev/null 2>&1 || true
fi

CLIP_TOOL=""
if CLIP_TOOL="$(copy_to_clipboard "$WSS_URL")"; then
    CLIP_NOTE="copied to clipboard via ${CLIP_TOOL}"
else
    CLIP_NOTE="no clipboard tool found (install wl-copy, xclip, or xsel)"
fi

cat <<EOF

====================================================================
  SlopPaint Collab Server + Cloudflare Tunnel are LIVE
--------------------------------------------------------------------
  Collab URL (wss):  ${WSS_URL}
  Clipboard:         ${CLIP_NOTE}
  WebUI Dashboard:   http://${UI_BIND}
  LAN Beacon:        UDP 41890 -> WS port ${WS_PORT}
--------------------------------------------------------------------
  Press Ctrl+C to stop both collab_server and cloudflared.
====================================================================

EOF

wait "$SERVER_PID" "$CF_PID"
