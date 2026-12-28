//! Embedded HTML WebUI dashboard, live terminal, and runtime settings editor for `collab_server`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use collab_proto::{CollabMode, CollabRole, PeerId, RoomCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, watch};

use crate::lan_beacon::LanBeaconController;
use crate::room::{RoomRegistry, ServerConfig};
use crate::stats::SharedLogBuffer;

const WEBUI_HTML: &str = include_str!("webui.html");
const MAX_HTTP_REQ_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminCmd {
    Help,
    Stats,
    Rooms,
    Config,
    Set(String, String),
    Kick(RoomCode, PeerId),
    Lock(RoomCode),
    Unlock(RoomCode),
    Close(RoomCode),
    Prune,
    Unban,
    Clear,
    Quit,
    Empty,
    Invalid(String),
}

pub fn parse_admin_command(line: &str) -> AdminCmd {
    let parts: Vec<&str> = line.split_whitespace().collect();
    let Some((&head, rest)) = parts.split_first() else {
        return AdminCmd::Empty;
    };
    let lower = head.to_ascii_lowercase();
    match lower.as_str() {
        "help" | "?" => AdminCmd::Help,
        "stats" => AdminCmd::Stats,
        "rooms" | "ls" => AdminCmd::Rooms,
        "config" | "settings" => AdminCmd::Config,
        "prune" => AdminCmd::Prune,
        "unban" | "clear-bans" => AdminCmd::Unban,
        "clear" | "cls" => AdminCmd::Clear,
        "quit" | "exit" | "q" => AdminCmd::Quit,
        "set" => {
            if rest.len() < 2 {
                return AdminCmd::Invalid("Usage: set <key> <value>".to_string());
            }
            AdminCmd::Set(rest[0].to_ascii_lowercase(), rest[1].to_string())
        }
        "lock" => {
            let Some(&raw_code) = rest.first() else {
                return AdminCmd::Invalid("Usage: lock <6-hex-code>".to_string());
            };
            let Ok(code) = RoomCode::parse(raw_code) else {
                return AdminCmd::Invalid(format!("Invalid room code: {raw_code}"));
            };
            AdminCmd::Lock(code)
        }
        "unlock" => {
            let Some(&raw_code) = rest.first() else {
                return AdminCmd::Invalid("Usage: unlock <6-hex-code>".to_string());
            };
            let Ok(code) = RoomCode::parse(raw_code) else {
                return AdminCmd::Invalid(format!("Invalid room code: {raw_code}"));
            };
            AdminCmd::Unlock(code)
        }
        "close" => {
            let Some(&raw_code) = rest.first() else {
                return AdminCmd::Invalid("Usage: close <6-hex-code>".to_string());
            };
            let Ok(code) = RoomCode::parse(raw_code) else {
                return AdminCmd::Invalid(format!("Invalid room code: {raw_code}"));
            };
            AdminCmd::Close(code)
        }
        "kick" => {
            if rest.len() < 2 {
                return AdminCmd::Invalid("Usage: kick <6-hex-code> <peer_id>".to_string());
            }
            let Ok(code) = RoomCode::parse(rest[0]) else {
                return AdminCmd::Invalid(format!("Invalid room code: {}", rest[0]));
            };
            let Ok(pid) = rest[1].parse::<u32>() else {
                return AdminCmd::Invalid(format!("Invalid peer id: {}", rest[1]));
            };
            AdminCmd::Kick(code, PeerId(pid))
        }
        _ => AdminCmd::Invalid(format!(
            "Unknown command `{head}`. Type `help` for available commands."
        )),
    }
}

#[derive(Debug, Clone, Serialize)]
struct SettingsDto {
    ws_bind: String,
    public_url: String,
    max_rooms: usize,
    max_peers_per_room: usize,
    idle_secs: u64,
    snapshot_refresh_ops: u64,
    rate_limit_window_secs: u64,
    rate_limit_max_failures: usize,
    lan_beacon_enabled: bool,
    lan_beacon_port: u16,
}

