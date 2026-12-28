//! Layers panel, drag-and-drop reorder, context menu, thumbnails, and blend mode tags.

#![allow(unused_imports)]

use ::rulers_3d::{GuideKind, Mesh3D, PerspectiveMode, SymmetryMode};
use anim_timeline::{OnionStepMode, PlaybackLoopMode, SpriteSheetLayout, Timeline};
use brush_io::{BrushSourceFormat, SmoothingMode};
use glam::Vec3;
use layer_psd::{BlendMode, Document, Layer, LayerId, LayerKind, ValueCorrection};
use paint_core::TileGrid;
use paint_pigment::{LinearRgba, MixMode};

use crate::native_dialog::{DialogKind, DialogMode};
use crate::profiling::ProfilerSnapshot;
use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;
use std::path::PathBuf;
use tools_engine::{
    LiquifyMode, SelectShape, SelectionMask, SelectionOp, SmudgeMixMode, TextAlign, ToolKind,
};

// ── Design Tokens (sloppaint dark glassmorphism) ─────────────────────────────────────────────────

use super::*;

pub(super) fn draw_layers_card(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    draw_layers_card_sized_ex(ui, state, doc, actions, 140.0, false);
}

pub(super) fn draw_layers_card_sized_ex(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
    scroll_max_h: f32,
    allow_dock_controls: bool,
) {
    glass_card_frame()
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            draw_layers_card_contents(ui, state, doc, actions, scroll_max_h, allow_dock_controls);
        });
}

