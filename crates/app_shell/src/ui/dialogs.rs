//! Export popup, palette menu, tools HUD, adjustments, canvas background, file browser, and profiler HUD.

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

pub(super) fn draw_palette_context_menu(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    let Some((pal_idx, slot_opt, anchor_xy, opened_frame)) = state.palettes.context_menu else {
        return;
    };
    state.palettes.ensure_valid_index();
    let Some(pal_snap) = state.palettes.decks.get(pal_idx).cloned() else {
        state.palettes.context_menu = None;
        return;
    };
    let valid_slot = slot_opt.filter(|&s| s < pal_snap.colors.len());
    let has_slot = valid_slot.is_some();
    let can_add = pal_snap.colors.len() < MAX_PALETTE_COLORS;

    let screen = ctx.content_rect();
    let menu_w = 212.0f32;
    let menu_h = if has_slot { 360.0f32 } else { 205.0f32 };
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
        "sloppaint_palette_context_menu",
        egui::pos2(x, y),
        menu_w - 16.0,
        |ui| {
            ui.horizontal(|ui| {
                if let Some(slot) = valid_slot {
                    let [r, g, b, _] = pal_snap.colors[slot];
                    let (sr, _) =
                        ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        sr,
                        RADIUS_SWATCH_SM,
                        egui::Color32::from_rgb(r, g, b),
                    );
                    ui.strong(format!("#{r:02X}{g:02X}{b:02X} • Slot {}", slot + 1));
                } else {
                    ui.add(
                        egui::Label::new(egui::RichText::new(&pal_snap.name).strong().size(12.5))
                            .truncate(),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("x").clicked() {
                        close_menu = true;
                    }
                });
            });
            ui.separator();

            let btn_w = ui.available_width();
            if let Some(slot) = valid_slot {
                let [r, g, b, _] = pal_snap.colors[slot];
                let hex = format!("#{r:02X}{g:02X}{b:02X}");

                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Set as Primary"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (_, toast) = state.palettes.grab_slot_as(slot, false, &mut state.picker);
                    if let Some(t) = toast {
                        actions.push_toast(t);
                    }
                    close_menu = true;
                }
                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Set as Secondary"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (_, toast) = state.palettes.grab_slot_as(slot, true, &mut state.picker);
                    if let Some(t) = toast {
                        actions.push_toast(t);
                    }
                    close_menu = true;
                }
                if ui
                    .add_sized(
                        [btn_w, 22.0],
                        egui::Button::new(format!("Copy Hex ({hex})")),
                    )
                    .clicked()
                {
                    ctx.copy_text(hex.clone());
                    actions.push_toast(format!("Copied {hex} to clipboard"));
                    close_menu = true;
                }
                ui.separator();

                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Replace with Active"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (ok, toast) = state.palettes.replace_slot(slot, &state.picker);
                    emit_palette_toast(actions, toast);
                    if ok {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                if ui
                    .add_enabled(
                        can_add,
                        egui::Button::new("Insert Active Color Here")
                            .min_size(egui::vec2(btn_w, 22.0)),
                    )
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (ok, toast) = state.palettes.insert_slot(slot, &state.picker);
                    emit_palette_toast(actions, toast);
                    if ok {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                if ui
                    .add_enabled(
                        can_add,
                        egui::Button::new("Duplicate Swatch").min_size(egui::vec2(btn_w, 22.0)),
                    )
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    if state.palettes.duplicate_slot(slot).is_some() {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                ui.horizontal(|ui| {
                    let half = (btn_w - 4.0) * 0.5;
                    if ui
                        .add_enabled(
                            slot > 0,
                            egui::Button::new("<- Move").min_size(egui::vec2(half, 22.0)),
                        )
                        .clicked()
                    {
                        state.palettes.active = pal_idx;
                        if state.palettes.move_slot(slot, -1).is_some() {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_enabled(
                            slot + 1 < pal_snap.colors.len(),
                            egui::Button::new("Move ->").min_size(egui::vec2(half, 22.0)),
                        )
                        .clicked()
                    {
                        state.palettes.active = pal_idx;
                        if state.palettes.move_slot(slot, 1).is_some() {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                });
                let grad_label = match state.palettes.grad_anchor {
                    Some((a_pal, a_slot)) if a_pal == pal_idx && a_slot == slot => {
                        "Clear Gradient Start".to_string()
                    }
                    Some((a_pal, a_slot)) if a_pal == pal_idx => {
                        format!("Blend Gradient from #{}", a_slot + 1)
                    }
                    _ => "Set Gradient Start".to_string(),
                };
                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new(grad_label))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (res, toast) = state.palettes.double_tap_slot(slot, &state.picker);
                    emit_palette_toast(actions, toast);
                    if res.is_some() {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Delete Swatch"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    if state.palettes.remove_slot(slot) {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                ui.separator();
            } else if ui
                .add_enabled(
                    can_add,
                    egui::Button::new("Add Active Color").min_size(egui::vec2(btn_w, 22.0)),
                )
                .clicked()
            {
                state.palettes.active = pal_idx;
                let (idx, toast) = state.palettes.add_color(&state.picker);
                emit_palette_toast(actions, toast);
                if idx.is_some() {
                    actions.palettes_changed = true;
                }
                close_menu = true;
            }

            ui.horizontal(|ui| {
                let half = (btn_w - 4.0) * 0.5;
                if ui
                    .add_enabled(
                        pal_snap.colors.len() > 1,
                        egui::Button::new("Sort Hue").min_size(egui::vec2(half, 22.0)),
                    )
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (ok, toast) = state.palettes.sort_active(false);
                    emit_palette_toast(actions, toast);
                    if ok {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                if ui
                    .add_enabled(
                        pal_snap.colors.len() > 1,
                        egui::Button::new("Sort Luma").min_size(egui::vec2(half, 22.0)),
                    )
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (ok, toast) = state.palettes.sort_active(true);
                    emit_palette_toast(actions, toast);
                    if ok {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
            });
            if ui
                .add_enabled(
                    pal_snap.colors.len() > 1,
                    egui::Button::new("Remove Duplicates").min_size(egui::vec2(btn_w, 22.0)),
                )
                .clicked()
            {
                state.palettes.active = pal_idx;
                let (n, toast) = state.palettes.deduplicate_active();
                emit_palette_toast(actions, toast);
                if n > 0 {
                    actions.palettes_changed = true;
                }
                close_menu = true;
            }
            ui.horizontal(|ui| {
                let half = (btn_w - 4.0) * 0.5;
                if ui
                    .add_sized([half, 22.0], egui::Button::new("New Palette"))
                    .clicked()
                {
                    state.palettes.create_new(&state.picker);
                    actions.palettes_changed = true;
                    close_menu = true;
                }
                if ui
                    .add_sized([half, 22.0], egui::Button::new("Dup Palette"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    if state.palettes.duplicate_active().is_some() {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
            });
            if state.palettes.decks.len() > 1
                && ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Delete Palette"))
                    .clicked()
            {
                state.palettes.active = pal_idx;
                if state.palettes.delete_active() {
                    actions.palettes_changed = true;
                }
                close_menu = true;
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
        state.palettes.context_menu = None;
    }
}

pub(super) fn draw_export_menu_popup(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let popup_w = (screen.width() - 16.0).clamp(220.0, 292.0);
    let x = (screen.right() - popup_w - 10.0).max(screen.left() + 8.0);
    let y = (screen.top() + 42.0).min((screen.bottom() - 260.0).max(screen.top() + 8.0));

    let mut close_menu = false;
    let resp = popup_frame(
        ctx,
        "sloppaint_export_menu_popup",
        egui::pos2(x, y),
        popup_w - 16.0,
        |ui| {
            ui.horizontal(|ui| {
                ui.label(brand_rich("Export", 13.5));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("x").clicked() {
                        close_menu = true;
                    }
                });
            });
            ui.separator();

            if state.studio_mode == StudioMode::TexturePaint3D {
                if ui
                    .add_sized(
                        [ui.available_width(), 26.0],
                        egui::Button::new("PNG (3D Render)..."),
                    )
                    .on_hover_text("Export shaded 3D textured model view as .png")
                    .clicked()
                {
                    actions.save_3d_render_png_dialog = true;
                    close_menu = true;
                }
                if ui
                    .add_sized(
                        [ui.available_width(), 26.0],
                        egui::Button::new("PNG (UV Texture)..."),
                    )
                    .on_hover_text("Export flattened UV texture map as .png")
                    .clicked()
                {
                    actions.save_png_dialog = true;
                    close_menu = true;
                }
                ui.separator();
                ui.label(
                    egui::RichText::new("3D Turntable Export")
                        .small()
                        .color(TEXT_MUTED),
                );
                ui.horizontal(|ui| {
                    ui.label("Folder:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.anim_export_dir)
                            .desired_width((ui.available_width() - 36.0).max(80.0)),
                    );
                    if ui.small_button("...").clicked() {
                        actions.pick_anim_dir_dialog = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.anim_export_stem)
                            .desired_width((ui.available_width() - 10.0).max(80.0)),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.small("Size:");
                    for sz in [256u32, 512, 768, 1024] {
                        if ui
                            .selectable_label(state.turntable_size == sz, format!("{sz}"))
                            .clicked()
                        {
                            state.turntable_size = sz;
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Frames");
                    ui.add(egui::DragValue::new(&mut state.turntable_frames).range(8..=72));
                    ui.label("FPS");
                    ui.add(
                        egui::DragValue::new(&mut state.turntable_fps)
                            .range(4.0..=30.0)
                            .speed(0.5),
                    );
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if draw_gradient_button(
                        ui,
                        "Export GIF...",
                        egui::vec2((ui.available_width() * 0.48).max(100.0), 26.0),
                        6,
                    )
                    .clicked()
                    {
                        actions.save_gif_dialog = true;
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            egui::Button::new("PNG Sequence"),
                        )
                        .clicked()
                    {
                        actions.export_3d_png_sequence = true;
                        close_menu = true;
                    }
                });
                return;
            }

            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::new("PNG (Flattened)..."),
                )
                .on_hover_text("Export flattened canvas as a .png image")
                .clicked()
            {
                actions.save_png_dialog = true;
                close_menu = true;
            }
            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::new("PSD (Layered)..."),
                )
                .on_hover_text("Export layered Adobe Photoshop .psd file")
                .clicked()
            {
                actions.save_psd_dialog = true;
                close_menu = true;
            }

            let anim_label = if state.view.export_menu_anim_open {
                "Animation v"
            } else {
                "Animation >"
            };
            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::selectable(state.view.export_menu_anim_open, anim_label),
                )
                .clicked()
            {
                state.view.export_menu_anim_open = !state.view.export_menu_anim_open;
            }

            if state.view.export_menu_anim_open {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Folder:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.anim_export_dir)
                            .desired_width((ui.available_width() - 36.0).max(80.0)),
                    );
                    if ui.small_button("...").clicked() {
                        actions.pick_anim_dir_dialog = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.anim_export_stem)
                            .desired_width((ui.available_width() - 10.0).max(80.0)),
                    );
                });

                ui.horizontal_wrapped(|ui| {
                    let is_grid =
                        matches!(state.anim_sheet_cfg.layout, SpriteSheetLayout::Grid { .. });
                    if ui.selectable_label(is_grid, "Grid").clicked() && !is_grid {
                        state.anim_sheet_cfg.layout = SpriteSheetLayout::Grid {
                            columns: None,
                            rows: None,
                        };
                    }
                    for (layout, label) in [
                        (SpriteSheetLayout::HorizontalStrip, "H-Strip"),
                        (SpriteSheetLayout::VerticalStrip, "V-Strip"),
                        (SpriteSheetLayout::PackedShelf, "Packed"),
                    ] {
                        if ui
                            .selectable_label(state.anim_sheet_cfg.layout == layout, label)
                            .clicked()
                        {
                            state.anim_sheet_cfg.layout = layout;
                        }
                    }
                });

                if let SpriteSheetLayout::Grid { columns, rows } = &mut state.anim_sheet_cfg.layout
                {
                    let mut grid_w = columns.unwrap_or(0);
                    let mut grid_h = rows.unwrap_or(0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Grid W")
                            .on_hover_text("Sprites per row (0 = Auto)");
                        if ui
                            .add(egui::DragValue::new(&mut grid_w).range(0..=64).speed(0.2))
                            .on_hover_text("Horizontal sprite count (0 = Auto)")
                            .changed()
                        {
                            *columns = (grid_w > 0).then_some(grid_w);
                        }
                        ui.label("Grid H")
                            .on_hover_text("Minimum sprite rows (0 = Auto)");
                        if ui
                            .add(egui::DragValue::new(&mut grid_h).range(0..=64).speed(0.2))
                            .on_hover_text("Vertical sprite count (0 = Auto)")
                            .changed()
                        {
                            *rows = (grid_h > 0).then_some(grid_h);
                        }
                    });
                }

                ui.horizontal_wrapped(|ui| {
                    ui.label("Pad");
                    ui.add(
                        egui::DragValue::new(&mut state.anim_sheet_cfg.padding_px).range(0..=32),
                    );
                    ui.checkbox(&mut state.anim_sheet_cfg.power_of_two, "POT");
                    ui.checkbox(&mut state.anim_sheet_cfg.trim_transparent, "Trim");
                });

                ui.label(
                    egui::RichText::new("Sprite Sheet Layers")
                        .small()
                        .color(TEXT_MUTED),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(!state.anim_sheet_per_layer, "Compressed (Single Sheet)")
                        .on_hover_text("Flatten all visible layers per frame into one sprite sheet")
                        .clicked()
                    {
                        state.anim_sheet_per_layer = false;
                    }
                    if ui
                        .selectable_label(state.anim_sheet_per_layer, "Per Layer (Same Size)")
                        .on_hover_text(
                            "Export every layer as its own sprite sheet with matching dimensions",
                        )
                        .clicked()
                    {
                        state.anim_sheet_per_layer = true;
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if draw_gradient_button(
                        ui,
                        "Export Sprite Sheet",
                        egui::vec2((ui.available_width() * 0.56).max(115.0), 26.0),
                        6,
                    )
                    .clicked()
                    {
                        actions.export_sprite_sheet = true;
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            egui::Button::new("PNG Sequence"),
                        )
                        .clicked()
                    {
                        actions.export_png_sequence = true;
                        close_menu = true;
                    }
                });
            }
            ui.separator();
            ui.label(egui::RichText::new("Timelapse").small().color(TEXT_MUTED));
            if ui
                .add_sized(
                    [ui.available_width(), 24.0],
                    egui::Button::new("Timelapse Recorder..."),
                )
                .on_hover_text("Open timelapse recorder controls")
                .clicked()
            {
                state.view.show_timelapse_window = true;
                close_menu = true;
            }
            let has_tl_frames = state.timelapse.frame_count > 0;
            ui.horizontal(|ui| {
                let half_w = ((ui.available_width() - 6.0) * 0.5).max(88.0);
                if ui
                    .add_enabled(
                        has_tl_frames,
                        egui::Button::new("Timelapse MP4...").min_size(egui::vec2(half_w, 24.0)),
                    )
                    .on_hover_text("Export recorded timelapse as pure-Rust H.264 .mp4")
                    .clicked()
                {
                    actions.save_timelapse_mp4_dialog = true;
                    close_menu = true;
                }
                if ui
                    .add_enabled(
                        has_tl_frames,
                        egui::Button::new("Timelapse GIF...").min_size(egui::vec2(half_w, 24.0)),
                    )
                    .on_hover_text("Export recorded timelapse as animated .gif")
                    .clicked()
                {
                    actions.save_timelapse_gif_dialog = true;
                    close_menu = true;
                }
            });
        },
    );

    let clicked_outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| !resp.response.rect.contains(p) && p.y > screen.top() + 34.0)
    });
    if clicked_outside {
        close_menu = true;
    }
    if close_menu {
        state.view.show_export_menu = false;
    }
}