impl SettingsDto {
    fn from_state(
        ws_bind: SocketAddr,
        public_url: &str,
        cfg: &ServerConfig,
        beacon: (bool, u16),
    ) -> Self {
        Self {
            ws_bind: ws_bind.to_string(),
            public_url: public_url.to_string(),
            max_rooms: cfg.max_rooms,
            max_peers_per_room: cfg.max_peers_per_room,
            idle_secs: cfg.idle_ttl.as_secs(),
            snapshot_refresh_ops: cfg.snapshot_refresh_ops,
            rate_limit_window_secs: cfg.rate_limit_window_secs,
            rate_limit_max_failures: cfg.rate_limit_max_failures,
            lan_beacon_enabled: beacon.0,
            lan_beacon_port: beacon.1,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct SettingsPatch {
    ws_bind: Option<String>,
    public_url: Option<String>,
    max_rooms: Option<usize>,
    max_peers_per_room: Option<usize>,
    idle_secs: Option<u64>,
    snapshot_refresh_ops: Option<u64>,
    rate_limit_window_secs: Option<u64>,
    rate_limit_max_failures: Option<usize>,
    lan_beacon_enabled: Option<bool>,
    lan_beacon_port: Option<u16>,
}

#[derive(Debug, Clone, Serialize)]
struct StatsDto {
    uptime_secs: u64,
    active_connections: usize,
    total_connections: u64,
    rooms_created: u64,
    total_ops: u64,
    ops_per_sec: f64,
    bytes_in: u64,
    bytes_out: u64,
    rate_limited_joins: u64,
}

#[derive(Debug, Clone, Serialize)]
struct PeerDto {
    id: u32,
    name: String,
    role: &'static str,
    color_rgb: [u8; 3],
}

#[derive(Debug, Clone, Serialize)]
struct RoomDto {
    code: String,
    mode: &'static str,
    locked: bool,
    seq: u64,
    peer_count: usize,
    peers: Vec<PeerDto>,
    idle_secs: u64,
    snapshot_bytes: usize,
}

#[derive(Debug, Clone, Serialize)]
struct LogDto {
    seq: u64,
    level: &'static str,
    elapsed_secs: u64,
    message: String,
}

#[derive(Debug, Clone, Serialize)]
struct StateResponse {
    ui_bind: String,
    settings: SettingsDto,
    stats: StatsDto,
    rooms: Vec<RoomDto>,
    logs: Vec<LogDto>,
}

#[derive(Debug, Deserialize)]
struct CommandRequest {
    command: String,
}

#[derive(Debug, Deserialize)]
struct RoomActionRequest {
    action: String,
    code: String,
    peer_id: Option<u32>,
}

#[derive(Clone)]
pub struct WebUiContext {
    pub registry: Arc<Mutex<RoomRegistry>>,
    pub logs: SharedLogBuffer,
    pub beacon: Arc<Mutex<LanBeaconController>>,
    pub ws_bind: Arc<Mutex<SocketAddr>>,
    pub public_url: Arc<Mutex<String>>,
    pub ws_rebind_tx: tokio::sync::mpsc::UnboundedSender<(SocketAddr, TcpListener)>,
    pub ui_bind: SocketAddr,
    pub ui_token: Arc<String>,
    pub shutdown_tx: watch::Sender<bool>,
}

pub fn parse_bind_addr(raw: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("ws://")
        .or_else(|| trimmed.strip_prefix("wss://"))
        .unwrap_or(trimmed);
    let host_port = without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .trim();
    host_port
        .parse::<SocketAddr>()
        .map_err(|err| format!("Invalid bind address `{raw}`: {err}"))
}

async fn apply_ws_rebind(
    raw: &str,
    ctx: &WebUiContext,
    keep_explicit_public_url: bool,
) -> Result<SocketAddr, String> {
    let new_addr = parse_bind_addr(raw)?;
    let old_addr = *ctx.ws_bind.lock().await;
    if new_addr == old_addr {
        return Ok(old_addr);
    }
    let new_listener = TcpListener::bind(new_addr)
        .await
        .map_err(|err| format!("Failed to bind WebSocket listener on {new_addr}: {err}"))?;
    ctx.ws_rebind_tx
        .send((new_addr, new_listener))
        .map_err(|_| "Server loop is no longer accepting rebind requests".to_string())?;
    *ctx.ws_bind.lock().await = new_addr;
    ctx.beacon.lock().await.set_ws_port(new_addr.port());
    if !keep_explicit_public_url {
        let mut url = ctx.public_url.lock().await;
        if *url == format!("ws://{old_addr}") {
            *url = format!("ws://{new_addr}");
        }
    }
    log::info!("Requested WebSocket rebind from {old_addr} to {new_addr}");
    Ok(new_addr)
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParsedHttpRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

pub fn parse_http_request(raw: &[u8]) -> Option<ParsedHttpRequest> {
    let text = std::str::from_utf8(raw).ok()?;
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut lines = head.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?;
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    Some(ParsedHttpRequest {
        method,
        path,
        query,
        headers,
        body: body.to_string(),
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let ab = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ab ^ bb);
    }
    diff == 0
}

fn is_allowed_host(host: &str, ui_bind: SocketAddr) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let port = ui_bind.port();
    if h == ui_bind.to_string().to_ascii_lowercase() {
        return true;
    }
    if ui_bind.ip().is_loopback() {
        return h == format!("127.0.0.1:{port}")
            || h == format!("localhost:{port}")
            || h == format!("[::1]:{port}");
    }
    false
}

/// Validates Host, Origin, bearer token, and JSON Content-Type for `/api/*` endpoints.
pub fn validate_api_request(
    req: &ParsedHttpRequest,
    ui_bind: SocketAddr,
    expected_token: &str,
) -> Result<(), (&'static str, &'static str)> {
    let Some(host) = req.headers.get("host") else {
        return Err(("403 Forbidden", "Missing Host header"));
    };
    if !is_allowed_host(host, ui_bind) {
        return Err(("403 Forbidden", "Invalid Host header"));
    }

    if let Some(origin) = req.headers.get("origin") {
        let authority = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .unwrap_or("");
        if authority.is_empty() || !is_allowed_host(authority, ui_bind) {
            return Err(("403 Forbidden", "Cross-origin request rejected"));
        }
    }

    let provided = req
        .headers
        .get("authorization")
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
        .unwrap_or("");
    if expected_token.is_empty()
        || !constant_time_eq(provided.as_bytes(), expected_token.as_bytes())
    {
        return Err(("401 Unauthorized", "Missing or invalid bearer token"));
    }

    if req.method == "POST" {
        let content_type = req
            .headers
            .get("content-type")
            .map(|v| v.split(';').next().unwrap_or("").trim())
            .unwrap_or("");
        if !content_type.eq_ignore_ascii_case("application/json") {
            return Err((
                "415 Unsupported Media Type",
                "Content-Type must be application/json",
            ));
        }
    }

    Ok(())
}

fn parse_content_length(header_bytes: &[u8]) -> usize {
    let Ok(text) = std::str::from_utf8(header_bytes) else {
        return 0;
    };
    for line in text.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            return value
                .trim()
                .parse::<usize>()
                .unwrap_or(0)
                .min(MAX_HTTP_REQ_BYTES);
        }
    }
    0
}

fn parse_query_u64(query: &str, key: &str) -> u64 {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return v.parse::<u64>().unwrap_or(0);
        }
    }
    0
}

