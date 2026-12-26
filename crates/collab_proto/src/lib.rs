//! Pure-Rust wire protocol for SlopPaint multiplayer/collab rooms.
//!
//! Contains room codes, peer/ownership state, delta-compressed tile patches,
//! layer/timeline/3D scene commands, and a bounds-checked binary codec.
//! Zero `wgpu`, `winit`, or async runtime dependencies.

pub mod codec;
pub mod messages;
pub mod room;

pub use codec::{decode_client_msg, decode_server_msg, encode_client_msg, encode_server_msg};
pub use messages::{
    ClientMsg, CollabErrorCode, CollabLayerCmd, CollabOp, CollabScene3dOp, CollabTimelineOp,
    HostCommand, ServerMsg, TilePatchWire, apply_tile_patch, encode_tile_patch,
};
pub use room::{
    CollabMode, CollabRole, LayerOwnershipMap, PeerId, PeerInfo, RoomCode, alloc_peer_layer_id,
    peer_color_rgb,
};

use thiserror::Error;

/// Current binary protocol version.
pub const PROTOCOL_VERSION: u16 = 1;
/// Maximum allowed `.slop`/`.3dslop` room snapshot size (64 MiB).
pub const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum allowed live op/message size (4 MiB).
pub const MAX_OP_BYTES: usize = 4 * 1024 * 1024;
/// Maximum peers accepted in a single room.
pub const MAX_PEERS: usize = 32;
/// Maximum UTF-8 bytes in a display name, layer name, or error message.
pub const MAX_SHORT_STRING_BYTES: usize = 1024;
/// Default UDP discovery beacon port for zero-config local Wi-Fi auto-connect.
pub const DEFAULT_LAN_BEACON_PORT: u16 = 41890;
/// Magic query sent by clients probing LAN for a SlopPaint collab server.
pub const LAN_BEACON_QUERY: &[u8] = b"SLOPCOLLAB?";
/// Magic response prefix sent by `collab_server --lan-beacon`.
pub const LAN_BEACON_REPLY_PREFIX: &[u8] = b"SLOPCOLLAB:";

/// Typed errors returned by protocol parsing and codec operations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CollabProtoError {
    #[error("invalid 6-digit hexadecimal room code")]
    InvalidRoomCode,
    #[error("invalid protocol header or version")]
    InvalidHeader,
    #[error("corrupt collab packet: {0}")]
    CorruptData(&'static str),
    #[error("payload exceeds protocol limit: {0}")]
    PayloadTooLarge(&'static str),
    #[error("tile compression failed: {0}")]
    Compression(&'static str),
}
