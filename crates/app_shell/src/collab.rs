//! Non-blocking WebSocket collab client bridge with optional LAN UDP auto-discovery.

use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use collab_proto::{
    ClientMsg, CollabErrorCode, CollabMode, CollabOp, CollabRole, DEFAULT_LAN_BEACON_PORT,
    HostCommand, LAN_BEACON_QUERY, LAN_BEACON_REPLY_PREFIX, LayerOwnershipMap, PeerId, PeerInfo,
    RoomCode, ServerMsg, alloc_peer_layer_id, decode_server_msg, encode_client_msg,
};
use layer_psd::LayerId;
use tungstenite::Message;

/// Connection lifecycle state exposed to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollabStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
}

/// Live cursor state for a remote collaborator on the canvas.
#[derive(Debug, Clone)]
pub struct RemoteCursor {
    pub peer_id: PeerId,
    pub name: String,
    pub color_rgb: [u8; 3],
    pub canvas_pos: [f32; 2],
    pub frame: u32,
    pub tool: u8,
    pub active_layer: u64,
    pub last_seen: Instant,
}

/// Read-only snapshot rendered by the Collab UI panel and Layers panel.
#[derive(Debug, Clone, Default)]
pub struct CollabUiSnapshot {
    pub status: CollabStatus,
    pub room_code: Option<String>,
    pub self_peer_id: Option<PeerId>,
    pub role: Option<CollabRole>,
    pub locked: bool,
    pub peers: Vec<PeerInfo>,
    pub ownership: LayerOwnershipMap,
    pub status_line: String,
}

/// High-level events drained by `EditorState::tick_and_flush_before_ui`.
#[derive(Debug)]
pub enum CollabEvent {
    Server(ServerMsg),
    StatusChanged {
        status: CollabStatus,
        message: String,
    },
    Disconnected {
        reason: String,
    },
}

enum WorkerCmd {
    Send(ClientMsg),
    Stop,
}

/// Manages a background WebSocket worker thread and local room session metadata.
pub struct CollabClient {
    cmd_tx: Option<mpsc::Sender<WorkerCmd>>,
    event_rx: Option<mpsc::Receiver<CollabEvent>>,
    pub status: CollabStatus,
    pub room_code: Option<RoomCode>,
    pub self_peer_id: Option<PeerId>,
    pub role: Option<CollabRole>,
    pub mode: Option<CollabMode>,
    pub locked: bool,
    pub peers: Vec<PeerInfo>,
    pub ownership: LayerOwnershipMap,
    pub remote_cursors: HashMap<PeerId, RemoteCursor>,
    pub status_line: String,
    local_layer_seq: u32,
    last_presence_sent: Instant,
}

impl Default for CollabClient {
    fn default() -> Self {
        Self::new()
    }
}

