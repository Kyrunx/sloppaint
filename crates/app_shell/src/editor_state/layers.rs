//! Layer command dispatch, metadata updates, tree reordering, and undo recording.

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

impl EditorState {
    pub(super) fn apply_layer_command(
        &mut self,
        cmd: LayerCommand,
        ctx: &mut EditorGpuCtx<'_>,
    ) -> bool {
        let frame = self.active_anim_frame;
        if self.collab.is_connected() {
            let target_id = match &cmd {
                LayerCommand::Rename { id, .. }
                | LayerCommand::ToggleClipping { id }
                | LayerCommand::ToggleAlphaLock { id }
                | LayerCommand::ToggleVisible { id }
                | LayerCommand::SetBlendMode { id, .. }
                | LayerCommand::SetOpacity { id, .. }
                | LayerCommand::SetAdjustment { id, .. }
                | LayerCommand::DeleteLayer { id }
                | LayerCommand::MoveUp { id }
                | LayerCommand::MoveDown { id }
                | LayerCommand::MergeDown { id }
                | LayerCommand::MergeGroup { id } => Some(*id),
                LayerCommand::MoveRelative { source, .. }
                | LayerCommand::GroupOnto { source, .. } => Some(*source),
                LayerCommand::AddRasterLayer
                | LayerCommand::AddGroup
                | LayerCommand::AddAdjustmentLayer { .. } => None,
            };
            if let Some(tid) = target_id
                && !self.collab.can_edit_layer(tid)
            {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
                return false;
            }
            if let LayerCommand::MergeDown { id } = &cmd
                && !self.collab.is_host()
                && let Some((parent_id, idx)) = self.doc.layer_parent_and_index(*id)
                && idx > 0
            {
                let lower_id = match parent_id {
                    None => self.doc.layers.get(idx - 1).map(|l| l.id),
                    Some(pid) => self.doc.find_layer(pid).and_then(|p| match &p.kind {
                        LayerKind::Group { children } => children.get(idx - 1).map(|l| l.id),
                        _ => None,
                    }),
                };
                if let Some(lid) = lower_id
                    && !self.collab.can_edit_layer(lid)
                {
                    self.set_status(
                        "Cannot merge onto a layer owned by another artist".to_string(),
                    );
                    return false;
                }
            }
        }
        match cmd {
            LayerCommand::Rename { id, new_name } => {
                let clean = new_name.trim().to_string();
                if clean.is_empty() {
                    return false;
                }
                let ok = self
                    .update_layer_meta(id, |layer| layer.name = clean.clone())
                    .1;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::Rename {
                            id: id.0,
                            new_name: clean,
                        },
                    });
                }
                ok
            }
            LayerCommand::ToggleClipping { id } => {
                let ok = self
                    .update_layer_meta(id, |layer| {
                        layer.clipping_mask = !layer.clipping_mask;
                    })
                    .0;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::ToggleClipping { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::ToggleAlphaLock { id } => {
                let ok = self
                    .update_layer_meta(id, |layer| {
                        layer.alpha_lock = !layer.alpha_lock;
                    })
                    .1;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::ToggleAlphaLock { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::ToggleVisible { id } => {
                let ok = self
                    .update_layer_meta(id, |layer| {
                        layer.visible = !layer.visible;
                    })
                    .0;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::ToggleVisible { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::SetBlendMode { id, mode } => {
                let ok = self
                    .update_layer_meta(id, |layer| {
                        layer.blend_mode = mode;
                    })
                    .0;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::SetBlendMode { id: id.0, mode },
                    });
                }
                ok
            }
            LayerCommand::SetOpacity {
                id,
                before,
                opacity,
                commit,
            } => {
                let clamped = opacity.clamp(0.0, 1.0);
                let Some(layer) = self.doc.find_layer_mut(id) else {
                    return false;
                };
                layer.opacity = clamped;
                if commit && (before - clamped).abs() > 1e-6 {
                    let after = layer.meta_snapshot();
                    let before_meta = layer_psd::LayerMetaSnapshot {
                        opacity: before.clamp(0.0, 1.0),
                        ..after.clone()
                    };
                    self.history.push_layer(LayerHistoryOp::SetMeta {
                        id,
                        before: before_meta,
                        after,
                    });
                    if self.collab.is_connected() {
                        self.collab.send_op(collab_proto::CollabOp::Layer {
                            frame,
                            cmd: collab_proto::CollabLayerCmd::SetOpacity {
                                id: id.0,
                                opacity: clamped,
                            },
                        });
                    }
                }
                self.autosave_dirty = true;
                true
            }
            LayerCommand::SetAdjustment {
                id,
                before,
                correction,
                commit,
            } => {
                let Some(layer) = self.doc.find_layer_mut(id) else {
                    return false;
                };
                let LayerKind::Adjustment(cur) = &mut layer.kind else {
                    return false;
                };
                *cur = correction;
                let adj_changed = commit && before != *cur;
                if adj_changed {
                    let sent = cur.clone();
                    let after = layer.meta_snapshot();
                    let before_meta = layer_psd::LayerMetaSnapshot {
                        adjustment: Some(before),
                        ..after.clone()
                    };
                    self.history.push_layer(LayerHistoryOp::SetMeta {
                        id,
                        before: before_meta,
                        after,
                    });
                    if self.collab.is_connected() {
                        self.collab.send_op(collab_proto::CollabOp::Layer {
                            frame,
                            cmd: collab_proto::CollabLayerCmd::SetAdjustment {
                                id: id.0,
                                correction: sent,
                            },
                        });
                    }
                }
                self.autosave_dirty = true;
                true
            }
            LayerCommand::AddRasterLayer => {
                let prev_active = self.doc.active_layer;
                let n = self.doc.layers.len() + 1;
                let name = format!("Layer {n}");
                let id = if let Some(cid) = self.collab.alloc_layer_id() {
                    self.doc
                        .layers
                        .push(layer_psd::Layer::new_raster(cid, name.clone()));
                    self.doc.active_layer = cid;
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::AddRaster { id: cid.0, name },
                    });
                    cid
                } else {
                    self.doc.add_raster_layer(name)
                };
                self.record_inserted_layer(id, prev_active, id);
                true
            }
            LayerCommand::AddGroup => {
                let prev_active = self.doc.active_layer;
                let n = self.doc.layers.len() + 1;
                let gname = format!("Group {n}");
                let cname = format!("Group Layer {n}");
                let (grp_id, child_id) = if let (Some(gid), Some(cid)) =
                    (self.collab.alloc_layer_id(), self.collab.alloc_layer_id())
                {
                    let child = layer_psd::Layer::new_raster(cid, cname.clone());
                    self.doc.layers.push(layer_psd::Layer::new_group(
                        gid,
                        gname.clone(),
                        vec![child],
                    ));
                    self.doc.active_layer = cid;
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::AddGroup {
                            id: gid.0,
                            child_id: cid.0,
                            name: gname,
                            child_name: cname,
                        },
                    });
                    (gid, cid)
                } else {
                    let cid = self.doc.alloc_id();
                    let child = layer_psd::Layer::new_raster(cid, cname);
                    let gid = self.doc.add_group(gname, vec![child]);
                    self.doc.active_layer = cid;
                    (gid, cid)
                };
                self.record_inserted_layer(grp_id, prev_active, child_id);
                true
            }
            LayerCommand::AddAdjustmentLayer { name, correction } => {
                let prev_active = self.doc.active_layer;
                let id = if let Some(aid) = self.collab.alloc_layer_id() {
                    self.doc.layers.push(layer_psd::Layer::new_adjustment(
                        aid,
                        name.clone(),
                        correction.clone(),
                    ));
                    self.doc.active_layer = aid;
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::AddAdjustment {
                            id: aid.0,
                            name,
                            correction,
                        },
                    });
                    aid
                } else {
                    self.doc.add_adjustment_layer(name, correction)
                };
                self.doc.active_layer = id;
                self.record_inserted_layer(id, prev_active, id);
                true
            }
            LayerCommand::DeleteLayer { id } => {
                if self.text_session.is_some()
                    || self.floating_transform.is_some()
                    || self.active_brush.is_some()
                    || self.active_tool_session.is_some()
                {
                    self.cancel_or_end_active_input(ctx);
                }
                let prev_active = self.doc.active_layer;
                let Some((parent_id, index)) = self.doc.layer_parent_and_index(id) else {
                    return false;
                };
                match self.doc.remove_layer(id) {
                    Ok(removed) => {
                        self.history.push_layer(LayerHistoryOp::RemoveLayer {
                            parent_id,
                            index,
                            layer: removed,
                            prev_active,
                        });
                        if self.collab.is_connected() {
                            self.collab.send_op(collab_proto::CollabOp::Layer {
                                frame,
                                cmd: collab_proto::CollabLayerCmd::Delete { id: id.0 },
                            });
                        }
                        self.autosave_dirty = true;
                        true
                    }
                    Err(e) => {
                        self.set_status(format!("Cannot delete: {e}"));
                        false
                    }
                }
            }
            LayerCommand::MoveRelative {
                source,
                target,
                above,
            } => {
                let ok =
                    self.apply_tree_reorder(|doc| doc.move_layer_relative(source, target, above));
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::MoveRelative {
                            source: source.0,
                            target: target.0,
                            above,
                        },
                    });
                }
                ok
            }
            LayerCommand::GroupOnto { source, target } => {
                let ok = self.apply_tree_reorder(|doc| doc.group_layers(source, target));
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::GroupOnto {
                            source: source.0,
                            target: target.0,
                        },
                    });
                }
                ok
            }
            LayerCommand::MoveUp { id } => {
                let ok = self.apply_tree_reorder(|doc| doc.move_layer_up(id));
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::MoveUp { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::MoveDown { id } => {
                let ok = self.apply_tree_reorder(|doc| doc.move_layer_down(id));
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::MoveDown { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::MergeDown { id } => {
                if self.text_session.is_some()
                    || self.floating_transform.is_some()
                    || self.active_brush.is_some()
                    || self.active_tool_session.is_some()
                {
                    self.cancel_or_end_active_input(ctx);
                }
                match self.doc.merge_layer_down(id) {
                    Ok(mut outcome) => {
                        if let Some(cid) = self.collab.alloc_layer_id() {
                            if let Some(m) = self.doc.find_layer_mut(outcome.merged_id) {
                                m.id = cid;
                            }
                            if self.doc.active_layer == outcome.merged_id {
                                self.doc.active_layer = cid;
                            }
                            outcome.merged_id = cid;
                            self.collab.send_op(collab_proto::CollabOp::Layer {
                                frame,
                                cmd: collab_proto::CollabLayerCmd::MergeDown {
                                    id: id.0,
                                    merged_id: cid.0,
                                },
                            });
                        }
                        let after = self
                            .doc
                            .find_layer(outcome.merged_id)
                            .cloned()
                            .into_iter()
                            .collect();
                        self.history.push_layer(LayerHistoryOp::ReplaceLayers {
                            parent_id: outcome.parent_id,
                            index: outcome.index,
                            before: outcome.removed,
                            after,
                            before_active: outcome.prev_active,
                            after_active: outcome.merged_id,
                        });
                        self.autosave_dirty = true;
                        self.set_status("Merged layer down.".to_string());
                        true
                    }
                    Err(e) => {
                        self.set_status(format!("Cannot merge: {e}"));
                        false
                    }
                }
            }
            LayerCommand::MergeGroup { id } => {
                if self.text_session.is_some()
                    || self.floating_transform.is_some()
                    || self.active_brush.is_some()
                    || self.active_tool_session.is_some()
                {
                    self.cancel_or_end_active_input(ctx);
                }
                match self.doc.merge_group(id) {
                    Ok(mut outcome) => {
                        self.studio.view.collapsed_groups.remove(&id);
                        if let Some(cid) = self.collab.alloc_layer_id() {
                            if let Some(m) = self.doc.find_layer_mut(outcome.merged_id) {
                                m.id = cid;
                            }
                            if self.doc.active_layer == outcome.merged_id {
                                self.doc.active_layer = cid;
                            }
                            outcome.merged_id = cid;
                            self.collab.send_op(collab_proto::CollabOp::Layer {
                                frame,
                                cmd: collab_proto::CollabLayerCmd::MergeGroup {
                                    id: id.0,
                                    merged_id: cid.0,
                                },
                            });
                        }
                        let after = self
                            .doc
                            .find_layer(outcome.merged_id)
                            .cloned()
                            .into_iter()
                            .collect();
                        self.history.push_layer(LayerHistoryOp::ReplaceLayers {
                            parent_id: outcome.parent_id,
                            index: outcome.index,
                            before: outcome.removed,
                            after,
                            before_active: outcome.prev_active,
                            after_active: outcome.merged_id,
                        });
                        self.autosave_dirty = true;
                        self.set_status("Merged group into raster layer.".to_string());
                        true
                    }
                    Err(e) => {
                        self.set_status(format!("Cannot merge group: {e}"));
                        false
                    }
                }
            }
        }
    }

    pub(super) fn update_layer_meta(
        &mut self,
        id: LayerId,
        mutate: impl FnOnce(&mut layer_psd::Layer),
    ) -> (bool, bool) {
        let Some(layer) = self.doc.find_layer_mut(id) else {
            return (false, false);
        };
        let before = layer.meta_snapshot();
        mutate(layer);
        let after = layer.meta_snapshot();
        if before == after {
            return (false, false);
        }
        self.history
            .push_layer(LayerHistoryOp::SetMeta { id, before, after });
        self.autosave_dirty = true;
        (true, true)
    }

    pub(super) fn record_inserted_layer(
        &mut self,
        inserted_id: LayerId,
        prev_active: LayerId,
        next_active: LayerId,
    ) {
        if let Some((parent_id, index)) = self.doc.layer_parent_and_index(inserted_id)
            && let Some(layer) = self.doc.find_layer(inserted_id).cloned()
        {
            self.history.push_layer(LayerHistoryOp::InsertLayer {
                parent_id,
                index,
                layer,
                prev_active,
                next_active,
            });
            self.autosave_dirty = true;
        }
    }

    pub(super) fn apply_tree_reorder(
        &mut self,
        mutate: impl FnOnce(&mut Document) -> bool,
    ) -> bool {
        let before = self.doc.outline();
        let before_active = self.doc.active_layer;
        if !mutate(&mut self.doc) {
            return false;
        }
        let after = self.doc.outline();
        let after_active = self.doc.active_layer;
        self.history.push_layer(LayerHistoryOp::ReorderTree {
            before,
            after,
            before_active,
            after_active,
        });
        self.autosave_dirty = true;
        true
    }
}
