//! In-memory room registry enforcing 6-hex codes, per-user layer ownership, and abuse caps.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use collab_proto::{
    ClientMsg, CollabErrorCode, CollabLayerCmd, CollabMode, CollabOp, CollabRole, CollabTimelineOp,
    HostCommand, LayerOwnershipMap, PeerId, PeerInfo, RoomCode, ServerMsg, alloc_peer_layer_id,
    peer_color_rgb,
};
use tokio::sync::mpsc;

use crate::rate_limit::JoinRateLimiter;
use crate::stats::{RoomSummary, ServerStats, ServerStatsSnapshot};

pub type PeerTx = mpsc::UnboundedSender<ServerMsg>;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub max_rooms: usize,
    pub max_peers_per_room: usize,
    pub idle_ttl: Duration,
    pub snapshot_refresh_ops: u64,
    pub rate_limit_window_secs: u64,
    pub rate_limit_max_failures: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            max_rooms: 32,
            max_peers_per_room: 8,
            idle_ttl: Duration::from_secs(1800),
            snapshot_refresh_ops: 40,
            rate_limit_window_secs: 60,
            rate_limit_max_failures: 10,
        }
    }
}

struct ConnectedPeer {
    info: PeerInfo,
    tx: PeerTx,
}

struct Room {
    code: RoomCode,
    mode: CollabMode,
    locked: bool,
    seq: u64,
    ops_since_snapshot: u64,
    ops_since_snapshot_log: Vec<(u64, PeerId, CollabOp)>,
    active_frame: u32,
    next_peer_id: u32,
    last_activity: Instant,
    snapshot_bytes: Vec<u8>,
    ownership: LayerOwnershipMap,
    peers: HashMap<PeerId, ConnectedPeer>,
}

impl Room {
    fn host_id(&self) -> PeerId {
        PeerId(1)
    }

    fn peer_list(&self) -> Vec<PeerInfo> {
        let mut out: Vec<PeerInfo> = self.peers.values().map(|p| p.info.clone()).collect();
        out.sort_by_key(|p| p.id);
        out
    }

    fn broadcast(&self, msg: &ServerMsg, exclude: Option<PeerId>) {
        for (&pid, peer) in &self.peers {
            if exclude == Some(pid) {
                continue;
            }
            let _ = peer.tx.send(msg.clone());
        }
    }

