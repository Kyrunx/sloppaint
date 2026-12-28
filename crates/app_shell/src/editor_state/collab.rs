//! Multiplayer collab snapshot encoding, tile-delta chunking, event polling, and remote op apply.

#![allow(unused_imports)]

use std::collections::{BTreeMap, HashSet};
use std::time::Instant;

use anim_timeline::{
    OnionSlice, Slop3dProject, SlopProject, Timeline, build_per_layer_sprite_sheets,
    build_sprite_sheet, compute_onion_slices, encode_rgba8_png, export_3d_png_sequence,
    export_3d_turntable_gif, export_layers_zip, export_png_sequence, load_aseprite_file,
    load_slop_project, load_slop3d_project, render_per_frame_animation_frames, save_slop_project,
    save_slop3d_project,
};
use glam::{Vec2, Vec3};
use layer_psd::{
    CanvasBackground, Document, LayerId, LayerKind, apply_correction_to_grid, export_psd,
    import_psd,
};
use paint_core::stroke::{
    DabDynamics, DabExpansionState, StrokeEngine, StrokeStabilizer, expand_dabs,
};
use paint_core::wet_paint::{BrushReservoir, StylusPoint};
use paint_core::{TileCoord, TileGrid};
use rulers_3d::{
    Mesh3D, SnapStrokeLock, builtin_mannequin, load_mesh_file, render_mesh_to_rgba,
    render_turntable_frames,
};
use tools_engine::{
    CanvasClipboard, FloatingTransform, HistoryBuilder, HistoryEntry, SelectShape, SelectionMask,
    TextRasterizer, ToolKind, ToolSession, TransformParams, copy_selected_pixels,
    cut_selected_pixels,
};

use crate::history::{LayerHistoryOp, StudioHistory};
use crate::native_dialog::{DialogKind, PendingDialog};
use crate::paint_gpu::{
    Camera2D, CanvasBgParams, DabRenderOptions, PaintGpuPipeline, ReadbackError,
};
use crate::profiling::FrameProfiler;
use crate::ref_3d_gpu::Ref3dGpuPipeline;
use crate::studio_state::LayerCommand;
use crate::text_session::ActiveTextSession;
use crate::ui::{
    CanvasOverlay, ColorPalette, MAX_PALETTE_COLORS, StudioMode, StudioState, UiActions,
    apply_workspace_layout, decode_palettes_file, encode_palettes_file, encode_workspace_layout,
};

use super::*;

pub(super) fn tool_kind_to_wire(tool: ToolKind) -> u8 {
    match tool {
        ToolKind::Brush => 0,
        ToolKind::Eraser => 1,
        ToolKind::Smudge => 2,
        ToolKind::Blur => 3,
        ToolKind::Liquify => 4,
        ToolKind::BucketFill => 5,
        ToolKind::LassoFill => 6,
        ToolKind::Eyedropper => 7,
        ToolKind::Select => 8,
        ToolKind::Transform => 9,
        ToolKind::Text => 10,
    }
}

