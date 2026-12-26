//! Bounds-checked little-endian binary codec for `collab_proto` messages.

use layer_psd::{BlendMode, ValueCorrection};
use paint_core::TileCoord;

use crate::messages::{
    ClientMsg, CollabErrorCode, CollabLayerCmd, CollabOp, CollabScene3dOp, CollabTimelineOp,
    HostCommand, ServerMsg, TilePatchWire,
};
use crate::room::{CollabMode, CollabRole, LayerOwnershipMap, PeerId, PeerInfo, RoomCode};
use crate::{
    CollabProtoError, MAX_OP_BYTES, MAX_PEERS, MAX_SHORT_STRING_BYTES, MAX_SNAPSHOT_BYTES,
    PROTOCOL_VERSION,
};

const MAGIC: &[u8; 4] = b"SLPC";
const MAX_PATCHES_PER_OP: usize = 256;
const MAX_OWNERSHIP_ENTRIES: usize = 16_384;

/// Encodes a [`ClientMsg`] into a binary WebSocket frame payload.
pub fn encode_client_msg(msg: &ClientMsg) -> Result<Vec<u8>, CollabProtoError> {
    let mut w = Vec::with_capacity(64);
    write_header(&mut w);
    match msg {
        ClientMsg::CreateRoom {
            display_name,
            mode,
            active_frame,
            existing_layer_ids,
            snapshot_bytes,
        } => {
            if snapshot_bytes.len() > MAX_SNAPSHOT_BYTES {
                return Err(CollabProtoError::PayloadTooLarge("snapshot exceeds 64 MiB"));
            }
            w.push(1);
            write_str(&mut w, display_name)?;
            w.push(mode_to_u8(*mode));
            write_u32(&mut w, *active_frame);
            write_u32(&mut w, existing_layer_ids.len() as u32);
            for &id in existing_layer_ids {
                write_u64(&mut w, id);
            }
            write_bytes(&mut w, snapshot_bytes, MAX_SNAPSHOT_BYTES)?;
        }
        ClientMsg::JoinRoom { code, display_name } => {
            w.push(2);
            w.extend_from_slice(&code.0);
            write_str(&mut w, display_name)?;
        }
        ClientMsg::SubmitOp { op } => {
            w.push(3);
            let mut body = Vec::new();
            encode_op(&mut body, op)?;
            if body.len() > MAX_OP_BYTES {
                return Err(CollabProtoError::PayloadTooLarge("op exceeds 4 MiB"));
            }
            w.extend_from_slice(&body);
        }
        ClientMsg::Presence {
            canvas_pos,
            frame,
            tool,
            active_layer,
        } => {
            w.push(4);
            write_f32(&mut w, canvas_pos[0]);
            write_f32(&mut w, canvas_pos[1]);
            write_u32(&mut w, *frame);
            w.push(*tool);
            write_u64(&mut w, *active_layer);
        }
        ClientMsg::HostAction(cmd) => {
            w.push(5);
            match cmd {
                HostCommand::Kick(peer) => {
                    w.push(1);
                    write_u32(&mut w, peer.0);
                }
                HostCommand::ReassignLayer {
                    layer_id,
                    new_owner,
                } => {
                    w.push(2);
                    write_u64(&mut w, *layer_id);
                    write_u32(&mut w, new_owner.0);
                }
                HostCommand::SetLocked(locked) => {
                    w.push(3);
                    w.push(u8::from(*locked));
                }
                HostCommand::UpdateSnapshot {
                    active_frame,
                    snapshot_bytes,
                } => {
                    if snapshot_bytes.len() > MAX_SNAPSHOT_BYTES {
                        return Err(CollabProtoError::PayloadTooLarge("snapshot exceeds 16 MiB"));
                    }
                    w.push(4);
                    write_u32(&mut w, *active_frame);
                    write_bytes(&mut w, snapshot_bytes, MAX_SNAPSHOT_BYTES)?;
                }
            }
        }
        ClientMsg::LeaveRoom => w.push(6),
        ClientMsg::Ping(nonce) => {
            w.push(7);
            write_u64(&mut w, *nonce);
        }
    }
    Ok(w)
}

