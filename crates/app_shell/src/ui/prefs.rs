//! Preferences and keyboard shortcuts windows.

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

pub(super) fn draw_pref_section_heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    let t = active_theme();
    ui.label(brand_rich(title, 14.0).color(t.brand_wordmark));
    if !subtitle.is_empty() {
        ui.label(egui::RichText::new(subtitle).small().color(t.text_muted));
    }
    ui.add_space(3.0);
}

pub(super) fn draw_preferences_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    _compact_ui: bool,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let narrow = screen.width() < 600.0;
    let panel_w = (screen.width() - 20.0).clamp(260.0, 440.0);
    let max_h = (screen.height() * 0.72).clamp(240.0, 480.0);
    let default_pos = [
        ((screen.width() - panel_w) * 0.5).max(10.0),
        ((screen.height() - max_h) * 0.35).clamp(36.0, 140.0),
    ];
    let mut open = state.view.show_preferences_window;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Preferences",
            width: panel_w,
            max_width: panel_w,
            default_pos: Some(default_pos),
            resizable: !narrow,
            scroll_salt_and_height: Some(("sloppaint_preferences_scroll", max_h)),
        },
        Some(&mut open),
        |ui| {
            let t = active_theme();
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::Appearance,
                    "Appearance",
                );
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::CanvasView,
                    "Canvas & View",
                );
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::InputStylus,
                    "Input & Stylus",
                );
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::FilesSystem,
                    "Files & System",
                );
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::Collab,
                    "Collab",
                );
            });
            ui.separator();

            match state.view.preferences_tab {
                PreferencesTab::Appearance => {
                    draw_pref_section_heading(
                        ui,
                        "Theme Presets",
                        "One-click studio palettes keeping glass depth and fonts intact.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        for (preset, label) in [
                            (ThemePreset::SloppaintViolet, "Sloppaint Violet"),
                            (ThemePreset::MidnightCharcoal, "Midnight Charcoal"),
                            (ThemePreset::OceanTeal, "Ocean Teal"),
                            (ThemePreset::WarmEmber, "Warm Ember"),
                            (ThemePreset::RoseQuartz, "Rose Quartz"),
                        ] {
                            let target = StudioTheme::from_preset(preset);
                            let selected = state.preferences.theme.accent_primary
                                == target.accent_primary
                                && state.preferences.theme.surface_card == target.surface_card;
                            if ui.selectable_label(selected, label).clicked() {
                                state.preferences.theme = target;
                            }
                        }
                    });

                    ui.add_space(6.0);
                    inset_well_frame().show(ui, |ui| {
                        draw_pref_section_heading(
                            ui,
                            "Basic Theme Colors",
                            "Customize studio accents, card surfaces, text, and canvas desk surround.",
                        );
                        egui::Grid::new("sloppaint_pref_theme_grid")
                            .num_columns(2)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Primary Accent");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.accent_primary,
                                );
                                ui.end_row();

                                ui.label("Secondary Accent");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.accent_secondary,
                                );
                                ui.end_row();

                                ui.label("Panel / Card Surface");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.surface_card,
                                );
                                ui.end_row();

                                ui.label("Primary Text");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.text_primary,
                                );
                                ui.end_row();

                                ui.label("Workspace Desk");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.workspace_desk,
                                );
                                ui.end_row();
                            });

                        ui.add_space(4.0);
                        let mut opacity_pct =
                            (f32::from(state.preferences.theme.card_opacity) / 255.0 * 100.0)
                                .round();
                        if ui
                            .add(
                                egui::Slider::new(&mut opacity_pct, 71.0..=100.0)
                                    .text("Glass Opacity")
                                    .custom_formatter(|v, _| format!("{v:.0}%")),
                            )
                            .changed()
                        {
                            state.preferences.theme.card_opacity =
                                ((opacity_pct / 100.0) * 255.0).round().clamp(180.0, 255.0) as u8;
                        }
                        if ui.small_button("Reset Theme Colors").clicked() {
                            state.preferences.theme = StudioTheme::default();
                        }
                    });

                    ui.add_space(6.0);
                    draw_pref_section_heading(
                        ui,
                        "Typography & Layout",
                        "Adjust control text scale for comfort and high-DPI readability.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.label("UI Text Scale:");
                        for (scale, lbl) in [
                            (0.90f32, "90%"),
                            (1.00, "100%"),
                            (1.10, "110%"),
                            (1.25, "125%"),
                        ] {
                            let sel = (state.preferences.ui_font_scale - scale).abs() < 0.02;
                            if ui.selectable_label(sel, lbl).clicked() {
                                state.preferences.ui_font_scale = scale;
                            }
                        }
                    });
                    ui.add(
                        egui::Slider::new(&mut state.preferences.ui_font_scale, 0.85..=1.35)
                            .text("Custom Scale")
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                    );

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Interface Layout:");
                        if ui
                            .selectable_label(state.view.mobile_compact_ui.is_none(), "Auto")
                            .clicked()
                        {
                            state.view.mobile_compact_ui = None;
                        }
                        if ui
                            .selectable_label(
                                state.view.mobile_compact_ui == Some(false),
                                "Desktop",
                            )
                            .clicked()
                        {
                            state.view.mobile_compact_ui = Some(false);
                        }
                        if ui
                            .selectable_label(
                                state.view.mobile_compact_ui == Some(true),
                                "Compact / Mobile",
                            )
                            .clicked()
                        {
                            state.view.mobile_compact_ui = Some(true);
                        }
                    });
                }

                PreferencesTab::CanvasView => {
                    inset_well_frame().show(ui, |ui| {
                        draw_pref_section_heading(
                            ui,
                            "Fit to Screen",
                            "Controls whether Fit brings the canvas edge-to-edge or keeps an N-pixel margin.",
                        );
                        let mut fit_changed = false;
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .selectable_label(
                                    state.preferences.fit_mode == FitScreenMode::Full,
                                    "Full (Edge-to-Edge)",
                                )
                                .on_hover_text(
                                    "Brings the canvas all the way to the touching edges of the screen (0 px margin)",
                                )
                                .clicked()
                                && state.preferences.fit_mode != FitScreenMode::Full
                            {
                                state.preferences.fit_mode = FitScreenMode::Full;
                                fit_changed = true;
                            }
                            let margin_lbl =
                                format!("Margin ({} px)", state.preferences.fit_margin_px);
                            if ui
                                .selectable_label(
                                    state.preferences.fit_mode == FitScreenMode::Margin,
                                    margin_lbl,
                                )
                                .on_hover_text(
                                    "Leaves a uniform N-pixel margin around the canvas when fitting to screen",
                                )
                                .clicked()
                                && state.preferences.fit_mode != FitScreenMode::Margin
                            {
                                state.preferences.fit_mode = FitScreenMode::Margin;
                                fit_changed = true;
                            }
                        });

                        ui.add_enabled_ui(
                            state.preferences.fit_mode == FitScreenMode::Margin,
                            |ui| {
                                if ui
                                    .add(
                                        egui::Slider::new(
                                            &mut state.preferences.fit_margin_px,
                                            0..=256,
                                        )
                                        .text("Margin (N)")
                                        .suffix(" px"),
                                    )
                                    .changed()
                                {
                                    fit_changed = true;
                                }
                            },
                        );

                        ui.horizontal(|ui| {
                            if ui
                                .button("Apply Fit Now")
                                .on_hover_text("Reframe the active canvas using this Fit setting")
                                .clicked()
                                || fit_changed
                            {
                                actions.reset_view = true;
                            }
                            ui.checkbox(
                                &mut state.preferences.auto_fit_on_open,
                                "Auto-fit when opening/creating canvas",
                            );
                        });
                    });

                    ui.add_space(6.0);
                    draw_pref_section_heading(
                        ui,
                        "Viewport & Surface Shading",
                        "Cursor feedback and studio impasto surface lighting.",
                    );
                    ui.checkbox(
                        &mut state.preferences.show_brush_cursor_ring,
                        "Show Brush Radius Cursor Ring",
                    );
                    ui.add(
                        egui::Slider::new(&mut state.impasto_strength, 0.0..=2.0)
                            .text("Impasto Lighting"),
                    );
                    draw_impasto_lighting_controls(
                        ui,
                        &mut state.impasto_light_angle_deg,
                        &mut state.impasto_light_elevation_deg,
                    );
                    if ui
                        .small_button("Open Canvas Background & Texture Impasto...")
                        .clicked()
                    {
                        state.view.show_canvas_bg_window = true;
                    }
                }

                PreferencesTab::InputStylus => {
                    draw_pref_section_heading(
                        ui,
                        "Stylus & Multi-Touch",
                        "Configure pen-only drawing and multi-finger canvas shortcuts.",
                    );
                    ui.checkbox(
                        &mut state.palm_rejection,
                        "Palm Rejection (Stylus-Only Drawing)",
                    )
                    .on_hover_text(
                        "Ignores single-finger/palm drawing contacts while still allowing pinch/pan gestures.",
                    );
                    ui.checkbox(
                        &mut state.preferences.touch_undo_redo_gestures,
                        "2-Finger Tap Undo & 3-Finger Tap Redo",
                    )
                    .on_hover_text(
                        "Quick multi-finger tap history shortcuts on touchscreens and pen displays.",
                    );

                    ui.add_space(6.0);
                    draw_pref_section_heading(
                        ui,
                        "Navigation Sensitivity",
                        "Adjust scroll wheel and trackpad zoom speed.",
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Slider::new(&mut state.preferences.wheel_zoom_speed, 0.4..=2.5)
                                .text("Wheel Zoom Speed")
                                .custom_formatter(|v, _| format!("{v:.2}×")),
                        );
                        if ui.small_button("1.0×").clicked() {
                            state.preferences.wheel_zoom_speed = 1.0;
                        }
                    });
                }

                PreferencesTab::FilesSystem => {
                    draw_pref_section_heading(
                        ui,
                        "Autosave Recovery",
                        "Periodically saves recovery snapshots when the document has unsaved edits.",
                    );
                    ui.checkbox(&mut state.autosave_enabled, "Enable Periodic Autosave");
                    ui.add_enabled_ui(state.autosave_enabled, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Interval:");
                            for (label, secs) in [("30s", 30), ("1m", 60), ("2m", 120), ("5m", 300)]
                            {
                                if ui
                                    .selectable_label(state.autosave_interval_secs == secs, label)
                                    .clicked()
                                {
                                    state.autosave_interval_secs = secs;
                                }
                            }
                            ui.add(
                                egui::DragValue::new(&mut state.autosave_interval_secs)
                                    .range(15..=1800)
                                    .suffix("s"),
                            );
                            if ui.small_button("Autosave Now").clicked() {
                                actions.autosave_now = true;
                            }
                        });
                    });

                    ui.add_space(6.0);
                    draw_pref_section_heading(
                        ui,
                        "Undo Memory & Diagnostics",
                        "Cap RAM retained by tile undo snapshots and inspect live GPU frame timings.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Undo Budget:");
                        for mb in [128u32, 256, 512, 1024] {
                            if ui
                                .selectable_label(
                                    state.preferences.undo_memory_limit_mb == mb,
                                    format!("{mb} MB"),
                                )
                                .clicked()
                            {
                                state.preferences.undo_memory_limit_mb = mb;
                            }
                        }
                    });
                    ui.add(
                        egui::Slider::new(&mut state.preferences.undo_memory_limit_mb, 64..=2048)
                            .text("Custom Limit")
                            .suffix(" MB"),
                    );
                    ui.checkbox(
                        &mut state.view.show_profiler_hud,
                        "Show Frame & GPU Profiler HUD",
                    );
                    ui.label(
                        egui::RichText::new("All preferences save automatically across sessions.")
                            .small()
                            .color(t.text_muted),
                    );
                }
                PreferencesTab::Collab => {
                    draw_pref_section_heading(
                        ui,
                        "Multiplayer / Collab Server",
                        "Configure your relay server (e.g. wss:// from Cloudflare Tunnel) or leave blank for local Wi-Fi auto-discovery.",
                    );
                    ui.horizontal(|ui| {
                        ui.label("Display Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.preferences.collab_display_name)
                                .desired_width(180.0)
                                .hint_text("Artist"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Server URL:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.preferences.collab_server_url)
                                .desired_width(240.0)
                                .hint_text("wss://collab.example.com (blank = LAN)"),
                        );
                        #[cfg(target_os = "android")]
                        if ui.button("Paste").clicked()
                            && let Some(text) = crate::mobile::get_system_clipboard_text()
                        {
                            state.preferences.collab_server_url = text.trim().to_string();
                        }
                        if ui.button("Copy").clicked() {
                            ui.ctx()
                                .copy_text(state.preferences.collab_server_url.clone());
                        }
                    });
                    ui.checkbox(
                        &mut state.preferences.collab_lan_fallback,
                        "Auto-discover collab server on local Wi-Fi (UDP port 41890)",
                    );
                    ui.label(
                        egui::RichText::new(
                            "Run the sandboxed host server via ./packaging/collab/run_sandboxed.sh",
                        )
                        .small()
                        .color(t.text_muted),
                    );
                }
            }
        },
    );
    state.view.show_preferences_window = open;
}