impl CollabClient {
    #[must_use]
    pub fn new() -> Self {
        Self {
            cmd_tx: None,
            event_rx: None,
            status: CollabStatus::Disconnected,
            room_code: None,
            self_peer_id: None,
            role: None,
            mode: None,
            locked: false,
            peers: Vec::new(),
            ownership: LayerOwnershipMap::new(),
            remote_cursors: HashMap::new(),
            status_line: "Offline".to_string(),
            local_layer_seq: 1,
            last_presence_sent: Instant::now(),
        }
    }

    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.status == CollabStatus::Connected && self.room_code.is_some()
    }

    #[must_use]
    pub fn is_host(&self) -> bool {
        self.is_connected() && self.role == Some(CollabRole::Host)
    }

    #[must_use]
    pub fn can_edit_layer(&self, layer_id: LayerId) -> bool {
        if !self.is_connected() {
            return true;
        }
        let Some(pid) = self.self_peer_id else {
            return true;
        };
        let Some(role) = self.role else {
            return true;
        };
        self.ownership.can_edit(pid, role, layer_id.0)
    }

    /// Allocates a collision-free `LayerId` scoped to this peer inside a collab room.
    pub fn alloc_layer_id(&mut self) -> Option<LayerId> {
        if !self.is_connected() {
            return None;
        }
        let pid = self.self_peer_id?;
        self.local_layer_seq = self.local_layer_seq.saturating_add(1).max(2);
        let id = alloc_peer_layer_id(pid, self.local_layer_seq);
        self.ownership.assign(id.0, pid);
        Some(id)
    }

    #[must_use]
    pub fn ui_snapshot(&self) -> CollabUiSnapshot {
        CollabUiSnapshot {
            status: self.status,
            room_code: self.room_code.map(RoomCode::to_hex_string),
            self_peer_id: self.self_peer_id,
            role: self.role,
            locked: self.locked,
            peers: self.peers.clone(),
            ownership: self.ownership.clone(),
            status_line: self.status_line.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn host_room(
        &mut self,
        server_url: &str,
        lan_fallback: bool,
        display_name: String,
        mode: CollabMode,
        active_frame: u32,
        existing_layer_ids: Vec<u64>,
        snapshot_bytes: Vec<u8>,
    ) {
        self.disconnect();
        let init_msg = ClientMsg::CreateRoom {
            display_name,
            mode,
            active_frame,
            existing_layer_ids,
            snapshot_bytes,
        };
        self.mode = Some(mode);
        self.role = Some(CollabRole::Host);
        self.start_worker(server_url.trim().to_string(), lan_fallback, init_msg);
    }

    pub fn join_room(
        &mut self,
        server_url: &str,
        lan_fallback: bool,
        code: RoomCode,
        display_name: String,
    ) {
        self.disconnect();
        let init_msg = ClientMsg::JoinRoom { code, display_name };
        self.role = Some(CollabRole::Guest);
        self.start_worker(server_url.trim().to_string(), lan_fallback, init_msg);
    }

    pub fn send_op(&self, op: CollabOp) {
        if self.is_connected() {
            self.send_raw(ClientMsg::SubmitOp { op });
        }
    }

    pub fn send_host_command(&self, cmd: HostCommand) {
        if self.is_host() {
            self.send_raw(ClientMsg::HostAction(cmd));
        }
    }

    pub fn send_snapshot_update(&self, active_frame: u32, snapshot_bytes: Vec<u8>) {
        if self.is_host() {
            self.send_raw(ClientMsg::HostAction(HostCommand::UpdateSnapshot {
                active_frame,
                snapshot_bytes,
            }));
        }
    }

    /// Sends a throttled (~20 Hz) collaborator cursor presence update.
    pub fn send_presence(&mut self, canvas_pos: [f32; 2], frame: u32, tool: u8, active_layer: u64) {
        if !self.is_connected() {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_presence_sent) < Duration::from_millis(50) {
            return;
        }
        self.last_presence_sent = now;
        self.send_raw(ClientMsg::Presence {
            canvas_pos,
            frame,
            tool,
            active_layer,
        });
    }

    fn send_raw(&self, msg: ClientMsg) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::Send(msg));
        }
    }

    pub fn disconnect(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Send(ClientMsg::LeaveRoom));
            let _ = tx.send(WorkerCmd::Stop);
        }
        self.event_rx = None;
        self.status = CollabStatus::Disconnected;
        self.room_code = None;
        self.self_peer_id = None;
        self.role = None;
        self.mode = None;
        self.locked = false;
        self.peers.clear();
        self.ownership = LayerOwnershipMap::new();
        self.remote_cursors.clear();
        self.status_line = "Offline".to_string();
        self.local_layer_seq = 1;
    }

    pub fn poll_events(&mut self) -> Vec<CollabEvent> {
        let mut out = Vec::new();
        if let Some(rx) = &self.event_rx {
            while let Ok(ev) = rx.try_recv() {
                out.push(ev);
            }
        }
        // Expire stale remote cursors (>5s without presence updates).
        let now = Instant::now();
        self.remote_cursors
            .retain(|_, c| now.duration_since(c.last_seen) <= Duration::from_secs(5));
        out
    }

    pub fn handle_server_bookkeeping(&mut self, msg: &ServerMsg) -> Option<String> {
        match msg {
            ServerMsg::RoomCreated {
                code,
                peer_id,
                color_rgb: _,
            } => {
                self.status = CollabStatus::Connected;
                self.room_code = Some(*code);
                self.self_peer_id = Some(*peer_id);
                self.role = Some(CollabRole::Host);
                self.status_line = format!("Hosting room {code}");
                Some(format!("Collab room created: {code}"))
            }
            ServerMsg::RoomJoined {
                code,
                peer_id,
                role,
                peers,
                ownership,
                mode,
                ..
            } => {
                self.status = CollabStatus::Connected;
                self.room_code = Some(*code);
                self.self_peer_id = Some(*peer_id);
                self.role = Some(*role);
                self.mode = Some(*mode);
                self.peers = peers.clone();
                self.ownership = ownership.clone();
                self.status_line = format!("Joined room {code}");
                Some(format!("Joined collab room {code}"))
            }
            ServerMsg::PeerJoined {
                peer,
                assigned_layer_id,
            } => {
                if !self.peers.iter().any(|p| p.id == peer.id) {
                    self.peers.push(peer.clone());
                }
                if let Some(lid) = assigned_layer_id {
                    self.ownership.assign(*lid, peer.id);
                }
                Some(format!("{} joined the room", peer.name))
            }
            ServerMsg::PeerLeft { peer_id } => {
                let name = self
                    .peers
                    .iter()
                    .find(|p| p.id == *peer_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "Peer".to_string());
                self.peers.retain(|p| p.id != *peer_id);
                self.remote_cursors.remove(peer_id);
                Some(format!("{name} left the room"))
            }
            ServerMsg::OwnershipUpdated {
                layer_id,
                new_owner,
            } => {
                self.ownership.assign(*layer_id, *new_owner);
                None
            }
            ServerMsg::RoomLockChanged { locked } => {
                self.locked = *locked;
                Some(if *locked {
                    "Room locked by host".to_string()
                } else {
                    "Room unlocked by host".to_string()
                })
            }
            ServerMsg::PresenceBroadcast {
                peer_id,
                canvas_pos,
                frame,
                tool,
                active_layer,
            } => {
                let (name, color_rgb) = self
                    .peers
                    .iter()
                    .find(|p| p.id == *peer_id)
                    .map(|p| (p.name.clone(), p.color_rgb))
                    .unwrap_or_else(|| {
                        (
                            format!("Peer {}", peer_id.0),
                            collab_proto::peer_color_rgb(*peer_id),
                        )
                    });
                self.remote_cursors.insert(
                    *peer_id,
                    RemoteCursor {
                        peer_id: *peer_id,
                        name,
                        color_rgb,
                        canvas_pos: *canvas_pos,
                        frame: *frame,
                        tool: *tool,
                        active_layer: *active_layer,
                        last_seen: Instant::now(),
                    },
                );
                None
            }
            ServerMsg::Kicked { reason } => {
                self.disconnect();
                Some(format!("Disconnected: {reason}"))
            }
            ServerMsg::Error { code, message } => {
                if *code == CollabErrorCode::HostDisconnected
                    || *code == CollabErrorCode::RoomNotFound
                    || *code == CollabErrorCode::RoomLocked
                    || *code == CollabErrorCode::RoomFull
                    || *code == CollabErrorCode::RateLimited
                    || *code == CollabErrorCode::ServerFull
                {
                    self.disconnect();
                }
                Some(format!("Collab: {message}"))
            }
            ServerMsg::OpBroadcast { .. } | ServerMsg::RequestSnapshot | ServerMsg::Pong(_) => None,
        }
    }

    fn start_worker(&mut self, server_url: String, lan_fallback: bool, init_msg: ClientMsg) {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        self.cmd_tx = Some(cmd_tx);
        self.event_rx = Some(ev_rx);
        self.status = CollabStatus::Connecting;
        self.status_line = "Connecting...".to_string();

        thread::spawn(move || {
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
            let target_url = if !server_url.is_empty() {
                Some(normalize_ws_url(&server_url))
            } else if lan_fallback {
                discover_lan_server(DEFAULT_LAN_BEACON_PORT)
            } else {
                None
            };

            let mut ws_res = target_url.as_deref().map(|url| {
                log::info!("Collab connecting to {url}");
                let res = tungstenite::connect(url);
                if let Err(ref e) = res {
                    log::warn!("Collab connect failed ({url}): {e}");
                }
                res
            });
            if (ws_res.is_none() || matches!(ws_res, Some(Err(_))))
                && lan_fallback
                && !server_url.is_empty()
                && let Some(lan_url) = discover_lan_server(DEFAULT_LAN_BEACON_PORT)
            {
                let _ = ev_tx.send(CollabEvent::StatusChanged {
                    status: CollabStatus::Connecting,
                    message: format!("Trying LAN server {lan_url}..."),
                });
                log::info!("Collab fallback connecting to {lan_url}");
                let lan_res = tungstenite::connect(&lan_url);
                if let Err(ref e) = lan_res {
                    log::warn!("Collab LAN fallback failed ({lan_url}): {e}");
                }
                if lan_res.is_ok() || ws_res.is_none() {
                    ws_res = Some(lan_res);
                }
            }

            let Some(Ok((mut ws, _))) = ws_res else {
                let err_msg = match ws_res {
                    Some(Err(e)) => format!("Connection failed: {e}"),
                    None => "No collab server configured or found on LAN".to_string(),
                    _ => "Connection failed".to_string(),
                };
                let _ = ev_tx.send(CollabEvent::Disconnected { reason: err_msg });
                return;
            };

            if let tungstenite::stream::MaybeTlsStream::Plain(tcp) = ws.get_mut() {
                let _ = tcp.set_read_timeout(Some(Duration::from_millis(20)));
            } else if let tungstenite::stream::MaybeTlsStream::Rustls(tls) = ws.get_mut() {
                let _ = tls.sock.set_read_timeout(Some(Duration::from_millis(20)));
            }

            match encode_client_msg(&init_msg) {
                Ok(bytes) => {
                    let _ = ws.send(Message::Binary(bytes.into()));
                }
                Err(err) => {
                    log::warn!("Collab initial message encode failed: {err}");
                }
            }

            let mut running = true;
            while running {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        WorkerCmd::Send(msg) => match encode_client_msg(&msg) {
                            Ok(bytes) => {
                                if ws.send(Message::Binary(bytes.into())).is_err() {
                                    running = false;
                                    break;
                                }
                            }
                            Err(err) => {
                                log::warn!(
                                    "Collab outbound message dropped (encode failed): {err}"
                                );
                            }
                        },
                        WorkerCmd::Stop => {
                            let _ = ws.close(None);
                            running = false;
                            break;
                        }
                    }
                }
                if !running {
                    break;
                }

                match ws.read() {
                    Ok(Message::Binary(data)) => match decode_server_msg(&data) {
                        Ok(srv) => {
                            if ev_tx.send(CollabEvent::Server(srv)).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            log::warn!("Collab inbound message dropped (decode failed): {err}");
                        }
                    },
                    Ok(Message::Close(_)) => {
                        let _ = ev_tx.send(CollabEvent::Disconnected {
                            reason: "Server closed connection".to_string(),
                        });
                        break;
                    }
                    Err(tungstenite::Error::Io(e))
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(e) => {
                        log::warn!("Collab connection lost: {e}");
                        let _ = ev_tx.send(CollabEvent::Disconnected {
                            reason: format!("Connection lost: {e}"),
                        });
                        break;
                    }
                    _ => {}
                }
            }
        });
    }
}