/// Decodes a [`ClientMsg`] from a binary WebSocket frame payload.
pub fn decode_client_msg(bytes: &[u8]) -> Result<ClientMsg, CollabProtoError> {
    let mut r = Reader::new(bytes);
    read_header(&mut r)?;
    let tag = r.read_u8()?;
    match tag {
        1 => {
            let display_name = r.read_str()?;
            let mode = u8_to_mode(r.read_u8()?)?;
            let active_frame = r.read_u32()?;
            let count = r.read_u32()? as usize;
            if count > MAX_OWNERSHIP_ENTRIES {
                return Err(CollabProtoError::PayloadTooLarge("too many layer IDs"));
            }
            let mut existing_layer_ids = Vec::with_capacity(count.min(256));
            for _ in 0..count {
                existing_layer_ids.push(r.read_u64()?);
            }
            let snapshot_bytes = r.read_blob(MAX_SNAPSHOT_BYTES)?;
            Ok(ClientMsg::CreateRoom {
                display_name,
                mode,
                active_frame,
                existing_layer_ids,
                snapshot_bytes,
            })
        }
        2 => {
            let b = r.read_exact(3)?;
            let code = RoomCode([b[0], b[1], b[2]]);
            let display_name = r.read_str()?;
            Ok(ClientMsg::JoinRoom { code, display_name })
        }
        3 => {
            if r.remaining() > MAX_OP_BYTES {
                return Err(CollabProtoError::PayloadTooLarge("op exceeds 512 KiB"));
            }
            Ok(ClientMsg::SubmitOp {
                op: decode_op(&mut r)?,
            })
        }
        4 => Ok(ClientMsg::Presence {
            canvas_pos: [r.read_f32()?, r.read_f32()?],
            frame: r.read_u32()?,
            tool: r.read_u8()?,
            active_layer: r.read_u64()?,
        }),
        5 => {
            let sub = r.read_u8()?;
            let cmd = match sub {
                1 => HostCommand::Kick(PeerId(r.read_u32()?)),
                2 => HostCommand::ReassignLayer {
                    layer_id: r.read_u64()?,
                    new_owner: PeerId(r.read_u32()?),
                },
                3 => HostCommand::SetLocked(r.read_u8()? != 0),
                4 => HostCommand::UpdateSnapshot {
                    active_frame: r.read_u32()?,
                    snapshot_bytes: r.read_blob(MAX_SNAPSHOT_BYTES)?,
                },
                _ => return Err(CollabProtoError::CorruptData("unknown host command tag")),
            };
            Ok(ClientMsg::HostAction(cmd))
        }
        6 => Ok(ClientMsg::LeaveRoom),
        7 => Ok(ClientMsg::Ping(r.read_u64()?)),
        _ => Err(CollabProtoError::CorruptData("unknown client message tag")),
    }
}

/// Encodes a [`ServerMsg`] into a binary WebSocket frame payload.
pub fn encode_server_msg(msg: &ServerMsg) -> Result<Vec<u8>, CollabProtoError> {
    let mut w = Vec::with_capacity(64);
    write_header(&mut w);
    match msg {
        ServerMsg::RoomCreated {
            code,
            peer_id,
            color_rgb,
        } => {
            w.push(1);
            w.extend_from_slice(&code.0);
            write_u32(&mut w, peer_id.0);
            w.extend_from_slice(color_rgb);
        }
        ServerMsg::RoomJoined {
            code,
            peer_id,
            role,
            peers,
            ownership,
            mode,
            active_frame,
            seq,
            assigned_layer_id,
            snapshot_bytes,
        } => {
            if snapshot_bytes.len() > MAX_SNAPSHOT_BYTES {
                return Err(CollabProtoError::PayloadTooLarge("snapshot exceeds 64 MiB"));
            }
            w.push(2);
            w.extend_from_slice(&code.0);
            write_u32(&mut w, peer_id.0);
            w.push(role_to_u8(*role));
            write_u32(&mut w, peers.len() as u32);
            for p in peers {
                encode_peer_info(&mut w, p)?;
            }
            let entries = ownership.entries();
            write_u32(&mut w, entries.len() as u32);
            for (&lid, &owner) in entries {
                write_u64(&mut w, lid);
                write_u32(&mut w, owner.0);
            }
            w.push(mode_to_u8(*mode));
            write_u32(&mut w, *active_frame);
            write_u64(&mut w, *seq);
            write_opt_u64(&mut w, *assigned_layer_id);
            write_bytes(&mut w, snapshot_bytes, MAX_SNAPSHOT_BYTES)?;
        }
        ServerMsg::OpBroadcast { seq, sender, op } => {
            w.push(3);
            write_u64(&mut w, *seq);
            write_u32(&mut w, sender.0);
            encode_op(&mut w, op)?;
        }
        ServerMsg::PresenceBroadcast {
            peer_id,
            canvas_pos,
            frame,
            tool,
            active_layer,
        } => {
            w.push(4);
            write_u32(&mut w, peer_id.0);
            write_f32(&mut w, canvas_pos[0]);
            write_f32(&mut w, canvas_pos[1]);
            write_u32(&mut w, *frame);
            w.push(*tool);
            write_u64(&mut w, *active_layer);
        }
        ServerMsg::PeerJoined {
            peer,
            assigned_layer_id,
        } => {
            w.push(5);
            encode_peer_info(&mut w, peer)?;
            write_opt_u64(&mut w, *assigned_layer_id);
        }
        ServerMsg::PeerLeft { peer_id } => {
            w.push(6);
            write_u32(&mut w, peer_id.0);
        }
        ServerMsg::OwnershipUpdated {
            layer_id,
            new_owner,
        } => {
            w.push(7);
            write_u64(&mut w, *layer_id);
            write_u32(&mut w, new_owner.0);
        }
        ServerMsg::RoomLockChanged { locked } => {
            w.push(8);
            w.push(u8::from(*locked));
        }
        ServerMsg::RequestSnapshot => w.push(9),
        ServerMsg::Kicked { reason } => {
            w.push(10);
            write_str(&mut w, reason)?;
        }
        ServerMsg::Error { code, message } => {
            w.push(11);
            w.push(error_code_to_u8(*code));
            write_str(&mut w, message)?;
        }
        ServerMsg::Pong(nonce) => {
            w.push(12);
            write_u64(&mut w, *nonce);
        }
    }
    Ok(w)
}