pub(super) fn draw_tools_hud_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    show_all_tools_grid: bool,
    actions: &mut UiActions,
) {
    if show_all_tools_grid {
        ui.horizontal_wrapped(|ui| {
            for kind in [
                ToolKind::Brush,
                ToolKind::Eraser,
                ToolKind::Smudge,
                ToolKind::Blur,
                ToolKind::Liquify,
                ToolKind::LassoFill,
                ToolKind::Eyedropper,
                ToolKind::BucketFill,
                ToolKind::Select,
                ToolKind::Transform,
                ToolKind::Text,
            ] {
                let active = state.readback().active_tool() == kind;
                if ui.selectable_label(active, short_tool_name(kind)).clicked() {
                    actions.set_tool = Some(kind);
                }
            }
        });
        ui.separator();
    } else {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    for kind in [ToolKind::Brush, ToolKind::LassoFill] {
                        let active = state.readback().active_tool() == kind;
                        if dock_icon_button(ui, active, |p, r, fg| {
                            draw_tool_glyph(p, r, kind, fg);
                        })
                        .clicked()
                        {
                            actions.set_tool = Some(kind);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    for kind in [ToolKind::Eyedropper, ToolKind::Eraser] {
                        let active = state.readback().active_tool() == kind;
                        if dock_icon_button(ui, active, |p, r, fg| {
                            draw_tool_glyph(p, r, kind, fg);
                        })
                        .clicked()
                        {
                            actions.set_tool = Some(kind);
                        }
                    }
                });
            });
            ui.add_space(4.0);
        });
    }

    for spec in tool_param_specs(state.readback().active_tool()) {
        draw_tool_param_control(ui, state, spec, false);
    }
    match state.readback().active_tool() {
        ToolKind::Brush
        | ToolKind::LassoFill
        | ToolKind::Eyedropper
        | ToolKind::Eraser
        | ToolKind::Blur
        | ToolKind::BucketFill => {}
        ToolKind::Smudge => {
            ui.separator();
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Pigment,
                    "KM",
                );
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Oklab,
                    "Oklab",
                );
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Direct,
                    "RGB",
                );
            });
        }
        ToolKind::Liquify => {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                for (mode, name) in [
                    (LiquifyMode::Push, "Push"),
                    (LiquifyMode::TwirlCw, "Twirl+"),
                    (LiquifyMode::TwirlCcw, "Twirl-"),
                    (LiquifyMode::Pinch, "Pinch"),
                    (LiquifyMode::Bloat, "Bloat"),
                ] {
                    ui.selectable_value(&mut state.tool_params.liquify_mode, mode, name);
                }
            });
        }
        ToolKind::Text => {
            let rb = state.readback();
            let mut size_px = rb.text_size_px();
            let mut line_height = rb.text_line_height();
            let mut letter_spacing_px = rb.text_letter_spacing_px();
            let mut align = rb.text_align();
            let mut wrap_enabled = rb.text_wrap_enabled();
            let mut wrap_width_px = rb.text_wrap_width_px();
            let font_name = rb.text_font_name().to_string();
            let is_editing = rb.is_editing();

            if ui
                .add(egui::Slider::new(&mut size_px, 8.0..=256.0).text("Size"))
                .changed()
            {
                actions.text_set_size_px = Some(size_px);
            }
            if ui
                .add(egui::Slider::new(&mut line_height, 0.5..=2.5).text("Line Height"))
                .changed()
            {
                actions.text_set_line_height = Some(line_height);
            }
            if ui
                .add(egui::Slider::new(&mut letter_spacing_px, -10.0..=40.0).text("Letter Spacing"))
                .changed()
            {
                actions.text_set_letter_spacing_px = Some(letter_spacing_px);
            }
            ui.horizontal(|ui| {
                ui.label("Align");
                let left = ui.selectable_value(&mut align, TextAlign::Left, "Left");
                let center = ui.selectable_value(&mut align, TextAlign::Center, "Center");
                let right = ui.selectable_value(&mut align, TextAlign::Right, "Right");
                if left.changed() || center.changed() || right.changed() {
                    actions.text_set_align = Some(align);
                }
            });
            if ui.checkbox(&mut wrap_enabled, "Wrap").changed() {
                actions.text_toggle_wrap = true;
            }
            if wrap_enabled
                && ui
                    .add(egui::Slider::new(&mut wrap_width_px, 32.0..=2048.0).text("Width"))
                    .changed()
            {
                actions.text_set_wrap_width_px = Some(wrap_width_px);
            }
            ui.horizontal(|ui| {
                ui.small(egui::RichText::new(format!("Font: {font_name}")).color(TEXT_MUTED));
                if ui
                    .small_button("Font…")
                    .on_hover_text("Load a .ttf/.otf/.ttc font file")
                    .clicked()
                {
                    actions.text_open_font_dialog = true;
                }
                if ui
                    .small_button("Default")
                    .on_hover_text("Use the bundled fallback font")
                    .clicked()
                {
                    actions.text_use_default_font = true;
                }
            });
            ui.separator();
            if is_editing {
                ui.horizontal(|ui| {
                    if ui
                        .button(egui::RichText::new("Apply").strong().color(ACCENT_VIOLET))
                        .on_hover_text("Commit text (Enter)")
                        .clicked()
                    {
                        actions.text_apply = true;
                    }
                    if ui
                        .button("Cancel")
                        .on_hover_text("Discard text (Esc)")
                        .clicked()
                    {
                        actions.text_cancel = true;
                    }
                });
                ui.small(
                    egui::RichText::new("Enter applies · Shift+Enter newline · Esc cancels")
                        .color(TEXT_MUTED),
                );
            } else {
                ui.small(
                    egui::RichText::new("Click the canvas to place text (T).").color(TEXT_MUTED),
                );
            }
        }
        ToolKind::Select => {
            ui.add(
                egui::Slider::new(&mut state.select_options.feather_px, 0.0..=32.0).text("Feather"),
            );
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut state.select_options.shape, SelectShape::Rect, "Rect");
                ui.selectable_value(
                    &mut state.select_options.shape,
                    SelectShape::Ellipse,
                    "Ellipse",
                );
                ui.selectable_value(&mut state.select_options.shape, SelectShape::Lasso, "Lasso");
                ui.selectable_value(
                    &mut state.select_options.shape,
                    SelectShape::MagicWand,
                    "Wand",
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(
                    &mut state.select_options.op,
                    SelectionOp::Replace,
                    "Replace",
                );
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Add, "Add");
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Subtract, "Sub");
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Intersect, "Int");
            });
            if state.select_options.shape == SelectShape::MagicWand {
                ui.add(
                    egui::Slider::new(&mut state.select_options.wand_tolerance, 0.0..=0.5)
                        .text("Tol"),
                );
            }
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("All").clicked() {
                    actions.select_all = true;
                }
                if ui.small_button("Clear").clicked() {
                    actions.clear_selection = true;
                }
                if ui.small_button("Invert").clicked() {
                    actions.invert_selection = true;
                }
                if !selection.is_empty() {
                    if ui.small_button("Fill").clicked() {
                        actions.fill_selection = true;
                    }
                    if ui.small_button("Del").clicked() {
                        actions.delete_selected = true;
                    }
                }
            });
        }
        ToolKind::Transform => {
            ui.small(if overlay.transform_active {
                "Drag canvas or edit below"
            } else {
                "Transform ready"
            });
            ui.separator();
            if !overlay.transform_active {
                if ui.button("Begin Transform").clicked() {
                    actions.begin_transform = true;
                }
            } else {
                let mut tx = overlay.transform_translate[0];
                let mut ty = overlay.transform_translate[1];
                let mut sx = overlay.transform_scale[0];
                let mut sy = overlay.transform_scale[1];
                let mut deg = overlay.transform_rotation_deg;
                let mut edited = false;
                edited |= ui
                    .add(egui::Slider::new(&mut tx, -1500.0..=1500.0).text("X"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut ty, -1500.0..=1500.0).text("Y"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut sx, -3.0..=3.0).text("ScaleX"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut sy, -3.0..=3.0).text("ScaleY"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut deg, -180.0..=180.0).text("Rot°"))
                    .changed();
                if edited {
                    actions.update_transform = Some(([tx, ty], [sx, sy], deg));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Flip H").clicked() {
                        actions.flip_transform_h = true;
                    }
                    if ui.small_button("Flip V").clicked() {
                        actions.flip_transform_v = true;
                    }
                    if ui.small_button("90°").clicked() {
                        actions.rotate_transform_90 = true;
                    }
                    if ui.small_button("Apply").clicked() {
                        actions.commit_transform = true;
                    }
                    if ui.small_button("Cancel").clicked() {
                        actions.cancel_transform = true;
                    }
                });
            }
        }
    }
}

