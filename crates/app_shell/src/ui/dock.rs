//! Top menu bar, left tool dock, right dockable/floating panels, color card, and palettes.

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

pub(super) fn draw_file_menu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    if ui.button("Home / Launcher...").clicked() {
        state.view.show_home_screen = true;
        ui.close();
    }
    ui.separator();
    if state.studio_mode == StudioMode::TexturePaint3D {
        if ui.button("Save 3D Texture Project (.3dslop)...").clicked() {
            actions.save_3dslop_dialog = true;
            ui.close();
        }
        if ui.button("Open 3D Texture Project (.3dslop)...").clicked() {
            actions.open_3dslop_dialog = true;
            ui.close();
        }
        if ui.button("New .3dslop from .obj/.fbx...").clicked() {
            actions.new_3dslop_model_dialog = true;
            ui.close();
        }
    } else {
        if ui.button("Save Project (.slop)...").clicked() {
            actions.save_slop_dialog = true;
            ui.close();
        }
        if ui.button("Open Project (.slop)...").clicked() {
            actions.open_slop_dialog = true;
            ui.close();
        }
    }
    if ui.button("Export PNG...").clicked() {
        actions.save_png_dialog = true;
        ui.close();
    }
    if ui.button("Export PSD...").clicked() {
        actions.save_psd_dialog = true;
        ui.close();
    }
    if ui.button("Export Animation...").clicked() {
        state.view.show_export_menu = true;
        state.view.export_menu_anim_open = true;
        ui.close();
    }
    if ui.button("Export Layers (.zip)...").clicked() {
        actions.export_layers_zip_dialog = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Open PSD...").clicked() {
        actions.open_psd_dialog = true;
        ui.close();
    }
    if ui.button("Open Aseprite (.aseprite/.ase)...").clicked() {
        actions.open_aseprite_dialog = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Quick Save PSD").clicked() {
        actions.save_psd = Some(state.readback().psd_path().to_string());
        ui.close();
    }
    if ui.button("Quick Load PSD").clicked() {
        actions.load_psd = Some(state.readback().psd_path().to_string());
        ui.close();
    }
    ui.separator();
    if ui
        .button("Import Brush File (.slopbrush/.abr/.sut/.brush)...")
        .clicked()
    {
        actions.open_brush_dialog = true;
        ui.close();
    }
    if ui.button("Import Procreate Folder...").clicked() {
        actions.open_brush_dir_dialog = true;
        ui.close();
    }
    if ui
        .button("Export Active Brush (.slopbrush/.brush)...")
        .on_hover_text("Export active brush as lossless .slopbrush or Procreate .brush")
        .clicked()
    {
        actions.save_brush_dialog = true;
        ui.close();
    }
    if ui
        .button("Export Brush Pack (.slopbrush/.brushset)...")
        .on_hover_text("Export all loaded brushes into a portable .slopbrush or .brushset archive")
        .clicked()
    {
        actions.save_brush_pack_dialog = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Import 3D Model (.obj/.fbx)...").clicked() {
        actions.open_model_3d_dialog = true;
        ui.close();
    }
    if ui.button("Import Image to Layer...").clicked() {
        actions.open_canvas_image_dialog = true;
        ui.close();
    }
    if ui.button("Open Reference Image...").clicked() {
        actions.open_reference_image_dialog = true;
        ui.close();
    }
}

pub(super) fn draw_edit_menu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    overlay: &CanvasOverlay,
    actions: &mut UiActions,
) {
    if ui
        .add_enabled(
            overlay.undo_count > 0,
            egui::Button::new(format!("Undo ({})  Ctrl+Z", overlay.undo_count)),
        )
        .clicked()
    {
        actions.undo = true;
        ui.close();
    }
    if ui
        .add_enabled(
            overlay.redo_count > 0,
            egui::Button::new(format!("Redo ({})  Ctrl+Y", overlay.redo_count)),
        )
        .clicked()
    {
        actions.redo = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Copy  Ctrl+C").clicked() {
        actions.copy_canvas = true;
        ui.close();
    }
    if ui.button("Cut  Ctrl+X").clicked() {
        actions.cut_canvas = true;
        ui.close();
    }
    if ui
        .add_enabled(overlay.has_clipboard, egui::Button::new("Paste  Ctrl+V"))
        .clicked()
    {
        actions.paste_clipboard = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Select All  Ctrl+A").clicked() {
        actions.select_all = true;
        ui.close();
    }
    if ui.button("Invert Selection  Ctrl+Shift+I").clicked() {
        actions.invert_selection = true;
        ui.close();
    }
    if ui.button("Deselect  Ctrl+D").clicked() {
        actions.clear_selection = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Clear Active Layer").clicked() {
        actions.clear_canvas = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Preferences...  Ctrl+,").clicked() {
        state.view.show_preferences_window = true;
        ui.close();
    }
}

pub(super) fn draw_view_menu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    if ui.button("Fit Canvas to Window").clicked() {
        actions.reset_view = true;
        ui.close();
    }
    ui.separator();
    ui.checkbox(&mut state.view.show_tools_hud, "Show Tools HUD");
    ui.checkbox(&mut state.view.show_brush_editor, "Show Brush Editor");
    if !compact_ui {
        draw_right_panel_view_submenu(
            ui,
            "Color & Palettes Panel",
            &mut state.view.color_panel_mode,
        );
        draw_right_panel_view_submenu(ui, "Layers Panel", &mut state.view.layers_panel_mode);
    }
    ui.checkbox(&mut state.view.show_timeline_bar, "Show Timeline Bar");
    ui.checkbox(
        &mut state.view.show_rulers_3d_window,
        "Show Rulers & 3D Reference",
    );
    ui.checkbox(
        &mut state.view.show_reference_window,
        "Show Reference Image",
    );
    ui.checkbox(&mut state.view.show_adjustments_window, "Show Adjustments");
    ui.checkbox(
        &mut state.view.show_canvas_bg_window,
        "Show Canvas Background",
    );
    ui.checkbox(&mut state.view.show_collab_window, "Show Collab Panel");
    ui.checkbox(&mut state.view.show_timelapse_window, "Show Timelapse");
    ui.separator();
    let mut m_flag = compact_ui;
    if ui.checkbox(&mut m_flag, "Mobile Compact UI").changed() {
        state.view.mobile_compact_ui = Some(m_flag);
    }
    ui.checkbox(&mut state.view.show_profiler_hud, "Show Profiler HUD");
}