/// Decodes a [`ServerMsg`] from a binary WebSocket frame payload.
pub fn decode_server_msg(bytes: &[u8]) -> Result<ServerMsg, CollabProtoError> {
    let mut r = Reader::new(bytes);
    read_header(&mut r)?;
    let tag = r.read_u8()?;
    match tag {
        1 => {
            let b = r.read_exact(3)?;
            let code = RoomCode([b[0], b[1], b[2]]);
            let peer_id = PeerId(r.read_u32()?);
            let c = r.read_exact(3)?;
            Ok(ServerMsg::RoomCreated {
                code,
                peer_id,
                color_rgb: [c[0], c[1], c[2]],
            })
        }
        2 => {
            let b = r.read_exact(3)?;
            let code = RoomCode([b[0], b[1], b[2]]);
            let peer_id = PeerId(r.read_u32()?);
            let role = u8_to_role(r.read_u8()?)?;
            let peer_count = r.read_u32()? as usize;
            if peer_count > MAX_PEERS {
                return Err(CollabProtoError::PayloadTooLarge("too many peers"));
            }
            let mut peers = Vec::with_capacity(peer_count);
            for _ in 0..peer_count {
                peers.push(decode_peer_info(&mut r)?);
            }
            let own_count = r.read_u32()? as usize;
            if own_count > MAX_OWNERSHIP_ENTRIES {
                return Err(CollabProtoError::PayloadTooLarge("too many ownership rows"));
            }
            let mut ownership = LayerOwnershipMap::new();
            for _ in 0..own_count {
                ownership.assign(r.read_u64()?, PeerId(r.read_u32()?));
            }
            let mode = u8_to_mode(r.read_u8()?)?;
            let active_frame = r.read_u32()?;
            let seq = r.read_u64()?;
            let assigned_layer_id = r.read_opt_u64()?;
            let snapshot_bytes = r.read_blob(MAX_SNAPSHOT_BYTES)?;
            Ok(ServerMsg::RoomJoined {
                code,
                peer_id,
                role,
                peers,
                ownership,
                mode,
                active_frame,
                seq,
                assigned_layer_id,
                snapshot_bytes,
            })
        }
        3 => Ok(ServerMsg::OpBroadcast {
            seq: r.read_u64()?,
            sender: PeerId(r.read_u32()?),
            op: decode_op(&mut r)?,
        }),
        4 => Ok(ServerMsg::PresenceBroadcast {
            peer_id: PeerId(r.read_u32()?),
            canvas_pos: [r.read_f32()?, r.read_f32()?],
            frame: r.read_u32()?,
            tool: r.read_u8()?,
            active_layer: r.read_u64()?,
        }),
        5 => Ok(ServerMsg::PeerJoined {
            peer: decode_peer_info(&mut r)?,
            assigned_layer_id: r.read_opt_u64()?,
        }),
        6 => Ok(ServerMsg::PeerLeft {
            peer_id: PeerId(r.read_u32()?),
        }),
        7 => Ok(ServerMsg::OwnershipUpdated {
            layer_id: r.read_u64()?,
            new_owner: PeerId(r.read_u32()?),
        }),
        8 => Ok(ServerMsg::RoomLockChanged {
            locked: r.read_u8()? != 0,
        }),
        9 => Ok(ServerMsg::RequestSnapshot),
        10 => Ok(ServerMsg::Kicked {
            reason: r.read_str()?,
        }),
        11 => Ok(ServerMsg::Error {
            code: u8_to_error_code(r.read_u8()?)?,
            message: r.read_str()?,
        }),
        12 => Ok(ServerMsg::Pong(r.read_u64()?)),
        _ => Err(CollabProtoError::CorruptData("unknown server message tag")),
    }
}