fn normalize_ws_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("wss://")
        .or_else(|| lower.strip_prefix("wss//"))
    {
        let start = trimmed.len() - rest.len();
        format!("wss://{}", &trimmed[start..])
    } else if let Some(rest) = lower
        .strip_prefix("ws://")
        .or_else(|| lower.strip_prefix("ws//"))
    {
        let start = trimmed.len() - rest.len();
        format!("ws://{}", &trimmed[start..])
    } else if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("https//"))
    {
        let start = trimmed.len() - rest.len();
        format!("wss://{}", &trimmed[start..])
    } else if let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("http//"))
    {
        let start = trimmed.len() - rest.len();
        format!("ws://{}", &trimmed[start..])
    } else if is_local_or_lan_host(trimmed) {
        format!("ws://{trimmed}")
    } else {
        format!("wss://{trimmed}")
    }
}

fn is_local_or_lan_host(host_port: &str) -> bool {
    let host = host_port
        .split('/')
        .next()
        .unwrap_or(host_port)
        .split(':')
        .next()
        .unwrap_or(host_port)
        .to_ascii_lowercase();
    if host == "localhost"
        || host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
    {
        return true;
    }
    if let Some(rest) = host.strip_prefix("172.")
        && let Some(second_octet) = rest.split('.').next().and_then(|s| s.parse::<u8>().ok())
    {
        return (16..=31).contains(&second_octet);
    }
    false
}