fn level_str(level: log::Level) -> &'static str {
    match level {
        log::Level::Error => "ERROR",
        log::Level::Warn => "WARN",
        log::Level::Info => "INFO",
        log::Level::Debug => "DEBUG",
        log::Level::Trace => "TRACE",
    }
}

pub async fn run_webui(ctx: WebUiContext, mut shutdown_rx: watch::Receiver<bool>) {
    let listener = match TcpListener::bind(ctx.ui_bind).await {
        Ok(l) => l,
        Err(err) => {
            log::error!("Failed to bind WebUI on {}: {err}", ctx.ui_bind);
            return;
        }
    };
    log::info!(
        "SlopPaint Collab WebUI listening on http://{}/#token={}",
        ctx.ui_bind,
        ctx.ui_token
    );

    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let ctx_clone = ctx.clone();
                        tokio::spawn(async move {
                            let _ = handle_http_conn(stream, ctx_clone).await;
                        });
                    }
                    Err(err) => log::warn!("WebUI accept error: {err}"),
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }
}

async fn read_http_request(stream: &mut TcpStream) -> Option<ParsedHttpRequest> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() >= MAX_HTTP_REQ_BYTES {
            return None;
        }
    };

    let content_len = parse_content_length(&buf[..header_end]);
    let target_len = header_end
        .saturating_add(content_len)
        .min(MAX_HTTP_REQ_BYTES);
    while buf.len() < target_len {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    if buf.len() > target_len {
        buf.truncate(target_len);
    }
    parse_http_request(&buf)
}

async fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
}

async fn write_json(stream: &mut TcpStream, status: &str, value: &impl Serialize) {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    write_response(stream, status, "application/json; charset=utf-8", &body).await;
}