pub(super) fn draw_options_menu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    timeline: &mut Timeline,
    actions: &mut UiActions,
) {
    ui.checkbox(&mut state.palm_rejection, "Palm Rejection (Stylus Only)")
        .on_hover_text("When enabled, only stylus touches draw on canvas; finger/palm touches are ignored for drawing.");
    ui.separator();
    ui.checkbox(&mut state.autosave_enabled, "Autosave (Overwrites Self)")
        .on_hover_text(
            "Periodically overwrites the single autosave .slop project file when modified.",
        );
    ui.add_enabled_ui(state.autosave_enabled, |ui| {
        ui.horizontal(|ui| {
            ui.label("Interval:");
            for (label, secs) in [("30s", 30), ("1m", 60), ("2m", 120), ("5m", 300)] {
                if ui
                    .selectable_label(state.autosave_interval_secs == secs, label)
                    .clicked()
                {
                    state.autosave_interval_secs = secs;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::DragValue::new(&mut state.autosave_interval_secs)
                    .range(15..=1800)
                    .suffix("s")
                    .prefix("Custom: "),
            );
            if ui.small_button("Autosave Now").clicked() {
                actions.autosave_now = true;
                ui.close();
            }
        });
    });
    ui.separator();
    if ui.button("Dry Wet Surface Paint").clicked() {
        actions.dry_paint = true;
        ui.close();
    }
    ui.separator();
    if ui
        .checkbox(&mut timeline.onion_skin.enabled, "Onion Skin")
        .changed()
    {
        actions.sync_anim_frame = true;
    }
    ui.checkbox(&mut state.view.show_onion_settings, "Onion Settings");
    if ui.button("Export Animation...").clicked() {
        state.view.show_export_menu = true;
        state.view.export_menu_anim_open = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Preferences...  Ctrl+,").clicked() {
        state.view.show_preferences_window = true;
        ui.close();
    }
    if ui.button("Home / Launcher...").clicked() {
        state.view.show_home_screen = true;
        ui.close();
    }
    if ui.button("Shortcuts & Controls").clicked() {
        state.view.show_shortcuts_help = true;
        ui.close();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_top_bar(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    timeline: &mut Timeline,
    mesh_3d: &mut Mesh3D,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    let screen = ui.ctx().content_rect();
    let portrait_non_mobile = is_non_mobile_portrait(screen.width(), screen.height(), compact_ui);
    let tight = compact_ui || portrait_non_mobile;
    let margin = if compact_ui {
        egui::Margin::symmetric(10, 6)
    } else if portrait_non_mobile {
        egui::Margin::symmetric(8, 4)
    } else {
        egui::Margin::symmetric(14, 7)
    };
    let t = active_theme();
    let frame = egui::Frame::new()
        .fill(t.bg_top_bar)
        .stroke(egui::Stroke::new(1.0, t.border_card))
        .inner_margin(margin);

    egui::Panel::top("sloppaint_top_bar")
        .frame(frame)
        .show(ui, |ui| {
            if compact_ui {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let menu_resp =
                        icon_action_button(ui, true, egui::vec2(30.0, 30.0), draw_hamburger_glyph)
                            .on_hover_text(
                                "Studio Menu (File, Edit, View, 3D, Options, Preferences)",
                            );
                    egui::Popup::menu(&menu_resp).show(|ui| {
                        ui.menu_button("File", |ui| {
                            draw_file_menu_contents(ui, state, actions);
                        });
                        ui.menu_button("Edit", |ui| {
                            draw_edit_menu_contents(ui, state, overlay, actions);
                        });
                        ui.menu_button("View", |ui| {
                            draw_view_menu_contents(ui, state, compact_ui, actions);
                        });
                        ui.menu_button("3D", |ui| {
                            draw_3d_submenu_contents(ui, state, mesh_3d, actions);
                        });
                        ui.menu_button("Options", |ui| {
                            draw_options_menu_contents(ui, state, timeline, actions);
                        });
                        ui.separator();
                        if ui.button("Preferences...").clicked() {
                            state.view.show_preferences_window = true;
                            ui.close();
                        }
                        if ui.button("Home / Launcher...").clicked() {
                            state.view.show_home_screen = true;
                            ui.close();
                        }
                        if ui.button("Shortcuts & Controls").clicked() {
                            state.view.show_shortcuts_help = true;
                            ui.close();
                        }
                    });

                    if icon_action_button(
                        ui,
                        overlay.undo_count > 0,
                        egui::vec2(30.0, 30.0),
                        |p, r, fg| draw_undo_redo_glyph(p, r, fg, false),
                    )
                    .on_hover_text("Undo")
                    .clicked()
                    {
                        actions.undo = true;
                    }
                    if icon_action_button(
                        ui,
                        overlay.redo_count > 0,
                        egui::vec2(30.0, 30.0),
                        |p, r, fg| draw_undo_redo_glyph(p, r, fg, true),
                    )
                    .on_hover_text("Redo")
                    .clicked()
                    {
                        actions.redo = true;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if draw_compact_export_button(ui, egui::vec2(82.0, 30.0))
                            .on_hover_text("Export PNG, PSD, or Animation")
                            .clicked()
                        {
                            state.view.show_export_menu = !state.view.show_export_menu;
                        }
                        if icon_action_button(
                            ui,
                            true,
                            egui::vec2(30.0, 30.0),
                            draw_fit_canvas_glyph,
                        )
                        .on_hover_text("Fit Canvas to Window")
                        .clicked()
                        {
                            actions.reset_view = true;
                        }
                        let active_tool = state.readback().active_tool();
                        if draw_compact_tool_toggle_button(ui, active_tool, egui::vec2(34.0, 30.0))
                            .on_hover_text("Toggle Brush / Eraser")
                            .clicked()
                        {
                            let next = if active_tool == ToolKind::Brush {
                                ToolKind::Eraser
                            } else {
                                ToolKind::Brush
                            };
                            actions.set_tool = Some(next);
                        }
                    });
                });
                return;
            }

            if portrait_non_mobile {
                ui.spacing_mut().item_spacing.x = 3.5;
                ui.spacing_mut().button_padding = egui::vec2(5.5, 3.0);
            } else {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.spacing_mut().button_padding = egui::vec2(8.0, 4.0);
            }
            ui.horizontal(|ui| {
                if portrait_non_mobile {
                    ui.label(brand_rich("slop", 15.0).color(t.brand_wordmark));
                    let (star_r, _) =
                        ui.allocate_exact_size(egui::vec2(14.0, 16.0), egui::Sense::hover());
                    draw_brand_star(ui.painter(), star_r.center(), 5.5, STAR_GOLD);
                } else {
                    ui.label(brand_rich("sloppaint", 16.0).color(t.brand_wordmark));
                    let (star_r, _) =
                        ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::hover());
                    draw_brand_star(ui.painter(), star_r.center(), 6.0, STAR_GOLD);
                    ui.add_space(6.0);
                }

                ui.menu_button("File", |ui| {
                    draw_file_menu_contents(ui, state, actions);
                });

                ui.menu_button("Edit", |ui| {
                    draw_edit_menu_contents(ui, state, overlay, actions);
                });

                ui.menu_button("View", |ui| {
                    draw_view_menu_contents(ui, state, compact_ui, actions);
                });

                ui.menu_button("3D", |ui| {
                    draw_3d_submenu_contents(ui, state, mesh_3d, actions);
                });

                ui.menu_button(if tight { "Opts" } else { "Options" }, |ui| {
                    draw_options_menu_contents(ui, state, timeline, actions);
                });

                if ui
                    .selectable_label(
                        state.view.show_preferences_window,
                        if tight { "Prefs" } else { "Preferences" },
                    )
                    .on_hover_text(
                        "Open Studio Preferences (Theme, Fit-to-Screen, UI Scale, Input)  Ctrl+,",
                    )
                    .clicked()
                {
                    state.view.show_preferences_window = !state.view.show_preferences_window;
                }

                if portrait_non_mobile {
                    // Compressed portrait non-mobile strip bounded inside remaining width so right actions never collide with left menus.
                    let rem_w = ui.available_width().max(40.0);
                    ui.allocate_ui(egui::vec2(rem_w, 26.0), |ui| {
                        egui::ScrollArea::horizontal()
                            .id_salt("sloppaint_portrait_right_scroll")
                            .scroll_source(egui::scroll_area::ScrollSource::ALL)
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                            )
                            .show(ui, |ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if draw_gradient_button(
                                            ui,
                                            "Export",
                                            egui::vec2(62.0, 24.0),
                                            8,
                                        )
                                        .on_hover_text("Export PNG, PSD, or Animation")
                                        .clicked()
                                        {
                                            state.view.show_export_menu =
                                                !state.view.show_export_menu;
                                        }
                                        if ui
                                            .selectable_label(state.palm_rejection, "Pen")
                                            .on_hover_text("Palm Rejection (stylus only)")
                                            .clicked()
                                        {
                                            state.palm_rejection = !state.palm_rejection;
                                        }
                                        if state.studio_mode == StudioMode::TexturePaint3D {
                                            if ui
                                                .selectable_label(
                                                    state.tex_paint_show_uv_2d,
                                                    "2D UV",
                                                )
                                                .on_hover_text("Toggle 3D Model vs 2D UV Sheet")
                                                .clicked()
                                            {
                                                state.tex_paint_show_uv_2d =
                                                    !state.tex_paint_show_uv_2d;
                                            }
                                            if ui
                                                .small_button("Save3D")
                                                .on_hover_text("Save .3dslop project")
                                                .clicked()
                                            {
                                                actions.save_3dslop_dialog = true;
                                            }
                                            if ui
                                                .small_button("Cam")
                                                .on_hover_text("Reset 3D camera")
                                                .clicked()
                                            {
                                                actions.reset_camera_3d_tex = true;
                                            }
                                            ui.menu_button("3D", |ui| {
                                                draw_3d_submenu_contents(
                                                    ui, state, mesh_3d, actions,
                                                );
                                            });
                                        } else {
                                            if ui
                                                .selectable_label(
                                                    state.view.show_rulers_3d_window,
                                                    "3D",
                                                )
                                                .on_hover_text("3D & Rulers")
                                                .clicked()
                                            {
                                                state.view.show_rulers_3d_window =
                                                    !state.view.show_rulers_3d_window;
                                            }
                                            if ui
                                                .selectable_label(
                                                    state.view.show_timeline_bar,
                                                    "Anim",
                                                )
                                                .on_hover_text("Timeline")
                                                .clicked()
                                            {
                                                state.view.show_timeline_bar =
                                                    !state.view.show_timeline_bar;
                                            }
                                        }
                                        if ui
                                            .small_button("Fit")
                                            .on_hover_text("Fit Canvas")
                                            .clicked()
                                        {
                                            actions.reset_view = true;
                                        }
                                        if icon_action_button(
                                            ui,
                                            overlay.redo_count > 0,
                                            egui::vec2(26.0, 24.0),
                                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, true),
                                        )
                                        .on_hover_text("Redo (Ctrl+Y)")
                                        .clicked()
                                        {
                                            actions.redo = true;
                                        }
                                        if icon_action_button(
                                            ui,
                                            overlay.undo_count > 0,
                                            egui::vec2(26.0, 24.0),
                                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, false),
                                        )
                                        .on_hover_text("Undo (Ctrl+Z)")
                                        .clicked()
                                        {
                                            actions.undo = true;
                                        }
                                        if !selection.is_empty() {
                                            if ui.small_button("Del").clicked() {
                                                actions.delete_selected = true;
                                            }
                                            if ui.small_button("Fill").clicked() {
                                                actions.fill_selection = true;
                                            }
                                        }
                                    },
                                );
                            });
                    });
                } else {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if draw_gradient_button(ui, "Export", egui::vec2(76.0, 26.0), 8)
                            .on_hover_text("Export PNG, PSD, or Animation")
                            .clicked()
                        {
                            state.view.show_export_menu = !state.view.show_export_menu;
                        }
                        if ui
                            .selectable_label(state.palm_rejection, "Palm Rej")
                            .on_hover_text("Toggle Palm Rejection (stylus-only drawing)")
                            .clicked()
                        {
                            state.palm_rejection = !state.palm_rejection;
                        }
                        if state.studio_mode == StudioMode::TexturePaint3D {
                            if ui
                                .small_button("Reset Cam")
                                .on_hover_text("Frame 3D model camera")
                                .clicked()
                            {
                                actions.reset_camera_3d_tex = true;
                            }
                            if ui
                                .selectable_label(state.tex_paint_show_uv_2d, "2D UV")
                                .on_hover_text("Switch between 3D mesh paint and flat 2D UV atlas")
                                .clicked()
                            {
                                state.tex_paint_show_uv_2d = !state.tex_paint_show_uv_2d;
                            }
                            if ui
                                .small_button("Save .3dslop")
                                .on_hover_text("Save 3D texture paint project (.3dslop)")
                                .clicked()
                            {
                                actions.save_3dslop_dialog = true;
                            }
                            if ui
                                .selectable_label(state.view.show_3d_scene_panel, "3D Panel")
                                .on_hover_text("Open floating Parts, Blendshapes, Light & AO panel")
                                .clicked()
                            {
                                state.view.show_3d_scene_panel = !state.view.show_3d_scene_panel;
                            }
                        } else {
                            if ui
                                .selectable_label(state.view.show_rulers_3d_window, "3D/Rulers")
                                .on_hover_text("Toggle Perspective Rulers, Symmetry & 3D Mannequin")
                                .clicked()
                            {
                                state.view.show_rulers_3d_window =
                                    !state.view.show_rulers_3d_window;
                            }
                            if ui
                                .selectable_label(state.view.show_timeline_bar, "Timeline")
                                .on_hover_text("Toggle bottom animation timeline bar")
                                .clicked()
                            {
                                state.view.show_timeline_bar = !state.view.show_timeline_bar;
                            }
                        }
                        if icon_action_button(
                            ui,
                            overlay.redo_count > 0,
                            egui::vec2(28.0, 24.0),
                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, true),
                        )
                        .on_hover_text("Redo (Ctrl+Y)")
                        .clicked()
                        {
                            actions.redo = true;
                        }
                        if icon_action_button(
                            ui,
                            overlay.undo_count > 0,
                            egui::vec2(28.0, 24.0),
                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, false),
                        )
                        .on_hover_text("Undo (Ctrl+Z)")
                        .clicked()
                        {
                            actions.undo = true;
                        }
                        ui.separator();
                        let fit_tip = match state.preferences.fit_mode {
                            FitScreenMode::Full => "Fit canvas edge-to-edge to screen",
                            FitScreenMode::Margin => "Fit canvas to screen with configured margin",
                        };
                        if ui.small_button("Fit").on_hover_text(fit_tip).clicked() {
                            actions.reset_view = true;
                        }
                        if !selection.is_empty() {
                            if ui
                                .small_button("Del Sel")
                                .on_hover_text("Delete selected pixels")
                                .clicked()
                            {
                                actions.delete_selected = true;
                            }
                            if ui
                                .small_button("Fill Sel")
                                .on_hover_text("Fill selection with active pigment")
                                .clicked()
                            {
                                actions.fill_selection = true;
                            }
                        }
                        let collab_label = if let Some(code) = &state.collab.room_code {
                            format!("● {} ({})", code, state.collab.peers.len().max(1))
                        } else {
                            "Collab".to_string()
                        };
                        let collab_btn = ui
                            .selectable_label(state.view.show_collab_window, collab_label)
                            .on_hover_text("Multiplayer / Collab room (6-hex code)");
                        if collab_btn.clicked() {
                            state.view.show_collab_window = !state.view.show_collab_window;
                        }
                        if state.timelapse.recording {
                            let rec_btn = ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("● REC")
                                            .small()
                                            .strong()
                                            .color(egui::Color32::from_rgb(255, 92, 92)),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text(format!(
                                    "Timelapse recording ({} frames) — click to open",
                                    state.timelapse.frame_count
                                ));
                            if rec_btn.clicked() {
                                state.view.show_timelapse_window = true;
                            }
                        }
                        let [dw, dh] = state.readback().document_size();
                        ui.label(
                            egui::RichText::new(format!("{dw}×{dh}"))
                                .small()
                                .color(t.text_muted),
                        );
                    });
                }
            });
        });
}