fn encode_op(w: &mut Vec<u8>, op: &CollabOp) -> Result<(), CollabProtoError> {
    match op {
        CollabOp::TileDelta {
            frame,
            layer_id,
            patches,
        } => {
            if patches.len() > MAX_PATCHES_PER_OP {
                return Err(CollabProtoError::PayloadTooLarge("too many tile patches"));
            }
            w.push(1);
            write_u32(w, *frame);
            write_u64(w, *layer_id);
            write_u32(w, patches.len() as u32);
            for p in patches {
                write_i32(w, p.coord.x);
                write_i32(w, p.coord.y);
                w.push(p.kind);
                write_bytes(w, &p.deflated_payload, MAX_OP_BYTES)?;
            }
        }
        CollabOp::Layer { frame, cmd } => {
            w.push(2);
            write_u32(w, *frame);
            encode_layer_cmd(w, cmd)?;
        }
        CollabOp::Timeline(top) => {
            w.push(3);
            match top {
                CollabTimelineOp::AddKeyframe { frame } => {
                    w.push(1);
                    write_u32(w, *frame);
                }
                CollabTimelineOp::ExtendTimeline => w.push(2),
                CollabTimelineOp::DeleteFrame { frame } => {
                    w.push(3);
                    write_u32(w, *frame);
                }
                CollabTimelineOp::SetFps { fps } => {
                    w.push(4);
                    write_f32(w, *fps);
                }
                CollabTimelineOp::AdjustHold { frame, delta } => {
                    w.push(5);
                    write_u32(w, *frame);
                    write_i32(w, *delta);
                }
            }
        }
        CollabOp::Scene3d(sop) => {
            w.push(4);
            match sop {
                CollabScene3dOp::SetPartVisible { index, visible } => {
                    w.push(1);
                    write_u32(w, *index);
                    w.push(u8::from(*visible));
                }
                CollabScene3dOp::SetBlendshape { index, weight } => {
                    w.push(2);
                    write_u32(w, *index);
                    write_f32(w, *weight);
                }
                CollabScene3dOp::SetAoStrength { ao_strength } => {
                    w.push(3);
                    write_f32(w, *ao_strength);
                }
            }
        }
    }
    Ok(())
}

fn decode_op(r: &mut Reader<'_>) -> Result<CollabOp, CollabProtoError> {
    match r.read_u8()? {
        1 => {
            let frame = r.read_u32()?;
            let layer_id = r.read_u64()?;
            let count = r.read_u32()? as usize;
            if count > MAX_PATCHES_PER_OP {
                return Err(CollabProtoError::PayloadTooLarge("too many tile patches"));
            }
            let mut patches = Vec::with_capacity(count);
            for _ in 0..count {
                let x = r.read_i32()?;
                let y = r.read_i32()?;
                let kind = r.read_u8()?;
                let deflated_payload = r.read_blob(MAX_OP_BYTES)?;
                patches.push(TilePatchWire {
                    coord: TileCoord { x, y },
                    kind,
                    deflated_payload,
                });
            }
            Ok(CollabOp::TileDelta {
                frame,
                layer_id,
                patches,
            })
        }
        2 => Ok(CollabOp::Layer {
            frame: r.read_u32()?,
            cmd: decode_layer_cmd(r)?,
        }),
        3 => {
            let top = match r.read_u8()? {
                1 => CollabTimelineOp::AddKeyframe {
                    frame: r.read_u32()?,
                },
                2 => CollabTimelineOp::ExtendTimeline,
                3 => CollabTimelineOp::DeleteFrame {
                    frame: r.read_u32()?,
                },
                4 => CollabTimelineOp::SetFps { fps: r.read_f32()? },
                5 => CollabTimelineOp::AdjustHold {
                    frame: r.read_u32()?,
                    delta: r.read_i32()?,
                },
                _ => return Err(CollabProtoError::CorruptData("unknown timeline op tag")),
            };
            Ok(CollabOp::Timeline(top))
        }
        4 => {
            let sop = match r.read_u8()? {
                1 => CollabScene3dOp::SetPartVisible {
                    index: r.read_u32()?,
                    visible: r.read_u8()? != 0,
                },
                2 => CollabScene3dOp::SetBlendshape {
                    index: r.read_u32()?,
                    weight: r.read_f32()?,
                },
                3 => CollabScene3dOp::SetAoStrength {
                    ao_strength: r.read_f32()?,
                },
                _ => return Err(CollabProtoError::CorruptData("unknown scene3d op tag")),
            };
            Ok(CollabOp::Scene3d(sop))
        }
        _ => Err(CollabProtoError::CorruptData("unknown collab op tag")),
    }
}