    fn send_to(&self, pid: PeerId, msg: ServerMsg) {
        if let Some(peer) = self.peers.get(&pid) {
            let _ = peer.tx.send(msg);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SessionMembership {
    pub code: RoomCode,
    pub peer_id: PeerId,
    pub role: CollabRole,
}

pub struct RoomRegistry {
    config: ServerConfig,
    rooms: HashMap<RoomCode, Room>,
    limiter: JoinRateLimiter,
    stats: ServerStats,
}

impl RoomRegistry {
    pub fn new(config: ServerConfig) -> Self {
        let limiter = JoinRateLimiter::new(
            Duration::from_secs(config.rate_limit_window_secs.max(5)),
            config.rate_limit_max_failures.max(1),
        );
        Self {
            config,
            rooms: HashMap::new(),
            limiter,
            stats: ServerStats::new(Instant::now()),
        }
    }

    pub fn config(&self) -> ServerConfig {
        self.config.clone()
    }

    pub fn update_config(&mut self, mut next: ServerConfig) -> ServerConfig {
        next.max_rooms = next.max_rooms.max(1);
        next.max_peers_per_room = next.max_peers_per_room.clamp(2, collab_proto::MAX_PEERS);
        next.idle_ttl = Duration::from_secs(next.idle_ttl.as_secs().max(30));
        next.snapshot_refresh_ops = next.snapshot_refresh_ops.max(1);
        next.rate_limit_window_secs = next.rate_limit_window_secs.max(5);
        next.rate_limit_max_failures = next.rate_limit_max_failures.max(1);
        self.limiter.update_limits(
            Duration::from_secs(next.rate_limit_window_secs),
            next.rate_limit_max_failures,
        );
        self.config = next.clone();
        log::info!(
            "Updated config: max_rooms={} max_peers={} idle={}s snap_ops={} rate_limit={}/{}s",
            next.max_rooms,
            next.max_peers_per_room,
            next.idle_ttl.as_secs(),
            next.snapshot_refresh_ops,
            next.rate_limit_max_failures,
            next.rate_limit_window_secs
        );
        next
    }

    pub fn clear_rate_limits(&mut self) {
        self.limiter.clear();
        log::info!("Cleared all join rate-limit entries");
    }

    pub fn force_prune(&mut self, now: Instant) -> usize {
        let before = self.rooms.len();
        self.prune_idle(now);
        before.saturating_sub(self.rooms.len())
    }

    pub fn on_connection_open(&mut self) {
        self.stats.active_connections = self.stats.active_connections.saturating_add(1);
        self.stats.total_connections = self.stats.total_connections.saturating_add(1);
    }

    pub fn on_connection_close(&mut self) {
        self.stats.active_connections = self.stats.active_connections.saturating_sub(1);
    }

    pub fn record_bytes_in(&mut self, bytes: u64) {
        self.stats.bytes_in = self.stats.bytes_in.saturating_add(bytes);
    }

    pub fn record_bytes_out(&mut self, bytes: u64) {
        self.stats.bytes_out = self.stats.bytes_out.saturating_add(bytes);
    }

    pub fn snapshot_summaries(&mut self, now: Instant) -> (ServerStatsSnapshot, Vec<RoomSummary>) {
        let stats = self.stats.snapshot(now);
        let mut rooms: Vec<RoomSummary> = self
            .rooms
            .values()
            .map(|r| RoomSummary {
                code: r.code,
                mode: r.mode,
                locked: r.locked,
                seq: r.seq,
                peer_count: r.peers.len(),
                peers: r.peer_list(),
                idle_secs: now.saturating_duration_since(r.last_activity).as_secs(),
                snapshot_bytes: r.snapshot_bytes.len(),
            })
            .collect();
        rooms.sort_by_key(|r| r.code.0);
        (stats, rooms)
    }

    pub fn admin_kick(&mut self, code: RoomCode, peer_id: PeerId) -> Result<String, String> {
        let Some(room) = self.rooms.get_mut(&code) else {
            return Err(format!("Room {code} not found"));
        };
        if peer_id == room.host_id() {
            return Err(format!(
                "Cannot kick host ({peer_id:?}); use `close {code}` to close the room"
            ));
        }
        let Some(removed) = room.peers.remove(&peer_id) else {
            return Err(format!("Peer {} not found in room {code}", peer_id.0));
        };
        let name = removed.info.name.clone();
        let _ = removed.tx.send(ServerMsg::Kicked {
            reason: "Removed by server admin".to_string(),
        });
        room.broadcast(&ServerMsg::PeerLeft { peer_id }, None);
        let msg = format!("Kicked peer {} ({name}) from room {code}", peer_id.0);
        log::info!("{msg}");
        Ok(msg)
    }

    pub fn admin_set_locked(&mut self, code: RoomCode, locked: bool) -> Result<String, String> {
        let Some(room) = self.rooms.get_mut(&code) else {
            return Err(format!("Room {code} not found"));
        };
        room.locked = locked;
        room.broadcast(&ServerMsg::RoomLockChanged { locked }, None);
        let state = if locked { "locked" } else { "unlocked" };
        let msg = format!("Room {code} {state}");
        log::info!("{msg}");
        Ok(msg)
    }

    pub fn admin_close_room(&mut self, code: RoomCode) -> Result<String, String> {
        let Some(room) = self.rooms.remove(&code) else {
            return Err(format!("Room {code} not found"));
        };
        room.broadcast(
            &ServerMsg::Error {
                code: CollabErrorCode::HostDisconnected,
                message: "Room closed by server admin".to_string(),
            },
            None,
        );
        let msg = format!(
            "Closed room {code} ({} peers disconnected)",
            room.peers.len()
        );
        log::info!("{msg}");
        Ok(msg)
    }

    pub fn prune_idle(&mut self, now: Instant) {
        let ttl = self.config.idle_ttl;
        self.rooms.retain(|code, room| {
            let alive = !room.peers.is_empty() && now.duration_since(room.last_activity) <= ttl;
            if !alive {
                log::info!("Closing idle/empty room {code}");
            }
            alive
        });
    }

    fn alloc_room_code(&self) -> Option<RoomCode> {
        for _ in 0..64 {
            let mut buf = [0u8; 3];
            if getrandom::fill(&mut buf).is_err() {
                return None;
            }
            let code = RoomCode(buf);
            if !self.rooms.contains_key(&code) {
                return Some(code);
            }
        }
        None
    }

    pub fn handle_message(
        &mut self,
        msg: ClientMsg,
        membership: &mut Option<SessionMembership>,
        tx: &PeerTx,
        peer_ip: IpAddr,
        now: Instant,
    ) {
        match msg {
            ClientMsg::Ping(nonce) => {
                let _ = tx.send(ServerMsg::Pong(nonce));
            }
            ClientMsg::CreateRoom {
                display_name,
                mode,
                active_frame,
                existing_layer_ids,
                snapshot_bytes,
            } => {
                if membership.is_some() {
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::BadRequest,
                        message: "Already inside a room".to_string(),
                    });
                    return;
                }
                self.prune_idle(now);
                if self.rooms.len() >= self.config.max_rooms {
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::ServerFull,
                        message: "Server room limit reached".to_string(),
                    });
                    return;
                }
                let Some(code) = self.alloc_room_code() else {
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::ServerFull,
                        message: "Could not allocate room code".to_string(),
                    });
                    return;
                };
                let host_id = PeerId(1);
                let color_rgb = peer_color_rgb(host_id);
                let clean_name = sanitize_name(&display_name, "Host");
                let mut ownership = LayerOwnershipMap::new();
                for lid in existing_layer_ids {
                    ownership.assign(lid, host_id);
                }
                let mut peers = HashMap::new();
                peers.insert(
                    host_id,
                    ConnectedPeer {
                        info: PeerInfo {
                            id: host_id,
                            name: clean_name,
                            role: CollabRole::Host,
                            color_rgb,
                        },
                        tx: tx.clone(),
                    },
                );
                self.rooms.insert(
                    code,
                    Room {
                        code,
                        mode,
                        locked: false,
                        seq: 0,
                        ops_since_snapshot: 0,
                        ops_since_snapshot_log: Vec::new(),
                        active_frame,
                        next_peer_id: 2,
                        last_activity: now,
                        snapshot_bytes,
                        ownership,
                        peers,
                    },
                );
                self.stats.rooms_created = self.stats.rooms_created.saturating_add(1);
                *membership = Some(SessionMembership {
                    code,
                    peer_id: host_id,
                    role: CollabRole::Host,
                });
                log::info!("Room {code} created by host ({peer_ip})");
                let _ = tx.send(ServerMsg::RoomCreated {
                    code,
                    peer_id: host_id,
                    color_rgb,
                });
            }
            ClientMsg::JoinRoom { code, display_name } => {
                if membership.is_some() {
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::BadRequest,
                        message: "Already inside a room".to_string(),
                    });
                    return;
                }
                if self.limiter.is_limited(peer_ip, now) {
                    self.stats.rate_limited_joins = self.stats.rate_limited_joins.saturating_add(1);
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::RateLimited,
                        message: "Too many failed join attempts; try again in a minute".to_string(),
                    });
                    return;
                }
                self.prune_idle(now);
                let Some(room) = self.rooms.get_mut(&code) else {
                    self.limiter.record_failure(peer_ip, now);
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::RoomNotFound,
                        message: format!("Room {code} not found"),
                    });
                    return;
                };
                if room.locked {
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::RoomLocked,
                        message: "Room is locked by the host".to_string(),
                    });
                    return;
                }
                if room.peers.len() >= self.config.max_peers_per_room {
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::RoomFull,
                        message: "Room is full".to_string(),
                    });
                    return;
                }
                let pid = PeerId(room.next_peer_id);
                room.next_peer_id = room.next_peer_id.saturating_add(1);
                let color_rgb = peer_color_rgb(pid);
                let clean_name = sanitize_name(&display_name, &format!("Guest {}", pid.0));
                let info = PeerInfo {
                    id: pid,
                    name: clean_name.clone(),
                    role: CollabRole::Guest,
                    color_rgb,
                };

                // Assign a dedicated starting layer to every joining guest so they can paint immediately.
                let assigned_layer = alloc_peer_layer_id(pid, 1).0;
                room.ownership.assign(assigned_layer, pid);
                room.last_activity = now;
                room.peers.insert(
                    pid,
                    ConnectedPeer {
                        info: info.clone(),
                        tx: tx.clone(),
                    },
                );
                let active_frame = room.active_frame;
                let mode = room.mode;
                // Snapshot prior ops BEFORE recording this guest's own AddRaster so the joining
                // guest doesn't receive a redundant self-AddRaster after RoomJoined.
                let pending_ops = room.ops_since_snapshot_log.clone();
                let seq = room.seq;
                // Record the guest's layer creation in the replay log so later-joining guests
                // create this layer before replaying any TileDelta ops painted on it.
                room.seq = room.seq.saturating_add(1);
                let add_layer_op = CollabOp::Layer {
                    frame: active_frame,
                    cmd: CollabLayerCmd::AddRaster {
                        id: assigned_layer,
                        name: format!("{clean_name}'s Layer"),
                    },
                };
                if room.ops_since_snapshot_log.len() >= 1024 {
                    room.ops_since_snapshot_log.remove(0);
                }
                room.ops_since_snapshot_log
                    .push((room.seq, pid, add_layer_op));
                let peers_snapshot = room.peer_list();
                let ownership_snapshot = room.ownership.clone();
                let snapshot_bytes = room.snapshot_bytes.clone();

                room.broadcast(
                    &ServerMsg::PeerJoined {
                        peer: info,
                        assigned_layer_id: Some(assigned_layer),
                    },
                    Some(pid),
                );
                room.send_to(room.host_id(), ServerMsg::RequestSnapshot);

                let _ = tx.send(ServerMsg::RoomJoined {
                    code: room.code,
                    peer_id: pid,
                    role: CollabRole::Guest,
                    peers: peers_snapshot,
                    ownership: ownership_snapshot,
                    mode,
                    active_frame,
                    seq,
                    assigned_layer_id: Some(assigned_layer),
                    snapshot_bytes,
                });
                for (op_seq, sender, op) in pending_ops {
                    let _ = tx.send(ServerMsg::OpBroadcast {
                        seq: op_seq,
                        sender,
                        op,
                    });
                }
                *membership = Some(SessionMembership {
                    code: room.code,
                    peer_id: pid,
                    role: CollabRole::Guest,
                });
                log::info!("Peer {pid:?} ({clean_name}) joined room {code}");
            }
            ClientMsg::SubmitOp { op } => {
                let Some(mem) = *membership else {
                    return;
                };
                let Some(room) = self.rooms.get_mut(&mem.code) else {
                    *membership = None;
                    return;
                };
                if !authorize_and_record_op(room, mem.peer_id, mem.role, &op) {
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::PermissionDenied,
                        message: "You do not have permission to edit that layer".to_string(),
                    });
                    return;
                }
                room.seq = room.seq.saturating_add(1);
                room.ops_since_snapshot = room.ops_since_snapshot.saturating_add(1);
                room.last_activity = now;
                self.stats.record_op(now);
                if room.ops_since_snapshot_log.len() >= 1024 {
                    room.ops_since_snapshot_log.remove(0);
                }
                room.ops_since_snapshot_log
                    .push((room.seq, mem.peer_id, op.clone()));
                let broadcast = ServerMsg::OpBroadcast {
                    seq: room.seq,
                    sender: mem.peer_id,
                    op,
                };
                room.broadcast(&broadcast, Some(mem.peer_id));
                if room.ops_since_snapshot >= self.config.snapshot_refresh_ops {
                    room.ops_since_snapshot = 0;
                    room.send_to(room.host_id(), ServerMsg::RequestSnapshot);
                }
            }
            ClientMsg::Presence {
                canvas_pos,
                frame,
                tool,
                active_layer,
            } => {
                let Some(mem) = *membership else {
                    return;
                };
                let Some(room) = self.rooms.get_mut(&mem.code) else {
                    *membership = None;
                    return;
                };
                room.last_activity = now;
                let msg = ServerMsg::PresenceBroadcast {
                    peer_id: mem.peer_id,
                    canvas_pos,
                    frame,
                    tool,
                    active_layer,
                };
                room.broadcast(&msg, Some(mem.peer_id));
            }
            ClientMsg::HostAction(cmd) => {
                let Some(mem) = *membership else {
                    return;
                };
                if mem.role != CollabRole::Host {
                    let _ = tx.send(ServerMsg::Error {
                        code: CollabErrorCode::PermissionDenied,
                        message: "Host permission required".to_string(),
                    });
                    return;
                }
                let Some(room) = self.rooms.get_mut(&mem.code) else {
                    *membership = None;
                    return;
                };
                room.last_activity = now;
                match cmd {
                    HostCommand::Kick(target) => {
                        if target != mem.peer_id
                            && let Some(removed) = room.peers.remove(&target)
                        {
                            let _ = removed.tx.send(ServerMsg::Kicked {
                                reason: "Removed by host".to_string(),
                            });
                            room.broadcast(&ServerMsg::PeerLeft { peer_id: target }, None);
                        }
                    }
                    HostCommand::ReassignLayer {
                        layer_id,
                        new_owner,
                    } => {
                        room.ownership.assign(layer_id, new_owner);
                        room.broadcast(
                            &ServerMsg::OwnershipUpdated {
                                layer_id,
                                new_owner,
                            },
                            None,
                        );
                    }
                    HostCommand::SetLocked(locked) => {
                        room.locked = locked;
                        room.broadcast(&ServerMsg::RoomLockChanged { locked }, None);
                    }
                    HostCommand::UpdateSnapshot {
                        active_frame,
                        snapshot_bytes,
                    } => {
                        room.active_frame = active_frame;
                        room.snapshot_bytes = snapshot_bytes;
                        room.ops_since_snapshot = 0;
                        room.ops_since_snapshot_log.clear();
                    }
                }
            }
            ClientMsg::LeaveRoom => {
                self.handle_disconnect(membership);
            }
        }
    }

    pub fn handle_disconnect(&mut self, membership: &mut Option<SessionMembership>) {
        let Some(mem) = membership.take() else {
            return;
        };
        if mem.role == CollabRole::Host {
            if let Some(room) = self.rooms.remove(&mem.code) {
                log::info!("Host left room {}; closing room", mem.code);
                room.broadcast(
                    &ServerMsg::Error {
                        code: CollabErrorCode::HostDisconnected,
                        message: "Host closed the room".to_string(),
                    },
                    Some(mem.peer_id),
                );
            }
            return;
        }
        if let Some(room) = self.rooms.get_mut(&mem.code) {
            room.peers.remove(&mem.peer_id);
            room.broadcast(
                &ServerMsg::PeerLeft {
                    peer_id: mem.peer_id,
                },
                None,
            );
            if room.peers.is_empty() {
                self.rooms.remove(&mem.code);
            }
        }
    }
}