#[derive(Default)]
pub(super) struct CurveEditResponse {
    started: bool,
    changed: bool,
    dragged: bool,
    stopped: bool,
}

pub(super) fn eval_curve_4_smooth(points: &[[f32; 2]; 4], x: f32) -> f32 {
    let xc = x.clamp(0.0, 1.0);
    if xc <= points[0][0] {
        return points[0][1];
    }
    for win in points.windows(2) {
        let (p0, p1) = (win[0], win[1]);
        if xc <= p1[0] {
            let t = ((xc - p0[0]) / (p1[0] - p0[0]).max(1e-6)).clamp(0.0, 1.0);
            let smooth = t * t * (3.0 - 2.0 * t);
            return p0[1] + (p1[1] - p0[1]) * smooth;
        }
    }
    points[3][1]
}

pub(super) fn normalize_curve_4(points: &[[f32; 2]]) -> [[f32; 2]; 4] {
    if points.len() == 4 {
        [points[0], points[1], points[2], points[3]]
    } else if points.is_empty() {
        [[0.0, 0.0], [0.33, 0.33], [0.67, 0.67], [1.0, 1.0]]
    } else {
        let last = points[points.len() - 1];
        [
            points[0],
            points.get(1).copied().unwrap_or(last),
            points.get(2).copied().unwrap_or(last),
            last,
        ]
    }
}

