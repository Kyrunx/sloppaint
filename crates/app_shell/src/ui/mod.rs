//! Studio UI layer built with `egui`: theme, dock chrome, panels, editors, and launcher.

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

pub use crate::studio_state::*;

mod brush_editor;
mod chrome;
mod collab;
mod dialogs;
mod dock;
mod launcher;
mod layers;
mod mobile;
mod prefs;
mod ref_panel;
mod rulers_3d;
mod theme;
mod timelapse;
mod timeline;

use self::rulers_3d::*;
use brush_editor::*;
use chrome::*;
use collab::*;
use dialogs::*;
use dock::*;
use launcher::*;
use layers::*;
use mobile::*;
use prefs::*;
use ref_panel::*;
use theme::*;
use timelapse::*;
use timeline::*;

pub use chrome::{ToolParamField, ToolParamSpec, is_non_mobile_portrait, tool_param_specs};
pub(crate) use theme::linear_to_hsv;
pub use theme::{BRAND_FONT_NAME, brand_font, brand_rich};

pub fn draw_studio_ui(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    timeline: &mut Timeline,
    mesh_3d: &mut Mesh3D,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
) -> UiActions {
    let ctx = ui.ctx().clone();
    let compact_ui = state
        .view
        .mobile_compact_ui
        .unwrap_or_else(|| ctx.content_rect().width() < 900.0);
    set_active_theme(&state.preferences.theme);
    apply_sloppaint_theme(&ctx, compact_ui, &state.preferences);

    let mut actions = UiActions::default();
    if state.view.show_home_screen {
        draw_home_launcher(&ctx, state, &mut actions);
        if state.view.show_preferences_window {
            draw_preferences_window(&ctx, state, compact_ui, &mut actions);
        }
        if state.view.file_browser.is_some() {
            draw_file_browser_modal(&ctx, state, &mut actions);
        }
        state.sync_active_brush_preset();
        return actions;
    }

    draw_canvas_overlay(&ctx, overlay);
    draw_top_bar(
        ui,
        state,
        timeline,
        mesh_3d,
        selection,
        overlay,
        compact_ui,
        &mut actions,
    );
    if state.view.show_timeline_bar && state.studio_mode == StudioMode::Canvas2D {
        draw_timeline_bar(ui, state, doc, timeline, &mut actions);
    }
    if compact_ui {
        draw_mobile_compact_chrome(ui, &ctx, state, doc, selection, overlay, &mut actions);
    } else {
        draw_left_tool_dock(&ctx, state, &mut actions);
        draw_right_panels(&ctx, state, doc, &mut actions);
        if state.view.show_tools_hud {
            draw_tools_hud(&ctx, state, selection, overlay, &mut actions);
        }
        if state.view.show_brush_editor {
            draw_brush_editor_window(&ctx, state, &mut actions);
        }
    }
    if state.view.show_adjustments_window {
        draw_adjustments_window(&ctx, state, doc, &mut actions);
    }
    if state.view.show_canvas_bg_window {
        draw_canvas_background_window(&ctx, state, doc, &mut actions);
    }
    if state.view.show_rulers_3d_window {
        draw_rulers_3d_window(&ctx, state, mesh_3d, &mut actions);
    }
    if state.view.show_reference_window {
        draw_reference_image_window(&ctx, state, &mut actions);
    }
    if state.view.show_collab_window {
        draw_collab_window(&ctx, state, doc, &mut actions);
    }
    if state.view.show_timelapse_window {
        draw_timelapse_window(&ctx, state, &mut actions);
    }
    if state.view.show_profiler_hud {
        draw_profiler_hud(&ctx, state, &overlay.profiler);
    }
    if state.view.show_shortcuts_help {
        draw_shortcuts_window(&ctx, state);
    }
    if state.view.show_preferences_window {
        draw_preferences_window(&ctx, state, compact_ui, &mut actions);
    }
    if state.view.layer_context_menu.is_some() {
        draw_layer_context_menu(&ctx, state, doc, &mut actions);
    }
    if state.palettes.context_menu.is_some() {
        draw_palette_context_menu(&ctx, state, &mut actions);
    }
    if state.view.show_export_menu {
        draw_export_menu_popup(&ctx, state, &mut actions);
    }
    if state.view.show_3d_scene_panel {
        draw_3d_scene_window(&ctx, state, mesh_3d, &mut actions);
    }
    if state.view.file_browser.is_some() {
        draw_file_browser_modal(&ctx, state, &mut actions);
    }
    draw_status_toast(&ctx, state, compact_ui, &mut actions);
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("sloppaint_central_rect"),
            ui.available_rect_before_wrap(),
        );
    });
    state.sync_active_brush_preset();
    actions
}

// ── Styling Helpers ──────────────────────────────────────────────────────────────────────────────

