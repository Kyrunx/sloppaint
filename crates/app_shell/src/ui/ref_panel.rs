//! PureRef-style infinite reference board window.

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

#[derive(Clone, Copy, Debug, Default)]
pub(super) enum RefBoardDragMode {
    #[default]
    Pan,
    MoveItem(u64),
    ResizeImage {
        id: u64,
        start_scale: f32,
        start_x: f32,
    },
}

pub(super) fn draw_reference_image_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    use crate::ref_panel::{ReferenceBoardItem, estimated_text_world_size};

    let screen = ctx.content_rect();
    let win_w = (screen.width() - 24.0).clamp(260.0, 380.0);
    let canvas_h = (screen.height() * 0.42).clamp(180.0, 360.0);
    let compact_layout = state
        .view
        .mobile_compact_ui
        .unwrap_or_else(|| screen.width() < 900.0);
    let def_x = if compact_layout {
        ((screen.width() - win_w) * 0.5).max(8.0)
    } else {
        72.0
    };
    let mut open = state.view.show_reference_window;
    let mut clear_board = false;
    let mut remove_id: Option<u64> = None;
    let mut bring_front_id: Option<u64> = None;
    let mut fit_requested = false;
    let mut add_text_requested = false;

    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Reference Board",
            width: win_w,
            max_width: screen.width().max(280.0),
            default_pos: Some([def_x, 58.0]),
            resizable: true,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            // Toolbar
            ui.horizontal_wrapped(|ui| {
                if ui
                    .small_button("+ Img")
                    .on_hover_text("Add reference image to board")
                    .clicked()
                {
                    actions.open_reference_image_dialog = true;
                }
                if ui
                    .small_button("+ Text")
                    .on_hover_text("Add editable sticky-note text to board")
                    .clicked()
                {
                    add_text_requested = true;
                }
                if ui
                    .small_button("Fit")
                    .on_hover_text("Frame all reference items")
                    .clicked()
                {
                    fit_requested = true;
                }
                if ui
                    .selectable_label(state.view.ref_eyedrop_mode, "Drop")
                    .on_hover_text("Eyedropper mode (or hold Alt and click any image)")
                    .clicked()
                {
                    state.view.ref_eyedrop_mode = !state.view.ref_eyedrop_mode;
                }
                if ui
                    .small_button("Open")
                    .on_hover_text("Load .sloppanel reference board")
                    .clicked()
                {
                    actions.open_ref_panel_dialog = true;
                }
                if ui
                    .small_button("Save")
                    .on_hover_text("Save board as .sloppanel")
                    .clicked()
                {
                    actions.save_ref_panel_dialog = true;
                }
                if !state.reference_board.items.is_empty()
                    && ui
                        .small_button("Clear")
                        .on_hover_text("Remove all items from board")
                        .clicked()
                {
                    clear_board = true;
                }
            });

            // Selected item inspector
            if let Some(sel_id) = state.reference_board.selected
                && let Some(item) = state.reference_board.find_item_mut(sel_id)
            {
                match item {
                    ReferenceBoardItem::Image(img) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::Slider::new(&mut img.scale, 0.05..=8.0)
                                    .logarithmic(true)
                                    .text("Scale"),
                            );
                            ui.checkbox(&mut img.grayscale, "Gray");
                            ui.checkbox(&mut img.flip_h, "Flip");
                            if ui
                                .small_button("To Canvas")
                                .on_hover_text("Copy selected image to a new canvas layer")
                                .clicked()
                            {
                                actions.reference_to_canvas = true;
                            }
                            if ui.small_button("Front").clicked() {
                                bring_front_id = Some(sel_id);
                            }
                            if ui.small_button("Del").clicked() {
                                remove_id = Some(sel_id);
                            }
                        });
                    }
                    ReferenceBoardItem::Text(txt) => {
                        ui.add(
                            egui::TextEdit::multiline(&mut txt.text)
                                .desired_rows(2)
                                .desired_width(ui.available_width())
                                .hint_text("Note text..."),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.add(egui::Slider::new(&mut txt.font_size, 8.0..=72.0).text("Size"));
                            for (label, bg) in [
                                ("Y", [252u8, 232, 131, 240]),
                                ("C", [176, 232, 248, 240]),
                                ("P", [255, 198, 210, 240]),
                                ("W", [244, 244, 248, 245]),
                            ] {
                                let col = egui::Color32::from_rgba_unmultiplied(
                                    bg[0], bg[1], bg[2], bg[3],
                                );
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new(label)
                                                .size(10.0)
                                                .color(egui::Color32::from_rgb(24, 24, 30)),
                                        )
                                        .fill(col)
                                        .min_size(egui::vec2(20.0, 18.0)),
                                    )
                                    .clicked()
                                {
                                    txt.bg_srgba = bg;
                                }
                            }
                            if ui.small_button("Front").clicked() {
                                bring_front_id = Some(sel_id);
                            }
                            if ui.small_button("Del").clicked() {
                                remove_id = Some(sel_id);
                            }
                        });
                    }
                }
            }

            ui.separator();

            // Interactive PureRef-style canvas viewport
            let avail_w = ui.available_width().max(200.0);
            let (canvas_rect, resp) = ui
                .allocate_exact_size(egui::vec2(avail_w, canvas_h), egui::Sense::click_and_drag());
            let origin = [canvas_rect.min.x, canvas_rect.min.y];
            let vp_size = [canvas_rect.width(), canvas_rect.height()];

            if add_text_requested {
                let center = state
                    .reference_board
                    .screen_to_world(origin, [canvas_rect.center().x, canvas_rect.center().y]);
                state
                    .reference_board
                    .add_text("Note".to_string(), [center[0] - 40.0, center[1] - 24.0]);
            }
            if fit_requested {
                state.reference_board.fit_all(vp_size);
            }

            // Wheel / pinch zoom around cursor
            if resp.hovered() {
                let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
                let zoom_d = ctx.input(|i| i.zoom_delta());
                let pivot = ctx
                    .input(|i| i.pointer.hover_pos())
                    .unwrap_or(canvas_rect.center());
                if (zoom_d - 1.0).abs() > 1e-3 {
                    state
                        .reference_board
                        .zoom_around(origin, [pivot.x, pivot.y], zoom_d);
                } else if scroll_y.abs() > 0.5 {
                    let factor = (1.0 + scroll_y * 0.0025).clamp(0.75, 1.35);
                    state
                        .reference_board
                        .zoom_around(origin, [pivot.x, pivot.y], factor);
                }
            }

            // Compute item screen rects for rendering and hit testing
            let item_rects: Vec<(u64, egui::Rect, bool)> = state
                .reference_board
                .items
                .iter()
                .map(|it| {
                    let [wx, wy] = it.pos();
                    let [ww, wh] = match it {
                        ReferenceBoardItem::Image(img) => img.display_size(),
                        ReferenceBoardItem::Text(txt) => estimated_text_world_size(txt),
                    };
                    let [sx, sy] = state.reference_board.world_to_screen(origin, [wx, wy]);
                    let r = egui::Rect::from_min_size(
                        egui::pos2(sx, sy),
                        egui::vec2(
                            ww * state.reference_board.zoom,
                            wh * state.reference_board.zoom,
                        ),
                    );
                    (it.id(), r, matches!(it, ReferenceBoardItem::Image(_)))
                })
                .collect();

            // Interaction: pan / select / move / resize / eyedrop
            let drag_id = egui::Id::unique("sloppaint_ref_board_drag");
            let alt_down = ctx.input(|i| i.modifiers.alt);
            let middle_or_right =
                ctx.input(|i| i.pointer.middle_down() || i.pointer.secondary_down());

            let sample_ref_image_at =
                |pos: egui::Pos2, state: &mut StudioState, actions: &mut UiActions| -> bool {
                    for &(id, rect, is_img) in item_rects.iter().rev() {
                        if !rect.contains(pos) {
                            continue;
                        }
                        if is_img
                            && let Some(ReferenceBoardItem::Image(img)) =
                                state.reference_board.find_item(id)
                            && img.width > 0
                            && img.height > 0
                        {
                            let mut u =
                                ((pos.x - rect.min.x) / rect.width().max(1.0)).clamp(0.0, 0.9999);
                            if img.flip_h {
                                u = 1.0 - u;
                            }
                            let v =
                                ((pos.y - rect.min.y) / rect.height().max(1.0)).clamp(0.0, 0.9999);
                            let px = (u * img.width as f32) as usize;
                            let py = (v * img.height as f32) as usize;
                            let idx = py.min(img.height as usize - 1) * img.width as usize
                                + px.min(img.width as usize - 1);
                            if let Some(&lin) = img.linear_pixels.get(idx) {
                                state.picker.primary = paint_pigment::LinearRgba {
                                    r: lin[0],
                                    g: lin[1],
                                    b: lin[2],
                                    a: 1.0,
                                };
                                state.picker.set_bridge_t(0.0);
                                actions.push_toast("Picked color from Reference");
                            }
                        }
                        return true;
                    }
                    false
                };

            let eyedrop_active = state.view.ref_eyedrop_mode || alt_down;
            if resp.drag_started()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let mode = if middle_or_right {
                    Some(RefBoardDragMode::Pan)
                } else if eyedrop_active {
                    if sample_ref_image_at(pos, state, actions) {
                        None
                    } else {
                        Some(RefBoardDragMode::Pan)
                    }
                } else {
                    let mut chosen = RefBoardDragMode::Pan;
                    for &(id, rect, is_img) in item_rects.iter().rev() {
                        if is_img && state.reference_board.selected == Some(id) {
                            let handle = egui::Rect::from_center_size(
                                rect.right_bottom(),
                                egui::vec2(18.0, 18.0),
                            );
                            if handle.contains(pos) {
                                let start_scale = state
                                    .reference_board
                                    .find_item(id)
                                    .and_then(|it| match it {
                                        ReferenceBoardItem::Image(im) => Some(im.scale),
                                        ReferenceBoardItem::Text(_) => None,
                                    })
                                    .unwrap_or(1.0);
                                chosen = RefBoardDragMode::ResizeImage {
                                    id,
                                    start_scale,
                                    start_x: pos.x,
                                };
                                break;
                            }
                        }
                        if rect.contains(pos) {
                            state.reference_board.selected = Some(id);
                            state.reference_board.bring_to_front(id);
                            chosen = RefBoardDragMode::MoveItem(id);
                            break;
                        }
                    }
                    Some(chosen)
                };
                if let Some(mode) = mode {
                    ctx.data_mut(|d| d.insert_temp(drag_id, mode));
                } else {
                    ctx.data_mut(|d| d.remove_temp::<RefBoardDragMode>(drag_id));
                }
            }
            if resp.dragged()
                && let Some(mode) = ctx.data(|d| d.get_temp::<RefBoardDragMode>(drag_id))
            {
                let delta = resp.drag_delta();
                match mode {
                    RefBoardDragMode::Pan => {
                        state.reference_board.pan[0] += delta.x;
                        state.reference_board.pan[1] += delta.y;
                    }
                    RefBoardDragMode::MoveItem(id) => {
                        let z = state.reference_board.zoom.max(0.1);
                        if let Some(it) = state.reference_board.find_item_mut(id) {
                            let p = it.pos_mut();
                            p[0] += delta.x / z;
                            p[1] += delta.y / z;
                        }
                    }
                    RefBoardDragMode::ResizeImage {
                        id,
                        start_scale,
                        start_x,
                    } => {
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let dx = pos.x - start_x;
                            let factor = (1.0 + dx * 0.008).clamp(0.1, 8.0);
                            if let Some(ReferenceBoardItem::Image(img)) =
                                state.reference_board.find_item_mut(id)
                            {
                                img.scale = (start_scale * factor).clamp(0.05, 8.0);
                            }
                        }
                    }
                }
            }
            if resp.drag_stopped() {
                ctx.data_mut(|d| d.remove_temp::<RefBoardDragMode>(drag_id));
            }

            if resp.clicked()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let mut hit_any = false;
                if eyedrop_active {
                    hit_any = sample_ref_image_at(pos, state, actions);
                } else {
                    for &(id, rect, _) in item_rects.iter().rev() {
                        if rect.contains(pos) {
                            hit_any = true;
                            state.reference_board.selected = Some(id);
                            state.reference_board.bring_to_front(id);
                            break;
                        }
                    }
                }
                if !hit_any {
                    state.reference_board.selected = None;
                }
            }

            // Paint board background + dot grid
            let p = ui.painter_at(canvas_rect);
            p.rect_filled(canvas_rect, egui::CornerRadius::same(RADIUS_INNER), BG_WELL);
            let grid_step = (28.0 * state.reference_board.zoom).clamp(12.0, 96.0);
            let ox = state.reference_board.pan[0].rem_euclid(grid_step);
            let oy = state.reference_board.pan[1].rem_euclid(grid_step);
            let dot_col = egui::Color32::from_white_alpha(20);
            let mut gx = canvas_rect.min.x + ox;
            while gx < canvas_rect.max.x {
                let mut gy = canvas_rect.min.y + oy;
                while gy < canvas_rect.max.y {
                    p.circle_filled(egui::pos2(gx, gy), 1.0, dot_col);
                    gy += grid_step;
                }
                gx += grid_step;
            }

            // Texture cache keyed per (board.version, item.id, grayscale)
            let cache_id = egui::Id::unique("sloppaint_ref_board_tex_cache");
            let mut tex_cache: std::collections::HashMap<(u64, u64, bool), egui::TextureHandle> =
                ctx.data(|d| d.get_temp(cache_id)).unwrap_or_default();
            tex_cache.retain(|&(ver, _, _), _| ver == state.reference_board.version);

            let max_dim = state.max_gpu_tex_dim.max(256) as usize;
            let t = active_theme();
            for (idx, item) in state.reference_board.items.iter().enumerate() {
                let (_, rect, _) = item_rects[idx];
                if !canvas_rect.intersects(rect) {
                    continue;
                }
                let is_sel = state.reference_board.selected == Some(item.id());
                match item {
                    ReferenceBoardItem::Image(img) => {
                        if img.width as usize <= max_dim && img.height as usize <= max_dim {
                            let key = (state.reference_board.version, img.id, img.grayscale);
                            let handle = tex_cache.entry(key).or_insert_with(|| {
                                let rgba_bytes: Vec<u8> = if img.grayscale {
                                    img.srgb_rgba
                                        .as_chunks::<4>()
                                        .0
                                        .iter()
                                        .flat_map(|rgba| {
                                            let y = ((0.299 * f32::from(rgba[0])
                                                + 0.587 * f32::from(rgba[1])
                                                + 0.114 * f32::from(rgba[2]))
                                            .round()
                                            .clamp(0.0, 255.0))
                                                as u8;
                                            [y, y, y, rgba[3]]
                                        })
                                        .collect()
                                } else {
                                    img.srgb_rgba.clone()
                                };
                                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                    [img.width as usize, img.height as usize],
                                    &rgba_bytes,
                                );
                                ctx.load_texture(
                                    format!("ref_board_{}_{}_{}", key.0, key.1, key.2),
                                    color_img,
                                    egui::TextureOptions::LINEAR,
                                )
                            });
                            let uv = if img.flip_h {
                                egui::Rect::from_min_max(egui::pos2(1.0, 0.0), egui::pos2(0.0, 1.0))
                            } else {
                                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0))
                            };
                            p.image(handle.id(), rect, uv, egui::Color32::WHITE);
                        }
                        if is_sel {
                            p.rect_stroke(
                                rect,
                                0.0,
                                egui::Stroke::new(1.5, t.accent_primary),
                                egui::StrokeKind::Outside,
                            );
                            let handle_rect = egui::Rect::from_center_size(
                                rect.right_bottom(),
                                egui::vec2(10.0, 10.0),
                            );
                            p.rect_filled(handle_rect, 2.0, t.accent_primary);
                            p.rect_stroke(
                                handle_rect,
                                2.0,
                                egui::Stroke::new(1.0, TEXT_PRIMARY),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                    ReferenceBoardItem::Text(txt) => {
                        let bg = egui::Color32::from_rgba_unmultiplied(
                            txt.bg_srgba[0],
                            txt.bg_srgba[1],
                            txt.bg_srgba[2],
                            txt.bg_srgba[3],
                        );
                        let fg = egui::Color32::from_rgba_unmultiplied(
                            txt.color_srgba[0],
                            txt.color_srgba[1],
                            txt.color_srgba[2],
                            txt.color_srgba[3],
                        );
                        p.rect_filled(rect, 6.0, bg);
                        p.rect_stroke(
                            rect,
                            6.0,
                            egui::Stroke::new(
                                if is_sel { 1.8 } else { 0.8 },
                                if is_sel {
                                    t.accent_primary
                                } else {
                                    egui::Color32::from_black_alpha(60)
                                },
                            ),
                            egui::StrokeKind::Inside,
                        );
                        let font_px = (txt.font_size * state.reference_board.zoom).clamp(7.0, 96.0);
                        let galley = p.layout(
                            txt.text.clone(),
                            egui::FontId::proportional(font_px),
                            fg,
                            (rect.width() - 12.0 * state.reference_board.zoom).max(20.0),
                        );
                        p.galley(
                            rect.min + egui::vec2(6.0, 6.0) * state.reference_board.zoom,
                            galley,
                            fg,
                        );
                    }
                }
            }
            ctx.data_mut(|d| d.insert_temp(cache_id, tex_cache));

            if state.reference_board.items.is_empty() {
                p.text(
                    canvas_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Add images (+ Img) or notes (+ Text)\nScroll to zoom • Drag empty space to pan",
                    egui::FontId::proportional(12.0),
                    TEXT_MUTED,
                );
            }

            p.rect_stroke(
                canvas_rect,
                egui::CornerRadius::same(RADIUS_INNER),
                egui::Stroke::new(1.0, BORDER_CARD),
                egui::StrokeKind::Inside,
            );

            // Bottom zoom controls (touch-friendly)
            ui.horizontal(|ui| {
                if ui.small_button(" - ").clicked() {
                    state.reference_board.zoom_around(
                        origin,
                        [canvas_rect.center().x, canvas_rect.center().y],
                        0.8,
                    );
                }
                if ui
                    .small_button(format!("{:.0}%", state.reference_board.zoom * 100.0))
                    .on_hover_text("Reset zoom to 100%")
                    .clicked()
                {
                    let factor = 1.0 / state.reference_board.zoom.max(0.1);
                    state.reference_board.zoom_around(
                        origin,
                        [canvas_rect.center().x, canvas_rect.center().y],
                        factor,
                    );
                }
                if ui.small_button(" + ").clicked() {
                    state.reference_board.zoom_around(
                        origin,
                        [canvas_rect.center().x, canvas_rect.center().y],
                        1.25,
                    );
                }
                if !state.reference_board.board_name.is_empty() {
                    ui.small(
                        egui::RichText::new(&state.reference_board.board_name).color(TEXT_MUTED),
                    );
                }
            });
        },
    );

    if let Some(id) = bring_front_id {
        state.reference_board.bring_to_front(id);
    }
    if let Some(id) = remove_id {
        state.reference_board.remove_item(id);
    }
    if clear_board {
        state.reference_board.clear();
    }
    state.view.show_reference_window = open;
}