fn encode_layer_cmd(w: &mut Vec<u8>, cmd: &CollabLayerCmd) -> Result<(), CollabProtoError> {
    match cmd {
        CollabLayerCmd::AddRaster { id, name } => {
            w.push(1);
            write_u64(w, *id);
            write_str(w, name)?;
        }
        CollabLayerCmd::AddGroup {
            id,
            child_id,
            name,
            child_name,
        } => {
            w.push(2);
            write_u64(w, *id);
            write_u64(w, *child_id);
            write_str(w, name)?;
            write_str(w, child_name)?;
        }
        CollabLayerCmd::AddAdjustment {
            id,
            name,
            correction,
        } => {
            w.push(3);
            write_u64(w, *id);
            write_str(w, name)?;
            encode_correction(w, correction)?;
        }
        CollabLayerCmd::Rename { id, new_name } => {
            w.push(4);
            write_u64(w, *id);
            write_str(w, new_name)?;
        }
        CollabLayerCmd::ToggleVisible { id } => {
            w.push(5);
            write_u64(w, *id);
        }
        CollabLayerCmd::ToggleClipping { id } => {
            w.push(6);
            write_u64(w, *id);
        }
        CollabLayerCmd::ToggleAlphaLock { id } => {
            w.push(7);
            write_u64(w, *id);
        }
        CollabLayerCmd::SetBlendMode { id, mode } => {
            w.push(8);
            write_u64(w, *id);
            w.extend_from_slice(&mode.to_psd_key());
        }
        CollabLayerCmd::SetOpacity { id, opacity } => {
            w.push(9);
            write_u64(w, *id);
            write_f32(w, *opacity);
        }
        CollabLayerCmd::SetAdjustment { id, correction } => {
            w.push(10);
            write_u64(w, *id);
            encode_correction(w, correction)?;
        }
        CollabLayerCmd::Delete { id } => {
            w.push(11);
            write_u64(w, *id);
        }
        CollabLayerCmd::MoveRelative {
            source,
            target,
            above,
        } => {
            w.push(12);
            write_u64(w, *source);
            write_u64(w, *target);
            w.push(u8::from(*above));
        }
        CollabLayerCmd::GroupOnto { source, target } => {
            w.push(13);
            write_u64(w, *source);
            write_u64(w, *target);
        }
        CollabLayerCmd::MoveUp { id } => {
            w.push(14);
            write_u64(w, *id);
        }
        CollabLayerCmd::MoveDown { id } => {
            w.push(15);
            write_u64(w, *id);
        }
        CollabLayerCmd::MergeDown { id, merged_id } => {
            w.push(16);
            write_u64(w, *id);
            write_u64(w, *merged_id);
        }
        CollabLayerCmd::MergeGroup { id, merged_id } => {
            w.push(17);
            write_u64(w, *id);
            write_u64(w, *merged_id);
        }
    }
    Ok(())
}

fn decode_layer_cmd(r: &mut Reader<'_>) -> Result<CollabLayerCmd, CollabProtoError> {
    match r.read_u8()? {
        1 => Ok(CollabLayerCmd::AddRaster {
            id: r.read_u64()?,
            name: r.read_str()?,
        }),
        2 => Ok(CollabLayerCmd::AddGroup {
            id: r.read_u64()?,
            child_id: r.read_u64()?,
            name: r.read_str()?,
            child_name: r.read_str()?,
        }),
        3 => Ok(CollabLayerCmd::AddAdjustment {
            id: r.read_u64()?,
            name: r.read_str()?,
            correction: decode_correction(r)?,
        }),
        4 => Ok(CollabLayerCmd::Rename {
            id: r.read_u64()?,
            new_name: r.read_str()?,
        }),
        5 => Ok(CollabLayerCmd::ToggleVisible { id: r.read_u64()? }),
        6 => Ok(CollabLayerCmd::ToggleClipping { id: r.read_u64()? }),
        7 => Ok(CollabLayerCmd::ToggleAlphaLock { id: r.read_u64()? }),
        8 => {
            let id = r.read_u64()?;
            let k = r.read_exact(4)?;
            Ok(CollabLayerCmd::SetBlendMode {
                id,
                mode: BlendMode::from_psd_key([k[0], k[1], k[2], k[3]]),
            })
        }
        9 => Ok(CollabLayerCmd::SetOpacity {
            id: r.read_u64()?,
            opacity: r.read_f32()?,
        }),
        10 => Ok(CollabLayerCmd::SetAdjustment {
            id: r.read_u64()?,
            correction: decode_correction(r)?,
        }),
        11 => Ok(CollabLayerCmd::Delete { id: r.read_u64()? }),
        12 => Ok(CollabLayerCmd::MoveRelative {
            source: r.read_u64()?,
            target: r.read_u64()?,
            above: r.read_u8()? != 0,
        }),
        13 => Ok(CollabLayerCmd::GroupOnto {
            source: r.read_u64()?,
            target: r.read_u64()?,
        }),
        14 => Ok(CollabLayerCmd::MoveUp { id: r.read_u64()? }),
        15 => Ok(CollabLayerCmd::MoveDown { id: r.read_u64()? }),
        16 => Ok(CollabLayerCmd::MergeDown {
            id: r.read_u64()?,
            merged_id: r.read_u64()?,
        }),
        17 => Ok(CollabLayerCmd::MergeGroup {
            id: r.read_u64()?,
            merged_id: r.read_u64()?,
        }),
        _ => Err(CollabProtoError::CorruptData("unknown layer command tag")),
    }
}