// ── Left Vertical Floating Pill Dock ─────────────────────────────────────────────────────────────

pub(super) fn emit_palette_toast(actions: &mut UiActions, toast: Option<String>) {
    if let Some(t) = toast {
        actions.push_toast(t);
    }
}

pub(super) fn draw_left_tool_dock(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    egui::Area::new(egui::Id::unique("sloppaint_left_dock"))
        .fixed_pos(egui::pos2(14.0, 60.0))
        .show(ctx, |ui| {
            dock_card_frame(6, 8).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 6.0);
                    let dock_tools = [
                        (ToolKind::Transform, "Transform (Ctrl+T)"),
                        (ToolKind::Brush, "Brush (B)"),
                        (ToolKind::LassoFill, "Lasso Fill (L)"),
                        (ToolKind::Eyedropper, "Eyedropper (I)"),
                        (ToolKind::Eraser, "Eraser (E)"),
                        (ToolKind::Smudge, "Smudge (S)"),
                        (ToolKind::Liquify, "Liquify (Q)"),
                        (ToolKind::BucketFill, "Bucket Fill (G)"),
                        (ToolKind::Blur, "Blur (U)"),
                        (ToolKind::Select, "Select (M)"),
                        (ToolKind::Text, "Text (T)"),
                    ];

                    for (kind, tip) in dock_tools {
                        let active = state.readback().active_tool() == kind;
                        if dock_icon_button(ui, active, |p, rect, fg| {
                            draw_tool_glyph(p, rect, kind, fg);
                        })
                        .on_hover_text(tip)
                        .clicked()
                        {
                            actions.set_tool = Some(kind);
                        }
                    }

                    ui.add_space(2.0);
                    ui.separator();
                    ui.add_space(2.0);

                    if dock_icon_button(ui, state.view.show_tools_hud, |p, r, fg| {
                        p.rect_stroke(
                            r.shrink(9.0),
                            2.0,
                            egui::Stroke::new(1.5, fg),
                            egui::StrokeKind::Inside,
                        );
                        p.line_segment(
                            [
                                egui::pos2(r.center().x - 5.0, r.center().y),
                                egui::pos2(r.center().x + 5.0, r.center().y),
                            ],
                            egui::Stroke::new(1.5, fg),
                        );
                    })
                    .on_hover_text("Toggle Tools mini-HUD")
                    .clicked()
                    {
                        state.view.show_tools_hud = !state.view.show_tools_hud;
                    }

                    if dock_icon_button(ui, state.view.show_brush_editor, |p, r, fg| {
                        let c = r.center();
                        let wave: Vec<egui::Pos2> = (0..=8)
                            .map(|i| {
                                let t = i as f32 / 8.0;
                                egui::pos2(c.x - 8.0 + t * 16.0, c.y - (t * TAU).sin() * 4.5)
                            })
                            .collect();
                        p.add(egui::Shape::line(wave, egui::Stroke::new(2.0, fg)));
                    })
                    .on_hover_text("Toggle Brush Editor")
                    .clicked()
                    {
                        state.view.show_brush_editor = !state.view.show_brush_editor;
                    }

                    if dock_icon_button(ui, state.view.show_adjustments_window, |p, r, fg| {
                        draw_gear_glyph(p, r, fg);
                    })
                    .on_hover_text("Toggle Adjustments & Filters")
                    .clicked()
                    {
                        state.view.show_adjustments_window = !state.view.show_adjustments_window;
                    }
                });
            });
        });
}

pub(super) fn dock_icon_button(
    ui: &mut egui::Ui,
    active: bool,
    draw_glyph: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let size = egui::vec2(34.0, 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let t = active_theme();
        let p = ui.painter();
        if active {
            p.rect_filled(rect, 9.0, t.accent_bright);
            add_h_gradient_quad(p, rect.shrink(1.0), t.accent_bright, t.accent_deep);
            p.rect_stroke(
                rect,
                9.0,
                egui::Stroke::new(1.0, DOCK_ACTIVE_BORDER),
                egui::StrokeKind::Inside,
            );
        } else if resp.hovered() {
            p.rect_filled(rect, 9.0, t.hover_fill);
        }
        let fg = if active {
            t.ink_on_accent
        } else if resp.hovered() {
            egui::Color32::WHITE
        } else {
            t.text_primary
        };
        draw_glyph(p, rect, fg);
    }
    resp
}