pub(super) fn draw_gradient_curve_editor(
    ui: &mut egui::Ui,
    points: &mut [[f32; 2]; 4],
    w: f32,
    id_salt: &str,
) -> CurveEditResponse {
    let mut out = CurveEditResponse::default();
    let h = 136.0;
    let bar_w = 10.0;
    let pad = 8.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click_and_drag());
    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.left() + bar_w + pad, rect.top() + pad),
        egui::pos2(rect.right() - pad, rect.bottom() - bar_w - pad),
    );
    let p = ui.painter();

    p.rect_filled(rect, egui::CornerRadius::same(RADIUS_INNER), BG_WELL);
    p.rect_stroke(
        rect,
        egui::CornerRadius::same(RADIUS_INNER),
        egui::Stroke::new(1.0, BORDER_CARD),
        egui::StrokeKind::Inside,
    );

    // Horizontal (input) and vertical (output) luminance gradient bars.
    let grad_steps = 16usize;
    let bottom_y0 = plot.bottom() + 2.0;
    let bottom_y1 = rect.bottom() - 3.0;
    let left_x0 = rect.left() + 3.0;
    let left_x1 = plot.left() - 2.0;
    for i in 0..grad_steps {
        let f0 = i as f32 / grad_steps as f32;
        let f1 = (i + 1) as f32 / grad_steps as f32;
        let g = (f0 * 255.0).round() as u8;
        let col = egui::Color32::from_gray(g);
        let hx0 = egui::lerp(plot.left()..=plot.right(), f0);
        let hx1 = egui::lerp(plot.left()..=plot.right(), f1);
        p.rect_filled(
            egui::Rect::from_min_max(egui::pos2(hx0, bottom_y0), egui::pos2(hx1, bottom_y1)),
            0.0,
            col,
        );
        let vy0 = egui::lerp(plot.bottom()..=plot.top(), f1);
        let vy1 = egui::lerp(plot.bottom()..=plot.top(), f0);
        p.rect_filled(
            egui::Rect::from_min_max(egui::pos2(left_x0, vy0), egui::pos2(left_x1, vy1)),
            0.0,
            col,
        );
    }

    // Subtle 4x4 grid + linear reference diagonal.
    let grid_stroke = egui::Stroke::new(0.6, egui::Color32::from_white_alpha(22));
    for i in 1..4 {
        let f = i as f32 / 4.0;
        let gx = egui::lerp(plot.left()..=plot.right(), f);
        let gy = egui::lerp(plot.bottom()..=plot.top(), f);
        p.line_segment(
            [egui::pos2(gx, plot.top()), egui::pos2(gx, plot.bottom())],
            grid_stroke,
        );
        p.line_segment(
            [egui::pos2(plot.left(), gy), egui::pos2(plot.right(), gy)],
            grid_stroke,
        );
    }
    p.line_segment(
        [plot.left_bottom(), plot.right_top()],
        egui::Stroke::new(0.9, egui::Color32::from_white_alpha(45)),
    );

    let to_screen = |pt: [f32; 2]| {
        egui::pos2(
            egui::lerp(plot.left()..=plot.right(), pt[0].clamp(0.0, 1.0)),
            egui::lerp(plot.bottom()..=plot.top(), pt[1].clamp(0.0, 1.0)),
        )
    };
    let to_norm = |pos: egui::Pos2| {
        [
            ((pos.x - plot.left()) / plot.width().max(1.0)).clamp(0.0, 1.0),
            ((plot.bottom() - pos.y) / plot.height().max(1.0)).clamp(0.0, 1.0),
        ]
    };

    let drag_id = ui.scope_id().with(id_salt);
    if resp.drag_started()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let mut best = 0usize;
        let mut best_d = f32::MAX;
        for (i, &pt) in points.iter().enumerate() {
            let d = to_screen(pt).distance(pos);
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        if best_d <= 28.0 {
            ui.ctx().data_mut(|d| d.insert_temp(drag_id, best));
            out.started = true;
        } else {
            ui.ctx().data_mut(|d| d.remove_temp::<usize>(drag_id));
        }
    }
    if resp.dragged()
        && let Some(pos) = resp.interact_pointer_pos()
        && let Some(idx) = ui.ctx().data(|d| d.get_temp::<usize>(drag_id))
    {
        let mut np = to_norm(pos);
        let min_gap = 0.02;
        if idx == 0 {
            np[0] = 0.0;
        } else if idx == 3 {
            np[0] = 1.0;
        } else {
            let lo = points[idx - 1][0] + min_gap;
            let hi = points[idx + 1][0] - min_gap;
            np[0] = np[0].clamp(lo, hi);
        }
        if (points[idx][0] - np[0]).abs() > 1e-4 || (points[idx][1] - np[1]).abs() > 1e-4 {
            points[idx] = np;
            out.changed = true;
        }
        out.dragged = true;
    }
    if resp.drag_stopped() {
        let had_drag = ui.ctx().data(|d| d.get_temp::<usize>(drag_id)).is_some();
        ui.ctx().data_mut(|d| d.remove_temp::<usize>(drag_id));
        if had_drag {
            out.stopped = true;
        }
    }

    // Draw smooth evaluated curve polyline.
    let samples: Vec<egui::Pos2> = (0..=32)
        .map(|i| {
            let x = i as f32 / 32.0;
            to_screen([x, eval_curve_4_smooth(points, x)])
        })
        .collect();
    p.add(egui::Shape::line(
        samples,
        egui::Stroke::new(2.0, ACCENT_VIOLET),
    ));

    // Draw draggable handles.
    for (i, &pt) in points.iter().enumerate() {
        let sp = to_screen(pt);
        let active = ui.ctx().data(|d| d.get_temp::<usize>(drag_id)) == Some(i);
        p.circle_filled(
            sp,
            if active { 6.0 } else { 4.8 },
            if active {
                egui::Color32::WHITE
            } else {
                ACCENT_VIOLET
            },
        );
        p.circle_stroke(
            sp,
            if active { 6.0 } else { 4.8 },
            egui::Stroke::new(1.2, egui::Color32::WHITE),
        );
    }

    // Preset row.
    ui.horizontal_wrapped(|ui| {
        for (lbl, preset) in [
            (
                "Linear",
                [[0.0, 0.0], [0.33, 0.33], [0.67, 0.67], [1.0, 1.0]],
            ),
            (
                "S-Curve",
                [[0.0, 0.0], [0.25, 0.14], [0.75, 0.86], [1.0, 1.0]],
            ),
            (
                "Lift",
                [[0.0, 0.12], [0.33, 0.48], [0.67, 0.80], [1.0, 1.0]],
            ),
            (
                "Deepen",
                [[0.0, 0.0], [0.33, 0.18], [0.67, 0.52], [1.0, 0.94]],
            ),
            (
                "Invert",
                [[0.0, 1.0], [0.33, 0.67], [0.67, 0.33], [1.0, 0.0]],
            ),
        ] {
            if ui.small_button(lbl).clicked() {
                *points = preset;
                out.changed = true;
            }
        }
    });
    out
}

