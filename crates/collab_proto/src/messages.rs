//! Wire messages, delta-compressed tile patches, and collaborator op definitions.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use layer_psd::{BlendMode, ValueCorrection};
use paint_core::{CanvasTile, TILE_SIZE, TileCoord, TileGrid, wet_paint::SurfaceMedium};

use crate::CollabProtoError;
use crate::room::{CollabMode, CollabRole, LayerOwnershipMap, PeerId, PeerInfo, RoomCode};

const TILE_PIXELS: usize = (TILE_SIZE * TILE_SIZE) as usize;
const DRY_RAW_LEN: usize = TILE_PIXELS * 4;
const WET_RAW_LEN: usize = TILE_PIXELS * (16 + 12);

/// Compact wire patch for a single 256×256 tile (`kind`: 0=empty/removed, 1=dry RGBA8, 2=wet f32+medium).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TilePatchWire {
    pub coord: TileCoord,
    pub kind: u8,
    pub deflated_payload: Vec<u8>,
}

/// Compresses a single tile (or `None` to remove a tile) into a [`TilePatchWire`].
pub fn encode_tile_patch(
    coord: TileCoord,
    tile: Option<&CanvasTile>,
) -> Result<TilePatchWire, CollabProtoError> {
    let Some(tile) = tile else {
        return Ok(TilePatchWire {
            coord,
            kind: 0,
            deflated_payload: Vec::new(),
        });
    };

    let pixels = tile.pixels();
    let medium = tile.medium();
    let is_empty = pixels.iter().all(|px| px[3] <= 0.0)
        && medium
            .iter()
            .all(|m| m.wetness == 0.0 && m.impasto == 0.0 && m.pigment_load == 0.0);
    if is_empty {
        return Ok(TilePatchWire {
            coord,
            kind: 0,
            deflated_payload: Vec::new(),
        });
    }

    let has_medium = medium
        .iter()
        .any(|m| m.wetness > 1e-5 || m.impasto > 1e-5 || m.pigment_load > 1e-5);
    let (kind, raw) = if !has_medium {
        let mut buf = vec![0u8; DRY_RAW_LEN];
        for (i, px) in pixels.iter().enumerate().take(TILE_PIXELS) {
            buf[i] = (px[0].clamp(0.0, 1.0) * 255.0).round() as u8;
            buf[TILE_PIXELS + i] = (px[1].clamp(0.0, 1.0) * 255.0).round() as u8;
            buf[TILE_PIXELS * 2 + i] = (px[2].clamp(0.0, 1.0) * 255.0).round() as u8;
            buf[TILE_PIXELS * 3 + i] = (px[3].clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        (1u8, buf)
    } else {
        let mut buf = Vec::with_capacity(WET_RAW_LEN);
        for px in pixels.iter().take(TILE_PIXELS) {
            for &c in px {
                buf.extend_from_slice(&c.to_le_bytes());
            }
        }
        for m in medium.iter().take(TILE_PIXELS) {
            buf.extend_from_slice(&m.wetness.to_le_bytes());
            buf.extend_from_slice(&m.impasto.to_le_bytes());
            buf.extend_from_slice(&m.pigment_load.to_le_bytes());
        }
        (2u8, buf)
    };

    let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw)
        .map_err(|_| CollabProtoError::Compression("deflate write failed"))?;
    let deflated = enc
        .finish()
        .map_err(|_| CollabProtoError::Compression("deflate finish failed"))?;
    Ok(TilePatchWire {
        coord,
        kind,
        deflated_payload: deflated,
    })
}

/// Applies a [`TilePatchWire`] directly onto `grid`, marking the tile dirty for GPU re-upload.
pub fn apply_tile_patch(
    grid: &mut TileGrid,
    patch: &TilePatchWire,
) -> Result<(), CollabProtoError> {
    match patch.kind {
        0 => {
            grid.remove_tile(patch.coord);
            Ok(())
        }
        1 => {
            let raw = inflate_bounded(&patch.deflated_payload, DRY_RAW_LEN)?;
            let tile = grid.get_or_create_tile(patch.coord);
            let px = tile.pixels_mut();
            for (i, dst) in px.iter_mut().enumerate().take(TILE_PIXELS) {
                *dst = [
                    f32::from(raw[i]) / 255.0,
                    f32::from(raw[TILE_PIXELS + i]) / 255.0,
                    f32::from(raw[TILE_PIXELS * 2 + i]) / 255.0,
                    f32::from(raw[TILE_PIXELS * 3 + i]) / 255.0,
                ];
            }
            for m in tile.medium_mut().iter_mut().take(TILE_PIXELS) {
                *m = SurfaceMedium::default();
            }
            tile.mark_dirty();
            Ok(())
        }
        2 => {
            let raw = inflate_bounded(&patch.deflated_payload, WET_RAW_LEN)?;
            let tile = grid.get_or_create_tile(patch.coord);
            let mut off = 0usize;
            for dst in tile.pixels_mut().iter_mut().take(TILE_PIXELS) {
                for ch in dst.iter_mut() {
                    let b = [raw[off], raw[off + 1], raw[off + 2], raw[off + 3]];
                    *ch = f32::from_le_bytes(b);
                    off += 4;
                }
            }
            for m in tile.medium_mut().iter_mut().take(TILE_PIXELS) {
                let w = f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
                let imp =
                    f32::from_le_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]]);
                let load =
                    f32::from_le_bytes([raw[off + 8], raw[off + 9], raw[off + 10], raw[off + 11]]);
                *m = SurfaceMedium {
                    wetness: w,
                    impasto: imp,
                    pigment_load: load,
                    _pad: 0.0,
                };
                off += 12;
            }
            tile.mark_dirty();
            Ok(())
        }
        _ => Err(CollabProtoError::CorruptData("unknown tile patch kind")),
    }
}