/// Splits tile patches into bounded chunks so multi-tile strokes and fills never exceed
/// `collab_proto::MAX_OP_BYTES`. Always emits at least 1 patch per chunk even if a single
/// wet/impasto tile exceeds `max_payload_bytes`.
pub(super) fn chunk_tile_patches(
    patches: Vec<collab_proto::TilePatchWire>,
    max_payload_bytes: usize,
    max_patches: usize,
) -> Vec<Vec<collab_proto::TilePatchWire>> {
    let max_patches = max_patches.max(1);
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0usize;

    for patch in patches {
        let patch_bytes = 16usize.saturating_add(patch.deflated_payload.len());
        if !current.is_empty()
            && (current.len() >= max_patches
                || current_bytes.saturating_add(patch_bytes) > max_payload_bytes)
        {
            chunks.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current_bytes = current_bytes.saturating_add(patch_bytes);
        current.push(patch);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

pub(super) fn collect_layer_ids(layers: &[layer_psd::Layer], out: &mut Vec<u64>) {
    for layer in layers {
        out.push(layer.id.0);
        if let LayerKind::Group { children } = &layer.kind {
            collect_layer_ids(children, out);
        }
    }
}

impl EditorState {
    pub(super) fn encode_collab_snapshot(
        &mut self,
    ) -> Result<(collab_proto::CollabMode, Vec<u8>), String> {
        match self.studio.studio_mode {
            StudioMode::TexturePaint3D => {
                let proj = anim_timeline::Slop3dProject {
                    tex_width: self.doc.width.clamp(64, 4096),
                    tex_height: self.doc.height.clamp(64, 4096),
                    model_source: self.model_3d_source.clone(),
                    mesh: self.mesh_3d.clone(),
                    camera: self.studio.camera_3d,
                    document: self.doc.clone(),
                };
                anim_timeline::encode_slop3d_project(&proj)
                    .map(|b| (collab_proto::CollabMode::Paint3D, b))
                    .map_err(|e| format!("3D snapshot encode failed: {e}"))
            }
            StudioMode::Canvas2D => {
                let proj = anim_timeline::SlopProject {
                    width: self.doc.width,
                    height: self.doc.height,
                    timeline: self.timeline.clone(),
                    frame_docs: self.snapshot_frame_docs(),
                    export_excluded: self.studio.export_excluded.clone(),
                    fonts: self.project_fonts.clone(),
                };
                anim_timeline::encode_slop_project(&proj)
                    .map(|b| (collab_proto::CollabMode::Canvas2D, b))
                    .map_err(|e| format!("2D snapshot encode failed: {e}"))
            }
        }
    }

    pub(super) fn handle_collab_actions(
        &mut self,
        host_room: bool,
        join_room: Option<String>,
        leave_room: bool,
        kick_peer: Option<collab_proto::PeerId>,
        set_locked: Option<bool>,
        reassign_layer: Option<(LayerId, collab_proto::PeerId)>,
    ) {
        if leave_room {
            self.collab.disconnect();
            self.set_status("Left collab room".to_string());
        }
        if host_room {
            match self.encode_collab_snapshot() {
                Ok((mode, snapshot_bytes)) => {
                    let mut existing_ids = Vec::new();
                    collect_layer_ids(&self.doc.layers, &mut existing_ids);
                    for fdoc in self.frame_docs.values() {
                        collect_layer_ids(&fdoc.layers, &mut existing_ids);
                    }
                    existing_ids.sort_unstable();
                    existing_ids.dedup();
                    let url = self.studio.preferences.collab_server_url.clone();
                    let lan = self.studio.preferences.collab_lan_fallback;
                    let name = self.studio.preferences.collab_display_name.clone();
                    self.collab.host_room(
                        &url,
                        lan,
                        name,
                        mode,
                        self.active_anim_frame,
                        existing_ids,
                        snapshot_bytes,
                    );
                    self.set_status("Creating collab room...".to_string());
                }
                Err(err) => self.set_status(err),
            }
        }
        if let Some(raw_code) = join_room {
            match collab_proto::RoomCode::parse(&raw_code) {
                Ok(code) => {
                    let url = self.studio.preferences.collab_server_url.clone();
                    let lan = self.studio.preferences.collab_lan_fallback;
                    let name = self.studio.preferences.collab_display_name.clone();
                    self.collab.join_room(&url, lan, code, name);
                    self.set_status(format!("Joining room {code}..."));
                }
                Err(_) => {
                    self.set_status("Enter a valid 6-digit hexadecimal room code".to_string());
                }
            }
        }
        if let Some(pid) = kick_peer {
            self.collab
                .send_host_command(collab_proto::HostCommand::Kick(pid));
        }
        if let Some(locked) = set_locked {
            self.collab
                .send_host_command(collab_proto::HostCommand::SetLocked(locked));
        }
        if let Some((lid, new_owner)) = reassign_layer {
            self.collab
                .send_host_command(collab_proto::HostCommand::ReassignLayer {
                    layer_id: lid.0,
                    new_owner,
                });
        }
    }

    pub(super) fn broadcast_layer_tiles(&self, layer_id: LayerId, coords: &[TileCoord]) {
        if !self.collab.is_connected() || coords.is_empty() {
            return;
        }
        let Some(layer) = self.doc.find_layer(layer_id) else {
            return;
        };
        let LayerKind::Raster(grid) = &layer.kind else {
            return;
        };
        let mut patches = Vec::with_capacity(coords.len());
        for &coord in coords {
            if let Ok(patch) = collab_proto::encode_tile_patch(coord, grid.get_tile(coord)) {
                patches.push(patch);
            }
        }
        if patches.is_empty() {
            return;
        }
        for chunk in chunk_tile_patches(patches, 384 * 1024, 64) {
            self.collab.send_op(collab_proto::CollabOp::TileDelta {
                frame: self.active_anim_frame,
                layer_id: layer_id.0,
                patches: chunk,
            });
        }
    }

    pub(super) fn poll_collab_events(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let events = self.collab.poll_events();
        for ev in events {
            match ev {
                crate::collab::CollabEvent::StatusChanged { status, message } => {
                    self.collab.status = status;
                    self.collab.status_line = message.clone();
                    self.set_status(message);
                }
                crate::collab::CollabEvent::Disconnected { reason } => {
                    self.collab.disconnect();
                    self.collab.status_line = reason.clone();
                    log::warn!("Collab disconnected: {reason}");
                    self.set_status(reason);
                }
                crate::collab::CollabEvent::Server(msg) => {
                    match &msg {
                        collab_proto::ServerMsg::RoomCreated {
                            peer_id, color_rgb, ..
                        } => {
                            let mut ids = Vec::new();
                            collect_layer_ids(&self.doc.layers, &mut ids);
                            for fdoc in self.frame_docs.values() {
                                collect_layer_ids(&fdoc.layers, &mut ids);
                            }
                            for id in ids {
                                self.collab.ownership.assign(id, *peer_id);
                            }
                            self.collab.peers = vec![collab_proto::PeerInfo {
                                id: *peer_id,
                                name: self.studio.preferences.collab_display_name.clone(),
                                role: collab_proto::CollabRole::Host,
                                color_rgb: *color_rgb,
                            }];
                        }
                        collab_proto::ServerMsg::RoomJoined {
                            mode,
                            active_frame,
                            assigned_layer_id,
                            snapshot_bytes,
                            ..
                        } => {
                            match mode {
                                collab_proto::CollabMode::Canvas2D => {
                                    match anim_timeline::decode_slop_project(snapshot_bytes) {
                                        Ok(proj) => {
                                            let mut frame_docs = proj.frame_docs;
                                            let doc = frame_docs
                                                .remove(active_frame)
                                                .unwrap_or_else(|| {
                                                    Document::new_clamped(proj.width, proj.height)
                                                });
                                            self.studio.studio_mode = StudioMode::Canvas2D;
                                            self.install_document_state(
                                                doc,
                                                proj.timeline,
                                                *active_frame,
                                                frame_docs,
                                                proj.fonts,
                                                ctx,
                                            );
                                        }
                                        Err(err) => {
                                            log::warn!(
                                                "Failed decoding collab 2D snapshot ({} bytes): {err}",
                                                snapshot_bytes.len()
                                            );
                                            self.set_status(format!(
                                                "Collab canvas snapshot failed to load: {err}"
                                            ));
                                        }
                                    }
                                }
                                collab_proto::CollabMode::Paint3D => {
                                    match anim_timeline::decode_slop3d_project(snapshot_bytes) {
                                        Ok(proj) => {
                                            self.studio.studio_mode = StudioMode::TexturePaint3D;
                                            self.mesh_3d = proj.mesh;
                                            self.model_3d_source = proj.model_source;
                                            if let Some(r3d) = ctx.ref_3d_gpu.as_deref_mut() {
                                                r3d.upload_mesh(ctx.device, &self.mesh_3d);
                                            }
                                            let tl = Timeline::new_clamped(1, 12.0);
                                            self.install_document_state(
                                                proj.document,
                                                tl,
                                                0,
                                                BTreeMap::new(),
                                                BTreeMap::new(),
                                                ctx,
                                            );
                                            self.tex_3d_paint_dirty = true;
                                        }
                                        Err(err) => {
                                            log::warn!(
                                                "Failed decoding collab 3D snapshot ({} bytes): {err}",
                                                snapshot_bytes.len()
                                            );
                                            self.set_status(format!(
                                                "Collab 3D snapshot failed to load: {err}"
                                            ));
                                        }
                                    }
                                }
                            }
                            if let Some(lid) = assigned_layer_id {
                                let layer_id = LayerId(*lid);
                                if self.doc.find_layer(layer_id).is_none() {
                                    let name = format!(
                                        "{}'s Layer",
                                        self.studio.preferences.collab_display_name
                                    );
                                    self.doc
                                        .layers
                                        .push(layer_psd::Layer::new_raster(layer_id, name));
                                }
                                self.doc.active_layer = layer_id;
                            }
                            self.recomposite_tiles(None, ctx);
                        }
                        collab_proto::ServerMsg::PeerJoined {
                            peer,
                            assigned_layer_id: Some(lid),
                        } => {
                            let layer_id = LayerId(*lid);
                            if self.doc.find_layer(layer_id).is_none() {
                                let name = format!("{}'s Layer", peer.name);
                                self.doc
                                    .layers
                                    .push(layer_psd::Layer::new_raster(layer_id, name));
                                self.recomposite_tiles(None, ctx);
                            }
                        }
                        collab_proto::ServerMsg::RequestSnapshot => {
                            if let Ok((_, bytes)) = self.encode_collab_snapshot() {
                                self.collab
                                    .send_snapshot_update(self.active_anim_frame, bytes);
                            }
                        }
                        collab_proto::ServerMsg::OpBroadcast { op, .. } => {
                            self.apply_remote_collab_op(op, ctx);
                        }
                        _ => {}
                    }
                    if let Some(toast) = self.collab.handle_server_bookkeeping(&msg) {
                        self.set_status(toast);
                    }
                }
            }
        }
    }

    pub(super) fn apply_remote_collab_op(
        &mut self,
        op: &collab_proto::CollabOp,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        match op {
            collab_proto::CollabOp::TileDelta {
                frame,
                layer_id,
                patches,
            } => {
                let target_doc = if *frame == self.active_anim_frame {
                    &mut self.doc
                } else if let Some(d) = self.frame_docs.get_mut(frame) {
                    d
                } else {
                    return;
                };
                if target_doc.find_layer(LayerId(*layer_id)).is_none() {
                    let inferred_name = self
                        .collab
                        .ownership
                        .owner_of(*layer_id)
                        .and_then(|pid| self.collab.peers.iter().find(|p| p.id == pid))
                        .map(|p| format!("{}'s Layer", p.name))
                        .unwrap_or_else(|| "Peer Layer".to_string());
                    target_doc.layers.push(layer_psd::Layer::new_raster(
                        LayerId(*layer_id),
                        inferred_name,
                    ));
                }
                let Some(layer) = target_doc.find_layer_mut(LayerId(*layer_id)) else {
                    return;
                };
                let LayerKind::Raster(grid) = &mut layer.kind else {
                    return;
                };
                let mut touched = Vec::with_capacity(patches.len());
                for patch in patches {
                    if collab_proto::apply_tile_patch(grid, patch).is_ok() {
                        touched.push(patch.coord);
                    }
                }
                if *frame == self.active_anim_frame && !touched.is_empty() {
                    self.recomposite_tiles(Some(&touched), ctx);
                    self.tex_3d_paint_dirty = true;
                }
            }
            collab_proto::CollabOp::Layer { frame, cmd } => {
                let is_active = *frame == self.active_anim_frame;
                let target_doc = if is_active {
                    &mut self.doc
                } else if let Some(d) = self.frame_docs.get_mut(frame) {
                    d
                } else {
                    return;
                };
                match cmd {
                    collab_proto::CollabLayerCmd::AddRaster { id, name } => {
                        if target_doc.find_layer(LayerId(*id)).is_none() {
                            target_doc
                                .layers
                                .push(layer_psd::Layer::new_raster(LayerId(*id), name.clone()));
                        }
                    }
                    collab_proto::CollabLayerCmd::Rename { id, new_name } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.name = new_name.clone();
                        }
                    }
                    collab_proto::CollabLayerCmd::ToggleVisible { id } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.visible = !l.visible;
                        }
                    }
                    collab_proto::CollabLayerCmd::ToggleClipping { id } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.clipping_mask = !l.clipping_mask;
                        }
                    }
                    collab_proto::CollabLayerCmd::ToggleAlphaLock { id } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.alpha_lock = !l.alpha_lock;
                        }
                    }
                    collab_proto::CollabLayerCmd::SetBlendMode { id, mode } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.blend_mode = *mode;
                        }
                    }
                    collab_proto::CollabLayerCmd::SetOpacity { id, opacity } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.opacity = opacity.clamp(0.0, 1.0);
                        }
                    }
                    collab_proto::CollabLayerCmd::SetAdjustment { id, correction } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id))
                            && let LayerKind::Adjustment(cur) = &mut l.kind
                        {
                            *cur = correction.clone();
                        }
                    }
                    collab_proto::CollabLayerCmd::Delete { id } => {
                        let _ = target_doc.remove_layer(LayerId(*id));
                    }
                    collab_proto::CollabLayerCmd::MoveRelative {
                        source,
                        target,
                        above,
                    } => {
                        target_doc.move_layer_relative(LayerId(*source), LayerId(*target), *above);
                    }
                    collab_proto::CollabLayerCmd::GroupOnto { source, target } => {
                        target_doc.group_layers(LayerId(*source), LayerId(*target));
                    }
                    collab_proto::CollabLayerCmd::MoveUp { id } => {
                        target_doc.move_layer_up(LayerId(*id));
                    }
                    collab_proto::CollabLayerCmd::MoveDown { id } => {
                        target_doc.move_layer_down(LayerId(*id));
                    }
                    collab_proto::CollabLayerCmd::AddGroup {
                        id,
                        child_id,
                        name,
                        child_name,
                    } => {
                        if target_doc.find_layer(LayerId(*id)).is_none() {
                            let child = layer_psd::Layer::new_raster(
                                LayerId(*child_id),
                                child_name.clone(),
                            );
                            target_doc.layers.push(layer_psd::Layer::new_group(
                                LayerId(*id),
                                name.clone(),
                                vec![child],
                            ));
                        }
                    }
                    collab_proto::CollabLayerCmd::AddAdjustment {
                        id,
                        name,
                        correction,
                    } => {
                        if target_doc.find_layer(LayerId(*id)).is_none() {
                            target_doc.layers.push(layer_psd::Layer::new_adjustment(
                                LayerId(*id),
                                name.clone(),
                                correction.clone(),
                            ));
                        }
                    }
                    collab_proto::CollabLayerCmd::MergeDown { id, merged_id } => {
                        if let Ok(outcome) = target_doc.merge_layer_down(LayerId(*id)) {
                            let new_id = LayerId(*merged_id);
                            if let Some(m) = target_doc.find_layer_mut(outcome.merged_id) {
                                m.id = new_id;
                            }
                            if target_doc.active_layer == outcome.merged_id {
                                target_doc.active_layer = new_id;
                            }
                        }
                    }
                    collab_proto::CollabLayerCmd::MergeGroup { id, merged_id } => {
                        if let Ok(outcome) = target_doc.merge_group(LayerId(*id)) {
                            let new_id = LayerId(*merged_id);
                            if let Some(m) = target_doc.find_layer_mut(outcome.merged_id) {
                                m.id = new_id;
                            }
                            if target_doc.active_layer == outcome.merged_id {
                                target_doc.active_layer = new_id;
                            }
                        }
                    }
                }
                if is_active {
                    self.recomposite_tiles(None, ctx);
                    self.tex_3d_paint_dirty = true;
                }
            }
            collab_proto::CollabOp::Timeline(top) => match top {
                collab_proto::CollabTimelineOp::ExtendTimeline => {
                    self.timeline.total_frames = self.timeline.total_frames.saturating_add(1);
                }
                collab_proto::CollabTimelineOp::SetFps { fps } => {
                    self.timeline.fps = fps.clamp(1.0, 60.0);
                }
                collab_proto::CollabTimelineOp::DeleteFrame { frame } => {
                    let _ = self.timeline.delete_frame(*frame);
                }
                collab_proto::CollabTimelineOp::AddKeyframe { frame } => {
                    if let Some(track) = self.timeline.tracks.first() {
                        let _ =
                            self.timeline
                                .add_cel(track.id, *frame, 1, Some(self.doc.active_layer));
                    }
                }
                collab_proto::CollabTimelineOp::AdjustHold { frame, delta } => {
                    if let Some(track) = self.timeline.tracks.first_mut()
                        && let Some(cel) = track
                            .cels
                            .iter_mut()
                            .find(|c| *frame >= c.start_frame && *frame <= c.end_frame())
                    {
                        cel.duration = (cel.duration as i32 + *delta).clamp(1, 120) as u32;
                    }
                }
            },
            collab_proto::CollabOp::Scene3d(sop) => match sop {
                collab_proto::CollabScene3dOp::SetPartVisible { index, visible } => {
                    if let Some(part) = self.mesh_3d.parts.get_mut(*index as usize) {
                        part.visible = *visible;
                    }
                }
                collab_proto::CollabScene3dOp::SetBlendshape { index, weight } => {
                    if let Some(bs) = self.mesh_3d.blendshapes.get_mut(*index as usize) {
                        bs.weight = *weight;
                    }
                }
                collab_proto::CollabScene3dOp::SetAoStrength { ao_strength } => {
                    self.studio.camera_3d.ao_strength = ao_strength.clamp(0.0, 1.0);
                }
            },
        }
    }
}