fn encode_correction(w: &mut Vec<u8>, corr: &ValueCorrection) -> Result<(), CollabProtoError> {
    match corr {
        ValueCorrection::BrightnessContrast {
            brightness,
            contrast,
        } => {
            w.push(0);
            write_f32(w, *brightness);
            write_f32(w, *contrast);
        }
        ValueCorrection::Levels {
            in_black,
            gamma,
            in_white,
            out_black,
            out_white,
        } => {
            w.push(1);
            write_f32(w, *in_black);
            write_f32(w, *gamma);
            write_f32(w, *in_white);
            write_f32(w, *out_black);
            write_f32(w, *out_white);
        }
        ValueCorrection::ToneCurve { points } => {
            if points.len() > 64 {
                return Err(CollabProtoError::PayloadTooLarge(
                    "too many tone curve points",
                ));
            }
            w.push(2);
            write_u32(w, points.len() as u32);
            for pt in points {
                write_f32(w, pt[0]);
                write_f32(w, pt[1]);
            }
        }
        ValueCorrection::HueSaturation {
            hue_deg,
            saturation,
            lightness,
        } => {
            w.push(3);
            write_f32(w, *hue_deg);
            write_f32(w, *saturation);
            write_f32(w, *lightness);
        }
        ValueCorrection::ColorBalance {
            shadows,
            midtones,
            highlights,
        } => {
            w.push(4);
            for arr in [shadows, midtones, highlights] {
                for &v in arr {
                    write_f32(w, v);
                }
            }
        }
        ValueCorrection::GrayscaleValueMap => w.push(5),
    }
    Ok(())
}

fn decode_correction(r: &mut Reader<'_>) -> Result<ValueCorrection, CollabProtoError> {
    match r.read_u8()? {
        0 => Ok(ValueCorrection::BrightnessContrast {
            brightness: r.read_f32()?,
            contrast: r.read_f32()?,
        }),
        1 => Ok(ValueCorrection::Levels {
            in_black: r.read_f32()?,
            gamma: r.read_f32()?,
            in_white: r.read_f32()?,
            out_black: r.read_f32()?,
            out_white: r.read_f32()?,
        }),
        2 => {
            let count = r.read_u32()? as usize;
            if count > 64 {
                return Err(CollabProtoError::PayloadTooLarge(
                    "too many tone curve points",
                ));
            }
            let mut points = Vec::with_capacity(count);
            for _ in 0..count {
                points.push([r.read_f32()?, r.read_f32()?]);
            }
            Ok(ValueCorrection::ToneCurve { points })
        }
        3 => Ok(ValueCorrection::HueSaturation {
            hue_deg: r.read_f32()?,
            saturation: r.read_f32()?,
            lightness: r.read_f32()?,
        }),
        4 => Ok(ValueCorrection::ColorBalance {
            shadows: [r.read_f32()?, r.read_f32()?, r.read_f32()?],
            midtones: [r.read_f32()?, r.read_f32()?, r.read_f32()?],
            highlights: [r.read_f32()?, r.read_f32()?, r.read_f32()?],
        }),
        5 => Ok(ValueCorrection::GrayscaleValueMap),
        _ => Err(CollabProtoError::CorruptData("unknown correction tag")),
    }
}

fn encode_peer_info(w: &mut Vec<u8>, p: &PeerInfo) -> Result<(), CollabProtoError> {
    write_u32(w, p.id.0);
    write_str(w, &p.name)?;
    w.push(role_to_u8(p.role));
    w.extend_from_slice(&p.color_rgb);
    Ok(())
}

fn decode_peer_info(r: &mut Reader<'_>) -> Result<PeerInfo, CollabProtoError> {
    let id = PeerId(r.read_u32()?);
    let name = r.read_str()?;
    let role = u8_to_role(r.read_u8()?)?;
    let c = r.read_exact(3)?;
    Ok(PeerInfo {
        id,
        name,
        role,
        color_rgb: [c[0], c[1], c[2]],
    })
}

fn write_header(w: &mut Vec<u8>) {
    w.extend_from_slice(MAGIC);
    w.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
}