pub(super) fn draw_tool_glyph(
    p: &egui::Painter,
    rect: egui::Rect,
    kind: ToolKind,
    fg: egui::Color32,
) {
    let c = rect.center();
    let s = egui::Stroke::new(1.8, fg);
    match kind {
        ToolKind::Transform => {
            // Filled crisp slanted pointer arrow matching mockup aesthetic.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 4.5, c.y - 7.5),
                    egui::pos2(c.x + 5.5, c.y + 1.5),
                    egui::pos2(c.x + 0.5, c.y + 2.2),
                    egui::pos2(c.x - 3.5, c.y + 6.5),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 0.2, c.y + 2.2),
                    egui::pos2(c.x + 3.0, c.y + 7.8),
                ],
                egui::Stroke::new(2.2, fg),
            );
        }
        ToolKind::Brush => {
            // Chunky angled filled brush handle + rounded teardrop bristle tip.
            p.line_segment(
                [
                    egui::pos2(c.x - 2.2, c.y + 2.2),
                    egui::pos2(c.x + 6.8, c.y - 6.8),
                ],
                egui::Stroke::new(3.2, fg),
            );
            p.circle_filled(egui::pos2(c.x + 6.8, c.y - 6.8), 1.4, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 1.5, c.y - 0.5),
                    egui::pos2(c.x + 0.8, c.y + 1.8),
                    egui::pos2(c.x - 4.0, c.y + 6.5),
                    egui::pos2(c.x - 7.5, c.y + 7.2),
                    egui::pos2(c.x - 6.5, c.y + 3.5),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::LassoFill => {
            p.add(egui::Shape::closed_line(
                vec![
                    egui::pos2(c.x - 6.5, c.y - 1.8),
                    egui::pos2(c.x - 1.5, c.y - 6.8),
                    egui::pos2(c.x + 6.5, c.y - 2.5),
                    egui::pos2(c.x + 4.8, c.y + 4.5),
                    egui::pos2(c.x - 2.8, c.y + 5.2),
                ],
                egui::Stroke::new(2.0, fg),
            ));
            p.circle_filled(egui::pos2(c.x - 2.5, c.y + 7.2), 2.1, fg);
        }
        ToolKind::Eyedropper => {
            // Filled pipette dropper silhouette: tapered needle + collar bar + plump bulb.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 7.2, c.y + 7.0),
                    egui::pos2(c.x - 4.8, c.y + 1.5),
                    egui::pos2(c.x + 2.2, c.y - 3.2),
                    egui::pos2(c.x + 3.5, c.y - 1.8),
                    egui::pos2(c.x - 1.8, c.y + 5.0),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 0.2, c.y - 4.8),
                    egui::pos2(c.x + 4.8, c.y + 0.2),
                ],
                egui::Stroke::new(2.2, fg),
            );
            p.circle_filled(egui::pos2(c.x + 4.8, c.y - 4.8), 3.1, fg);
        }
        ToolKind::Eraser => {
            // Chunky tilted two-tone filled eraser block matching #2 in mockup.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 7.2, c.y + 2.4),
                    egui::pos2(c.x + 1.2, c.y - 6.0),
                    egui::pos2(c.x + 7.0, c.y - 0.2),
                    egui::pos2(c.x - 1.4, c.y + 7.2),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 3.5, c.y + 4.8),
                    egui::pos2(c.x + 4.8, c.y + 4.8),
                ],
                egui::Stroke::new(1.8, fg),
            );
        }
        ToolKind::Smudge => {
            // Smooth S-curve fingertip smudge + two tapered trail dots.
            let curve = vec![
                egui::pos2(c.x - 6.5, c.y + 5.5),
                egui::pos2(c.x - 2.0, c.y - 2.5),
                egui::pos2(c.x + 1.8, c.y + 2.5),
                egui::pos2(c.x + 5.5, c.y - 4.5),
            ];
            p.add(egui::Shape::line(curve, egui::Stroke::new(2.4, fg)));
            p.circle_filled(egui::pos2(c.x + 5.6, c.y - 4.6), 2.3, fg);
        }
        ToolKind::Liquify => {
            // Glossy multi-lobed liquid puddle + splash droplet.
            let pool_pts: Vec<egui::Pos2> = (0..24)
                .map(|i| {
                    let a = (i as f32 / 24.0) * TAU;
                    egui::pos2(c.x - 0.5 + a.cos() * 6.2, c.y + 3.2 + a.sin() * 2.8)
                })
                .collect();
            p.add(egui::Shape::convex_polygon(
                pool_pts,
                fg,
                egui::Stroke::NONE,
            ));
            p.circle_filled(egui::pos2(c.x - 4.5, c.y + 2.8), 2.5, fg);
            p.circle_filled(egui::pos2(c.x + 3.8, c.y + 2.0), 2.4, fg);
            p.circle_filled(egui::pos2(c.x + 0.2, c.y + 1.0), 2.1, fg);
            // Tiny separate droplet above right.
            p.circle_filled(egui::pos2(c.x + 5.6, c.y - 3.6), 1.4, fg);
            // Subtle glossy specular crescent inside the puddle.
            let sheen = vec![
                egui::pos2(c.x - 4.0, c.y + 2.5),
                egui::pos2(c.x - 1.6, c.y + 1.9),
                egui::pos2(c.x + 1.2, c.y + 2.1),
            ];
            p.add(egui::Shape::line(sheen, egui::Stroke::new(1.3, BG_WELL)));
        }
        ToolKind::BucketFill => {
            // Tilted filled paint bucket + cozy droplet matching #4 in mockup.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 6.8, c.y - 0.2),
                    egui::pos2(c.x - 0.2, c.y - 6.4),
                    egui::pos2(c.x + 5.4, c.y - 0.6),
                    egui::pos2(c.x - 1.2, c.y + 5.6),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.circle_stroke(egui::pos2(c.x - 0.4, c.y - 5.2), 2.8, s);
            p.circle_filled(egui::pos2(c.x + 5.6, c.y + 5.2), 2.2, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x + 5.6, c.y + 1.2),
                    egui::pos2(c.x + 7.5, c.y + 5.2),
                    egui::pos2(c.x + 3.7, c.y + 5.2),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::Blur => {
            // Filled smooth waterdrop matching soft blur silhouette.
            p.circle_filled(egui::pos2(c.x, c.y + 2.4), 4.8, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x, c.y - 7.0),
                    egui::pos2(c.x + 4.6, c.y + 1.8),
                    egui::pos2(c.x - 4.6, c.y + 1.8),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::Select => {
            // Dashed rounded square matching #3 in mockup.
            let half = 6.2;
            let len = 3.2;
            let ds = egui::Stroke::new(2.0, fg);
            for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let cx = c.x + sx * half;
                let cy = c.y + sy * half;
                p.line_segment([egui::pos2(cx, cy), egui::pos2(cx - sx * len, cy)], ds);
                p.line_segment([egui::pos2(cx, cy), egui::pos2(cx, cy - sy * len)], ds);
            }
        }
        ToolKind::Text => {
            // D.1 stub: simple "T" glyph; the interactive text tool UI lands in D.2.
            p.line_segment(
                [
                    egui::pos2(c.x - 5.0, c.y - 5.5),
                    egui::pos2(c.x + 5.0, c.y - 5.5),
                ],
                s,
            );
            p.line_segment([egui::pos2(c.x, c.y - 5.5), egui::pos2(c.x, c.y + 6.0)], s);
        }
    }
}

// ── Right Column: Color Wheel Card & Layers Card ─────────────────────────────────────────────────

pub(super) fn draw_right_panel_view_submenu(
    ui: &mut egui::Ui,
    label: &str,
    mode: &mut RightPanelMode,
) {
    ui.menu_button(label, |ui| {
        if ui
            .selectable_label(*mode == RightPanelMode::Docked, "Docked (Right Column)")
            .clicked()
        {
            *mode = RightPanelMode::Docked;
            ui.close();
        }
        if ui
            .selectable_label(*mode == RightPanelMode::Floating, "Floating Window")
            .clicked()
        {
            *mode = RightPanelMode::Floating;
            ui.close();
        }
        if ui
            .selectable_label(*mode == RightPanelMode::Collapsed, "Collapsed (Edge Dock)")
            .clicked()
        {
            *mode = RightPanelMode::Collapsed;
            ui.close();
        }
    });
}

pub(super) fn panel_chrome_icon_button(
    ui: &mut egui::Ui,
    tip: &str,
    draw_glyph: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let size = egui::vec2(18.0, 18.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() {
            p.rect_filled(rect, 4.0, HOVER_FILL);
            p.rect_stroke(
                rect,
                4.0,
                egui::Stroke::new(1.0, BORDER_CARD),
                egui::StrokeKind::Inside,
            );
        }
        let fg = if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        draw_glyph(p, rect, fg);
    }
    resp.on_hover_text(tip)
}