fn discover_lan_server(beacon_port: u16) -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = sock.send_to(LAN_BEACON_QUERY, ("255.255.255.255", beacon_port));
    let mut buf = [0u8; 64];
    let (len, src) = sock.recv_from(&mut buf).ok()?;
    let reply = buf.get(..len)?;
    let port_bytes = reply.strip_prefix(LAN_BEACON_REPLY_PREFIX)?;
    let port_str = std::str::from_utf8(port_bytes).ok()?.trim();
    let port = port_str.parse::<u16>().ok()?;
    Some(format!("ws://{}:{port}", src.ip()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_ws_url_uses_ws_for_local_and_wss_for_public_hosts() {
        assert_eq!(normalize_ws_url("localhost:8443"), "ws://localhost:8443");
        assert_eq!(normalize_ws_url("127.0.0.1:8443"), "ws://127.0.0.1:8443");
        assert_eq!(
            normalize_ws_url("192.168.1.25:8443"),
            "ws://192.168.1.25:8443"
        );
        assert_eq!(normalize_ws_url("10.0.0.5:8443"), "ws://10.0.0.5:8443");
        assert_eq!(normalize_ws_url("172.16.0.9:8443"), "ws://172.16.0.9:8443");
        assert_eq!(
            normalize_ws_url("collab.example.com"),
            "wss://collab.example.com"
        );
        assert_eq!(
            normalize_ws_url("https://demo.trycloudflare.com/"),
            "wss://demo.trycloudflare.com"
        );
        assert_eq!(
            normalize_ws_url("http://192.168.1.2:8443"),
            "ws://192.168.1.2:8443"
        );
        assert_eq!(
            normalize_ws_url("wss//demo.trycloudflare.com"),
            "wss://demo.trycloudflare.com"
        );
        assert_eq!(
            normalize_ws_url("ws//192.168.1.5:8443"),
            "ws://192.168.1.5:8443"
        );
        assert_eq!(
            normalize_ws_url("WSS://demo.trycloudflare.com/"),
            "wss://demo.trycloudflare.com"
        );
    }
}