fn authorize_and_record_op(
    room: &mut Room,
    sender: PeerId,
    role: CollabRole,
    op: &CollabOp,
) -> bool {
    match op {
        CollabOp::TileDelta { layer_id, .. } => room.ownership.can_edit(sender, role, *layer_id),
        CollabOp::Layer { cmd, .. } => match cmd {
            CollabLayerCmd::AddRaster { id, .. } | CollabLayerCmd::AddAdjustment { id, .. } => {
                room.ownership.assign(*id, sender);
                true
            }
            CollabLayerCmd::AddGroup { id, child_id, .. } => {
                room.ownership.assign(*id, sender);
                room.ownership.assign(*child_id, sender);
                true
            }
            CollabLayerCmd::Delete { id } => {
                if !room.ownership.can_edit(sender, role, *id) {
                    return false;
                }
                room.ownership.remove(*id);
                true
            }
            CollabLayerCmd::Rename { id, .. }
            | CollabLayerCmd::ToggleVisible { id }
            | CollabLayerCmd::ToggleClipping { id }
            | CollabLayerCmd::ToggleAlphaLock { id }
            | CollabLayerCmd::SetBlendMode { id, .. }
            | CollabLayerCmd::SetOpacity { id, .. }
            | CollabLayerCmd::SetAdjustment { id, .. }
            | CollabLayerCmd::MoveUp { id }
            | CollabLayerCmd::MoveDown { id } => room.ownership.can_edit(sender, role, *id),
            CollabLayerCmd::MoveRelative { source, target, .. }
            | CollabLayerCmd::GroupOnto { source, target } => {
                room.ownership.can_edit(sender, role, *source)
                    && (role == CollabRole::Host || room.ownership.can_edit(sender, role, *target))
            }
            CollabLayerCmd::MergeDown { id, merged_id }
            | CollabLayerCmd::MergeGroup { id, merged_id } => {
                if !room.ownership.can_edit(sender, role, *id) {
                    return false;
                }
                room.ownership.assign(*merged_id, sender);
                true
            }
        },
        CollabOp::Timeline(top) => match top {
            CollabTimelineOp::DeleteFrame { .. } | CollabTimelineOp::SetFps { .. } => {
                role == CollabRole::Host
            }
            CollabTimelineOp::AddKeyframe { .. }
            | CollabTimelineOp::ExtendTimeline
            | CollabTimelineOp::AdjustHold { .. } => true,
        },
        CollabOp::Scene3d(_) => role == CollabRole::Host,
    }
}