pub(super) fn draw_adjustments_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let portrait_mobile = screen.width() < 600.0;
    let panel_w = (screen.width() - 16.0).clamp(220.0, 276.0);
    let max_h = (screen.height() * 0.56).clamp(180.0, 380.0);
    let mut open = state.view.show_adjustments_window;
    let default_pos = if portrait_mobile {
        [((screen.width() - panel_w) * 0.5).max(8.0), 40.0]
    } else {
        [(screen.width() - panel_w - 20.0).clamp(12.0, 340.0), 64.0]
    };
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Adjustments & Filters",
            width: panel_w,
            max_width: panel_w,
            default_pos: Some(default_pos),
            resizable: !portrait_mobile,
            scroll_salt_and_height: Some(("sloppaint_adjustments_scroll", max_h)),
        },
        Some(&mut open),
        |ui| {
            if let Some(layer) = doc.find_layer(doc.active_layer)
                && let LayerKind::Adjustment(orig_corr) = &layer.kind
            {
                let mut draft_corr = orig_corr.clone();
                let mut started = false;
                let mut changed = false;
                let mut dragged = false;
                let mut stopped = false;

                ui.label(egui::RichText::new("Live Adjustment Layer").strong());
                match &mut draft_corr {
                    ValueCorrection::BrightnessContrast {
                        brightness,
                        contrast,
                    } => {
                        let r1 =
                            ui.add(egui::Slider::new(brightness, -0.5..=0.5).text("Brightness"));
                        let r2 = ui.add(egui::Slider::new(contrast, -0.8..=0.8).text("Contrast"));
                        started = r1.drag_started() || r2.drag_started();
                        changed = r1.changed() || r2.changed();
                        dragged = r1.dragged() || r2.dragged();
                        stopped = r1.drag_stopped() || r2.drag_stopped();
                    }
                    ValueCorrection::Levels {
                        in_black,
                        gamma,
                        in_white,
                        ..
                    } => {
                        let r1 = ui.add(egui::Slider::new(in_black, 0.0..=0.8).text("Black"));
                        let r2 = ui.add(egui::Slider::new(gamma, 0.2..=3.0).text("Gamma"));
                        let r3 = ui.add(egui::Slider::new(in_white, 0.2..=1.0).text("White"));
                        started = r1.drag_started() || r2.drag_started() || r3.drag_started();
                        changed = r1.changed() || r2.changed() || r3.changed();
                        dragged = r1.dragged() || r2.dragged() || r3.dragged();
                        stopped = r1.drag_stopped() || r2.drag_stopped() || r3.drag_stopped();
                    }
                    ValueCorrection::ToneCurve { points } => {
                        let mut pts = normalize_curve_4(points);
                        let resp = draw_gradient_curve_editor(
                            ui,
                            &mut pts,
                            (ui.available_width() - 4.0).clamp(160.0, 248.0),
                            "live_tone_curve_drag",
                        );
                        if resp.changed {
                            *points = pts.to_vec();
                        }
                        started = resp.started;
                        changed = resp.changed;
                        dragged = resp.dragged;
                        stopped = resp.stopped;
                    }
                    _ => {}
                }

                if started {
                    state.view.layer_adj_drag = Some((layer.id, orig_corr.clone()));
                }
                if changed {
                    let before = state
                        .view
                        .layer_adj_drag
                        .as_ref()
                        .filter(|(id, _)| *id == layer.id)
                        .map_or_else(|| orig_corr.clone(), |(_, c)| c.clone());
                    let commit = !dragged;
                    if commit {
                        state.view.layer_adj_drag = None;
                    }
                    actions.layer_commands.push(LayerCommand::SetAdjustment {
                        id: layer.id,
                        before,
                        correction: draft_corr,
                        commit,
                    });
                } else if stopped
                    && let Some((drag_id, before)) = state.view.layer_adj_drag.take()
                    && drag_id == layer.id
                {
                    actions.layer_commands.push(LayerCommand::SetAdjustment {
                        id: layer.id,
                        before,
                        correction: orig_corr.clone(),
                        commit: true,
                    });
                }
                ui.separator();
            }

            ui.label(egui::RichText::new("Apply to Active Layer").strong());
            ui.add(
                egui::Slider::new(&mut state.adj_draft.brightness, -0.5..=0.5).text("Brightness"),
            );
            ui.add(egui::Slider::new(&mut state.adj_draft.contrast, -0.8..=0.8).text("Contrast"));
            if ui.button("Apply B/C").clicked() {
                actions.apply_correction = Some(ValueCorrection::BrightnessContrast {
                    brightness: state.adj_draft.brightness,
                    contrast: state.adj_draft.contrast,
                });
            }

            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.adj_draft.levels_black, 0.0..=0.8).text("In Black"),
            );
            ui.add(egui::Slider::new(&mut state.adj_draft.levels_gamma, 0.2..=3.0).text("Gamma"));
            ui.add(
                egui::Slider::new(&mut state.adj_draft.levels_white, 0.2..=1.0).text("In White"),
            );
            if ui.button("Apply Levels").clicked() {
                actions.apply_correction = Some(ValueCorrection::Levels {
                    in_black: state.adj_draft.levels_black,
                    gamma: state.adj_draft.levels_gamma,
                    in_white: state.adj_draft.levels_white,
                    out_black: 0.0,
                    out_white: 1.0,
                });
            }

            ui.separator();
            ui.add(egui::Slider::new(&mut state.adj_draft.hue_deg, -180.0..=180.0).text("Hue"));
            ui.add(egui::Slider::new(&mut state.adj_draft.saturation, -1.0..=1.0).text("Sat"));
            ui.add(egui::Slider::new(&mut state.adj_draft.lightness, -1.0..=1.0).text("Light"));
            ui.horizontal(|ui| {
                if ui.button("Apply HSL").clicked() {
                    actions.apply_correction = Some(ValueCorrection::HueSaturation {
                        hue_deg: state.adj_draft.hue_deg,
                        saturation: state.adj_draft.saturation,
                        lightness: state.adj_draft.lightness,
                    });
                }
                if ui.button("Desaturate").clicked() {
                    actions.apply_correction = Some(ValueCorrection::GrayscaleValueMap);
                }
            });

            ui.separator();
            ui.label(egui::RichText::new("Gradient Curves").strong());
            draw_gradient_curve_editor(
                ui,
                &mut state.adj_draft.curve_points,
                (ui.available_width() - 4.0).clamp(160.0, 248.0),
                "draft_tone_curve_drag",
            );
            ui.horizontal(|ui| {
                if ui.button("Apply Curve").clicked() {
                    actions.apply_correction = Some(ValueCorrection::ToneCurve {
                        points: state.adj_draft.curve_points.to_vec(),
                    });
                }
                if ui.button("+ Curve Adj").clicked() {
                    actions
                        .layer_commands
                        .push(LayerCommand::AddAdjustmentLayer {
                            name: "Curves".to_string(),
                            correction: ValueCorrection::ToneCurve {
                                points: state.adj_draft.curve_points.to_vec(),
                            },
                        });
                }
            });

            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Dry Paint").clicked() {
                    actions.dry_paint = true;
                }
                if ui.button("Clear Layer").clicked() {
                    actions.clear_canvas = true;
                }
            });
        },
    );
    state.view.show_adjustments_window = open;
}