pub(super) fn draw_panel_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let inner = r.shrink(3.5);
    p.rect_stroke(
        inner,
        1.5,
        egui::Stroke::new(1.2, fg),
        egui::StrokeKind::Inside,
    );
    let bar = egui::Rect::from_min_max(
        egui::pos2(inner.right() - 4.0, inner.top() + 1.0),
        egui::pos2(inner.right() - 1.0, inner.bottom() - 1.0),
    );
    p.rect_filled(bar, 0.5, fg);
}

pub(super) fn draw_panel_float_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let back = egui::Rect::from_min_size(r.min + egui::vec2(3.5, 5.5), egui::vec2(7.5, 7.5));
    let front = egui::Rect::from_min_size(r.min + egui::vec2(6.5, 3.5), egui::vec2(7.5, 7.5));
    p.rect_stroke(
        back,
        1.0,
        egui::Stroke::new(1.1, fg),
        egui::StrokeKind::Inside,
    );
    p.rect_filled(front, 1.0, BG_WELL);
    p.rect_stroke(
        front,
        1.0,
        egui::Stroke::new(1.2, fg),
        egui::StrokeKind::Inside,
    );
}

pub(super) fn draw_panel_collapse_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    p.line_segment(
        [egui::pos2(c.x - 3.5, c.y - 3.5), egui::pos2(c.x, c.y)],
        egui::Stroke::new(1.4, fg),
    );
    p.line_segment(
        [egui::pos2(c.x, c.y), egui::pos2(c.x - 3.5, c.y + 3.5)],
        egui::Stroke::new(1.4, fg),
    );
    p.line_segment(
        [
            egui::pos2(c.x + 3.0, c.y - 4.0),
            egui::pos2(c.x + 3.0, c.y + 4.0),
        ],
        egui::Stroke::new(1.4, fg),
    );
}

pub(super) fn draw_color_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    p.circle_stroke(c, 7.0, egui::Stroke::new(1.8, fg));
    p.circle_filled(c, 2.4, fg);
}

pub(super) fn draw_layers_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    for dy in [-3.5f32, 0.0, 3.5] {
        let pts = vec![
            egui::pos2(c.x, c.y + dy - 2.5),
            egui::pos2(c.x + 7.0, c.y + dy),
            egui::pos2(c.x, c.y + dy + 2.5),
            egui::pos2(c.x - 7.0, c.y + dy),
        ];
        p.add(egui::Shape::closed_line(pts, egui::Stroke::new(1.3, fg)));
    }
}

/// Draws Dock / Float / Collapse header controls in `right_to_left` layout.
pub(super) fn draw_right_panel_mode_controls(
    ui: &mut egui::Ui,
    mode: &mut RightPanelMode,
    panel_label: &str,
) {
    if panel_chrome_icon_button(
        ui,
        &format!("Collapse {panel_label} into right-edge dock"),
        draw_panel_collapse_glyph,
    )
    .clicked()
    {
        *mode = RightPanelMode::Collapsed;
        return;
    }
    match *mode {
        RightPanelMode::Docked => {
            if panel_chrome_icon_button(
                ui,
                &format!("Undock {panel_label} into floating window"),
                draw_panel_float_glyph,
            )
            .clicked()
            {
                *mode = RightPanelMode::Floating;
            }
        }
        RightPanelMode::Floating => {
            if panel_chrome_icon_button(
                ui,
                &format!("Dock {panel_label} into right column"),
                draw_panel_dock_glyph,
            )
            .clicked()
            {
                *mode = RightPanelMode::Docked;
            }
        }
        RightPanelMode::Collapsed => {}
    }
}

pub(super) fn draw_collapsed_rail_entry(
    ui: &mut egui::Ui,
    mode: &mut RightPanelMode,
    label: &str,
    glyph: fn(&egui::Painter, egui::Rect, egui::Color32),
) {
    let resp = dock_icon_button(ui, false, glyph).on_hover_text(format!(
        "Dock {label} into right column (right-click to float)"
    ));
    if resp.clicked() {
        *mode = RightPanelMode::Docked;
    } else if resp.secondary_clicked() {
        *mode = RightPanelMode::Floating;
    }
    if panel_chrome_icon_button(ui, &format!("Float {label} window"), draw_panel_float_glyph)
        .clicked()
    {
        *mode = RightPanelMode::Floating;
    }
}

pub(super) fn draw_right_dock_rail(ctx: &egui::Context, state: &mut StudioState) {
    egui::Area::new(egui::Id::unique("sloppaint_right_dock_rail"))
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-10.0, 46.0))
        .show(ctx, |ui| {
            dock_card_frame(5, 7).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 4.0);
                    if state.view.color_panel_mode == RightPanelMode::Collapsed {
                        draw_collapsed_rail_entry(
                            ui,
                            &mut state.view.color_panel_mode,
                            "Color & Palettes",
                            draw_color_dock_glyph,
                        );
                    }
                    if state.view.color_panel_mode == RightPanelMode::Collapsed
                        && state.view.layers_panel_mode == RightPanelMode::Collapsed
                    {
                        ui.separator();
                    }
                    if state.view.layers_panel_mode == RightPanelMode::Collapsed {
                        draw_collapsed_rail_entry(
                            ui,
                            &mut state.view.layers_panel_mode,
                            "Layers",
                            draw_layers_dock_glyph,
                        );
                    }
                });
            });
        });
}

pub(super) fn draw_right_panels(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let bottom_reserved =
        if state.view.show_timeline_bar && state.studio_mode == StudioMode::Canvas2D {
            176.0
        } else {
            14.0
        };
    let max_h = (screen.height() - 56.0 - bottom_reserved).max(260.0);
    let compact_right = max_h < 680.0;

    let any_collapsed = state.view.color_panel_mode == RightPanelMode::Collapsed
        || state.view.layers_panel_mode == RightPanelMode::Collapsed;
    let any_docked = state.view.color_panel_mode == RightPanelMode::Docked
        || state.view.layers_panel_mode == RightPanelMode::Docked;

    if any_collapsed {
        draw_right_dock_rail(ctx, state);
    }

    if any_docked {
        let dock_offset_x = if any_collapsed { -62.0 } else { -10.0 };
        egui::Area::new(egui::Id::unique("sloppaint_right_column"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(dock_offset_x, 48.0))
            .show(ctx, |ui| {
                ui.set_max_width(256.0);
                ui.set_max_height(max_h);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing =
                        egui::vec2(0.0, if compact_right { 6.0 } else { 9.0 });
                    if state.view.color_panel_mode == RightPanelMode::Docked {
                        draw_color_card_ex(ui, state, actions, true);
                    }
                    if state.view.layers_panel_mode == RightPanelMode::Docked {
                        let layers_scroll_max =
                            if state.view.color_panel_mode == RightPanelMode::Docked {
                                (max_h - 395.0).clamp(72.0, 148.0)
                            } else {
                                (max_h - 150.0).clamp(110.0, 420.0)
                            };
                        draw_layers_card_sized_ex(ui, state, doc, actions, layers_scroll_max, true);
                    }
                });
            });
    }

    if state.view.color_panel_mode == RightPanelMode::Floating {
        let default_x = (screen.width() - 486.0).max(76.0);
        let mut open = true;
        studio_window(
            ctx,
            StudioWindowSpec {
                title: "Color & Palettes",
                width: 256.0,
                max_width: 264.0,
                default_pos: Some([default_x, 56.0]),
                resizable: false,
                scroll_salt_and_height: None,
            },
            Some(&mut open),
            |ui| {
                draw_color_card_contents(ui, state, actions, true);
            },
        );
        if !open {
            state.view.color_panel_mode = RightPanelMode::Collapsed;
        }
    }

    if state.view.layers_panel_mode == RightPanelMode::Floating {
        let default_x = (screen.width() - 486.0).max(76.0);
        let default_y = if state.view.color_panel_mode == RightPanelMode::Floating {
            450.0f32.min((screen.height() - 280.0).max(96.0))
        } else {
            56.0
        };
        let mut open = true;
        studio_window(
            ctx,
            StudioWindowSpec {
                title: "Layers",
                width: 256.0,
                max_width: 264.0,
                default_pos: Some([default_x, default_y]),
                resizable: false,
                scroll_salt_and_height: None,
            },
            Some(&mut open),
            |ui| {
                draw_layers_card_contents(ui, state, doc, actions, 210.0, true);
            },
        );
        if !open {
            state.view.layers_panel_mode = RightPanelMode::Collapsed;
        }
    }
}

pub(super) fn draw_color_card(ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions) {
    draw_color_card_ex(ui, state, actions, false);
}

pub(super) fn draw_color_card_ex(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    actions: &mut UiActions,
    allow_dock_controls: bool,
) {
    glass_card_frame()
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            draw_color_card_contents(ui, state, actions, allow_dock_controls);
        });
}