pub(super) fn draw_layers_card_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
    scroll_max_h: f32,
    allow_dock_controls: bool,
) {
    let card_w = ui.available_width().clamp(212.0, 240.0);
    ui.set_width(card_w);
    ui.spacing_mut().item_spacing.y = 5.0;
    ui.horizontal(|ui| {
        ui.label(brand_rich("Layers", 14.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if allow_dock_controls {
                draw_right_panel_mode_controls(ui, &mut state.view.layers_panel_mode, "Layers");
            }
            if ui
                .selectable_label(doc.value_check_overlay, "Gray")
                .on_hover_text("Toggle grayscale value check")
                .clicked()
            {
                doc.value_check_overlay = !doc.value_check_overlay;
                actions.recomposite_all = true;
            }
        });
    });

    // Active Blend Mode + Clip toggle + Opacity row matching mockup header above layer rows.
    if let Some(layer) = doc.find_layer(doc.active_layer) {
        let mut selected_blend = layer.blend_mode;
        ui.horizontal(|ui| {
            let combo_w = (ui.available_width() - 44.0).max(110.0);
            egui::ComboBox::from_id_salt("sloppaint_layer_blend")
                .width(combo_w)
                .selected_text(format!("{:?}", selected_blend))
                .show_ui(ui, |ui| {
                    for mode in all_blend_modes() {
                        ui.selectable_value(&mut selected_blend, mode, format!("{mode:?}"));
                    }
                });
            if ui
                .selectable_label(layer.clipping_mask, "Clip")
                .on_hover_text("Toggle clipping mask onto the layer or group below")
                .clicked()
            {
                actions
                    .layer_commands
                    .push(LayerCommand::ToggleClipping { id: layer.id });
            }
        });
        if selected_blend != layer.blend_mode {
            actions.layer_commands.push(LayerCommand::SetBlendMode {
                id: layer.id,
                mode: selected_blend,
            });
        }

        let mut op = layer.opacity;
        let op_resp = ui.add(
            egui::Slider::new(&mut op, 0.0..=1.0)
                .text("Opacity")
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
        );
        if op_resp.drag_started() {
            state.view.layer_opacity_drag = Some((layer.id, layer.opacity));
        }
        if op_resp.changed() {
            let before = state
                .view
                .layer_opacity_drag
                .filter(|(id, _)| *id == layer.id)
                .map_or(layer.opacity, |(_, b)| b);
            let commit = !op_resp.dragged();
            if commit {
                state.view.layer_opacity_drag = None;
            }
            actions.layer_commands.push(LayerCommand::SetOpacity {
                id: layer.id,
                before,
                opacity: op,
                commit,
            });
        } else if op_resp.drag_stopped()
            && let Some((drag_id, before)) = state.view.layer_opacity_drag.take()
            && drag_id == layer.id
        {
            actions.layer_commands.push(LayerCommand::SetOpacity {
                id: layer.id,
                before,
                opacity: layer.opacity,
                commit: true,
            });
        }
    }

    ui.add_space(2.0);
    let mut active = doc.active_layer;
    let ctx = ui.ctx().clone();
    let doc_size = state.readback().document_size();
    let ptr_pos = ctx.input(|i| i.pointer.interact_pos());
    let ptr_down = ctx.input(|i| i.pointer.any_down());
    let sec_clicked = ctx.input(|i| i.pointer.secondary_clicked());
    let compact_ui = state
        .view
        .mobile_compact_ui
        .unwrap_or_else(|| ctx.content_rect().width() < 900.0);
    let mut drag_ui = LayerDragUiState {
        drag_source: state.view.layer_drag_source,
        pending_drop: None,
        open_context: None,
        toggle_visible: None,
        toggle_collapse: None,
        collapsed_groups: state.view.collapsed_groups.clone(),
        compact_ui,
        ptr_pos,
        sec_clicked,
        collab_connected: state.collab.status == crate::collab::CollabStatus::Connected,
        collab_is_guest: state.collab.role == Some(collab_proto::CollabRole::Guest),
        collab_self_peer_id: state.collab.self_peer_id,
        collab_ownership: state.collab.ownership.clone(),
    };
    let export_excluded = &mut state.export_excluded;
    egui::ScrollArea::vertical()
        .max_height(scroll_max_h)
        .id_salt("sloppaint_layers_scroll")
        .scroll_source(egui::scroll_area::ScrollSource::ALL)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
            draw_layer_rows(
                &ctx,
                doc_size,
                ui,
                &doc.layers,
                0,
                &mut active,
                export_excluded,
                false,
                &mut drag_ui,
            );
        });
    doc.active_layer = active;
    if let Some(vis_id) = drag_ui.toggle_visible {
        actions
            .layer_commands
            .push(LayerCommand::ToggleVisible { id: vis_id });
    }
    if let Some(grp_id) = drag_ui.toggle_collapse
        && !state.view.collapsed_groups.remove(&grp_id)
    {
        state.view.collapsed_groups.insert(grp_id);
    }
    state.view.layer_drag_source = drag_ui.drag_source;
    if let Some((ctx_id, ctx_pos)) = drag_ui.open_context {
        let frame_nr = ctx.cumulative_frame_nr();
        state.view.layer_context_menu = Some((ctx_id, ctx_pos, frame_nr));
        state.view.layer_rename_target = None;
        doc.active_layer = ctx_id;
    }
    if let Some(src_id) = state.view.layer_drag_source {
        if let Some(pos) = ptr_pos
            && ptr_down
        {
            let src_name = doc
                .find_layer(src_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "Layer".to_string());
            let badge = match drag_ui.pending_drop {
                Some(LayerDropZone::GroupOnto(tid)) => {
                    let tname = doc
                        .find_layer(tid)
                        .map(|l| l.name.as_str())
                        .unwrap_or("Layer");
                    format!("+ Group '{src_name}' onto '{tname}'")
                }
                Some(LayerDropZone::Above(_)) | Some(LayerDropZone::Below(_)) => {
                    format!("Reorder '{src_name}'")
                }
                None => format!("Dragging '{src_name}'"),
            };
            egui::Area::new(egui::Id::unique("sloppaint_layer_drag_pill"))
                .fixed_pos(egui::pos2(pos.x + 14.0, pos.y + 10.0))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style())
                        .fill(BG_CARD)
                        .stroke(egui::Stroke::new(1.2, ACCENT_VIOLET))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(badge).size(11.5).color(TEXT_PRIMARY));
                        });
                });
        } else {
            if let Some(zone) = drag_ui.pending_drop {
                match zone {
                    LayerDropZone::Above(target_id) => {
                        actions.layer_commands.push(LayerCommand::MoveRelative {
                            source: src_id,
                            target: target_id,
                            above: true,
                        });
                    }
                    LayerDropZone::Below(target_id) => {
                        actions.layer_commands.push(LayerCommand::MoveRelative {
                            source: src_id,
                            target: target_id,
                            above: false,
                        });
                    }
                    LayerDropZone::GroupOnto(target_id) => {
                        actions.layer_commands.push(LayerCommand::GroupOnto {
                            source: src_id,
                            target: target_id,
                        });
                    }
                }
            }
            state.view.layer_drag_source = None;
        }
    }

    ui.separator();
    ui.horizontal(|ui| {
        if ui
            .small_button("+L")
            .on_hover_text("Add raster layer")
            .clicked()
        {
            actions.layer_commands.push(LayerCommand::AddRasterLayer);
        }
        if ui
            .small_button("+Grp")
            .on_hover_text("Add layer group")
            .clicked()
        {
            actions.layer_commands.push(LayerCommand::AddGroup);
        }
        if ui
            .small_button("+Adj")
            .on_hover_text("Add Brightness/Contrast layer")
            .clicked()
        {
            actions
                .layer_commands
                .push(LayerCommand::AddAdjustmentLayer {
                    name: "B/C Adj".to_string(),
                    correction: ValueCorrection::BrightnessContrast {
                        brightness: 0.0,
                        contrast: 0.15,
                    },
                });
        }
        let active_is_group = doc
            .find_layer(doc.active_layer)
            .is_some_and(|l| matches!(l.kind, LayerKind::Group { .. }));
        let can_merge = active_is_group
            || doc
                .layer_parent_and_index(doc.active_layer)
                .is_some_and(|(_, idx)| idx > 0);
        if ui
            .add_enabled(can_merge, egui::Button::new("Mrg").small())
            .on_hover_text(if active_is_group {
                "Merge group into a single raster layer"
            } else {
                "Merge active layer down onto layer below"
            })
            .clicked()
        {
            if active_is_group {
                actions.layer_commands.push(LayerCommand::MergeGroup {
                    id: doc.active_layer,
                });
            } else {
                actions.layer_commands.push(LayerCommand::MergeDown {
                    id: doc.active_layer,
                });
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("v")
                .on_hover_text("Move layer down")
                .clicked()
            {
                actions.layer_commands.push(LayerCommand::MoveDown {
                    id: doc.active_layer,
                });
            }
            if ui
                .small_button("^")
                .on_hover_text("Move layer up")
                .clicked()
            {
                actions.layer_commands.push(LayerCommand::MoveUp {
                    id: doc.active_layer,
                });
            }
        });
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LayerDropZone {
    Above(LayerId),
    GroupOnto(LayerId),
    Below(LayerId),
}

pub(super) struct LayerDragUiState {
    drag_source: Option<LayerId>,
    pending_drop: Option<LayerDropZone>,
    open_context: Option<(LayerId, [f32; 2])>,
    toggle_visible: Option<LayerId>,
    toggle_collapse: Option<LayerId>,
    collapsed_groups: HashSet<LayerId>,
    compact_ui: bool,
    ptr_pos: Option<egui::Pos2>,
    sec_clicked: bool,
    collab_connected: bool,
    collab_is_guest: bool,
    collab_self_peer_id: Option<collab_proto::PeerId>,
    collab_ownership: collab_proto::LayerOwnershipMap,
}

pub(super) fn state_collab_connected(drag_ui: &LayerDragUiState) -> bool {
    drag_ui.collab_connected
}

pub(super) fn classify_layer_drop_zone(
    row_rect: egui::Rect,
    ptr_y: f32,
    target_id: LayerId,
) -> LayerDropZone {
    let h = row_rect.height().max(1.0);
    let rel_y = ((ptr_y - row_rect.top()) / h).clamp(0.0, 1.0);
    if rel_y < 0.28 {
        LayerDropZone::Above(target_id)
    } else if rel_y > 0.72 {
        LayerDropZone::Below(target_id)
    } else {
        LayerDropZone::GroupOnto(target_id)
    }
}

pub(super) fn draw_layer_grip_handle(ui: &mut egui::Ui, id: LayerId) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(12.0, 20.0), egui::Sense::click_and_drag());
    if ui.is_rect_visible(rect) {
        let col = if resp.hovered() || resp.dragged() {
            ACCENT_VIOLET
        } else {
            TEXT_MUTED
        };
        let p = ui.painter();
        let c = rect.center();
        for row in [-4.5f32, 0.0, 4.5] {
            for col_dx in [-2.2f32, 2.2] {
                p.circle_filled(egui::pos2(c.x + col_dx, c.y + row), 1.15, col);
            }
        }
    }
    let _ = id;
    resp
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_layer_rows(
    ctx: &egui::Context,
    doc_size: [u32; 2],
    ui: &mut egui::Ui,
    layers: &[Layer],
    indent: usize,
    active: &mut LayerId,
    export_excluded: &mut HashSet<LayerId>,
    parent_export_excluded: bool,
    drag_ui: &mut LayerDragUiState,
) {
    for layer in layers.iter().rev() {
        let is_selected = layer.id == *active;
        let is_dragging_self = drag_ui.drag_source == Some(layer.id);
        let self_excluded = export_excluded.contains(&layer.id);
        let effectively_excluded = parent_export_excluded || self_excluded;
        let row_fill = if is_dragging_self {
            BG_WELL
        } else if is_selected {
            ACCENT_SOFT
        } else {
            BG_CARD_ALT
        };
        let row_stroke = if is_selected {
            egui::Stroke::new(1.0, ACCENT_VIOLET)
        } else {
            egui::Stroke::new(0.8, BORDER_CARD)
        };
        let frame_resp = egui::Frame::new()
            .fill(row_fill)
            .stroke(row_stroke)
            .corner_radius(egui::CornerRadius::same(RADIUS_INNER))
            .inner_margin(egui::Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if indent > 0 {
                        ui.add_space((indent * 10) as f32);
                    }
                    let grip_resp = draw_layer_grip_handle(ui, layer.id)
                        .on_hover_text("Drag to reorder or drop onto another layer to group");
                    if grip_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    let is_group = matches!(layer.kind, LayerKind::Group { .. });
                    let is_collapsed = is_group && drag_ui.collapsed_groups.contains(&layer.id);
                    if is_group {
                        let arrow = if is_collapsed { "▸" } else { "▾" };
                        let tip = if is_collapsed {
                            "Expand group"
                        } else {
                            "Minimize group"
                        };
                        if ui
                            .add(
                                egui::Button::new(egui::RichText::new(arrow).size(11.0))
                                    .frame(false)
                                    .min_size(egui::vec2(16.0, 18.0)),
                            )
                            .on_hover_text(tip)
                            .clicked()
                        {
                            drag_ui.toggle_collapse = Some(layer.id);
                        }
                    }

                    // Thumbnail (checkerboard + sampled TileGrid preview).
                    let thumb_rect = paint_layer_thumbnail(ctx, doc_size, ui, layer);
                    let thumb_resp = ui.interact(
                        thumb_rect,
                        ui.make_persistent_id(("lthumb", layer.id.0)),
                        egui::Sense::click_and_drag(),
                    );
                    if thumb_resp.clicked() {
                        *active = layer.id;
                    }
                    if thumb_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    let clip_prefix = if layer.clipping_mask { "↳ " } else { "" };
                    let kind_prefix = match &layer.kind {
                        LayerKind::Raster(_) => "",
                        LayerKind::Group { .. } => "[G] ",
                        LayerKind::Adjustment(_) => "[Adj] ",
                    };
                    let lock_tag = if layer.alpha_lock { " [L]" } else { "" };
                    let blend_tag = if layer.blend_mode != BlendMode::Normal {
                        format!(" [{}]", short_blend_tag(layer.blend_mode))
                    } else {
                        String::new()
                    };
                    let count_tag = match &layer.kind {
                        LayerKind::Group { children } if is_collapsed => {
                            format!(" ({})", children.len())
                        }
                        _ => String::new(),
                    };
                    let label = format!(
                        "{clip_prefix}{kind_prefix}{}{count_tag}{blend_tag}{lock_tag}",
                        layer.name
                    );
                    if state_collab_connected(drag_ui)
                        && let Some(owner_pid) = drag_ui.collab_ownership.owner_of(layer.id.0)
                    {
                        let col_rgb = collab_proto::peer_color_rgb(owner_pid);
                        let col = egui::Color32::from_rgb(col_rgb[0], col_rgb[1], col_rgb[2]);
                        let is_locked_for_guest = drag_ui.collab_is_guest
                            && drag_ui.collab_self_peer_id != Some(owner_pid);
                        let (dot_rect, dot_resp) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot_rect.center(), 3.2, col);
                        if is_locked_for_guest {
                            ui.painter().circle_stroke(
                                dot_rect.center(),
                                3.8,
                                egui::Stroke::new(0.8, TEXT_MUTED),
                            );
                        }
                        dot_resp.on_hover_text(if is_locked_for_guest {
                            "Owned by another artist (read-only)"
                        } else {
                            "Collab layer owner"
                        });
                    }
                    let label_sense = if drag_ui.compact_ui {
                        egui::Sense::click()
                    } else {
                        egui::Sense::click_and_drag()
                    };
                    let label_resp = ui.add(egui::Label::new(label).truncate().sense(label_sense));
                    if label_resp.clicked() {
                        *active = layer.id;
                    }
                    if label_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if eye_toggle_button(ui, layer.visible)
                            .on_hover_text("Toggle layer visibility")
                            .clicked()
                        {
                            drag_ui.toggle_visible = Some(layer.id);
                        }
                        let exp_included = !effectively_excluded;
                        let exp_resp = ui
                            .add(
                                egui::Button::new(egui::RichText::new("E").size(10.5).color(
                                    if exp_included {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_MUTED
                                    },
                                ))
                                .fill(if exp_included {
                                    ACCENT_SOFT
                                } else {
                                    egui::Color32::TRANSPARENT
                                })
                                .min_size(egui::vec2(22.0, 22.0)),
                            )
                            .on_hover_text(if parent_export_excluded {
                                "Excluded from ZIP export by parent group"
                            } else if self_excluded {
                                "Excluded from ZIP export (click to include)"
                            } else {
                                "Included in ZIP export (click to exclude)"
                            });
                        if exp_resp.clicked() && !parent_export_excluded {
                            if self_excluded {
                                export_excluded.remove(&layer.id);
                            } else {
                                export_excluded.insert(layer.id);
                            }
                        }
                    });

                    let any_click =
                        grip_resp.clicked() || thumb_resp.clicked() || label_resp.clicked();
                    let any_dbl = grip_resp.double_clicked()
                        || thumb_resp.double_clicked()
                        || label_resp.double_clicked();
                    let any_sec = grip_resp.secondary_clicked()
                        || thumb_resp.secondary_clicked()
                        || label_resp.secondary_clicked();
                    (any_click, any_dbl, any_sec)
                })
                .inner
            });

        let row_rect = frame_resp.response.rect;
        let (any_click, any_dbl, any_sec) = frame_resp.inner;
        let row_sec =
            drag_ui.sec_clicked && drag_ui.ptr_pos.is_some_and(|pos| row_rect.contains(pos));

        let mut touch_dbl = false;
        if any_click {
            let now = ctx.input(|i| i.time);
            let tap_pos = drag_ui.ptr_pos.unwrap_or(row_rect.center());
            let tap_id = egui::Id::unique("sloppaint_layer_tap");
            let prev: Option<(u64, f64, [f32; 2])> = ctx.data(|d| d.get_temp(tap_id));
            if let Some((pid, pt, pxy)) = prev
                && pid == layer.id.0
                && (now - pt) <= 0.45
                && tap_pos.distance(egui::pos2(pxy[0], pxy[1])) <= 32.0
            {
                touch_dbl = true;
                ctx.data_mut(|d| d.remove_temp::<(u64, f64, [f32; 2])>(tap_id));
            } else {
                ctx.data_mut(|d| d.insert_temp(tap_id, (layer.id.0, now, [tap_pos.x, tap_pos.y])));
            }
        }

        if any_sec || row_sec || any_dbl || touch_dbl {
            let pos = drag_ui.ptr_pos.unwrap_or(row_rect.center());
            drag_ui.open_context = Some((layer.id, [pos.x, pos.y]));
            drag_ui.drag_source = None;
        }

        if let Some(src_id) = drag_ui.drag_source
            && src_id != layer.id
            && let Some(pos) = drag_ui.ptr_pos
            && row_rect.contains(pos)
        {
            let zone = classify_layer_drop_zone(row_rect, pos.y, layer.id);
            drag_ui.pending_drop = Some(zone);
            let p = ui.painter();
            match zone {
                LayerDropZone::Above(_) => {
                    let y = row_rect.top();
                    p.line_segment(
                        [
                            egui::pos2(row_rect.left() + 4.0, y),
                            egui::pos2(row_rect.right() - 4.0, y),
                        ],
                        egui::Stroke::new(2.5, ACCENT_VIOLET),
                    );
                    p.circle_filled(egui::pos2(row_rect.left() + 4.0, y), 3.5, ACCENT_VIOLET);
                }
                LayerDropZone::Below(_) => {
                    let y = row_rect.bottom();
                    p.line_segment(
                        [
                            egui::pos2(row_rect.left() + 4.0, y),
                            egui::pos2(row_rect.right() - 4.0, y),
                        ],
                        egui::Stroke::new(2.5, ACCENT_VIOLET),
                    );
                    p.circle_filled(egui::pos2(row_rect.left() + 4.0, y), 3.5, ACCENT_VIOLET);
                }
                LayerDropZone::GroupOnto(_) => {
                    p.rect_filled(
                        row_rect,
                        egui::CornerRadius::same(RADIUS_INNER),
                        drop_highlight_fill(),
                    );
                    p.rect_stroke(
                        row_rect,
                        egui::CornerRadius::same(RADIUS_INNER),
                        egui::Stroke::new(2.0, ACCENT_INDIGO),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }

        if let LayerKind::Group { children } = &layer.kind
            && !drag_ui.collapsed_groups.contains(&layer.id)
        {
            draw_layer_rows(
                ctx,
                doc_size,
                ui,
                children,
                indent + 1,
                active,
                export_excluded,
                effectively_excluded,
                drag_ui,
            );
        }
    }
}

pub(super) fn draw_layer_context_menu(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let Some((target_id, anchor_xy, opened_frame)) = state.view.layer_context_menu else {
        return;
    };
    let Some((layer_name, is_locked, is_clipped, is_group)) = doc.find_layer(target_id).map(|l| {
        (
            l.name.clone(),
            l.alpha_lock,
            l.clipping_mask,
            matches!(l.kind, LayerKind::Group { .. }),
        )
    }) else {
        state.view.layer_context_menu = None;
        state.view.layer_rename_target = None;
        return;
    };
    let can_merge_down = doc
        .layer_parent_and_index(target_id)
        .is_some_and(|(_, idx)| idx > 0);
    let is_collapsed = is_group && state.view.collapsed_groups.contains(&target_id);

    let screen = ctx.content_rect();
    let menu_w = 186.0f32;
    let menu_h = 205.0f32;
    let x = anchor_xy[0].clamp(
        screen.left() + 8.0,
        (screen.right() - menu_w - 8.0).max(8.0),
    );
    let y = anchor_xy[1].clamp(
        screen.top() + 8.0,
        (screen.bottom() - menu_h - 8.0).max(8.0),
    );

    let mut close_menu = false;
    let resp = popup_frame(
        ctx,
        "sloppaint_layer_context_menu",
        egui::pos2(x, y),
        menu_w - 16.0,
        |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(&layer_name).strong().size(12.5))
                        .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("x").clicked() {
                        close_menu = true;
                    }
                });
            });
            ui.separator();

            let is_renaming = state
                .view
                .layer_rename_target
                .as_ref()
                .is_some_and(|(id, _)| *id == target_id);
            if is_renaming {
                let mut commit_name: Option<String> = None;
                let mut cancel_rename = false;
                if let Some((_, buf)) = &mut state.view.layer_rename_target {
                    let edit_resp = ui.add(
                        egui::TextEdit::singleline(buf)
                            .desired_width(ui.available_width() - 12.0)
                            .hint_text("Layer name"),
                    );
                    edit_resp.request_focus();
                    let mut commit =
                        edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if ui.small_button("OK").clicked() {
                            commit = true;
                        }
                        if ui.small_button("Cancel").clicked() {
                            cancel_rename = true;
                        }
                    });
                    if commit {
                        commit_name = Some(buf.trim().to_string());
                    }
                }
                if let Some(clean) = commit_name {
                    if !clean.is_empty() {
                        actions.layer_commands.push(LayerCommand::Rename {
                            id: target_id,
                            new_name: clean,
                        });
                    }
                    state.view.layer_rename_target = None;
                    close_menu = true;
                } else if cancel_rename {
                    state.view.layer_rename_target = None;
                }
            } else {
                if ui
                    .add_sized([ui.available_width(), 24.0], egui::Button::new("Rename"))
                    .clicked()
                {
                    state.view.layer_rename_target = Some((target_id, layer_name.clone()));
                }
                let clip_label = if is_clipped {
                    "Release Clipping Mask"
                } else {
                    "Clip to Below"
                };
                if ui
                    .add_sized([ui.available_width(), 24.0], egui::Button::new(clip_label))
                    .clicked()
                {
                    actions
                        .layer_commands
                        .push(LayerCommand::ToggleClipping { id: target_id });
                    close_menu = true;
                }
                let lock_label = if is_locked {
                    "Unlock Alpha"
                } else {
                    "Lock Alpha"
                };
                if ui
                    .add_sized([ui.available_width(), 24.0], egui::Button::new(lock_label))
                    .clicked()
                {
                    actions
                        .layer_commands
                        .push(LayerCommand::ToggleAlphaLock { id: target_id });
                    close_menu = true;
                }
                if is_group {
                    let grp_toggle = if is_collapsed {
                        "Expand Group"
                    } else {
                        "Minimize Group"
                    };
                    if ui
                        .add_sized([ui.available_width(), 24.0], egui::Button::new(grp_toggle))
                        .clicked()
                    {
                        if !state.view.collapsed_groups.remove(&target_id) {
                            state.view.collapsed_groups.insert(target_id);
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [ui.available_width(), 24.0],
                            egui::Button::new("Merge Group"),
                        )
                        .clicked()
                    {
                        actions
                            .layer_commands
                            .push(LayerCommand::MergeGroup { id: target_id });
                        close_menu = true;
                    }
                }
                if ui
                    .add_enabled_ui(can_merge_down, |ui| {
                        ui.add_sized(
                            [ui.available_width(), 24.0],
                            egui::Button::new("Merge Down"),
                        )
                    })
                    .inner
                    .clicked()
                {
                    actions
                        .layer_commands
                        .push(LayerCommand::MergeDown { id: target_id });
                    close_menu = true;
                }
                if ui
                    .add_sized(
                        [ui.available_width(), 24.0],
                        egui::Button::new("Adjustments"),
                    )
                    .clicked()
                {
                    doc.active_layer = target_id;
                    state.view.show_adjustments_window = true;
                    close_menu = true;
                }
                if ui
                    .add_sized(
                        [ui.available_width(), 24.0],
                        egui::Button::new("Delete Layer"),
                    )
                    .clicked()
                {
                    actions
                        .layer_commands
                        .push(LayerCommand::DeleteLayer { id: target_id });
                    close_menu = true;
                }
            }
        },
    );

    if ctx.cumulative_frame_nr() > opened_frame {
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !resp.response.rect.contains(p))
        });
        if clicked_outside {
            close_menu = true;
        }
    }
    if close_menu {
        state.view.layer_context_menu = None;
        state.view.layer_rename_target = None;
    }
}