/// Phase C.2: editor for the canvas background rendered beneath Layer 0.
/// Reads live state from `doc.background` and emits [`UiActions`] that the
/// renderer applies (and pushes to the GPU) within the same frame.
pub(super) fn draw_canvas_background_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let portrait_mobile = screen.width() < 600.0;
    let panel_w = (screen.width() - 16.0).clamp(232.0, 300.0);
    let max_h = (screen.height() * 0.52).clamp(170.0, 360.0);
    let mut open = state.view.show_canvas_bg_window;
    let default_pos = if portrait_mobile {
        [((screen.width() - panel_w) * 0.5).max(8.0), 40.0]
    } else {
        [(screen.width() - panel_w - 20.0).clamp(12.0, 340.0), 64.0]
    };
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Canvas Background",
            width: panel_w,
            max_width: panel_w,
            default_pos: Some(default_pos),
            resizable: !portrait_mobile,
            scroll_salt_and_height: Some(("sloppaint_canvas_bg_scroll", max_h)),
        },
        Some(&mut open),
        |ui| {
            ui.label(
                egui::RichText::new("Workspace surface rendered beneath Layer 0")
                    .small()
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);

            let mode = doc.background.mode();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(mode == 0, "Checkerboard")
                    .on_hover_text("Neutral parity checkerboard paper")
                    .clicked()
                    && mode != 0
                {
                    actions.set_canvas_bg_mode = Some(0);
                }
                if ui
                    .selectable_label(mode == 1, "Solid")
                    .on_hover_text("Flat solid color fill")
                    .clicked()
                    && mode != 1
                {
                    actions.set_canvas_bg_mode = Some(1);
                }
                if ui
                    .selectable_label(mode == 2, "Tiled")
                    .on_hover_text("Seamless texture tiled across the canvas")
                    .clicked()
                    && mode != 2
                {
                    actions.set_canvas_bg_mode = Some(2);
                }
            });

            // Solid and tiled modes share a linear-RGBA tint.
            if mode == 1 || mode == 2 {
                ui.add_space(6.0);
                let tint = doc.background.tint();
                let [r, g, b, a] = LinearRgba {
                    r: tint[0],
                    g: tint[1],
                    b: tint[2],
                    a: tint[3],
                }
                .to_srgb_u8();
                let mut srgba = [r, g, b, a];
                ui.horizontal(|ui| {
                    ui.label("Tint");
                    if ui
                        .color_edit_button_srgba_unmultiplied(&mut srgba)
                        .changed()
                    {
                        let lin = LinearRgba::from_srgb_u8(srgba[0], srgba[1], srgba[2], srgba[3]);
                        actions.set_canvas_bg_tint = Some([lin.r, lin.g, lin.b, lin.a]);
                    }
                });
            }

            if mode == 2 {
                ui.add_space(6.0);
                if ui
                    .button("Load Texture Image…")
                    .on_hover_text("Import a seamless PNG/JPEG/WebP/BMP as the tiled background")
                    .clicked()
                {
                    actions.open_canvas_bg_texture_dialog = true;
                }
                let mut tile_scale = doc.background.tile_scale();
                if ui
                    .add(
                        egui::Slider::new(&mut tile_scale, 8.0..=2048.0)
                            .text("Tile Scale")
                            .custom_formatter(|v, _| format!("{v:.0}px")),
                    )
                    .changed()
                {
                    actions.set_canvas_bg_tile_scale = Some(tile_scale);
                }
                let mut tooth = doc.background.paper_tooth();
                if ui
                    .add(
                        egui::Slider::new(&mut tooth, 0.0..=paint_core::MAX_PAPER_TOOTH)
                            .text("Impasto Height"),
                    )
                    .on_hover_text(
                        "Solves background texture luminance as a 3D height map affecting impasto lighting on paint",
                    )
                    .changed()
                {
                    actions.set_canvas_bg_paper_tooth = Some(tooth);
                }
                if let Some((_, w, h)) = doc.background.texture() {
                    ui.small(format!("Texture: {w}×{h} px"));
                }
            }

            if mode == 0 {
                ui.add_space(6.0);
                ui.small("Checkerboard ignores tint, tile scale, and impasto height.");
            }
        },
    );
    state.view.show_canvas_bg_window = open;
}