async fn handle_http_conn(mut stream: TcpStream, ctx: WebUiContext) {
    let Some(req) = read_http_request(&mut stream).await else {
        return;
    };

    if req.path.starts_with("/api/")
        && let Err((status, msg)) = validate_api_request(&req, ctx.ui_bind, &ctx.ui_token)
    {
        write_json(
            &mut stream,
            status,
            &serde_json::json!({ "ok": false, "error": msg }),
        )
        .await;
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                WEBUI_HTML.as_bytes(),
            )
            .await;
        }
        ("GET", "/api/state") => {
            let since_log = parse_query_u64(&req.query, "since_log");
            let (cfg, stats, rooms) = {
                let reg = ctx.registry.lock().await;
                let cfg = reg.config();
                let (stats, rooms) = reg.snapshot_summaries(Instant::now());
                (cfg, stats, rooms)
            };
            let beacon = ctx.beacon.lock().await.status();
            let logs = ctx
                .logs
                .lock()
                .map(|b| b.entries_since(since_log))
                .unwrap_or_default()
                .into_iter()
                .map(|e| LogDto {
                    seq: e.seq,
                    level: level_str(e.level),
                    elapsed_secs: e.elapsed_secs,
                    message: e.message,
                })
                .collect();
            let rooms_dto = rooms
                .into_iter()
                .map(|r| RoomDto {
                    code: r.code.to_string(),
                    mode: match r.mode {
                        CollabMode::Canvas2D => "2D",
                        CollabMode::Paint3D => "3D",
                    },
                    locked: r.locked,
                    seq: r.seq,
                    peer_count: r.peer_count,
                    peers: r
                        .peers
                        .into_iter()
                        .map(|p| PeerDto {
                            id: p.id.0,
                            name: p.name,
                            role: match p.role {
                                CollabRole::Host => "HOST",
                                CollabRole::Guest => "GUEST",
                            },
                            color_rgb: p.color_rgb,
                        })
                        .collect(),
                    idle_secs: r.idle_secs,
                    snapshot_bytes: r.snapshot_bytes,
                })
                .collect();
            let ws_bind = *ctx.ws_bind.lock().await;
            let public_url = ctx.public_url.lock().await.clone();
            let resp = StateResponse {
                ui_bind: ctx.ui_bind.to_string(),
                settings: SettingsDto::from_state(ws_bind, &public_url, &cfg, beacon),
                stats: StatsDto {
                    uptime_secs: stats.uptime.as_secs(),
                    active_connections: stats.active_connections,
                    total_connections: stats.total_connections,
                    rooms_created: stats.rooms_created,
                    total_ops: stats.total_ops,
                    ops_per_sec: stats.ops_per_sec,
                    bytes_in: stats.bytes_in,
                    bytes_out: stats.bytes_out,
                    rate_limited_joins: stats.rate_limited_joins,
                },
                rooms: rooms_dto,
                logs,
            };
            write_json(&mut stream, "200 OK", &resp).await;
        }
        ("POST", "/api/settings") => {
            let patch: SettingsPatch = match serde_json::from_str(&req.body) {
                Ok(p) => p,
                Err(err) => {
                    write_json(
                        &mut stream,
                        "400 Bad Request",
                        &serde_json::json!({ "ok": false, "error": format!("Invalid JSON: {err}") }),
                    )
                    .await;
                    return;
                }
            };
            if let Some(raw_bind) = patch.ws_bind.as_deref()
                && !raw_bind.trim().is_empty()
            {
                let has_explicit_url = patch
                    .public_url
                    .as_deref()
                    .is_some_and(|u| !u.trim().is_empty());
                if let Err(err) = apply_ws_rebind(raw_bind, &ctx, has_explicit_url).await {
                    log::warn!("{err}");
                    write_json(
                        &mut stream,
                        "400 Bad Request",
                        &serde_json::json!({ "ok": false, "error": err }),
                    )
                    .await;
                    return;
                }
            }
            if let Some(raw_url) = patch.public_url.as_deref() {
                let ws_bind = *ctx.ws_bind.lock().await;
                let trimmed = raw_url.trim();
                let next_url = if trimmed.is_empty() {
                    format!("ws://{ws_bind}")
                } else {
                    trimmed.to_string()
                };
                let mut url_guard = ctx.public_url.lock().await;
                if *url_guard != next_url {
                    *url_guard = next_url.clone();
                    log::info!("Updated public server URL to {next_url}");
                }
            }
            let applied_cfg = {
                let mut reg = ctx.registry.lock().await;
                let mut next = reg.config();
                if let Some(v) = patch.max_rooms {
                    next.max_rooms = v;
                }
                if let Some(v) = patch.max_peers_per_room {
                    next.max_peers_per_room = v;
                }
                if let Some(v) = patch.idle_secs {
                    next.idle_ttl = Duration::from_secs(v);
                }
                if let Some(v) = patch.snapshot_refresh_ops {
                    next.snapshot_refresh_ops = v;
                }
                if let Some(v) = patch.rate_limit_window_secs {
                    next.rate_limit_window_secs = v;
                }
                if let Some(v) = patch.rate_limit_max_failures {
                    next.rate_limit_max_failures = v;
                }
                reg.update_config(next)
            };
            let beacon_status = {
                let mut b = ctx.beacon.lock().await;
                let (cur_en, cur_port) = b.status();
                let next_en = patch.lan_beacon_enabled.unwrap_or(cur_en);
                let next_port = patch.lan_beacon_port.unwrap_or(cur_port).max(1024);
                if next_en != cur_en || next_port != cur_port {
                    b.apply(next_en, next_port);
                }
                b.status()
            };
            let ws_bind = *ctx.ws_bind.lock().await;
            let public_url = ctx.public_url.lock().await.clone();
            write_json(
                &mut stream,
                "200 OK",
                &serde_json::json!({
                    "ok": true,
                    "settings": SettingsDto::from_state(ws_bind, &public_url, &applied_cfg, beacon_status),
                }),
            )
            .await;
        }
        ("POST", "/api/rooms/action") => {
            let act: RoomActionRequest = match serde_json::from_str(&req.body) {
                Ok(a) => a,
                Err(err) => {
                    write_json(
                        &mut stream,
                        "400 Bad Request",
                        &serde_json::json!({ "ok": false, "message": format!("Invalid JSON: {err}") }),
                    )
                    .await;
                    return;
                }
            };
            let Ok(code) = RoomCode::parse(&act.code) else {
                write_json(
                    &mut stream,
                    "400 Bad Request",
                    &serde_json::json!({ "ok": false, "message": format!("Invalid room code: {}", act.code) }),
                )
                .await;
                return;
            };
            let mut reg = ctx.registry.lock().await;
            let res = match act.action.as_str() {
                "lock" => reg.admin_set_locked(code, true),
                "unlock" => reg.admin_set_locked(code, false),
                "close" => reg.admin_close_room(code),
                "kick" => match act.peer_id {
                    Some(pid) => reg.admin_kick(code, PeerId(pid)),
                    None => Err("Missing peer_id for kick".to_string()),
                },
                other => Err(format!("Unknown action: {other}")),
            };
            match res {
                Ok(message) => {
                    write_json(
                        &mut stream,
                        "200 OK",
                        &serde_json::json!({ "ok": true, "message": message }),
                    )
                    .await;
                }
                Err(message) => {
                    log::warn!("{message}");
                    write_json(
                        &mut stream,
                        "400 Bad Request",
                        &serde_json::json!({ "ok": false, "message": message }),
                    )
                    .await;
                }
            }
        }
        ("POST", "/api/prune") => {
            let pruned = ctx.registry.lock().await.force_prune(Instant::now());
            log::info!("Pruned {pruned} idle/empty room(s)");
            write_json(
                &mut stream,
                "200 OK",
                &serde_json::json!({ "ok": true, "pruned": pruned }),
            )
            .await;
        }
        ("POST", "/api/clear-rate-limits") => {
            ctx.registry.lock().await.clear_rate_limits();
            write_json(&mut stream, "200 OK", &serde_json::json!({ "ok": true })).await;
        }
        ("POST", "/api/clear-logs") => {
            if let Ok(mut buf) = ctx.logs.lock() {
                buf.clear();
            }
            write_json(&mut stream, "200 OK", &serde_json::json!({ "ok": true })).await;
        }
        ("POST", "/api/shutdown") => {
            log::info!("Shutdown requested from WebUI");
            let _ = ctx.shutdown_tx.send(true);
            write_json(&mut stream, "200 OK", &serde_json::json!({ "ok": true })).await;
        }
        ("POST", "/api/command") => {
            let cmd_req: CommandRequest = match serde_json::from_str(&req.body) {
                Ok(c) => c,
                Err(err) => {
                    write_json(
                        &mut stream,
                        "400 Bad Request",
                        &serde_json::json!({ "ok": false, "output": format!("Invalid JSON: {err}") }),
                    )
                    .await;
                    return;
                }
            };
            let trimmed = cmd_req.command.trim();
            if !trimmed.is_empty() {
                log::info!("> {trimmed}");
            }
            let (ok, clear, output) = execute_command(trimmed, &ctx).await;
            write_json(
                &mut stream,
                "200 OK",
                &serde_json::json!({ "ok": ok, "clear": clear, "output": output }),
            )
            .await;
        }
        _ => {
            write_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"Not Found",
            )
            .await;
        }
    }
}