fn read_header(r: &mut Reader<'_>) -> Result<(), CollabProtoError> {
    let m = r.read_exact(4)?;
    if m != MAGIC {
        return Err(CollabProtoError::InvalidHeader);
    }
    let ver = r.read_u16()?;
    if ver != PROTOCOL_VERSION {
        return Err(CollabProtoError::InvalidHeader);
    }
    Ok(())
}

fn mode_to_u8(mode: CollabMode) -> u8 {
    match mode {
        CollabMode::Canvas2D => 0,
        CollabMode::Paint3D => 1,
    }
}

fn u8_to_mode(v: u8) -> Result<CollabMode, CollabProtoError> {
    match v {
        0 => Ok(CollabMode::Canvas2D),
        1 => Ok(CollabMode::Paint3D),
        _ => Err(CollabProtoError::CorruptData("unknown collab mode")),
    }
}

fn role_to_u8(role: CollabRole) -> u8 {
    match role {
        CollabRole::Host => 0,
        CollabRole::Guest => 1,
    }
}

fn u8_to_role(v: u8) -> Result<CollabRole, CollabProtoError> {
    match v {
        0 => Ok(CollabRole::Host),
        1 => Ok(CollabRole::Guest),
        _ => Err(CollabProtoError::CorruptData("unknown collab role")),
    }
}

fn error_code_to_u8(code: CollabErrorCode) -> u8 {
    match code {
        CollabErrorCode::BadRequest => 0,
        CollabErrorCode::RoomNotFound => 1,
        CollabErrorCode::RoomFull => 2,
        CollabErrorCode::RoomLocked => 3,
        CollabErrorCode::RateLimited => 4,
        CollabErrorCode::PermissionDenied => 5,
        CollabErrorCode::ServerFull => 6,
        CollabErrorCode::HostDisconnected => 7,
    }
}

fn u8_to_error_code(v: u8) -> Result<CollabErrorCode, CollabProtoError> {
    match v {
        0 => Ok(CollabErrorCode::BadRequest),
        1 => Ok(CollabErrorCode::RoomNotFound),
        2 => Ok(CollabErrorCode::RoomFull),
        3 => Ok(CollabErrorCode::RoomLocked),
        4 => Ok(CollabErrorCode::RateLimited),
        5 => Ok(CollabErrorCode::PermissionDenied),
        6 => Ok(CollabErrorCode::ServerFull),
        7 => Ok(CollabErrorCode::HostDisconnected),
        _ => Err(CollabProtoError::CorruptData("unknown error code")),
    }
}

fn write_u32(w: &mut Vec<u8>, v: u32) {
    w.extend_from_slice(&v.to_le_bytes());
}

fn write_i32(w: &mut Vec<u8>, v: i32) {
    w.extend_from_slice(&v.to_le_bytes());
}

fn write_u64(w: &mut Vec<u8>, v: u64) {
    w.extend_from_slice(&v.to_le_bytes());
}

fn write_f32(w: &mut Vec<u8>, v: f32) {
    w.extend_from_slice(&v.to_le_bytes());
}

fn write_opt_u64(w: &mut Vec<u8>, v: Option<u64>) {
    match v {
        None => w.push(0),
        Some(x) => {
            w.push(1);
            write_u64(w, x);
        }
    }
}

fn write_str(w: &mut Vec<u8>, s: &str) -> Result<(), CollabProtoError> {
    if s.len() > MAX_SHORT_STRING_BYTES {
        return Err(CollabProtoError::PayloadTooLarge("string exceeds limit"));
    }
    write_u32(w, s.len() as u32);
    w.extend_from_slice(s.as_bytes());
    Ok(())
}