pub(super) fn draw_file_browser_modal(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    let Some(mut modal) = state.view.file_browser.take() else {
        return;
    };
    let screen = ctx.content_rect();
    let w = (screen.width() - 28.0).clamp(260.0, 520.0);
    let h = (screen.height() - 36.0).clamp(240.0, 440.0);

    let spec = modal.kind.spec();
    let title = spec.title;
    let is_save = spec.mode == DialogMode::SaveFile;
    let is_dir_pick = spec.mode == DialogMode::Directory;

    let mut close_modal = false;
    let mut picked_path: Option<PathBuf> = None;

    egui::Window::new(brand_rich(title, 15.0))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(w, h))
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(app_dir) = crate::mobile::preferred_app_data_dir()
                    && ui.small_button("App Files").clicked()
                {
                    modal.dir = app_dir;
                }
                for (label, candidate) in [
                    ("Download", "/sdcard/Download"),
                    ("Docs", "/sdcard/Documents"),
                    ("Pics", "/sdcard/Pictures"),
                ] {
                    let p = PathBuf::from(candidate);
                    if p.is_dir() && ui.small_button(label).clicked() {
                        modal.dir = p;
                    }
                }
                if let Some(home) = std::env::var_os("HOME")
                    && ui.small_button("Home").clicked()
                {
                    modal.dir = PathBuf::from(home);
                }
                if let Some(parent) = modal.dir.parent().map(PathBuf::from)
                    && ui.small_button(".. Up").clicked()
                {
                    modal.dir = parent;
                }
            });
            ui.small(egui::RichText::new(modal.dir.display().to_string()).color(TEXT_MUTED));
            if let Some(err) = &modal.error {
                ui.small(egui::RichText::new(err).color(STATUS_ERR_SOFT));
            }
            ui.separator();

            let mut dirs = Vec::new();
            let mut files = Vec::new();
            match std::fs::read_dir(&modal.dir) {
                Ok(rd) => {
                    modal.error = None;
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_dir() {
                            dirs.push(p);
                        } else if !is_dir_pick && file_matches_dialog_kind(modal.kind, &p) {
                            files.push(p);
                        }
                    }
                    dirs.sort();
                    files.sort();
                }
                Err(err) => {
                    modal.error = Some(format!("Cannot read folder: {err}"));
                }
            }

            egui::ScrollArea::vertical()
                .id_salt("inapp_file_browser_scroll")
                .max_height((h - 140.0).max(110.0))
                .show(ui, |ui| {
                    for d in dirs {
                        let name = d.file_name().and_then(|s| s.to_str()).unwrap_or("folder");
                        if ui
                            .selectable_label(false, format!("[Dir] {name}"))
                            .clicked()
                        {
                            modal.dir = d;
                        }
                    }
                    for f in files {
                        let name = f.file_name().and_then(|s| s.to_str()).unwrap_or("file");
                        if ui.selectable_label(false, name).clicked() {
                            if is_save {
                                modal.filename = name.to_string();
                            } else {
                                picked_path = Some(f);
                            }
                        }
                    }
                });

            ui.separator();
            if is_save {
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut modal.filename)
                            .desired_width((w - 150.0).max(100.0)),
                    );
                    if draw_gradient_button(ui, "Save", egui::vec2(64.0, 24.0), 6).clicked() {
                        let clean = modal.filename.trim();
                        if !clean.is_empty() {
                            picked_path = Some(modal.dir.join(clean));
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                if is_dir_pick
                    && draw_gradient_button(ui, "Select This Folder", egui::vec2(130.0, 24.0), 6)
                        .clicked()
                {
                    picked_path = Some(modal.dir.clone());
                }
                if ui.button("Cancel").clicked() {
                    close_modal = true;
                }
            });
        });

    if let Some(raw_path) = picked_path {
        let valid_path = match modal.kind.validate_picked_path(raw_path) {
            Ok(p) => p,
            Err(err) => {
                modal.error = Some(err.to_string());
                state.view.file_browser = Some(modal);
                return;
            }
        };
        let p_str = valid_path.display().to_string();
        match modal.kind {
            DialogKind::OpenBrush | DialogKind::PickBrushDir => {
                actions.import_brush = Some(p_str);
            }
            DialogKind::SaveBrush => actions.export_brush = Some(p_str),
            DialogKind::SaveBrushPack => actions.export_brush_pack = Some(p_str),
            DialogKind::OpenBrushTipImage => actions.load_brush_tip_image = Some(p_str),
            DialogKind::OpenBrushGrainImage => actions.load_brush_grain_image = Some(p_str),
            DialogKind::OpenPsd => actions.load_psd = Some(p_str),
            DialogKind::SavePsd => actions.save_psd = Some(p_str),
            DialogKind::OpenAseprite => actions.load_aseprite = Some(p_str),
            DialogKind::SavePng => actions.save_png = Some(p_str),
            DialogKind::OpenSlop => actions.load_slop = Some(p_str),
            DialogKind::SaveSlop => actions.save_slop = Some(p_str),
            DialogKind::ExportLayersZip => actions.export_layers_zip = Some(p_str),
            DialogKind::OpenModel3d => {
                actions.load_model_3d = Some(p_str);
            }
            DialogKind::Open3dSlop => actions.load_3dslop = Some(p_str),
            DialogKind::Save3dSlop => actions.save_3dslop = Some(p_str),
            DialogKind::SaveGif => actions.save_gif = Some(p_str),
            DialogKind::Save3dRenderPng => actions.save_3d_render_png = Some(p_str),
            DialogKind::New3dSlopModel => {
                actions.load_3dslop = None;
                actions.save_3dslop = None;
                actions.load_model_3d = Some(p_str);
                state.studio_mode = StudioMode::TexturePaint3D;
            }
            DialogKind::PickAnimDir => state.anim_export_dir = p_str,
            DialogKind::ImportCanvasImage => actions.import_canvas_image = Some(p_str),
            DialogKind::OpenReferenceImage => actions.load_reference_image = Some(p_str),
            DialogKind::OpenRefPanel => actions.load_ref_panel = Some(p_str),
            DialogKind::SaveRefPanel => actions.save_ref_panel = Some(p_str),
            DialogKind::OpenCanvasBgTexture => actions.load_canvas_bg_texture = Some(p_str),
            DialogKind::OpenFontFile => actions.load_font_file = Some(p_str),
            DialogKind::SaveTimelapseMp4 => actions.save_timelapse_mp4 = Some(p_str),
            DialogKind::SaveTimelapseGif => actions.save_timelapse_gif = Some(p_str),
        }
        return;
    }

    if !close_modal {
        state.view.file_browser = Some(modal);
    }
}