pub(super) fn draw_color_card_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    actions: &mut UiActions,
    allow_dock_controls: bool,
) {
    let card_w = ui.available_width().clamp(212.0, 240.0);
    ui.set_width(card_w);
    ui.spacing_mut().item_spacing.y = 2.5;
    ui.horizontal(|ui| {
        ui.selectable_value(
            &mut state.view.color_panel_tab,
            ColorPanelTab::Colors,
            "Colors",
        );
        ui.selectable_value(
            &mut state.view.color_panel_tab,
            ColorPanelTab::Palettes,
            "Palettes",
        );
        if allow_dock_controls {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                draw_right_panel_mode_controls(
                    ui,
                    &mut state.view.color_panel_mode,
                    "Color & Palettes",
                );
            });
        } else if state.view.color_panel_tab == ColorPanelTab::Colors {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab");
                ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM");
            });
        }
    });

    if state.view.color_panel_tab == ColorPanelTab::Palettes {
        draw_palettes_contents(ui, state, false, actions);
        return;
    }

    if allow_dock_controls {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Mix").small().color(TEXT_MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab");
                ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM");
            });
        });
    }

    // Active edited swatch (Primary or Secondary).
    let target_swatch = if state.palettes.edit_secondary_swatch {
        &mut state.picker.secondary
    } else {
        &mut state.picker.primary
    };
    let [mut h, mut s, mut v] = linear_to_hsv(*target_swatch);
    let hsv_id = ui.make_persistent_id("sloppaint_hsv_cache");
    // Keep hue & saturation stable when V==0 or S==0 by caching in egui temp data.
    let (cached_h, cached_s): (f32, f32) = ui.ctx().data(|d| d.get_temp(hsv_id).unwrap_or((h, s)));
    if s < 0.002 {
        h = cached_h;
    }
    if v < 0.002 {
        h = cached_h;
        s = cached_s;
    }

    let wheel_changed = draw_color_wheel_triangle(ui, &mut h, &mut s, &mut v);
    let mut hsb_changed = wheel_changed;

    hsb_changed |= draw_hue_gradient_slider(ui, "Hue", &mut h);
    hsb_changed |= draw_sat_gradient_slider(ui, "Saturation", h, &mut s, v);
    hsb_changed |= draw_val_gradient_slider(ui, "Brightness", h, s, &mut v);

    ui.ctx().data_mut(|d| d.insert_temp(hsv_id, (h, s)));

    if hsb_changed {
        let updated = hsv_to_linear(h, s, v);
        if state.palettes.edit_secondary_swatch {
            state.picker.secondary = updated;
        } else {
            state.picker.primary = updated;
        }
    }

    ui.add_space(2.0);
    // Header row: Segmented Pigment Picker + Primary/Secondary swap circles.
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{} Segment Picker", state.picker.steps))
                .small()
                .color(TEXT_MUTED),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let sec_u8 = state.picker.secondary.to_srgb_u8();
            let pri_u8 = state.picker.primary.to_srgb_u8();
            if swatch_dot_button(
                ui,
                egui::Color32::from_rgb(sec_u8[0], sec_u8[1], sec_u8[2]),
                state.palettes.edit_secondary_swatch,
            )
            .on_hover_text("Click to edit Secondary swatch")
            .clicked()
            {
                state.palettes.edit_secondary_swatch = true;
            }
            if ui
                .small_button("<>")
                .on_hover_text("Swap Primary/Secondary")
                .clicked()
            {
                state.picker.swap_swatches();
            }
            if swatch_dot_button(
                ui,
                egui::Color32::from_rgb(pri_u8[0], pri_u8[1], pri_u8[2]),
                !state.palettes.edit_secondary_swatch,
            )
            .on_hover_text("Click to edit Primary swatch")
            .clicked()
            {
                state.palettes.edit_secondary_swatch = false;
            }
        });
    });

    // Rounded segmented Kubelka-Munk strip.
    let strip = state.picker.generate_bridge_strip();
    let count = strip.len().max(1);
    let strip_w = ui.available_width();
    let (strip_rect, strip_resp) =
        ui.allocate_exact_size(egui::vec2(strip_w, 17.0), egui::Sense::click_and_drag());
    if ui.is_rect_visible(strip_rect) {
        let p = ui.painter();
        p.rect_filled(strip_rect, 6.0, BG_WELL);
        let seg_w = strip_w / count as f32;
        for (i, swatch) in strip.iter().enumerate() {
            let t = if count > 1 {
                i as f32 / (count - 1) as f32
            } else {
                0.5
            };
            let [r, g, b, _] = swatch.to_srgb_u8();
            let col = egui::Color32::from_rgb(r, g, b);
            let x0 = strip_rect.left() + seg_w * i as f32;
            let seg_rect = egui::Rect::from_min_max(
                egui::pos2(x0, strip_rect.top()),
                egui::pos2(x0 + seg_w, strip_rect.bottom()),
            );
            let cr = if i == 0 {
                egui::CornerRadius {
                    nw: 6,
                    sw: 6,
                    ne: 0,
                    se: 0,
                }
            } else if i + 1 == count {
                egui::CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: 6,
                    se: 6,
                }
            } else {
                egui::CornerRadius::ZERO
            };
            p.rect_filled(seg_rect, cr, col);
            let selected = (state.picker.bridge_t - t).abs() <= (0.5 / count as f32);
            if selected {
                p.rect_stroke(
                    seg_rect.shrink(1.0),
                    3.0,
                    egui::Stroke::new(2.0, egui::Color32::WHITE),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
    if (strip_resp.clicked() || strip_resp.dragged())
        && let Some(ptr) = strip_resp.interact_pointer_pos()
    {
        let norm = ((ptr.x - strip_rect.left()) / strip_w).clamp(0.0, 1.0);
        let snapped = if count > 1 {
            (norm * (count - 1) as f32).round() / (count - 1) as f32
        } else {
            0.5
        };
        state.picker.set_bridge_t(snapped);
    }

    let [pr, pg, pb, _] = state.picker.picked_color().to_srgb_u8();
    ui.horizontal(|ui| {
        ui.monospace(egui::RichText::new(format!("#{pr:02X}{pg:02X}{pb:02X}")).small());
        let mut t = state.picker.bridge_t;
        if ui
            .add(egui::Slider::new(&mut t, 0.0..=1.0).show_value(false))
            .on_hover_text("Smooth bridge mix")
            .changed()
        {
            state.picker.set_bridge_t(t);
        }
        if ui
            .small_button("50%")
            .on_hover_text("Snap bridge mix to the exact 50/50 midpoint")
            .clicked()
        {
            state.picker.snap_exact_midpoint();
        }
    });
}

pub(super) fn swatch_dot_button(
    ui: &mut egui::Ui,
    color: egui::Color32,
    selected: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.circle_filled(rect.center(), 7.0, color);
        if selected {
            p.circle_stroke(
                rect.center(),
                7.5,
                egui::Stroke::new(1.8, egui::Color32::WHITE),
            );
        } else {
            p.circle_stroke(rect.center(), 7.0, egui::Stroke::new(1.0, BORDER_CARD));
        }
    }
    resp
}

pub(super) fn draw_palettes_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    state.palettes.ensure_valid_index();
    let pal_count = state.palettes.decks.len();
    let active_idx = state.palettes.active;

    // Palette selector + New / Duplicate / Delete controls.
    ui.horizontal(|ui| {
        let cur_label = state
            .palettes
            .decks
            .get(active_idx)
            .map(|p| format!("{} ({}/{})", p.name, p.colors.len(), MAX_PALETTE_COLORS))
            .unwrap_or_else(|| "Palette".to_string());
        egui::ComboBox::from_id_salt("palette_selector_combo")
            .selected_text(cur_label)
            .width((ui.available_width() - 96.0).max(88.0))
            .show_ui(ui, |ui| {
                for idx in 0..pal_count {
                    let text = format!(
                        "{} ({}/{})",
                        state.palettes.decks[idx].name,
                        state.palettes.decks[idx].colors.len(),
                        MAX_PALETTE_COLORS
                    );
                    if ui
                        .selectable_value(&mut state.palettes.active, idx, text)
                        .clicked()
                    {
                        state.palettes.grad_anchor = None;
                        state.palettes.selected_slot = None;
                    }
                }
            });
        if ui
            .small_button("+New")
            .on_hover_text("Create new palette")
            .clicked()
        {
            state.palettes.create_new(&state.picker);
            actions.palettes_changed = true;
        }
        if ui
            .small_button("Dup")
            .on_hover_text("Duplicate active palette")
            .clicked()
        {
            let _ = state.palettes.duplicate_active();
            actions.palettes_changed = true;
        }
        if pal_count > 1
            && ui
                .small_button("Del")
                .on_hover_text("Delete active palette")
                .clicked()
        {
            let _ = state.palettes.delete_active();
            actions.palettes_changed = true;
        }
    });

    // Palette name editor + Mix mode & +Add color controls.
    ui.horizontal(|ui| {
        if let Some(pal) = state.palettes.decks.get_mut(state.palettes.active) {
            let name_edit = ui.add(
                egui::TextEdit::singleline(&mut pal.name)
                    .desired_width((ui.available_width() - 122.0).max(70.0))
                    .hint_text("Palette name"),
            );
            if name_edit.changed() {
                actions.palettes_changed = true;
            }
        }
        let can_add = state
            .palettes
            .decks
            .get(state.palettes.active)
            .is_some_and(|p| p.colors.len() < MAX_PALETTE_COLORS);
        if ui
            .add_enabled(can_add, egui::Button::new("+Add").small())
            .on_hover_text("Append active color (max 40)")
            .clicked()
        {
            let (idx, toast) = state.palettes.add_color(&state.picker);
            emit_palette_toast(actions, toast);
            if idx.is_some() {
                actions.palettes_changed = true;
            }
        }
        ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM")
            .on_hover_text("Kubelka-Munk pigment gradient");
        ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab")
            .on_hover_text("Perceptual Oklab gradient");
    });

    if let Some((anchor_pal, anchor_slot)) = state.palettes.grad_anchor
        && anchor_pal == state.palettes.active
    {
        ui.horizontal(|ui| {
            ui.small(
                egui::RichText::new(format!(
                    "Gradient from slot {} — double-tap 2nd tile",
                    anchor_slot + 1
                ))
                .color(GOLD_HILIGHT),
            );
            if ui.small_button("Cancel").clicked() {
                state.palettes.grad_anchor = None;
            }
        });
    } else {
        ui.small(
            egui::RichText::new(
                "Click: Grab • Hold: Replace • 2x Click: Blend • Right-Click: Menu",
            )
            .color(TEXT_MUTED),
        );
    }

    ui.add_space(4.0);

    // Track pointer hold for long-press replacement cleanly without conflicting with short press or double tap.
    let hold_id = egui::Id::unique("sloppaint_palette_hold");
    let mut hold_state: Option<(usize, usize, f64, bool)> = ui.ctx().data(|d| d.get_temp(hold_id));
    let now = ui.ctx().input(|i| i.time);
    let pointer_down = ui.ctx().input(|i| i.pointer.primary_down());
    if !pointer_down {
        hold_state = None;
    }

    let cols: usize = 8;
    let gap = if compact_ui { 4.0 } else { 3.0 };
    let avail_w = ui.available_width().max(176.0);
    let tile_size = if compact_ui {
        ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).clamp(20.0, 32.0)
    } else {
        ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).clamp(17.0, 23.0)
    };

    let active_pal_idx = state.palettes.active;
    let colors_snapshot: Vec<[u8; 4]> = state
        .palettes
        .decks
        .get(active_pal_idx)
        .map(|p| p.colors.clone())
        .unwrap_or_default();
    let total_tiles = colors_snapshot.len();
    let show_plus = total_tiles < MAX_PALETTE_COLORS;
    let grid_items = total_tiles + usize::from(show_plus);
    let rows = grid_items.div_ceil(cols);

    let mut grab_slot: Option<usize> = None;
    let mut replace_slot: Option<usize> = None;
    let mut double_tap_slot: Option<usize> = None;
    let mut open_context: Option<(Option<usize>, [f32; 2])> = None;
    let mut append_new = false;

    egui::ScrollArea::vertical()
        .id_salt("sloppaint_palette_grid_scroll")
        .max_height(if compact_ui { 200.0 } else { 118.0 })
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
    for r in 0..rows {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
            for c in 0..cols {
                let idx = r * cols + c;
                if idx >= grid_items {
                    break;
                }
                if idx < total_tiles {
                    let [cr, cg, cb, ca] = colors_snapshot[idx];
                    let swatch_col = egui::Color32::from_rgba_unmultiplied(cr, cg, cb, ca);
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(tile_size, tile_size),
                        egui::Sense::click(),
                    );
                    let is_anchor = state.palettes.grad_anchor == Some((active_pal_idx, idx));
                    let is_selected = state.palettes.selected_slot == Some(idx);

                    if ui.is_rect_visible(rect) {
                        let p = ui.painter();
                        p.rect_filled(rect, 4.0, swatch_col);
                        if is_anchor {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(2.2, GOLD_STROKE),
                                egui::StrokeKind::Inside,
                            );
                        } else if is_selected {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(1.8, egui::Color32::WHITE),
                                egui::StrokeKind::Inside,
                            );
                        } else {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(1.0, BORDER_CARD),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }

                    let resp = resp.on_hover_text(format!(
                        "#{cr:02X}{cg:02X}{cb:02X} • Click: Grab • 2x Click: Gradient • Right-Click: Menu"
                    ));

                    let mut suppress_click = false;
                    if resp.is_pointer_button_down_on() {
                        match hold_state {
                            Some((h_pal, h_idx, t0, fired))
                                if h_pal == active_pal_idx && h_idx == idx =>
                            {
                                if !fired && now - t0 >= 0.45 {
                                    replace_slot = Some(idx);
                                    hold_state = Some((h_pal, h_idx, t0, true));
                                    suppress_click = true;
                                } else {
                                    if fired {
                                        suppress_click = true;
                                    }
                                    ui.ctx().request_repaint_after(
                                        std::time::Duration::from_millis(55),
                                    );
                                }
                            }
                            _ => {
                                hold_state = Some((active_pal_idx, idx, now, false));
                                ui.ctx().request_repaint_after(
                                    std::time::Duration::from_millis(55),
                                );
                            }
                        }
                    } else if let Some((h_pal, h_idx, _t0, fired)) = hold_state
                        && h_pal == active_pal_idx
                        && h_idx == idx
                        && fired
                    {
                        suppress_click = true;
                        hold_state = None;
                    }

                    if resp.double_clicked() {
                        double_tap_slot = Some(idx);
                    } else if resp.clicked() && !suppress_click {
                        grab_slot = Some(idx);
                    } else if resp.secondary_clicked() {
                        let pos = resp
                            .interact_pointer_pos()
                            .unwrap_or_else(|| rect.right_bottom());
                        open_context = Some((Some(idx), [pos.x, pos.y]));
                    }
                } else {
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(tile_size, tile_size),
                        egui::Sense::click(),
                    );
                    if ui.is_rect_visible(rect) {
                        let p = ui.painter();
                        p.rect_filled(rect, 4.0, BG_WELL);
                        p.rect_stroke(
                            rect,
                            4.0,
                            egui::Stroke::new(1.0, BORDER_CARD),
                            egui::StrokeKind::Inside,
                        );
                        p.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "+",
                            egui::FontId::proportional(14.0),
                            TEXT_MUTED,
                        );
                    }
                    let resp = resp.on_hover_text("Add active color to palette • Right-Click: Menu");
                    if resp.clicked() {
                        append_new = true;
                    } else if resp.secondary_clicked() {
                        let pos = resp
                            .interact_pointer_pos()
                            .unwrap_or_else(|| rect.right_bottom());
                        open_context = Some((None, [pos.x, pos.y]));
                    }
                }
            }
        });
    }
        });

    ui.ctx().data_mut(|d| d.insert_temp(hold_id, hold_state));

    if let Some((slot_opt, pos)) = open_context {
        state.palettes.context_menu = Some((
            active_pal_idx,
            slot_opt,
            pos,
            ui.ctx().cumulative_frame_nr(),
        ));
        if let Some(slot) = slot_opt {
            state.palettes.selected_slot = Some(slot);
        }
    } else if let Some(slot) = double_tap_slot {
        let (res, toast) = state.palettes.double_tap_slot(slot, &state.picker);
        emit_palette_toast(actions, toast);
        if res.is_some() {
            actions.palettes_changed = true;
        }
    } else if let Some(slot) = replace_slot {
        let (ok, toast) = state.palettes.replace_slot(slot, &state.picker);
        emit_palette_toast(actions, toast);
        if ok {
            actions.palettes_changed = true;
        }
    } else if let Some(slot) = grab_slot {
        let sec = state.palettes.edit_secondary_swatch;
        let (_, toast) = state.palettes.grab_slot_as(slot, sec, &mut state.picker);
        emit_palette_toast(actions, toast);
    } else if append_new {
        let (idx, toast) = state.palettes.add_color(&state.picker);
        emit_palette_toast(actions, toast);
        if idx.is_some() {
            actions.palettes_changed = true;
        }
    }

    // Selected slot quick editor strip (show hex, replace with active color, remove slot).
    if let Some(sel) = state.palettes.selected_slot
        && let Some(&[r, g, b, _]) = state
            .palettes
            .decks
            .get(state.palettes.active)
            .and_then(|p| p.colors.get(sel))
    {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let (sw_r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(sw_r, RADIUS_SWATCH_SM, egui::Color32::from_rgb(r, g, b));
            ui.monospace(egui::RichText::new(format!("#{r:02X}{g:02X}{b:02X}")).small());
            if ui.small_button("Set Active").clicked() {
                let (ok, toast) = state.palettes.replace_slot(sel, &state.picker);
                emit_palette_toast(actions, toast);
                if ok {
                    actions.palettes_changed = true;
                }
            }
            if ui.small_button("Remove").clicked() && state.palettes.remove_slot(sel) {
                actions.palettes_changed = true;
            }
        });
    }
}

