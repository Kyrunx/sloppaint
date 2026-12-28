//! Standalone RAM-only WebSocket relay server for SlopPaint multiplayer/collab mode.
//!
//! Designed to run inside a hardened container (`packaging/collab/Containerfile`) or
//! systemd sandbox (`packaging/collab/sloppaint-collab.service`) with zero disk access.

mod lan_beacon;
mod rate_limit;
mod room;
mod stats;
mod webui;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use collab_proto::{decode_client_msg, encode_server_msg};
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::lan_beacon::LanBeaconController;
use crate::room::{PEER_CHANNEL_CAPACITY, RoomRegistry, ServerConfig};
use crate::stats::{LogBuffer, ServerLogger, ServerStats};
use crate::webui::WebUiContext;

#[derive(Debug)]
struct CliArgs {
    bind: SocketAddr,
    public_url: Option<String>,
    ui_bind: SocketAddr,
    ui_token: Option<String>,
    no_ui: bool,
    lan_beacon: bool,
    lan_port: u16,
    config: ServerConfig,
}

fn generate_ui_token() -> String {
    let mut buf = [0u8; 32];
    if let Err(err) = getrandom::fill(&mut buf) {
        log::error!("Failed to generate random WebUI token: {err}");
        return String::new();
    }
    let mut out = String::with_capacity(64);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn parse_args() -> CliArgs {
    let mut bind: SocketAddr = "127.0.0.1:8443"
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 8443)));
    let mut public_url: Option<String> = None;
    let mut ui_bind: SocketAddr = "127.0.0.1:8444"
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 8444)));
    let mut ui_token: Option<String> = std::env::var("SLOPPAINT_UI_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut no_ui = false;
    let mut lan_beacon = false;
    let mut lan_port = collab_proto::DEFAULT_LAN_BEACON_PORT;
    let mut config = ServerConfig::default();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--bind" => {
                if let Some(val) = args.get(i + 1)
                    && let Ok(parsed) = val.parse::<SocketAddr>()
                {
                    bind = parsed;
                    i += 1;
                }
            }
            "--public-url" => {
                if let Some(val) = args.get(i + 1) {
                    public_url = Some(val.clone());
                    i += 1;
                }
            }
            "--ui-bind" => {
                if let Some(val) = args.get(i + 1)
                    && let Ok(parsed) = val.parse::<SocketAddr>()
                {
                    ui_bind = parsed;
                    i += 1;
                }
            }
            "--ui-token" => {
                if let Some(val) = args.get(i + 1) {
                    let trimmed = val.trim().to_string();
                    if !trimmed.is_empty() {
                        ui_token = Some(trimmed);
                    }
                    i += 1;
                }
            }
            "--no-ui" => no_ui = true,
            "--lan-beacon" => lan_beacon = true,
            "--lan-port" => {
                if let Some(val) = args.get(i + 1)
                    && let Ok(p) = val.parse::<u16>()
                {
                    lan_port = p;
                    i += 1;
                }
            }
            "--max-rooms" => {
                if let Some(val) = args.get(i + 1)
                    && let Ok(n) = val.parse::<usize>()
                {
                    config.max_rooms = n.max(1);
                    i += 1;
                }
            }
            "--max-peers" => {
                if let Some(val) = args.get(i + 1)
                    && let Ok(n) = val.parse::<usize>()
                {
                    config.max_peers_per_room = n.clamp(2, collab_proto::MAX_PEERS);
                    i += 1;
                }
            }
            "--idle-secs" => {
                if let Some(val) = args.get(i + 1)
                    && let Ok(s) = val.parse::<u64>()
                {
                    config.idle_ttl = Duration::from_secs(s.max(30));
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    CliArgs {
        bind,
        public_url,
        ui_bind,
        ui_token,
        no_ui,
        lan_beacon,
        lan_port,
        config,
    }
}

async fn handle_client(
    stream: TcpStream,
    addr: SocketAddr,
    registry: Arc<Mutex<RoomRegistry>>,
    stats: Arc<ServerStats>,
) {
    let mut ws_config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    ws_config.max_message_size = Some(collab_proto::MAX_SNAPSHOT_BYTES);
    ws_config.max_frame_size = Some(collab_proto::MAX_SNAPSHOT_BYTES);
    let ws = match tokio_tungstenite::accept_async_with_config(stream, Some(ws_config)).await {
        Ok(ws) => ws,
        Err(err) => {
            log::debug!("WebSocket handshake failed from {addr}: {err}");
            return;
        }
    };
    stats.on_connection_open();
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (tx, mut rx) = mpsc::channel(PEER_CHANNEL_CAPACITY);
    let (disc_tx, mut disc_rx) = watch::channel(false);

    let writer_stats = Arc::clone(&stats);
    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let Ok(bytes) = encode_server_msg(&msg) else {
                continue;
            };
            let len = bytes.len() as u64;
            if ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                break;
            }
            writer_stats.record_bytes_out(len);
        }
    });

    let mut membership = None;
    let peer_ip = addr.ip();
    loop {
        let frame_res = tokio::select! {
            next = ws_rx.next() => match next {
                Some(res) => res,
                None => break,
            },
            _ = disc_rx.changed() => {
                if *disc_rx.borrow() {
                    break;
                }
                continue;
            }
        };
        let Ok(frame) = frame_res else {
            break;
        };
        match frame {
            Message::Binary(data) => {
                let len = data.len() as u64;
                stats.record_bytes_in(len);
                let Ok(client_msg) = decode_client_msg(&data) else {
                    log::debug!("Dropped malformed packet from {addr}");
                    continue;
                };
                let mut reg = registry.lock().await;
                let was_in_room = membership.is_some();
                reg.handle_message(client_msg, &mut membership, &tx, peer_ip, Instant::now());
                if !was_in_room && let Some(mem) = membership {
                    reg.register_disconnect_signal(mem, disc_tx.clone());
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    {
        let mut reg = registry.lock().await;
        reg.handle_disconnect(&mut membership);
    }
    stats.on_connection_close();
    drop(tx);
    let _ = writer.await;
}

#[tokio::main]
async fn main() {
    let cli = parse_args();

    let shared_logs = Arc::new(StdMutex::new(LogBuffer::new(Instant::now())));
    if let Err(err) = ServerLogger::install(Arc::clone(&shared_logs), log::LevelFilter::Info) {
        eprintln!("Failed to initialize server logger: {err}");
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    }

    let mut listener = match TcpListener::bind(cli.bind).await {
        Ok(l) => l,
        Err(err) => {
            log::error!("Failed to bind collab_server on {}: {err}", cli.bind);
            std::process::exit(1);
        }
    };
    let initial_public_url = cli
        .public_url
        .unwrap_or_else(|| format!("ws://{}", cli.bind));
    log::info!(
        "sloppaint collab_server listening on {} (url={}, max_rooms={}, max_peers={}, idle={}s)",
        cli.bind,
        initial_public_url,
        cli.config.max_rooms,
        cli.config.max_peers_per_room,
        cli.config.idle_ttl.as_secs()
    );

    let beacon = Arc::new(Mutex::new(LanBeaconController::new(
        cli.bind.port(),
        cli.lan_port,
    )));
    if cli.lan_beacon {
        beacon.lock().await.apply(true, cli.lan_port);
    }

    let shared_stats = Arc::new(ServerStats::new(Instant::now()));
    let registry = Arc::new(Mutex::new(RoomRegistry::new_with_stats(
        cli.config,
        Arc::clone(&shared_stats),
    )));
    let prune_reg = Arc::clone(&registry);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            prune_reg.lock().await.prune_idle(Instant::now());
        }
    });

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (ws_rebind_tx, mut ws_rebind_rx) = mpsc::unbounded_channel::<(SocketAddr, TcpListener)>();
    if !cli.no_ui {
        let ui_token = cli.ui_token.unwrap_or_else(generate_ui_token);
        if ui_token.is_empty() {
            log::error!("Refusing to start WebUI without a valid admin token");
        } else {
            let ctx = WebUiContext {
                registry: Arc::clone(&registry),
                logs: Arc::clone(&shared_logs),
                beacon: Arc::clone(&beacon),
                ws_bind: Arc::new(Mutex::new(cli.bind)),
                public_url: Arc::new(Mutex::new(initial_public_url)),
                ws_rebind_tx,
                ui_bind: cli.ui_bind,
                ui_token: Arc::new(ui_token),
                shutdown_tx: shutdown_tx.clone(),
            };
            let ui_rx = shutdown_rx.clone();
            tokio::spawn(webui::run_webui(ctx, ui_rx));
        }
    }

    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, addr)) => {
                        let reg = Arc::clone(&registry);
                        let stats = Arc::clone(&shared_stats);
                        tokio::spawn(handle_client(stream, addr, reg, stats));
                    }
                    Err(err) => log::warn!("TCP accept error: {err}"),
                }
            }
            Some((new_addr, new_listener)) = ws_rebind_rx.recv() => {
                listener = new_listener;
                log::info!("WebSocket listener rebound to {new_addr}");
            }
            _ = tokio::signal::ctrl_c() => {
                log::info!("Shutting down collab_server");
                let _ = shutdown_tx.send(true);
                break;
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    log::info!("Shutting down collab_server");
                    break;
                }
            }
        }
    }
}