fn sanitize_name(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    trimmed.chars().take(32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_lifecycle_enforces_ownership_and_rate_limits() {
        let mut reg = RoomRegistry::new(ServerConfig::default());
        let (host_tx, mut host_rx) = mpsc::unbounded_channel();
        let (guest_tx, mut guest_rx) = mpsc::unbounded_channel();
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let now = Instant::now();

        let mut host_mem = None;
        reg.handle_message(
            ClientMsg::CreateRoom {
                display_name: "Host".to_string(),
                mode: CollabMode::Canvas2D,
                active_frame: 0,
                existing_layer_ids: vec![1],
                snapshot_bytes: vec![1, 2, 3],
            },
            &mut host_mem,
            &host_tx,
            ip,
            now,
        );
        let ServerMsg::RoomCreated { code, peer_id, .. } = host_rx.try_recv().unwrap() else {
            panic!("expected RoomCreated");
        };
        assert_eq!(peer_id, PeerId(1));

        let mut guest_mem = None;
        reg.handle_message(
            ClientMsg::JoinRoom {
                code,
                display_name: "Tablet".to_string(),
            },
            &mut guest_mem,
            &guest_tx,
            ip,
            now,
        );
        let ServerMsg::RoomJoined {
            assigned_layer_id, ..
        } = guest_rx.try_recv().unwrap()
        else {
            panic!("expected RoomJoined");
        };
        let guest_layer = assigned_layer_id.unwrap();

        // Guest cannot paint on host's layer 1.
        reg.handle_message(
            ClientMsg::SubmitOp {
                op: CollabOp::TileDelta {
                    frame: 0,
                    layer_id: 1,
                    patches: Vec::new(),
                },
            },
            &mut guest_mem,
            &guest_tx,
            ip,
            now,
        );
        assert!(matches!(
            guest_rx.try_recv().unwrap(),
            ServerMsg::Error {
                code: CollabErrorCode::PermissionDenied,
                ..
            }
        ));

        // Drain PeerJoined + RequestSnapshot on host.
        while host_rx.try_recv().is_ok() {}

        // Guest CAN paint on their assigned layer.
        reg.handle_message(
            ClientMsg::SubmitOp {
                op: CollabOp::TileDelta {
                    frame: 0,
                    layer_id: guest_layer,
                    patches: Vec::new(),
                },
            },
            &mut guest_mem,
            &guest_tx,
            ip,
            now,
        );
        assert!(matches!(
            host_rx.try_recv().unwrap(),
            ServerMsg::OpBroadcast { seq: 2, .. }
        ));

        // Late-joining guest receives pending ops recorded since the last snapshot.
        let (late_tx, mut late_rx) = mpsc::unbounded_channel();
        let mut late_mem = None;
        reg.handle_message(
            ClientMsg::JoinRoom {
                code,
                display_name: "Latecomer".to_string(),
            },
            &mut late_mem,
            &late_tx,
            ip,
            now,
        );
        assert!(matches!(
            late_rx.try_recv().unwrap(),
            ServerMsg::RoomJoined { seq: 2, .. }
        ));
        assert!(matches!(
            late_rx.try_recv().unwrap(),
            ServerMsg::OpBroadcast { seq: 1, .. }
        ));
        assert!(matches!(
            late_rx.try_recv().unwrap(),
            ServerMsg::OpBroadcast { seq: 2, .. }
        ));
    }

    #[test]
    fn stats_snapshot_and_admin_actions_work() {
        let mut reg = RoomRegistry::new(ServerConfig::default());
        let (host_tx, mut host_rx) = mpsc::unbounded_channel();
        let (guest_tx, mut guest_rx) = mpsc::unbounded_channel();
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let now = Instant::now();

        reg.on_connection_open();
        reg.on_connection_open();
        reg.record_bytes_in(128);
        reg.record_bytes_out(256);

        let mut host_mem = None;
        reg.handle_message(
            ClientMsg::CreateRoom {
                display_name: "Host".to_string(),
                mode: CollabMode::Canvas2D,
                active_frame: 0,
                existing_layer_ids: vec![1],
                snapshot_bytes: vec![1, 2, 3, 4],
            },
            &mut host_mem,
            &host_tx,
            ip,
            now,
        );
        let ServerMsg::RoomCreated { code, .. } = host_rx.try_recv().unwrap() else {
            panic!("expected RoomCreated");
        };

        let mut guest_mem = None;
        reg.handle_message(
            ClientMsg::JoinRoom {
                code,
                display_name: "Guest".to_string(),
            },
            &mut guest_mem,
            &guest_tx,
            ip,
            now,
        );
        let ServerMsg::RoomJoined {
            peer_id: guest_id, ..
        } = guest_rx.try_recv().unwrap()
        else {
            panic!("expected RoomJoined");
        };

        let (stats, rooms) = reg.snapshot_summaries(now);
        assert_eq!(stats.active_connections, 2);
        assert_eq!(stats.total_connections, 2);
        assert_eq!(stats.rooms_created, 1);
        assert_eq!(stats.bytes_in, 128);
        assert_eq!(stats.bytes_out, 256);
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].code, code);
        assert_eq!(rooms[0].peer_count, 2);
        assert_eq!(rooms[0].snapshot_bytes, 4);

        // Lock & unlock.
        assert!(reg.admin_set_locked(code, true).is_ok());
        assert!(reg.snapshot_summaries(now).1[0].locked);
        assert!(reg.admin_set_locked(code, false).is_ok());
        assert!(!reg.snapshot_summaries(now).1[0].locked);
        while guest_rx.try_recv().is_ok() {}

        // Cannot kick host; can kick guest.
        assert!(reg.admin_kick(code, PeerId(1)).is_err());
        assert!(reg.admin_kick(code, guest_id).is_ok());
        assert!(matches!(
            guest_rx.try_recv().unwrap(),
            ServerMsg::Kicked { .. }
        ));
        assert_eq!(reg.snapshot_summaries(now).1[0].peer_count, 1);

        // Close room.
        assert!(reg.admin_close_room(code).is_ok());
        assert!(reg.snapshot_summaries(now).1.is_empty());
        assert!(reg.admin_close_room(code).is_err());

        reg.on_connection_close();
        assert_eq!(reg.snapshot_summaries(now).0.active_connections, 1);
    }

    #[test]
    fn update_config_clamps_values_and_clear_rate_limits_unblocks() {
        let mut reg = RoomRegistry::new(ServerConfig::default());
        let applied = reg.update_config(ServerConfig {
            max_rooms: 0,
            max_peers_per_room: 999,
            idle_ttl: Duration::from_secs(1),
            snapshot_refresh_ops: 0,
            rate_limit_window_secs: 1,
            rate_limit_max_failures: 0,
        });
        assert_eq!(applied.max_rooms, 1);
        assert_eq!(applied.max_peers_per_room, collab_proto::MAX_PEERS);
        assert_eq!(applied.idle_ttl.as_secs(), 30);
        assert_eq!(applied.snapshot_refresh_ops, 1);
        assert_eq!(applied.rate_limit_window_secs, 5);
        assert_eq!(applied.rate_limit_max_failures, 1);
        assert_eq!(reg.limiter.window_secs(), 5);
        assert_eq!(reg.limiter.max_failures(), 1);

        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let now = Instant::now();
        reg.limiter.record_failure(ip, now);
        assert!(reg.limiter.is_limited(ip, now));
        reg.clear_rate_limits();
        assert!(!reg.limiter.is_limited(ip, now));
    }

    #[test]
    fn late_joining_guest_receives_prior_guest_layer_before_tile_delta() {
        let mut reg = RoomRegistry::new(ServerConfig::default());
        let now = Instant::now();
        let ip: IpAddr = "127.0.0.1".parse().unwrap();

        let (host_tx, mut host_rx) = mpsc::unbounded_channel();
        let mut host_mem = None;
        reg.handle_message(
            ClientMsg::CreateRoom {
                display_name: "Host".to_string(),
                mode: CollabMode::Canvas2D,
                active_frame: 0,
                existing_layer_ids: vec![1],
                snapshot_bytes: vec![1, 2, 3],
            },
            &mut host_mem,
            &host_tx,
            ip,
            now,
        );
        let code = match host_rx.try_recv().unwrap() {
            ServerMsg::RoomCreated { code, .. } => code,
            other => panic!("expected RoomCreated, got {other:?}"),
        };

        // Guest A joins and paints on their assigned layer.
        let (ga_tx, mut ga_rx) = mpsc::unbounded_channel();
        let mut ga_mem = None;
        reg.handle_message(
            ClientMsg::JoinRoom {
                code,
                display_name: "Alice".to_string(),
            },
            &mut ga_mem,
            &ga_tx,
            ip,
            now,
        );
        let ga_layer = match ga_rx.try_recv().unwrap() {
            ServerMsg::RoomJoined {
                assigned_layer_id, ..
            } => assigned_layer_id.unwrap(),
            other => panic!("expected RoomJoined, got {other:?}"),
        };
        reg.handle_message(
            ClientMsg::SubmitOp {
                op: CollabOp::TileDelta {
                    frame: 0,
                    layer_id: ga_layer,
                    patches: Vec::new(),
                },
            },
            &mut ga_mem,
            &ga_tx,
            ip,
            now,
        );

        // Guest B joins before host refreshes snapshot.
        let (gb_tx, mut gb_rx) = mpsc::unbounded_channel();
        let mut gb_mem = None;
        reg.handle_message(
            ClientMsg::JoinRoom {
                code,
                display_name: "Bob".to_string(),
            },
            &mut gb_mem,
            &gb_tx,
            ip,
            now,
        );
        assert!(matches!(
            gb_rx.try_recv().unwrap(),
            ServerMsg::RoomJoined { .. }
        ));
        let mut saw_add = false;
        let mut saw_delta_after_add = false;
        while let Ok(msg) = gb_rx.try_recv() {
            if let ServerMsg::OpBroadcast { op, .. } = msg {
                match op {
                    CollabOp::Layer {
                        cmd: CollabLayerCmd::AddRaster { id, .. },
                        ..
                    } if id == ga_layer => saw_add = true,
                    CollabOp::TileDelta { layer_id, .. } if layer_id == ga_layer && saw_add => {
                        saw_delta_after_add = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_add,
            "late joiner must receive AddRaster for prior guest"
        );
        assert!(
            saw_delta_after_add,
            "TileDelta must replay after AddRaster for prior guest layer"
        );
    }
}