fn inflate_bounded(data: &[u8], expected_len: usize) -> Result<Vec<u8>, CollabProtoError> {
    let mut dec = DeflateDecoder::new(data).take(expected_len as u64 + 1);
    let mut out = Vec::with_capacity(expected_len);
    dec.read_to_end(&mut out)
        .map_err(|_| CollabProtoError::Compression("inflate failed"))?;
    if out.len() != expected_len {
        return Err(CollabProtoError::CorruptData(
            "inflated tile byte length mismatch",
        ));
    }
    Ok(out)
}

/// Synchronized layer tree/metadata commands with explicit collision-free IDs.
#[derive(Debug, Clone, PartialEq)]
pub enum CollabLayerCmd {
    AddRaster {
        id: u64,
        name: String,
    },
    AddGroup {
        id: u64,
        child_id: u64,
        name: String,
        child_name: String,
    },
    AddAdjustment {
        id: u64,
        name: String,
        correction: ValueCorrection,
    },
    Rename {
        id: u64,
        new_name: String,
    },
    ToggleVisible {
        id: u64,
    },
    ToggleClipping {
        id: u64,
    },
    ToggleAlphaLock {
        id: u64,
    },
    SetBlendMode {
        id: u64,
        mode: BlendMode,
    },
    SetOpacity {
        id: u64,
        opacity: f32,
    },
    SetAdjustment {
        id: u64,
        correction: ValueCorrection,
    },
    Delete {
        id: u64,
    },
    MoveRelative {
        source: u64,
        target: u64,
        above: bool,
    },
    GroupOnto {
        source: u64,
        target: u64,
    },
    MoveUp {
        id: u64,
    },
    MoveDown {
        id: u64,
    },
    MergeDown {
        id: u64,
        merged_id: u64,
    },
    MergeGroup {
        id: u64,
        merged_id: u64,
    },
}

/// Synchronized animation timeline mutations (destructive ops are host-only).
#[derive(Debug, Clone, PartialEq)]
pub enum CollabTimelineOp {
    AddKeyframe { frame: u32 },
    ExtendTimeline,
    DeleteFrame { frame: u32 },
    SetFps { fps: f32 },
    AdjustHold { frame: u32, delta: i32 },
}

/// Synchronized 3D scene properties (each peer keeps an independent camera).
#[derive(Debug, Clone, PartialEq)]
pub enum CollabScene3dOp {
    SetPartVisible { index: u32, visible: bool },
    SetBlendshape { index: u32, weight: f32 },
    SetAoStrength { ao_strength: f32 },
}

/// Ordered collaborative edit operation validated and broadcast by `collab_server`.
#[derive(Debug, Clone, PartialEq)]
pub enum CollabOp {
    TileDelta {
        frame: u32,
        layer_id: u64,
        patches: Vec<TilePatchWire>,
    },
    Layer {
        frame: u32,
        cmd: CollabLayerCmd,
    },
    Timeline(CollabTimelineOp),
    Scene3d(CollabScene3dOp),
}

/// Host-only room moderation and snapshot refresh actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCommand {
    Kick(PeerId),
    ReassignLayer {
        layer_id: u64,
        new_owner: PeerId,
    },
    SetLocked(bool),
    UpdateSnapshot {
        active_frame: u32,
        snapshot_bytes: Vec<u8>,
    },
}

/// Typed protocol error codes returned by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollabErrorCode {
    BadRequest,
    RoomNotFound,
    RoomFull,
    RoomLocked,
    RateLimited,
    PermissionDenied,
    ServerFull,
    HostDisconnected,
}

/// Messages sent from a SlopPaint client to `collab_server`.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientMsg {
    CreateRoom {
        display_name: String,
        mode: CollabMode,
        active_frame: u32,
        existing_layer_ids: Vec<u64>,
        snapshot_bytes: Vec<u8>,
    },
    JoinRoom {
        code: RoomCode,
        display_name: String,
    },
    SubmitOp {
        op: CollabOp,
    },
    Presence {
        canvas_pos: [f32; 2],
        frame: u32,
        tool: u8,
        active_layer: u64,
    },
    HostAction(HostCommand),
    LeaveRoom,
    Ping(u64),
}

/// Messages sent from `collab_server` to a SlopPaint client.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerMsg {
    RoomCreated {
        code: RoomCode,
        peer_id: PeerId,
        color_rgb: [u8; 3],
    },
    RoomJoined {
        code: RoomCode,
        peer_id: PeerId,
        role: CollabRole,
        peers: Vec<PeerInfo>,
        ownership: LayerOwnershipMap,
        mode: CollabMode,
        active_frame: u32,
        seq: u64,
        assigned_layer_id: Option<u64>,
        snapshot_bytes: Vec<u8>,
    },
    OpBroadcast {
        seq: u64,
        sender: PeerId,
        op: CollabOp,
    },
    PresenceBroadcast {
        peer_id: PeerId,
        canvas_pos: [f32; 2],
        frame: u32,
        tool: u8,
        active_layer: u64,
    },
    PeerJoined {
        peer: PeerInfo,
        assigned_layer_id: Option<u64>,
    },
    PeerLeft {
        peer_id: PeerId,
    },
    OwnershipUpdated {
        layer_id: u64,
        new_owner: PeerId,
    },
    RoomLockChanged {
        locked: bool,
    },
    RequestSnapshot,
    Kicked {
        reason: String,
    },
    Error {
        code: CollabErrorCode,
        message: String,
    },
    Pong(u64),
}