pub(super) fn draw_shortcut_row(ui: &mut egui::Ui, keys: &str, desc: &str) {
    let t = active_theme();
    egui::Frame::new()
        .fill(t.bg_card_alt)
        .stroke(egui::Stroke::new(1.0, t.border_card))
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(keys)
                    .monospace()
                    .color(t.brand_wordmark),
            );
        });
    ui.label(egui::RichText::new(desc).color(t.text_primary));
    ui.end_row();
}

pub(super) fn draw_shortcuts_window(ctx: &egui::Context, state: &mut StudioState) {
    let mut open = state.view.show_shortcuts_help;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Shortcuts & Controls",
            width: 390.0,
            max_width: 440.0,
            default_pos: Some([320.0, 96.0]),
            resizable: false,
            scroll_salt_and_height: Some(("sloppaint_shortcuts_scroll", 420.0)),
        },
        Some(&mut open),
        |ui| {
            draw_pref_section_heading(ui, "File & History", "");
            egui::Grid::new("shortcuts_grid_file")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    draw_shortcut_row(ui, "Ctrl+Z / Ctrl+Y", "Undo / Redo");
                    draw_shortcut_row(ui, "2-Tap / 3-Tap", "Touch Undo / Redo");
                    draw_shortcut_row(ui, "Ctrl+S / Ctrl+Shift+S", "Save / Save As (.slop)");
                    draw_shortcut_row(ui, "Ctrl+O", "Open Project (.slop)");
                    draw_shortcut_row(ui, "Ctrl+,", "Open Preferences");
                });
            ui.add_space(6.0);
            draw_pref_section_heading(ui, "Canvas & Selection", "");
            egui::Grid::new("shortcuts_grid_canvas")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    draw_shortcut_row(ui, "Space + Drag", "Pan Canvas");
                    draw_shortcut_row(ui, "Wheel / Pinch", "Zoom Canvas");
                    draw_shortcut_row(ui, "Ctrl+A / Ctrl+D", "Select All / Deselect");
                    draw_shortcut_row(ui, "Ctrl+Shift+I", "Invert Selection");
                    draw_shortcut_row(ui, "Ctrl+C / X / V", "Copy / Cut / Paste");
                });
            ui.add_space(6.0);
            draw_pref_section_heading(ui, "Tools", "");
            egui::Grid::new("shortcuts_grid_tools")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    draw_shortcut_row(
                        ui,
                        "B / E / S / U / Q",
                        "Brush / Erase / Smudge / Blur / Liquify",
                    );
                    draw_shortcut_row(ui, "L / G / M / I", "Lasso Fill / Bucket / Select / Pick");
                    draw_shortcut_row(ui, "T / Ctrl+T", "Text Tool / Transform Tool");
                    draw_shortcut_row(ui, "[  /  ]", "Decrease / Increase Brush Size");
                });
        },
    );
    state.view.show_shortcuts_help = open;
}

// ── Animation Timeline Bottom Bar ────────────────────────────────────────────────────────────────