pub(super) fn draw_color_wheel_triangle(
    ui: &mut egui::Ui,
    h: &mut f32,
    s: &mut f32,
    v: &mut f32,
) -> bool {
    let side = if ui.ctx().content_rect().width() < 900.0 {
        142.0
    } else {
        118.0
    };
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), side),
        egui::Sense::click_and_drag(),
    );
    let center = rect.center();
    let outer_r = side * 0.48;
    let inner_r = outer_r * 0.74;
    let tri_r = inner_r * 0.94;

    let hue_rad = *h * TAU;
    let p_hue = center + egui::vec2(hue_rad.cos(), hue_rad.sin()) * tri_r;
    let p_white =
        center + egui::vec2((hue_rad + TAU / 3.0).cos(), (hue_rad + TAU / 3.0).sin()) * tri_r;
    let p_black = center
        + egui::vec2(
            (hue_rad + 2.0 * TAU / 3.0).cos(),
            (hue_rad + 2.0 * TAU / 3.0).sin(),
        ) * tri_r;

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        // Smooth hue ring mesh (72 segments).
        let segs = 72usize;
        let mut ring_mesh = egui::epaint::Mesh::default();
        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * TAU;
            let a1 = ((i + 1) as f32 / segs as f32) * TAU;
            let c0 = hsv_to_color32(i as f32 / segs as f32, 1.0, 1.0);
            let c1 = hsv_to_color32((i + 1) as f32 / segs as f32, 1.0, 1.0);
            let v0 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a0.cos(), a0.sin()) * inner_r,
                c0,
            );
            let v1 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a0.cos(), a0.sin()) * outer_r,
                c0,
            );
            let v2 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a1.cos(), a1.sin()) * outer_r,
                c1,
            );
            let v3 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a1.cos(), a1.sin()) * inner_r,
                c1,
            );
            ring_mesh.add_triangle(v0, v1, v2);
            ring_mesh.add_triangle(v0, v2, v3);
        }
        p.add(egui::Shape::mesh(ring_mesh));
        p.circle_stroke(center, outer_r, egui::Stroke::new(1.0, BORDER_CARD));
        p.circle_stroke(center, inner_r, egui::Stroke::new(1.0, BORDER_CARD));

        // Inner rotatable S/V triangle mesh.
        let mut tri_mesh = egui::epaint::Mesh::default();
        let pure_col = hsv_to_color32(*h, 1.0, 1.0);
        let i0 = push_mesh_vtx(&mut tri_mesh, p_hue, pure_col);
        let i1 = push_mesh_vtx(&mut tri_mesh, p_white, egui::Color32::WHITE);
        let i2 = push_mesh_vtx(&mut tri_mesh, p_black, egui::Color32::BLACK);
        tri_mesh.add_triangle(i0, i1, i2);
        p.add(egui::Shape::mesh(tri_mesh));

        // Hue indicator on ring.
        let ring_mid = (inner_r + outer_r) * 0.5;
        let ring_dot = center + egui::vec2(hue_rad.cos(), hue_rad.sin()) * ring_mid;
        p.circle_stroke(ring_dot, 5.0, egui::Stroke::new(2.0, egui::Color32::WHITE));
        p.circle_stroke(ring_dot, 3.0, egui::Stroke::new(1.0, egui::Color32::BLACK));

        // SV indicator inside triangle: P = V*S*p_hue + V*(1-S)*p_white + (1-V)*p_black.
        let sv_pos = p_hue.to_vec2() * (*v * *s)
            + p_white.to_vec2() * (*v * (1.0 - *s))
            + p_black.to_vec2() * (1.0 - *v);
        let sv_pt = egui::pos2(sv_pos.x, sv_pos.y);
        p.circle_stroke(sv_pt, 5.0, egui::Stroke::new(2.0, egui::Color32::WHITE));
        p.circle_stroke(sv_pt, 3.5, egui::Stroke::new(1.0, egui::Color32::BLACK));
    }

    let mode_id = ui.make_persistent_id("wheel_drag_mode");
    let mut changed = false;
    let started_or_clicked = resp.drag_started() || resp.clicked();
    if started_or_clicked && let Some(ptr) = resp.interact_pointer_pos() {
        let dist = ptr.distance(center);
        let mode = if dist >= inner_r * 0.96 { 1u8 } else { 2u8 };
        ui.ctx().data_mut(|d| d.insert_temp(mode_id, mode));
    }
    if (resp.clicked() || resp.dragged())
        && let Some(ptr) = resp.interact_pointer_pos()
    {
        let mode: u8 = ui.ctx().data(|d| d.get_temp(mode_id).unwrap_or(2u8));
        if mode == 1 {
            let d = ptr - center;
            *h = d.y.atan2(d.x).rem_euclid(TAU) / TAU;
            changed = true;
        } else {
            // Solve barycentric weights of `ptr` relative to (p_hue, p_white, p_black) and clamp to triangle.
            let (mut w_hue, mut w_white, mut w_black) = barycentric(ptr, p_hue, p_white, p_black);
            w_hue = w_hue.max(0.0);
            w_white = w_white.max(0.0);
            w_black = w_black.max(0.0);
            let sum = (w_hue + w_white + w_black).max(1e-5);
            w_hue /= sum;
            w_black /= sum;
            let new_v = (1.0 - w_black).clamp(0.0, 1.0);
            let new_s = if new_v > 1e-4 {
                (w_hue / new_v).clamp(0.0, 1.0)
            } else {
                *s
            };
            *v = new_v;
            *s = new_s;
            changed = true;
        }
    }
    changed
}