pub(super) fn eye_toggle_button(ui: &mut egui::Ui, visible: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let c = rect.center();
        let col = if visible { TEXT_PRIMARY } else { TEXT_MUTED };
        let st = egui::Stroke::new(1.3, col);
        let top_arc = vec![
            egui::pos2(c.x - 7.0, c.y),
            egui::pos2(c.x - 3.0, c.y - 4.0),
            egui::pos2(c.x + 3.0, c.y - 4.0),
            egui::pos2(c.x + 7.0, c.y),
        ];
        let bot_arc = vec![
            egui::pos2(c.x - 7.0, c.y),
            egui::pos2(c.x - 3.0, c.y + 4.0),
            egui::pos2(c.x + 3.0, c.y + 4.0),
            egui::pos2(c.x + 7.0, c.y),
        ];
        p.add(egui::Shape::line(top_arc, st));
        p.add(egui::Shape::line(bot_arc, st));
        if visible {
            p.circle_filled(c, 2.3, col);
        } else {
            p.line_segment(
                [
                    egui::pos2(c.x - 6.0, c.y + 5.0),
                    egui::pos2(c.x + 6.0, c.y - 5.0),
                ],
                st,
            );
        }
    }
    resp
}

#[derive(Clone)]
pub(super) struct CachedThumb {
    hash: u64,
    tex: egui::TextureHandle,
}