async fn execute_command(line: &str, ctx: &WebUiContext) -> (bool, bool, String) {
    match parse_admin_command(line) {
        AdminCmd::Empty => (true, false, String::new()),
        AdminCmd::Help => {
            let msg = "Commands: help | stats | rooms | config | set <key> <val> | lock <code> | unlock <code> | kick <code> <peer_id> | close <code> | prune | unban | clear | quit\nSet keys: ws_bind, public_url, max_rooms, max_peers, idle_secs, snapshot_ops, rate_window, rate_max, lan_beacon (on/off), lan_port".to_string();
            log::info!("{msg}");
            (true, false, msg)
        }
        AdminCmd::Stats => {
            let (cfg, stats, rooms) = {
                let reg = ctx.registry.lock().await;
                let cfg = reg.config();
                let (s, r) = reg.snapshot_summaries(Instant::now());
                (cfg, s, r)
            };
            let peers: usize = rooms.iter().map(|r| r.peer_count).sum();
            let msg = format!(
                "uptime={}s rooms={}/{} peers={} conns={}/{} ops={} ({:.1}/s) rx={}B tx={}B rate_limited={}",
                stats.uptime.as_secs(),
                rooms.len(),
                cfg.max_rooms,
                peers,
                stats.active_connections,
                stats.total_connections,
                stats.total_ops,
                stats.ops_per_sec,
                stats.bytes_in,
                stats.bytes_out,
                stats.rate_limited_joins
            );
            log::info!("{msg}");
            (true, false, msg)
        }
        AdminCmd::Rooms => {
            let (cfg, rooms) = {
                let reg = ctx.registry.lock().await;
                let cfg = reg.config();
                let (_, r) = reg.snapshot_summaries(Instant::now());
                (cfg, r)
            };
            if rooms.is_empty() {
                let msg = "No active rooms.".to_string();
                log::info!("{msg}");
                (true, false, msg)
            } else {
                let mut out = String::new();
                for r in rooms {
                    let line = format!(
                        "{} peers={}/{} seq={} locked={} idle={}s snap={}B",
                        r.code,
                        r.peer_count,
                        cfg.max_peers_per_room,
                        r.seq,
                        r.locked,
                        r.idle_secs,
                        r.snapshot_bytes
                    );
                    log::info!("{line}");
                    out.push_str(&line);
                    out.push('\n');
                }
                (true, false, out)
            }
        }
        AdminCmd::Config => {
            let cfg = ctx.registry.lock().await.config();
            let (beacon_on, beacon_port) = ctx.beacon.lock().await.status();
            let ws_bind = *ctx.ws_bind.lock().await;
            let public_url = ctx.public_url.lock().await.clone();
            let msg = format!(
                "ws_bind={ws_bind} public_url={public_url} max_rooms={} max_peers={} idle_secs={} snapshot_ops={} rate_window={} rate_max={} lan_beacon={} lan_port={}",
                cfg.max_rooms,
                cfg.max_peers_per_room,
                cfg.idle_ttl.as_secs(),
                cfg.snapshot_refresh_ops,
                cfg.rate_limit_window_secs,
                cfg.rate_limit_max_failures,
                if beacon_on { "on" } else { "off" },
                beacon_port
            );
            log::info!("{msg}");
            (true, false, msg)
        }
        AdminCmd::Set(key, val) => apply_set_command(&key, &val, ctx).await,
        AdminCmd::Kick(code, peer_id) => {
            match ctx.registry.lock().await.admin_kick(code, peer_id) {
                Ok(msg) => (true, false, msg),
                Err(err) => {
                    log::warn!("{err}");
                    (false, false, err)
                }
            }
        }
        AdminCmd::Lock(code) => match ctx.registry.lock().await.admin_set_locked(code, true) {
            Ok(msg) => (true, false, msg),
            Err(err) => {
                log::warn!("{err}");
                (false, false, err)
            }
        },
        AdminCmd::Unlock(code) => match ctx.registry.lock().await.admin_set_locked(code, false) {
            Ok(msg) => (true, false, msg),
            Err(err) => {
                log::warn!("{err}");
                (false, false, err)
            }
        },
        AdminCmd::Close(code) => match ctx.registry.lock().await.admin_close_room(code) {
            Ok(msg) => (true, false, msg),
            Err(err) => {
                log::warn!("{err}");
                (false, false, err)
            }
        },
        AdminCmd::Prune => {
            let n = ctx.registry.lock().await.force_prune(Instant::now());
            let msg = format!("Pruned {n} idle/empty room(s)");
            log::info!("{msg}");
            (true, false, msg)
        }
        AdminCmd::Unban => {
            ctx.registry.lock().await.clear_rate_limits();
            (true, false, "Cleared join rate limits".to_string())
        }
        AdminCmd::Clear => {
            if let Ok(mut buf) = ctx.logs.lock() {
                buf.clear();
            }
            (true, true, String::new())
        }
        AdminCmd::Quit => {
            log::info!("Shutdown requested via terminal command");
            let _ = ctx.shutdown_tx.send(true);
            (true, false, "Shutting down...".to_string())
        }
        AdminCmd::Invalid(msg) => {
            log::warn!("{msg}");
            (false, false, msg)
        }
    }
}