pub(super) fn file_matches_dialog_kind(kind: DialogKind, path: &std::path::Path) -> bool {
    kind.matches_extension(path)
}

pub(super) fn draw_profiler_hud(
    ctx: &egui::Context,
    state: &mut StudioState,
    prof: &ProfilerSnapshot,
) {
    let screen = ctx.content_rect();
    let w = (screen.width() - 16.0).clamp(180.0, 224.0);
    let mut open = state.view.show_profiler_hud;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Profiler",
            width: w,
            max_width: w,
            default_pos: Some([12.0, 44.0]),
            resizable: false,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            let fps_col = if prof.p95_frame_ms > 16.67 {
                STATUS_WARN
            } else if prof.p95_frame_ms <= 8.33 && prof.p95_frame_ms > 0.0 {
                STATUS_OK
            } else {
                ACCENT_VIOLET
            };
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("{:.0} FPS", prof.fps))
                        .strong()
                        .size(15.0)
                        .color(fps_col),
                );
                ui.small(format!(
                    "avg {:.2} | p95 {:.2} | pk {:.2} ms",
                    prof.avg_frame_ms, prof.p95_frame_ms, prof.peak_frame_ms
                ));
            });
            ui.small(format!(
                "Frame {:.2} | UI {:.2} | Compose {:.2} | Dab {:.2} ms",
                prof.frame_ms, prof.ui_ms, prof.compose_ms, prof.dab_ms
            ));
            ui.small(format!(
                "GPU Tiles: {} (evict {}) ~{:.1} MB VRAM",
                prof.gpu_tile_count, prof.gpu_evicted_tiles, prof.approx_vram_mb
            ));
            ui.small(format!(
                "Undo: {} steps (~{:.1} MB RAM)",
                prof.undo_steps, prof.undo_bytes_mb
            ));

            let (rect, _) = ui.allocate_exact_size(egui::vec2(194.0, 34.0), egui::Sense::hover());
            if ui.is_rect_visible(rect) && !prof.history_ms.is_empty() {
                let p = ui.painter();
                p.rect_filled(rect, 4.0, BG_WELL);
                let max_ms = prof.peak_frame_ms.max(16.67);
                let bw = rect.width() / prof.history_ms.len().max(1) as f32;
                for (i, &ms) in prof.history_ms.iter().enumerate() {
                    let frac = (ms / max_ms).clamp(0.05, 1.0);
                    let h = frac * (rect.height() - 4.0);
                    let x0 = rect.min.x + (i as f32) * bw;
                    let col = if ms > 16.67 {
                        STATUS_WARN
                    } else {
                        ACCENT_INDIGO
                    };
                    p.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x0, rect.max.y - 2.0 - h),
                            egui::pos2((x0 + bw - 0.5).max(x0 + 1.0), rect.max.y - 2.0),
                        ),
                        1.0,
                        col,
                    );
                }
            }
        },
    );
    state.view.show_profiler_hud = open;
}

// ── Startup Home Screen (Recent `.slop` Files + Brush Import Menu) ───────────────────────────────