pub(super) fn paint_layer_thumbnail(
    ctx: &egui::Context,
    doc_size: [u32; 2],
    ui: &mut egui::Ui,
    layer: &Layer,
) -> egui::Rect {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return rect;
    }
    let p = ui.painter();
    p.rect_filled(rect, 4.0, BG_WELL);

    match &layer.kind {
        LayerKind::Raster(grid) => {
            let hash = grid_version_hash(grid);
            let cache_id = egui::Id::unique("sloppaint_layer_thumbs");
            let cached: Option<CachedThumb> = ctx.data(|d| {
                d.get_temp::<HashMap<u64, CachedThumb>>(cache_id)
                    .and_then(|m| m.get(&layer.id.0).cloned())
            });
            let tex = if let Some(entry) = cached
                && entry.hash == hash
            {
                entry.tex
            } else {
                let img = build_grid_thumbnail(grid, doc_size, 24);
                let handle = ctx.load_texture(
                    format!("layer_thumb_{}", layer.id.0),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                ctx.data_mut(|d| {
                    let mut map = d
                        .get_temp::<HashMap<u64, CachedThumb>>(cache_id)
                        .unwrap_or_default();
                    map.insert(
                        layer.id.0,
                        CachedThumb {
                            hash,
                            tex: handle.clone(),
                        },
                    );
                    d.insert_temp(cache_id, map);
                });
                handle
            };
            p.image(
                tex.id(),
                rect.shrink(1.0),
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        LayerKind::Adjustment(_) => {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Adj",
                egui::FontId::proportional(9.5),
                ACCENT_VIOLET,
            );
        }
        LayerKind::Group { .. } => {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Dir",
                egui::FontId::proportional(9.5),
                TEXT_MUTED,
            );
        }
    }
    p.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(0.8, BORDER_CARD),
        egui::StrokeKind::Inside,
    );
    rect
}