pub(super) fn barycentric(
    p: egui::Pos2,
    a: egui::Pos2,
    b: egui::Pos2,
    c: egui::Pos2,
) -> (f32, f32, f32) {
    let v0 = b - a;
    let v1 = c - a;
    let v2 = p - a;
    let d00 = v0.dot(v0);
    let d01 = v0.dot(v1);
    let d11 = v1.dot(v1);
    let d20 = v2.dot(v0);
    let d21 = v2.dot(v1);
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() <= 1e-6 {
        return (1.0, 0.0, 0.0);
    }
    let w_b = (d11 * d20 - d01 * d21) / denom;
    let w_c = (d00 * d21 - d01 * d20) / denom;
    let w_a = 1.0 - w_b - w_c;
    (w_a, w_b, w_c)
}

pub(super) fn draw_hue_gradient_slider(ui: &mut egui::Ui, label: &str, h: &mut f32) -> bool {
    draw_custom_gradient_bar(ui, label, h, |p, rect| {
        let stops = 6usize;
        for i in 0..stops {
            let t0 = i as f32 / stops as f32;
            let t1 = (i + 1) as f32 / stops as f32;
            let x0 = egui::lerp(rect.left()..=rect.right(), t0);
            let x1 = egui::lerp(rect.left()..=rect.right(), t1);
            let r =
                egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x1, rect.bottom()));
            add_h_gradient_quad(
                p,
                r,
                hsv_to_color32(t0, 1.0, 1.0),
                hsv_to_color32(t1, 1.0, 1.0),
            );
        }
    })
}

pub(super) fn draw_sat_gradient_slider(
    ui: &mut egui::Ui,
    label: &str,
    h: f32,
    s: &mut f32,
    v: f32,
) -> bool {
    draw_custom_gradient_bar(ui, label, s, |p, rect| {
        let left = hsv_to_color32(h, 0.0, v.max(0.2));
        let right = hsv_to_color32(h, 1.0, v.max(0.2));
        add_h_gradient_quad(p, rect, left, right);
    })
}

pub(super) fn draw_val_gradient_slider(
    ui: &mut egui::Ui,
    label: &str,
    h: f32,
    s: f32,
    v: &mut f32,
) -> bool {
    draw_custom_gradient_bar(ui, label, v, |p, rect| {
        let left = egui::Color32::BLACK;
        let right = hsv_to_color32(h, s, 1.0);
        add_h_gradient_quad(p, rect, left, right);
    })
}

pub(super) fn draw_custom_gradient_bar(
    ui: &mut egui::Ui,
    label: &str,
    val: &mut f32,
    paint_track: impl FnOnce(&egui::Painter, egui::Rect),
) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 12.0), egui::Sense::click_and_drag());
    let resp = resp.on_hover_text(label);
    if ui.is_rect_visible(rect) {
        let track = rect.shrink2(egui::vec2(2.0, 3.0));
        let p = ui.painter();
        p.rect_filled(track, 3.0, BG_WELL);
        paint_track(p, track);
        p.rect_stroke(
            track,
            3.0,
            egui::Stroke::new(0.8, BORDER_CARD),
            egui::StrokeKind::Outside,
        );
        let handle_x = egui::lerp(track.left()..=track.right(), val.clamp(0.0, 1.0));
        let handle = egui::pos2(handle_x, rect.center().y);
        p.circle_filled(handle, 5.0, egui::Color32::WHITE);
        p.circle_stroke(handle, 5.0, egui::Stroke::new(1.0, ACCENT_VIOLET));
    }
    if (resp.clicked() || resp.dragged())
        && let Some(ptr) = resp.interact_pointer_pos()
    {
        *val = ((ptr.x - rect.left()) / w.max(1.0)).clamp(0.0, 1.0);
        return true;
    }
    false
}

// ── Layers Card (with live raster thumbnails + eye toggles + bottom toolbar) ─────────────────────