fn write_bytes(w: &mut Vec<u8>, data: &[u8], max_len: usize) -> Result<(), CollabProtoError> {
    if data.len() > max_len {
        return Err(CollabProtoError::PayloadTooLarge("blob exceeds limit"));
    }
    write_u32(w, data.len() as u32);
    w.extend_from_slice(data);
    Ok(())
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], CollabProtoError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(CollabProtoError::CorruptData("cursor overflow"))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or(CollabProtoError::CorruptData("unexpected EOF"))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, CollabProtoError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, CollabProtoError> {
        let b = self.read_exact(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, CollabProtoError> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, CollabProtoError> {
        let b = self.read_exact(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, CollabProtoError> {
        let b = self.read_exact(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_f32(&mut self) -> Result<f32, CollabProtoError> {
        let b = self.read_exact(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_opt_u64(&mut self) -> Result<Option<u64>, CollabProtoError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_u64()?)),
            _ => Err(CollabProtoError::CorruptData("invalid Option tag")),
        }
    }

    fn read_str(&mut self) -> Result<String, CollabProtoError> {
        let len = self.read_u32()? as usize;
        if len > MAX_SHORT_STRING_BYTES {
            return Err(CollabProtoError::PayloadTooLarge("string exceeds limit"));
        }
        let b = self.read_exact(len)?;
        String::from_utf8(b.to_vec()).map_err(|_| CollabProtoError::CorruptData("invalid UTF-8"))
    }

    fn read_blob(&mut self, max_len: usize) -> Result<Vec<u8>, CollabProtoError> {
        let len = self.read_u32()? as usize;
        if len > max_len {
            return Err(CollabProtoError::PayloadTooLarge("blob exceeds limit"));
        }
        Ok(self.read_exact(len)?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{apply_tile_patch, encode_tile_patch};
    use paint_core::TileGrid;

    #[test]
    fn client_and_server_messages_round_trip_and_reject_truncation() {
        let mut grid = TileGrid::new();
        grid.set_pixel(5, 7, [0.8, 0.4, 0.2, 1.0]);
        let patch = encode_tile_patch(
            TileCoord { x: 0, y: 0 },
            grid.get_tile(TileCoord { x: 0, y: 0 }),
        )
        .unwrap();

        let client_msgs = vec![
            ClientMsg::CreateRoom {
                display_name: "Host".to_string(),
                mode: CollabMode::Paint3D,
                active_frame: 0,
                existing_layer_ids: vec![1, 2],
                snapshot_bytes: vec![1, 2, 3, 4],
            },
            ClientMsg::JoinRoom {
                code: RoomCode([0xAB, 0xCD, 0xEF]),
                display_name: "Guest".to_string(),
            },
            ClientMsg::SubmitOp {
                op: CollabOp::TileDelta {
                    frame: 0,
                    layer_id: 2,
                    patches: vec![patch.clone()],
                },
            },
            ClientMsg::SubmitOp {
                op: CollabOp::Layer {
                    frame: 1,
                    cmd: CollabLayerCmd::SetBlendMode {
                        id: 42,
                        mode: BlendMode::Multiply,
                    },
                },
            },
            ClientMsg::SubmitOp {
                op: CollabOp::Timeline(CollabTimelineOp::SetFps { fps: 24.0 }),
            },
            ClientMsg::SubmitOp {
                op: CollabOp::Scene3d(CollabScene3dOp::SetBlendshape {
                    index: 2,
                    weight: 0.75,
                }),
            },
            ClientMsg::Presence {
                canvas_pos: [12.5, 44.0],
                frame: 0,
                tool: 1,
                active_layer: 2,
            },
            ClientMsg::HostAction(HostCommand::SetLocked(true)),
            ClientMsg::LeaveRoom,
            ClientMsg::Ping(99),
        ];

        for msg in client_msgs {
            let bytes = encode_client_msg(&msg).unwrap();
            let decoded = decode_client_msg(&bytes).unwrap();
            assert_eq!(decoded, msg);
            for cut in 0..bytes.len().min(12) {
                assert!(decode_client_msg(&bytes[..cut]).is_err());
            }
        }

        let mut restored = TileGrid::new();
        apply_tile_patch(&mut restored, &patch).unwrap();
        let px = restored
            .get_tile(TileCoord { x: 0, y: 0 })
            .unwrap()
            .get_pixel(5, 7)
            .unwrap();
        assert!((px[0] - 0.8).abs() < 0.01 && (px[3] - 1.0).abs() < 0.01);

        let srv = ServerMsg::RoomJoined {
            code: RoomCode([0x12, 0x34, 0x56]),
            peer_id: PeerId(2),
            role: CollabRole::Guest,
            peers: vec![PeerInfo {
                id: PeerId(1),
                name: "Host".to_string(),
                role: CollabRole::Host,
                color_rgb: [124, 92, 255],
            }],
            ownership: LayerOwnershipMap::new(),
            mode: CollabMode::Canvas2D,
            active_frame: 0,
            seq: 7,
            assigned_layer_id: Some(100),
            snapshot_bytes: vec![9, 8, 7],
        };
        let sbytes = encode_server_msg(&srv).unwrap();
        assert_eq!(decode_server_msg(&sbytes).unwrap(), srv);
    }

    #[test]
    fn large_tile_delta_above_512k_round_trips() {
        let big_payload = vec![0xABu8; 700 * 1024];
        let msg = ClientMsg::SubmitOp {
            op: CollabOp::TileDelta {
                frame: 0,
                layer_id: 42,
                patches: vec![TilePatchWire {
                    coord: TileCoord { x: 1, y: -2 },
                    kind: 2,
                    deflated_payload: big_payload,
                }],
            },
        };
        let encoded = encode_client_msg(&msg).unwrap();
        assert!(encoded.len() > 512 * 1024);
        let decoded = decode_client_msg(&encoded).unwrap();
        assert_eq!(decoded, msg);
    }
}