pub(super) fn grid_version_hash(grid: &TileGrid) -> u64 {
    let mut h = 0x517cc1b727220a95u64 ^ (grid.tiles().len() as u64);
    for tile in grid.tiles().values() {
        h ^= tile.version().wrapping_mul(0x9e3779b97f4a7c15);
    }
    h
}

pub(super) fn build_grid_thumbnail(
    grid: &TileGrid,
    doc_size: [u32; 2],
    thumb_sz: usize,
) -> egui::ColorImage {
    let dw = doc_size[0].max(1) as f32;
    let dh = doc_size[1].max(1) as f32;
    let mut rgba = vec![0u8; thumb_sz * thumb_sz * 4];

    for ty in 0..thumb_sz {
        for tx in 0..thumb_sz {
            let chk = if ((tx / 4) + (ty / 4)) % 2 == 0 {
                [56.0f32, 62.0, 82.0]
            } else {
                [38.0f32, 42.0, 58.0]
            };
            let cx = ((tx as f32 + 0.5) / thumb_sz as f32 * dw) as i32;
            let cy = ((ty as f32 + 0.5) / thumb_sz as f32 * dh) as i32;
            let (coord, lx, ly) = TileGrid::canvas_to_tile(cx, cy);
            let src = grid
                .get_tile(coord)
                .and_then(|t| t.get_pixel(lx, ly).ok())
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            let a = src[3].clamp(0.0, 1.0);
            let sr = paint_pigment::linear_to_srgb(src[0]) * 255.0;
            let sg = paint_pigment::linear_to_srgb(src[1]) * 255.0;
            let sb = paint_pigment::linear_to_srgb(src[2]) * 255.0;
            let idx = (ty * thumb_sz + tx) * 4;
            rgba[idx] = (sr * a + chk[0] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = (sg * a + chk[1] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = (sb * a + chk[2] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = 255;
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([thumb_sz, thumb_sz], &rgba)
}

// ── Floating Draggable Quick `Tools` Mini-HUD (open by default, toggleable) ──────────────────────

pub(super) fn all_blend_modes() -> [BlendMode; 19] {
    [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::ColorDodge,
        BlendMode::ColorBurn,
        BlendMode::LinearDodge,
        BlendMode::LinearBurn,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::LinearLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ]
}

pub(super) fn short_blend_tag(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "Nrm",
        BlendMode::Multiply => "Mul",
        BlendMode::Screen => "Scr",
        BlendMode::Overlay => "Ovl",
        BlendMode::Darken => "Drk",
        BlendMode::Lighten => "Lgt",
        BlendMode::ColorDodge => "CDg",
        BlendMode::ColorBurn => "CBn",
        BlendMode::LinearDodge => "LDg",
        BlendMode::LinearBurn => "LBn",
        BlendMode::SoftLight => "SLt",
        BlendMode::HardLight => "HLt",
        BlendMode::LinearLight => "LLt",
        BlendMode::Difference => "Dif",
        BlendMode::Exclusion => "Exc",
        BlendMode::Hue => "Hue",
        BlendMode::Saturation => "Sat",
        BlendMode::Color => "Col",
        BlendMode::Luminosity => "Lum",
    }
}