fn draw_canvas_overlay(ctx: &egui::Context, overlay: &CanvasOverlay) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::unique("canvas_gizmo_overlay"),
    ));
    let ppp = ctx.pixels_per_point().max(0.5);
    let to_pt = |p: [f32; 2]| egui::pos2(p[0] / ppp, p[1] / ppp);

    if let Some(ref drop_label) = overlay.hovered_drop_label {
        let screen = ctx.content_rect();
        painter.rect_stroke(
            screen.shrink(8.0),
            12.0,
            egui::Stroke::new(3.0, ACCENT_VIOLET),
            egui::StrokeKind::Inside,
        );
        let banner = egui::Rect::from_center_size(screen.center(), egui::vec2(380.0, 58.0));
        painter.rect_filled(banner, 12.0, BG_CARD);
        painter.text(
            banner.center(),
            egui::Align2::CENTER_CENTER,
            format!("Drop to Import: {drop_label}"),
            egui::FontId::proportional(16.0),
            egui::Color32::WHITE,
        );
    }

    if let Some((min_s, max_s)) = overlay.selection_bounds_screen {
        let rect = egui::Rect::from_two_pos(to_pt(min_s), to_pt(max_s));
        painter.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.5, ACCENT_INDIGO),
            egui::StrokeKind::Outside,
        );
    }

    if let Some((a, b)) = overlay.select_rect_screen {
        let rect = egui::Rect::from_two_pos(to_pt(a), to_pt(b));
        if overlay.select_is_ellipse {
            let center = rect.center();
            let rx = (rect.width() * 0.5).max(1.0);
            let ry = (rect.height() * 0.5).max(1.0);
            let pts: Vec<egui::Pos2> = (0..=48)
                .map(|i| {
                    let ang = (i as f32 / 48.0) * TAU;
                    egui::pos2(center.x + rx * ang.cos(), center.y + ry * ang.sin())
                })
                .collect();
            painter.add(egui::Shape::line(
                pts,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
            ));
        } else {
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
                egui::StrokeKind::Outside,
            );
        }
    }

    if overlay.lasso_screen_pts.len() >= 2 {
        let pts: Vec<egui::Pos2> = overlay.lasso_screen_pts.iter().map(|&p| to_pt(p)).collect();
        painter.add(egui::Shape::line(
            pts,
            egui::Stroke::new(2.0, ACCENT_VIOLET),
        ));
    }

    if let Some(corners) = overlay.transform_corners_screen {
        let pts = vec![
            to_pt(corners[0]),
            to_pt(corners[1]),
            to_pt(corners[2]),
            to_pt(corners[3]),
        ];
        painter.add(egui::Shape::closed_line(
            pts,
            egui::Stroke::new(2.0, ACCENT_VIOLET),
        ));

        let top_mid = [
            (corners[0][0] + corners[1][0]) * 0.5,
            (corners[0][1] + corners[1][1]) * 0.5,
        ];
        if let Some(rot_h) = overlay.transform_rotate_handle_screen {
            let tm_pt = to_pt(top_mid);
            let rh_pt = to_pt(rot_h);
            painter.line_segment([tm_pt, rh_pt], egui::Stroke::new(1.8, ACCENT_VIOLET));
            painter.circle_filled(rh_pt, 6.0, egui::Color32::WHITE);
            painter.circle_stroke(rh_pt, 6.0, egui::Stroke::new(1.8, ACCENT_INDIGO));
        }

        let edge_mids = [
            top_mid,
            [
                (corners[1][0] + corners[2][0]) * 0.5,
                (corners[1][1] + corners[2][1]) * 0.5,
            ],
            [
                (corners[2][0] + corners[3][0]) * 0.5,
                (corners[2][1] + corners[3][1]) * 0.5,
            ],
            [
                (corners[3][0] + corners[0][0]) * 0.5,
                (corners[3][1] + corners[0][1]) * 0.5,
            ],
        ];
        for em in edge_mids {
            let p = to_pt(em);
            let handle = egui::Rect::from_center_size(p, egui::vec2(8.0, 8.0));
            painter.rect_filled(handle, 2.0, egui::Color32::WHITE);
            painter.rect_stroke(
                handle,
                2.0,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
                egui::StrokeKind::Outside,
            );
        }

        for c in corners {
            let p = to_pt(c);
            let handle = egui::Rect::from_center_size(p, egui::vec2(10.5, 10.5));
            painter.rect_filled(handle, 2.5, egui::Color32::WHITE);
            painter.rect_stroke(
                handle,
                2.5,
                egui::Stroke::new(1.8, ACCENT_INDIGO),
                egui::StrokeKind::Outside,
            );
        }
    }

    if let Some(corners) = overlay.text_box_corners_screen {
        let pts: Vec<egui::Pos2> = corners.iter().map(|&c| to_pt(c)).collect();
        painter.add(egui::Shape::closed_line(
            pts,
            egui::Stroke::new(1.2, text_box_stroke()),
        ));
    }
    if let (Some(top), Some(bottom)) = (overlay.text_caret_screen, overlay.text_caret_bottom_screen)
    {
        // Blink at ~1.4 Hz so the caret reads as an insertion point.
        let blink_on = (ctx.input(|i| i.time) * 1.4).fract() < 0.55;
        if blink_on {
            painter.line_segment(
                [to_pt(top), to_pt(bottom)],
                egui::Stroke::new(2.0, ACCENT_VIOLET),
            );
        }
    }

    if let Some((anchor_s, raw_s, radius_s)) = overlay.pulled_string_tether {
        let a_pt = to_pt(anchor_s);
        let r_pt = to_pt(raw_s);
        let rad = (radius_s / ppp).max(2.0);
        painter.circle_stroke(
            a_pt,
            rad,
            egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied(164, 128, 255, 95),
            ),
        );
        painter.line_segment([a_pt, r_pt], egui::Stroke::new(1.6, ACCENT_VIOLET_BRIGHT));
        painter.circle_filled(a_pt, 3.0, ACCENT_VIOLET_BRIGHT);
    }

    if overlay.show_brush_ring
        && let Some(pos) = overlay.cursor_screen_pos
    {
        let r = (overlay.brush_screen_radius / ppp).max(2.0);
        painter.circle_stroke(to_pt(pos), r, egui::Stroke::new(1.1, brush_ring_stroke()));
    }

    for &(a, b, kind) in &overlay.guide_segments_screen {
        painter.line_segment(
            [to_pt(a), to_pt(b)],
            egui::Stroke::new(1.1, guide_stroke_color(kind)),
        );
    }

    for (idx, &vp) in overlay.vanishing_points_screen.iter().enumerate() {
        let p = to_pt(vp);
        painter.circle_stroke(p, 7.0, egui::Stroke::new(1.6, ACCENT_VIOLET));
        painter.text(
            egui::pos2(p.x + 10.0, p.y - 10.0),
            egui::Align2::LEFT_BOTTOM,
            format!("VP{}", idx + 1),
            egui::FontId::proportional(11.0),
            TEXT_PRIMARY,
        );
    }

    for rc in &overlay.remote_cursors {
        let p = to_pt(rc.screen_pos);
        let col = egui::Color32::from_rgb(rc.color_rgb[0], rc.color_rgb[1], rc.color_rgb[2]);
        painter.circle_stroke(p, 8.0, egui::Stroke::new(2.0, col));
        painter.circle_filled(p, 2.5, col);
        let label_pos = egui::pos2(p.x + 11.0, p.y - 11.0);
        let galley = painter.layout_no_wrap(
            rc.name.clone(),
            egui::FontId::proportional(11.0),
            egui::Color32::WHITE,
        );
        let bg_rect = egui::Rect::from_min_size(
            label_pos - egui::vec2(4.0, 2.0),
            galley.size() + egui::vec2(8.0, 4.0),
        );
        painter.rect_filled(
            bg_rect,
            4.0,
            egui::Color32::from_rgba_unmultiplied(18, 22, 34, 210),
        );
        painter.rect_stroke(
            bg_rect,
            4.0,
            egui::Stroke::new(1.0, col),
            egui::StrokeKind::Inside,
        );
        painter.galley(label_pos, galley, egui::Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_font_is_registered_in_shared_context() {
        let ctx = crate::sloppaint_egui_context();
        let ok = ctx.fonts(|f| {
            let defs = f.definitions();
            defs.font_data.contains_key(BRAND_FONT_NAME)
                && defs
                    .families
                    .contains_key(&egui::FontFamily::Name(BRAND_FONT_NAME.into()))
        });
        assert!(
            ok,
            "the bundled MangoFill brand font must be registered as a named family"
        );
    }

    #[test]
    fn delete_brush_preset_and_pack_updates_selection_cleanly() {
        let mut state = StudioState::default();
        assert!(state.view.show_tools_hud && state.view.show_brush_editor);
        let starter_count = state.presets.len();
        let mut imported = state.presets[0].clone();
        imported.name = "Pack Brush A".to_string();
        state.presets.push(imported.clone());
        state
            .preset_sources
            .push(Some("/tmp/test_pack.abr".to_string()));
        imported.name = "Pack Brush B".to_string();
        state.presets.push(imported);
        state
            .preset_sources
            .push(Some("/tmp/test_pack.abr".to_string()));
        state.active_preset = Some(starter_count + 1);

        let (name, next) = state.remove_brush_preset(starter_count).unwrap();
        assert_eq!(name, "Pack Brush A");
        assert_eq!(next, Some(starter_count));

        let (removed, next_after_pack) = state.remove_brush_pack("/tmp/test_pack.abr");
        assert_eq!(removed, 1);
        assert_eq!(next_after_pack, Some(0));
        assert_eq!(state.presets.len(), starter_count);
    }

    #[test]
    fn hsv_linear_round_trip_preserves_primary_colors() {
        let blue = LinearRgba::from_srgb_u8(24, 72, 224, 255);
        let [h, s, v] = linear_to_hsv(blue);
        let back = hsv_to_linear(h, s, v);
        assert!((back.r - blue.r).abs() < 1e-4);
        assert!((back.g - blue.g).abs() < 1e-4);
        assert!((back.b - blue.b).abs() < 1e-4);
    }

    #[test]
    fn sync_and_duplicate_brush_preset_retains_settings_across_tools() {
        let mut state = StudioState::default();
        state.brush.radius_px = 48.0;
        state.brush_dynamics.stabilization = 0.85;
        state.sync_active_brush_preset();

        // Simulate switching tools cleanly and restoring preset #0.
        // active_tool is renderer-owned; presets sync directly on StudioState.
        assert!((state.presets[0].params.radius_px - 48.0).abs() < 1e-5);
        assert!((state.presets[0].dynamics.stabilization - 0.85).abs() < 1e-5);

        let copy_idx = state.duplicate_active_brush_preset().unwrap();
        assert_eq!(state.active_preset, Some(copy_idx));
        assert!((state.presets[copy_idx].params.radius_px - 48.0).abs() < 1e-5);
        assert!(state.presets[copy_idx].name.ends_with("Copy"));

        assert!(!state.rename_brush_preset(copy_idx, "   "));
        assert!(!state.rename_brush_preset(999, "Nope"));
        assert!(state.rename_brush_preset(copy_idx, "  Dry Charcoal  "));
        assert_eq!(state.presets[copy_idx].name, "Dry Charcoal");
    }

    #[test]
    fn home_screen_starts_open_and_deduplicates_recent_slop_files() {
        let mut state = StudioState::default();
        assert!(state.view.show_home_screen);
        state.record_recent_slop("/art/one.slop");
        state.record_recent_slop("/art/two.slop");
        state.record_recent_slop("/art/one.slop");
        assert_eq!(
            state.readback().recent_slop_files(),
            vec!["/art/one.slop".to_string(), "/art/two.slop".to_string()]
        );
        assert!(state.autosave_enabled);
        assert_eq!(state.autosave_interval_secs, 120);
    }

    #[test]
    fn short_tool_names_cover_all_tools() {
        for tool in [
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
            assert!(!short_tool_name(tool).is_empty());
        }
    }

    #[test]
    fn palette_grab_replace_cap_and_double_tap_gradient_work() {
        let mut state = StudioState::default();
        let new_idx = state.palettes.create_new(&state.picker);
        assert_eq!(state.palettes.active, new_idx);
        assert_eq!(state.palettes.decks[new_idx].colors.len(), 2);

        // Set primary to red, secondary to blue, and test short-press grab + cap at 40.
        state.palettes.edit_secondary_swatch = false;
        state.picker.primary = LinearRgba::from_srgb_u8(255, 0, 0, 255);
        state.picker.set_bridge_t(0.0);
        assert!(state.replace_palette_slot(0));
        state.picker.primary = LinearRgba::from_srgb_u8(0, 0, 255, 255);
        state.picker.set_bridge_t(0.0);
        for _ in 0..50 {
            let _ = state.add_active_color_to_palette();
        }
        assert_eq!(
            state.palettes.decks[new_idx].colors.len(),
            MAX_PALETTE_COLORS
        );
        assert!(state.add_active_color_to_palette().is_none());

        // Double tap slot 0 then slot 4 -> blends slots 1..=3 smoothly from red to blue.
        assert_eq!(state.double_tap_palette_slot(0), None);
        assert_eq!(state.double_tap_palette_slot(4), Some((0, 4)));
        let mid = state.palettes.decks[new_idx].colors[2];
        assert_ne!(mid, [0, 0, 255, 255]);
        assert!(mid[0] > 20 && mid[2] > 20);

        // Grab slot 2 back into picker.
        let sec = state.palettes.edit_secondary_swatch;
        let grabbed = state
            .palettes
            .grab_slot_as(2, sec, &mut state.picker)
            .0
            .unwrap();
        assert_eq!(grabbed, mid);
        assert_eq!(state.picker.picked_color().to_srgb_u8(), mid);

        // Persistence round-trip preserves names and up to 40 colors safely.
        let encoded = encode_palettes_file(&state.palettes.decks);
        let decoded = decode_palettes_file(&encoded);
        assert_eq!(decoded.len(), state.palettes.decks.len());
        assert_eq!(decoded[new_idx].colors.len(), MAX_PALETTE_COLORS);
        assert_eq!(decoded[new_idx].colors[0], [255, 0, 0, 255]);
        assert_eq!(decoded[new_idx].colors[2], mid);
    }

    #[test]
    fn non_mobile_portrait_detection_respects_orientation_and_compact_flag() {
        assert!(is_non_mobile_portrait(720.0, 1280.0, false));
        assert!(!is_non_mobile_portrait(1280.0, 720.0, false));
        assert!(!is_non_mobile_portrait(720.0, 1280.0, true));
    }

    #[test]
    fn workspace_layout_round_trip_and_toast_error_detection_work() {
        let mut src = StudioState::default();
        src.view.show_tools_hud = false;
        src.view.show_timeline_bar = false;
        src.view.show_reference_window = true;
        src.view.color_panel_tab = ColorPanelTab::Palettes;
        src.view.color_panel_mode = RightPanelMode::Floating;
        src.view.layers_panel_mode = RightPanelMode::Collapsed;
        src.view.mobile_compact_ui = Some(false);
        src.palm_rejection = true;
        src.autosave_enabled = false;
        src.autosave_interval_secs = 240;

        let encoded = encode_workspace_layout(&src);
        let mut dst = StudioState::default();
        apply_workspace_layout(&mut dst, &encoded);

        assert!(!dst.view.show_tools_hud);
        assert!(!dst.view.show_timeline_bar);
        assert!(dst.view.show_reference_window);
        assert!(dst.palm_rejection);
        assert!(!dst.autosave_enabled);
        assert_eq!(dst.autosave_interval_secs, 240);
        assert_eq!(dst.view.color_panel_tab, ColorPanelTab::Palettes);
        assert_eq!(dst.view.color_panel_mode, RightPanelMode::Floating);
        assert_eq!(dst.view.layers_panel_mode, RightPanelMode::Collapsed);
        assert_eq!(dst.view.mobile_compact_ui, Some(false));

        // Corrupt values fall back cleanly without panicking.
        apply_workspace_layout(
            &mut dst,
            "autosave_interval_secs=abc\ncolor_panel_mode=bogus\nlayers_panel_mode=nope\nunknown_key=123\n",
        );
        assert_eq!(dst.autosave_interval_secs, 240);
        assert_eq!(dst.view.color_panel_mode, RightPanelMode::Floating);
        assert_eq!(dst.view.layers_panel_mode, RightPanelMode::Collapsed);

        assert!(toast_is_error_message(
            "PSD import error: malformed signature"
        ));
        assert!(toast_is_error_message(
            "Cannot read folder: permission denied"
        ));
        assert!(!toast_is_error_message(
            "Saved project.slop to Android storage"
        ));
    }

    #[test]
    fn brush_preview_renders_differently_when_settings_change() {
        let base_state = StudioState::default();
        let base_img = render_brush_stroke_preview_rgba(&base_state, 160, 54);
        let base_hash = brush_preview_hash(&base_state, 160, 54);

        let mut spaced_state = StudioState::default();
        spaced_state.brush.spacing_ratio = 1.4;
        assert_ne!(brush_preview_hash(&spaced_state, 160, 54), base_hash);
        assert_ne!(
            render_brush_stroke_preview_rgba(&spaced_state, 160, 54),
            base_img
        );

        let mut scattered_state = StudioState::default();
        scattered_state.brush_dynamics.scatter = 1.2;
        scattered_state.brush_dynamics.size_jitter = 0.7;
        assert_ne!(brush_preview_hash(&scattered_state, 160, 54), base_hash);
        assert_ne!(
            render_brush_stroke_preview_rgba(&scattered_state, 160, 54),
            base_img
        );

        let mut shaped_state = StudioState::default();
        shaped_state.brush_dynamics.roundness = 0.25;
        shaped_state.brush_dynamics.angle_deg = 45.0;
        assert_ne!(
            render_brush_tip_preview_rgba(&shaped_state, 54, 54),
            render_brush_tip_preview_rgba(&base_state, 54, 54)
        );
    }

    #[test]
    fn layer_drop_zone_classification_splits_above_group_and_below() {
        let r = egui::Rect::from_min_size(egui::pos2(0.0, 100.0), egui::vec2(200.0, 40.0));
        let tid = LayerId(7);
        assert_eq!(
            classify_layer_drop_zone(r, 104.0, tid),
            LayerDropZone::Above(tid)
        );
        assert_eq!(
            classify_layer_drop_zone(r, 120.0, tid),
            LayerDropZone::GroupOnto(tid)
        );
        assert_eq!(
            classify_layer_drop_zone(r, 136.0, tid),
            LayerDropZone::Below(tid)
        );
    }

    #[test]
    fn palette_context_menu_actions_insert_move_sort_and_dedup_work() {
        let mut s = StudioState::default();
        s.palettes = PaletteState {
            decks: vec![ColorPalette {
                name: "Deck".to_string(),
                colors: vec![
                    [255, 255, 255, 255],
                    [255, 0, 0, 255],
                    [255, 0, 0, 255],
                    [10, 10, 10, 255],
                ],
            }],
            active: 0,
            ..Default::default()
        };

        // Deduplicate preserves first-seen order and drops exact repeats.
        assert_eq!(s.deduplicate_active_palette(), 1);
        assert_eq!(s.palettes.decks[0].colors.len(), 3);

        // Sort by luma puts darkest first and white last.
        assert!(s.sort_active_palette(true));
        assert_eq!(s.palettes.decks[0].colors[0], [10, 10, 10, 255]);
        assert_eq!(s.palettes.decks[0].colors[2], [255, 255, 255, 255]);

        // Duplicate & move swatch cleanly.
        assert_eq!(s.duplicate_palette_slot(0), Some(1));
        assert_eq!(s.palettes.decks[0].colors[1], [10, 10, 10, 255]);
        assert_eq!(s.move_palette_slot(2, 1), Some(3));
        assert_eq!(s.palettes.decks[0].colors[3], [255, 0, 0, 255]);

        // Insert active picker color explicitly into Secondary grab test.
        s.picker.primary = LinearRgba::from_srgb_u8(0, 180, 90, 255);
        s.picker.set_bridge_t(0.0);
        assert!(s.insert_palette_slot(0));
        assert_eq!(s.palettes.decks[0].colors[0], [0, 180, 90, 255]);
        assert_eq!(s.grab_palette_slot_as(0, true), Some([0, 180, 90, 255]));
        assert_eq!(s.picker.secondary.to_srgb_u8(), [0, 180, 90, 255]);
    }

    #[test]
    fn text_tool_selection_requests_intent_without_mutating_readback() {
        let state = StudioState::default();
        let actions = UiActions {
            set_tool: Some(ToolKind::Text),
            ..Default::default()
        };
        assert_eq!(actions.set_tool, Some(ToolKind::Text));
        assert_eq!(state.readback().active_tool(), ToolKind::Brush);
        assert!(!actions.begin_transform);
        assert!(!actions.commit_transform);
    }

    #[test]
    fn font_dialog_matches_font_extensions() {
        use std::path::Path;
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.ttf")
        ));
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.otf")
        ));
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("FONT.TTC")
        ));
        assert!(!file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.png")
        ));
        assert!(!file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.woff")
        ));
    }

    #[test]
    fn non_compact_right_panels_render_across_all_dock_modes() {
        let ctx = crate::sloppaint_egui_context();
        let modes = [
            RightPanelMode::Docked,
            RightPanelMode::Floating,
            RightPanelMode::Collapsed,
        ];
        for color_mode in modes {
            for layers_mode in modes {
                for color_tab in [ColorPanelTab::Colors, ColorPanelTab::Palettes] {
                    let mut state = StudioState::default();
                    state.view.show_home_screen = false;
                    state.view.mobile_compact_ui = Some(false);
                    state.view.color_panel_tab = color_tab;
                    state.view.color_panel_mode = color_mode;
                    state.view.layers_panel_mode = layers_mode;
                    let mut doc = Document::new(64, 64).unwrap();
                    let mut timeline = Timeline::new(2, 12.0).unwrap();
                    let mut mesh_3d = ::rulers_3d::builtin_mannequin();
                    let selection = SelectionMask::default();
                    let overlay = CanvasOverlay::default();
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1280.0, 800.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| {
                        let _ = draw_studio_ui(
                            ui,
                            &mut state,
                            &mut doc,
                            &mut timeline,
                            &mut mesh_3d,
                            &selection,
                            &overlay,
                        );
                    });
                    assert!(
                        !out.shapes.is_empty(),
                        "expected rendered shapes for ({color_mode:?}, {layers_mode:?}, tab={color_tab:?})"
                    );
                    out.textures_delta.clear();
                }
            }
        }
    }

    #[test]
    fn theme_tokens_and_contrast_meet_aa_without_ctx() {
        fn rel_luminance(c: egui::Color32) -> f64 {
            let [r, g, b, _] = c.to_srgba_unmultiplied();
            let lin =
                |u: u8| -> f64 { f64::from(paint_pigment::srgb_to_linear(f32::from(u) / 255.0)) };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        }
        fn contrast_ratio(a: egui::Color32, b: egui::Color32) -> f64 {
            let la = rel_luminance(a);
            let lb = rel_luminance(b);
            let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
            (hi + 0.05) / (lo + 0.05)
        }

        // Concentric outer/inner rounding invariant for floating cards.
        assert_eq!(RADIUS_CARD, RADIUS_INNER + CARD_PADDING as u8);

        // Text on surfaces >= 4.5:1 (WCAG AA).
        assert!(contrast_ratio(TEXT_PRIMARY, BG_TOP_BAR) >= 4.5);
        assert!(contrast_ratio(TEXT_PRIMARY, BG_CARD) >= 4.5);
        assert!(contrast_ratio(TEXT_PRIMARY, BG_CARD_ALT) >= 4.5);
        assert!(contrast_ratio(TEXT_MUTED, BG_TOP_BAR) >= 4.5);

        // Dark ink on bright accents >= 4.5:1.
        for accent in [
            ACCENT_VIOLET,
            ACCENT_INDIGO,
            STAR_GOLD,
            ACCENT_VIOLET_BRIGHT,
            ACCENT_VIOLET_DEEP,
        ] {
            assert!(
                contrast_ratio(INK_ON_ACCENT, accent) >= 4.5,
                "INK_ON_ACCENT failed AA contrast on {accent:?}"
            );
        }

        // Semantic tokens stay distinct.
        assert_ne!(STATUS_WARN, STATUS_OK);
        assert_ne!(STATUS_ERR_SOFT, STATUS_OK);
        assert_ne!(BG_WELL, BG_CARD);
    }

    #[test]
    fn tool_param_specs_cover_all_tools_with_valid_ranges() {
        use std::collections::HashSet;
        for tool in [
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
            let specs = tool_param_specs(tool);
            let mut seen = HashSet::new();
            for spec in specs {
                assert!(spec.min.is_finite() && spec.max.is_finite());
                assert!(
                    spec.min < spec.max,
                    "{tool:?} {:?} invalid range",
                    spec.field
                );
                assert!(spec.mobile_speed > 0.0);
                assert!(
                    seen.insert(spec.field as u8),
                    "duplicate field {:?} for {tool:?}",
                    spec.field
                );
            }
            if matches!(tool, ToolKind::Smudge) {
                assert_eq!(specs[0].field, ToolParamField::ToolRadius);
                assert!((specs[0].max - 120.0).abs() < f32::EPSILON);
            }
            if matches!(tool, ToolKind::Liquify) {
                assert_eq!(specs[0].field, ToolParamField::ToolRadius);
                assert!((specs[0].max - 160.0).abs() < f32::EPSILON);
            }
        }
    }

    #[test]
    fn brand_star_geometry_matches_app_icon() {
        let pts = crate::app_icon::unit_star_points(0.0, 0.0, 1.0);
        for (i, &(x, y)) in pts.iter().enumerate() {
            let r = (x * x + y * y).sqrt();
            let expected_r = if i % 2 == 0 {
                crate::app_icon::STAR_OUTER_SCALES[i / 2]
            } else {
                crate::app_icon::STAR_INNER_SCALES[i / 2]
            };
            assert!(
                (r - expected_r).abs() < 1e-5,
                "star vertex {i} radius {r} != {expected_r}"
            );
            let mut angle = y.atan2(x);
            let mut expected_angle = -std::f32::consts::FRAC_PI_2
                + (i as f32) * (std::f32::consts::TAU / 10.0)
                + crate::app_icon::STAR_TILT_RAD;
            while expected_angle > std::f32::consts::PI {
                expected_angle -= std::f32::consts::TAU;
            }
            while expected_angle < -std::f32::consts::PI {
                expected_angle += std::f32::consts::TAU;
            }
            while angle > std::f32::consts::PI {
                angle -= std::f32::consts::TAU;
            }
            let diff = (angle - expected_angle).abs();
            let wrap_diff = diff.min(std::f32::consts::TAU - diff);
            assert!(
                wrap_diff < 1e-5,
                "star vertex {i} angle mismatch: {wrap_diff}"
            );
        }
    }

    #[test]
    fn mobile_compact_ui_renders_across_phone_and_tablet_viewports() {
        let ctx = crate::sloppaint_egui_context();
        for (w, h, tab) in [
            (390.0f32, 844.0f32, MobileDrawerTab::Closed),
            (390.0, 844.0, MobileDrawerTab::Brush),
            (844.0, 390.0, MobileDrawerTab::Color),
        ] {
            let mut state = StudioState::default();
            state.view.show_home_screen = false;
            state.view.mobile_compact_ui = Some(true);
            state.view.mobile_drawer_tab = tab;
            let mut doc = Document::new(64, 64).unwrap();
            let mut timeline = Timeline::new(2, 12.0).unwrap();
            let mut mesh_3d = ::rulers_3d::builtin_mannequin();
            let selection = SelectionMask::default();
            let overlay = CanvasOverlay::default();
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let _ = draw_studio_ui(
                    ui,
                    &mut state,
                    &mut doc,
                    &mut timeline,
                    &mut mesh_3d,
                    &selection,
                    &overlay,
                );
            });
            assert!(
                !out.shapes.is_empty(),
                "expected compact mobile UI shapes for {w}x{h} tab={tab:?}"
            );
            out.textures_delta.clear();
        }
    }

    #[test]
    fn starter_brushes_have_unique_names_and_valid_procedural_masks() {
        let state = StudioState::default();
        assert_eq!(state.presets.len(), 12);
        let mut names = std::collections::HashSet::new();
        let mut textured_tips = 0usize;
        let mut textured_grains = 0usize;
        for preset in &state.presets {
            assert!(
                names.insert(preset.name.clone()),
                "duplicate preset {}",
                preset.name
            );
            assert!(preset.params.radius_px > 0.0 && preset.params.radius_px.is_finite());
            if let Some(tip) = &preset.tip {
                assert!(tip.width >= 32 && tip.height >= 32);
                assert!(tip.alpha.iter().any(|&a| a > 0.5));
                assert!(tip.alpha.iter().any(|&a| a < 0.2));
                textured_tips += 1;
            }
            if let Some(grain) = &preset.texture {
                assert!(grain.width >= 64 && grain.height >= 64);
                assert!(grain.alpha.iter().all(|a| a.is_finite()));
                textured_grains += 1;
            }
        }
        assert!(textured_tips >= 8);
        assert!(textured_grains >= 5);
    }

    #[test]
    fn launcher_screen_size_option_adjusts_to_rotated_screens() {
        let ctx = crate::sloppaint_egui_context();
        let mut state = StudioState::default();
        state.view.show_home_screen = true;
        state.view.home_use_screen_size = true;
        let mut doc = Document::new_clamped(64, 64);
        let mut timeline = Timeline::new_clamped(2, 12.0);
        let mut mesh_3d = ::rulers_3d::builtin_mannequin();
        let selection = SelectionMask::default();
        let overlay = CanvasOverlay::default();

        // 1) Landscape viewport 1600x900 -> Screen preset sets 1600x900.
        let raw_landscape = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 900.0),
            )),
            ..Default::default()
        };
        let mut out_l = ctx.run_ui(raw_landscape, |ui| {
            let _ = draw_studio_ui(
                ui,
                &mut state,
                &mut doc,
                &mut timeline,
                &mut mesh_3d,
                &selection,
                &overlay,
            );
        });
        out_l.textures_delta.clear();
        assert_eq!((state.home_preset_w, state.home_preset_h), (1600, 900));

        // 2) Rotated portrait viewport 900x1600 -> Screen preset auto-rotates to 900x1600.
        let raw_portrait = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1600.0),
            )),
            ..Default::default()
        };
        let mut out_p = ctx.run_ui(raw_portrait, |ui| {
            let _ = draw_studio_ui(
                ui,
                &mut state,
                &mut doc,
                &mut timeline,
                &mut mesh_3d,
                &selection,
                &overlay,
            );
        });
        out_p.textures_delta.clear();
        assert_eq!((state.home_preset_w, state.home_preset_h), (900, 1600));
    }

    #[test]
    fn preferences_window_and_theme_presets_render_and_preserve_contrast() {
        for preset in [
            ThemePreset::SloppaintViolet,
            ThemePreset::MidnightCharcoal,
            ThemePreset::OceanTeal,
            ThemePreset::WarmEmber,
            ThemePreset::RoseQuartz,
        ] {
            let theme = StudioTheme::from_preset(preset);
            let resolved = resolve_studio_theme(&theme);
            let mid = resolved
                .accent_secondary
                .lerp_to_gamma(resolved.accent_primary, 0.5);
            let la = color_rel_luminance(mid);
            let lb = color_rel_luminance(resolved.ink_on_accent);
            let contrast = (la.max(lb) + 0.05) / (la.min(lb) + 0.05);
            assert!(
                contrast >= 4.2,
                "preset {preset:?} CTA ink contrast {contrast} too low"
            );
        }

        let ctx = crate::sloppaint_egui_context();
        let mut state = StudioState::default();
        state.view.show_home_screen = false;
        state.view.show_preferences_window = true;
        state.preferences.theme = StudioTheme::from_preset(ThemePreset::OceanTeal);
        let mut doc = Document::new_clamped(64, 64);
        let mut timeline = Timeline::new_clamped(2, 12.0);
        let mut mesh_3d = ::rulers_3d::builtin_mannequin();
        let selection = SelectionMask::default();
        let overlay = CanvasOverlay::default();

        for tab in [
            PreferencesTab::Appearance,
            PreferencesTab::CanvasView,
            PreferencesTab::InputStylus,
            PreferencesTab::FilesSystem,
        ] {
            state.view.preferences_tab = tab;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 800.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let _ = draw_studio_ui(
                    ui,
                    &mut state,
                    &mut doc,
                    &mut timeline,
                    &mut mesh_3d,
                    &selection,
                    &overlay,
                );
            });
            assert!(!out.shapes.is_empty());
            out.textures_delta.clear();
        }
    }
}
