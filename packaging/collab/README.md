# SlopPaint Collab Relay Server (Sandboxed)

`collab_server` is a stateless, RAM-only WebSocket relay for SlopPaint multiplayer rooms. It never reads or writes files, never spawns shells, and enforces 6-digit hexadecimal room codes, per-IP join rate limiting, and per-user layer ownership.

## Option 1: Rootless Container (Recommended)

Localhost-only (pair with Cloudflare Tunnel for internet access):
```bash
./packaging/collab/run_sandboxed.sh
```

Local Wi-Fi / LAN mode (enables zero-config UDP auto-discovery for PC + tablet):
```bash
./packaging/collab/run_sandboxed.sh --lan
```

## Option 2: Hardened `systemd` Unit

```bash
cargo build --release -p collab_server
sudo install -m 755 target/release/collab_server /usr/local/bin/collab_server
sudo cp packaging/collab/sloppaint-collab.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now sloppaint-collab
```

## Exposing Over TLS Without Port-Forwarding (Cloudflare Tunnel)

```bash
cloudflared tunnel --url http://127.0.0.1:8443
```
Paste the resulting `wss://<subdomain>.trycloudflare.com` URL into SlopPaint **Preferences → Collab → Server URL**.