async fn apply_set_command(key: &str, val: &str, ctx: &WebUiContext) -> (bool, bool, String) {
    match key {
        "ws_bind" => match apply_ws_rebind(val, ctx, false).await {
            Ok(addr) => (true, false, format!("Rebound ws_bind to {addr}")),
            Err(err) => {
                log::warn!("{err}");
                (false, false, err)
            }
        },
        "public_url" => {
            let next_url = val.trim().to_string();
            *ctx.public_url.lock().await = next_url.clone();
            log::info!("Updated public server URL to {next_url}");
            (true, false, format!("Updated public_url={next_url}"))
        }
        "max_rooms" | "max_peers" | "idle_secs" | "snapshot_ops" | "rate_window" | "rate_max" => {
            let mut reg = ctx.registry.lock().await;
            let mut next = reg.config();
            match key {
                "max_rooms" => {
                    let Ok(v) = val.parse::<usize>() else {
                        let msg = format!("Invalid integer: {val}");
                        log::warn!("{msg}");
                        return (false, false, msg);
                    };
                    next.max_rooms = v;
                }
                "max_peers" => {
                    let Ok(v) = val.parse::<usize>() else {
                        let msg = format!("Invalid integer: {val}");
                        log::warn!("{msg}");
                        return (false, false, msg);
                    };
                    next.max_peers_per_room = v;
                }
                "idle_secs" => {
                    let Ok(v) = val.parse::<u64>() else {
                        let msg = format!("Invalid integer: {val}");
                        log::warn!("{msg}");
                        return (false, false, msg);
                    };
                    next.idle_ttl = Duration::from_secs(v);
                }
                "snapshot_ops" => {
                    let Ok(v) = val.parse::<u64>() else {
                        let msg = format!("Invalid integer: {val}");
                        log::warn!("{msg}");
                        return (false, false, msg);
                    };
                    next.snapshot_refresh_ops = v;
                }
                "rate_window" => {
                    let Ok(v) = val.parse::<u64>() else {
                        let msg = format!("Invalid integer: {val}");
                        log::warn!("{msg}");
                        return (false, false, msg);
                    };
                    next.rate_limit_window_secs = v;
                }
                "rate_max" => {
                    let Ok(v) = val.parse::<usize>() else {
                        let msg = format!("Invalid integer: {val}");
                        log::warn!("{msg}");
                        return (false, false, msg);
                    };
                    next.rate_limit_max_failures = v;
                }
                _ => {}
            }
            let _ = reg.update_config(next);
            (true, false, format!("Updated {key}"))
        }
        "lan_beacon" => {
            let enabled = match val.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" | "yes" => true,
                "off" | "false" | "0" | "no" => false,
                _ => {
                    let msg = format!("Invalid boolean for lan_beacon: {val}");
                    log::warn!("{msg}");
                    return (false, false, msg);
                }
            };
            let mut b = ctx.beacon.lock().await;
            let (_, port) = b.status();
            b.apply(enabled, port);
            (true, false, format!("Set lan_beacon={enabled}"))
        }
        "lan_port" => {
            let Ok(port) = val.parse::<u16>() else {
                let msg = format!("Invalid port: {val}");
                log::warn!("{msg}");
                return (false, false, msg);
            };
            let clamped = port.max(1024);
            let mut b = ctx.beacon.lock().await;
            let (enabled, _) = b.status();
            b.apply(enabled, clamped);
            (true, false, format!("Set lan_port={clamped}"))
        }
        _ => {
            let msg = format!("Unknown setting key `{key}`");
            log::warn!("{msg}");
            (false, false, msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_admin_command_handles_all_commands() {
        assert_eq!(parse_admin_command("   "), AdminCmd::Empty);
        assert_eq!(parse_admin_command("HELP"), AdminCmd::Help);
        assert_eq!(parse_admin_command("stats"), AdminCmd::Stats);
        assert_eq!(parse_admin_command("ls"), AdminCmd::Rooms);
        assert_eq!(parse_admin_command("config"), AdminCmd::Config);
        assert_eq!(parse_admin_command("prune"), AdminCmd::Prune);
        assert_eq!(parse_admin_command("unban"), AdminCmd::Unban);
        assert_eq!(parse_admin_command("clear"), AdminCmd::Clear);
        assert_eq!(parse_admin_command("exit"), AdminCmd::Quit);
        assert_eq!(
            parse_admin_command("set MAX_ROOMS 64"),
            AdminCmd::Set("max_rooms".to_string(), "64".to_string())
        );

        let expected = RoomCode([0xAB, 0xCD, 0xEF]);
        assert_eq!(
            parse_admin_command("lock #abcdef"),
            AdminCmd::Lock(expected)
        );
        assert_eq!(
            parse_admin_command("unlock ABCDEF"),
            AdminCmd::Unlock(expected)
        );
        assert_eq!(
            parse_admin_command("close abcdef"),
            AdminCmd::Close(expected)
        );
        assert_eq!(
            parse_admin_command("kick #AbCdEf 3"),
            AdminCmd::Kick(expected, PeerId(3))
        );

        assert!(matches!(
            parse_admin_command("set only_key"),
            AdminCmd::Invalid(_)
        ));
        assert!(matches!(
            parse_admin_command("lock zzzzzz"),
            AdminCmd::Invalid(_)
        ));
        assert!(matches!(
            parse_admin_command("kick abcdef nope"),
            AdminCmd::Invalid(_)
        ));
        assert!(matches!(
            parse_admin_command("unknown"),
            AdminCmd::Invalid(_)
        ));
    }

    #[test]
    fn parse_http_request_extracts_method_path_query_and_body() {
        let raw = b"POST /api/settings?foo=1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: 15\r\n\r\n{\"max_rooms\":4}";
        let req = parse_http_request(raw).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/api/settings");
        assert_eq!(req.query, "foo=1");
        assert_eq!(req.body, "{\"max_rooms\":4}");
        assert_eq!(parse_query_u64("a=2&since_log=42", "since_log"), 42);
    }

    #[test]
    fn parse_bind_addr_accepts_plain_and_ws_urls() {
        let expected: SocketAddr = "127.0.0.1:8443".parse().unwrap();
        assert_eq!(parse_bind_addr("127.0.0.1:8443").unwrap(), expected);
        assert_eq!(parse_bind_addr("ws://127.0.0.1:8443").unwrap(), expected);
        assert_eq!(
            parse_bind_addr("wss://127.0.0.1:8443/ws").unwrap(),
            expected
        );
        assert!(parse_bind_addr("not-an-addr").is_err());
    }

    #[test]
    fn api_request_validation_enforces_host_origin_bearer_and_content_type() {
        let ui_bind: SocketAddr = "127.0.0.1:8444".parse().unwrap();
        let token = "deadbeef0123456789";

        // Missing token -> 401
        let raw_no_auth = b"GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:8444\r\n\r\n";
        let req = parse_http_request(raw_no_auth).unwrap();
        assert_eq!(
            validate_api_request(&req, ui_bind, token).unwrap_err().0,
            "401 Unauthorized"
        );

        // Wrong token -> 401
        let raw_bad_auth =
            b"GET /api/state HTTP/1.1\r\nHost: localhost:8444\r\nAuthorization: Bearer wrong\r\n\r\n";
        let req = parse_http_request(raw_bad_auth).unwrap();
        assert_eq!(
            validate_api_request(&req, ui_bind, token).unwrap_err().0,
            "401 Unauthorized"
        );

        // Valid GET -> Ok
        let raw_ok = format!(
            "GET /api/state HTTP/1.1\r\nHost: localhost:8444\r\nAuthorization: Bearer {token}\r\n\r\n"
        );
        let req = parse_http_request(raw_ok.as_bytes()).unwrap();
        assert!(validate_api_request(&req, ui_bind, token).is_ok());

        // DNS rebinding Host -> 403
        let raw_bad_host = format!(
            "GET /api/state HTTP/1.1\r\nHost: evil.example:8444\r\nAuthorization: Bearer {token}\r\n\r\n"
        );
        let req = parse_http_request(raw_bad_host.as_bytes()).unwrap();
        assert_eq!(
            validate_api_request(&req, ui_bind, token).unwrap_err().0,
            "403 Forbidden"
        );

        // Cross-origin POST -> 403
        let raw_xorigin = format!(
            "POST /api/prune HTTP/1.1\r\nHost: 127.0.0.1:8444\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\r\n{{}}"
        );
        let req = parse_http_request(raw_xorigin.as_bytes()).unwrap();
        assert_eq!(
            validate_api_request(&req, ui_bind, token).unwrap_err().0,
            "403 Forbidden"
        );

        // Non-JSON POST -> 415
        let raw_plain = format!(
            "POST /api/prune HTTP/1.1\r\nHost: 127.0.0.1:8444\r\nAuthorization: Bearer {token}\r\nContent-Type: text/plain\r\n\r\nhello"
        );
        let req = parse_http_request(raw_plain.as_bytes()).unwrap();
        assert_eq!(
            validate_api_request(&req, ui_bind, token).unwrap_err().0,
            "415 Unsupported Media Type"
        );

        // Valid JSON POST -> Ok
        let raw_post_ok = format!(
            "POST /api/prune HTTP/1.1\r\nHost: 127.0.0.1:8444\r\nOrigin: http://127.0.0.1:8444\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json; charset=utf-8\r\n\r\n{{}}"
        );
        let req = parse_http_request(raw_post_ok.as_bytes()).unwrap();
        assert!(validate_api_request(&req, ui_bind, token).is_ok());
    }
}
