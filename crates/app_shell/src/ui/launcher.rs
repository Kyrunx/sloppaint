//! Home launcher screen, recent project rows, and new-canvas preset dialogs.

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

/// Recent-project row: filename over a truncated path with a remove button.
/// The full path stays reachable via the hover tooltip on the path line.
/// Returns `(open_clicked, remove_clicked)`.
pub(super) fn draw_recent_project_row(
    ui: &mut egui::Ui,
    row_w: f32,
    fname: &str,
    path: &str,
    badge: &str,
    preview: Option<(egui::TextureId, egui::Vec2)>,
) -> (bool, bool) {
    let remove_w = 26.0;
    let thumb_w = 64.0;
    let thumb_h = 48.0;
    let (row_rect, row_resp) =
        ui.allocate_exact_size(egui::vec2(row_w, 60.0), egui::Sense::hover());
    if !ui.is_rect_visible(row_rect) {
        return (false, false);
    }
    let t = active_theme();
    {
        let p = ui.painter();
        p.rect_filled(
            row_rect,
            8.0,
            if row_resp.hovered() {
                t.hover_fill
            } else {
                t.bg_card_alt
            },
        );
        p.rect_stroke(
            row_rect,
            8.0,
            egui::Stroke::new(1.0, t.border_card),
            egui::StrokeKind::Inside,
        );
    }

    let thumb_rect = egui::Rect::from_min_size(
        egui::pos2(row_rect.left() + 6.0, row_rect.center().y - thumb_h * 0.5),
        egui::vec2(thumb_w, thumb_h),
    );
    {
        let p = ui.painter();
        p.rect_filled(thumb_rect, 6.0, BG_WELL);
        if let Some((tex_id, tex_size)) = preview {
            let tw = tex_size.x.max(1.0);
            let th = tex_size.y.max(1.0);
            let scale = (thumb_w / tw).min(thumb_h / th);
            let draw_sz = egui::vec2(tw * scale, th * scale);
            let fit_rect = egui::Rect::from_center_size(thumb_rect.center(), draw_sz);
            p.image(
                tex_id,
                fit_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            p.text(
                thumb_rect.center(),
                egui::Align2::CENTER_CENTER,
                badge,
                egui::FontId::proportional(11.5),
                TEXT_MUTED,
            );
        }
        p.rect_stroke(
            thumb_rect,
            6.0,
            egui::Stroke::new(1.0, t.border_card),
            egui::StrokeKind::Inside,
        );
    }
    if let Some((tex_id, tex_size)) = preview {
        let thumb_resp = ui.interact(
            thumb_rect,
            ui.make_persistent_id(("sloppaint_recent_thumb", path)),
            egui::Sense::hover(),
        );
        thumb_resp.on_hover_ui(|ui| {
            let tw = tex_size.x.max(1.0);
            let th = tex_size.y.max(1.0);
            let scale = (160.0 / tw).min(120.0 / th).min(1.0);
            ui.image(egui::load::SizedTexture::new(
                tex_id,
                egui::vec2(tw * scale, th * scale),
            ));
        });
    }

    let text_rect = egui::Rect::from_min_max(
        egui::pos2(thumb_rect.right() + 10.0, row_rect.top() + 8.0),
        row_rect.right_bottom() - egui::vec2(remove_w + 6.0, 8.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(text_rect), |ui| {
        ui.vertical(|ui| {
            ui.set_width(text_rect.width());
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.label(
                egui::RichText::new(fname)
                    .strong()
                    .size(12.5)
                    .color(t.text_primary),
            );
            ui.add(
                egui::Label::new(egui::RichText::new(path).size(10.5).color(t.text_muted))
                    .truncate(),
            )
            .on_hover_text(path);
        });
    });
    let click_rect = egui::Rect::from_min_max(
        row_rect.left_top() + egui::vec2(4.0, 4.0),
        row_rect.right_bottom() - egui::vec2(remove_w + 6.0, 4.0),
    );
    let open_resp = ui.interact(
        click_rect,
        ui.make_persistent_id(("sloppaint_recent_row", path)),
        egui::Sense::click(),
    );

    let rm_rect = egui::Rect::from_two_pos(
        egui::pos2(
            row_rect.right() - remove_w - 3.0,
            row_rect.center().y - 12.0,
        ),
        egui::pos2(row_rect.right() - 3.0, row_rect.center().y + 12.0),
    );
    let rm_resp = ui.interact(
        rm_rect,
        ui.make_persistent_id(("sloppaint_recent_remove", path)),
        egui::Sense::click(),
    );
    {
        let p = ui.painter();
        if rm_resp.hovered() {
            p.rect_filled(rm_rect, 6.0, HOVER_FILL);
        }
        let c = rm_rect.center();
        let glyph = if rm_resp.hovered() {
            egui::Color32::WHITE
        } else {
            TEXT_MUTED
        };
        let st = egui::Stroke::new(1.6, glyph);
        p.line_segment([c + egui::vec2(-4.0, -4.0), c + egui::vec2(4.0, 4.0)], st);
        p.line_segment([c + egui::vec2(4.0, -4.0), c + egui::vec2(-4.0, 4.0)], st);
    }

    (open_resp.clicked(), rm_resp.clicked())
}

/// Computes the live physical screen/viewport pixel dimensions `[w, h]` for the Home Launcher,
/// automatically reflecting rotated portrait (`h > w`) or landscape (`w >= h`) displays.
#[must_use]
pub(super) fn resolve_launcher_screen_size(ctx: &egui::Context, state: &StudioState) -> [u32; 2] {
    let rect = ctx.content_rect();
    let ppp = ctx.pixels_per_point().max(1.0);
    if rect.width() >= 64.0
        && rect.height() >= 64.0
        && rect.width().is_finite()
        && rect.height().is_finite()
    {
        let w = (rect.width() * ppp).round() as u32;
        let h = (rect.height() * ppp).round() as u32;
        [w.clamp(64, 8192), h.clamp(64, 8192)]
    } else {
        let [vw, vh] = state.readback().viewport_size();
        [vw.clamp(64, 8192), vh.clamp(64, 8192)]
    }
}

pub(super) fn draw_home_launcher(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    if state.launcher_previews.poll_ready(ctx) {
        ctx.request_repaint();
    }
    let t = active_theme();
    let screen = ctx.content_rect();
    let [live_screen_w, live_screen_h] = resolve_launcher_screen_size(ctx, state);
    if state.view.home_use_screen_size {
        state.home_preset_w = live_screen_w;
        state.home_preset_h = live_screen_h;
    }

    let is_narrow = screen.height() > screen.width() || screen.width() < 640.0;
    let max_w = if is_narrow {
        (screen.width() - 28.0).clamp(260.0, 520.0)
    } else {
        (screen.width() - 32.0).clamp(340.0, 820.0)
    };
    let max_h = (screen.height() - 32.0).clamp(280.0, 620.0);

    egui::Area::new(egui::Id::unique("sloppaint_home_backdrop"))
        .fixed_pos(screen.min)
        .order(egui::Order::Background)
        .show(ctx, |ui| {
            ui.painter().rect_filled(screen, 0.0, backdrop_deep());
        });

    egui::Window::new("sloppaint — Home")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .default_width(max_w)
        .max_width(max_w)
        .max_height(max_h)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(brand_rich("sloppaint", 24.0).color(t.brand_wordmark));
                let (star_r, _) =
                    ui.allocate_exact_size(egui::vec2(18.0, 22.0), egui::Sense::hover());
                draw_brand_star(ui.painter(), star_r.center(), 7.0, STAR_GOLD);
                if !is_narrow {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Project Launcher & Brush Studio")
                            .size(13.0)
                            .color(t.text_muted),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if draw_gradient_button(ui, "Enter Canvas", egui::vec2(110.0, 30.0), 8).clicked()
                    {
                        state.view.show_home_screen = false;
                    }
                    if ui
                        .selectable_label(state.view.show_preferences_window, "Preferences")
                        .on_hover_text("Open Studio Preferences (Theme Colors, Fit-to-Screen, UI Scale)")
                        .clicked()
                    {
                        state.view.show_preferences_window = !state.view.show_preferences_window;
                    }
                });
            });
            ui.separator();

            let col_w = if is_narrow {
                (max_w - 28.0).max(240.0)
            } else {
                ((max_w - 42.0) * 0.5).max(260.0)
            };

            let draw_projects_col = |ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions| {
                ui.horizontal(|ui| {
                    ui.selectable_value(
                        &mut state.view.launcher_tab,
                        LauncherTab::Canvas2D,
                        "2D Canvas (.slop)",
                    );
                    ui.selectable_value(
                        &mut state.view.launcher_tab,
                        LauncherTab::TexturePaint3D,
                        "3D Texture Paint (.3dslop)",
                    );
                });
                ui.separator();

                if state.view.launcher_tab == LauncherTab::TexturePaint3D {
                    ui.label(brand_rich("3D Texture Painting (.3dslop)", 14.0));
                    ui.small(
                        egui::RichText::new(
                            "Paint with all brushes, layers & Kubelka-Munk pigments directly onto an .obj/.fbx model.",
                        )
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.small("Texture:");
                        for sz in [512u32, 1024, 2048, 4096] {
                            let label = format!("{sz}px");
                            if ui.selectable_label(state.tex_paint_size_preset == sz, label).clicked() {
                                state.tex_paint_size_preset = sz;
                            }
                        }
                    });
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        if draw_gradient_button(ui, "New .3dslop (.obj/.fbx)...", egui::vec2(174.0, 28.0), 8)
                            .on_hover_text("Load an .obj or .fbx file into a new 3D texture paint workspace")
                            .clicked()
                        {
                            actions.new_3dslop_model_dialog = true;
                        }
                        if ui
                            .button("Load .3dslop...")
                            .on_hover_text("Open an existing .3dslop 3D texture paint file")
                            .clicked()
                        {
                            actions.open_3dslop_dialog = true;
                        }
                        if ui
                            .button("Demo Mannequin")
                            .on_hover_text("Start texture painting on the built-in 3D artist mannequin")
                            .clicked()
                        {
                            actions.new_3dslop_demo = true;
                        }
                    });
                    ui.separator();
                    ui.label(
                        brand_rich("Recent .3dslop Files", 13.0).color(TEXT_MUTED),
                    );
                    let mut remove_3d_idx: Option<usize> = None;
                    let mut open_3d_recent: Option<String> = None;
                    egui::ScrollArea::vertical()
                        .id_salt("home_recent_3dslop_scroll")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            if state.readback().recent_3dslop_files().is_empty() {
                                ui.small(
                                    egui::RichText::new(
                                        "No recent .3dslop projects yet.\nPick New .3dslop or Load .3dslop above to enter 3D texture paint mode.",
                                    )
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                let recent_3d: Vec<String> =
                                    state.readback().recent_3dslop_files().to_vec();
                                for (i, path_str) in recent_3d.iter().enumerate() {
                                    let fname = std::path::Path::new(path_str)
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or(path_str);
                                    let preview = state.launcher_previews.request_or_get(
                                        path_str,
                                        crate::launcher_previews::PreviewKind::Slop3D,
                                    );
                                    let (opened, removed) = draw_recent_project_row(
                                        ui,
                                        (col_w - 34.0).max(140.0),
                                        fname,
                                        path_str,
                                        "3D",
                                        preview,
                                    );
                                    if opened {
                                        open_3d_recent = Some(path_str.clone());
                                    }
                                    if removed {
                                        remove_3d_idx = Some(i);
                                    }
                                }
                            }
                        });
                    if let Some(p) = open_3d_recent {
                        actions.load_3dslop = Some(p);
                    }
                    if let Some(i) = remove_3d_idx {
                        actions.remove_recent_3dslop = Some(i);
                    }
                    return;
                }

                ui.label(brand_rich("New & Recent .slop Projects", 14.0));
                ui.add_space(4.0);
                inset_well_frame().show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let screen_lbl = format!("Screen ({live_screen_w}×{live_screen_h})");
                        let screen_tip = if live_screen_h > live_screen_w {
                            "Matches current rotated Portrait screen size (auto-adjusts on screen rotation)"
                        } else {
                            "Matches current Landscape screen size (auto-adjusts on screen rotation)"
                        };
                        if ui
                            .selectable_label(state.view.home_use_screen_size, screen_lbl)
                            .on_hover_text(screen_tip)
                            .clicked()
                        {
                            state.view.home_use_screen_size = true;
                            state.home_preset_w = live_screen_w;
                            state.home_preset_h = live_screen_h;
                        }
                        for (w, h, lbl) in [
                            (1920u32, 1080u32, "1080p"),
                            (2560, 1440, "1440p"),
                            (3000, 3000, "3K Sq"),
                            (4096, 4096, "4K Sq"),
                        ] {
                            let ( target_w, target_h ) = if live_screen_h > live_screen_w && w != h {
                                (h, w)
                            } else {
                                (w, h)
                            };
                            let sel = !state.view.home_use_screen_size
                                && state.home_preset_w == target_w
                                && state.home_preset_h == target_h;
                            if ui
                                .selectable_label(sel, lbl)
                                .on_hover_text(format!("{target_w}×{target_h} px"))
                                .clicked()
                            {
                                state.view.home_use_screen_size = false;
                                state.home_preset_w = target_w;
                                state.home_preset_h = target_h;
                            }
                        }
                    });
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(
                                egui::DragValue::new(&mut state.home_preset_w)
                                    .range(64..=8192)
                                    .prefix("W: "),
                            )
                            .changed()
                        {
                            state.view.home_use_screen_size = false;
                        }
                        if ui
                            .small_button("⇄")
                            .on_hover_text("Swap Width & Height (Portrait / Landscape)")
                            .clicked()
                        {
                            state.view.home_use_screen_size = false;
                            std::mem::swap(&mut state.home_preset_w, &mut state.home_preset_h);
                        }
                        if ui
                            .add(
                                egui::DragValue::new(&mut state.home_preset_h)
                                    .range(64..=8192)
                                    .prefix("H: "),
                            )
                            .changed()
                        {
                            state.view.home_use_screen_size = false;
                        }
                        let orient = if state.home_preset_w == state.home_preset_h {
                            "Square"
                        } else if state.home_preset_h > state.home_preset_w {
                            "Portrait"
                        } else {
                            "Landscape"
                        };
                        ui.small(egui::RichText::new(orient).color(t.text_muted));
                        if draw_gradient_button(ui, "New Canvas", egui::vec2(104.0, 28.0), 8)
                            .clicked()
                        {
                            actions.new_canvas =
                                Some([state.home_preset_w.max(64), state.home_preset_h.max(64)]);
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open .slop File...").clicked() {
                        actions.open_slop_dialog = true;
                    }
                    if ui.button("Open .psd File...").clicked() {
                        actions.open_psd_dialog = true;
                    }
                    if ui.button("Import .aseprite...").clicked() {
                        actions.open_aseprite_dialog = true;
                    }
                    if ui.button("Import Image...").clicked() {
                        actions.open_canvas_image_dialog = true;
                    }
                    if !state.readback().autosave_path().is_empty()
                        && std::path::Path::new(state.readback().autosave_path()).exists()
                        && ui
                            .button("Recover Autosave")
                            .on_hover_text(state.readback().autosave_path())
                            .clicked()
                    {
                        actions.load_slop = Some(state.readback().autosave_path().to_string());
                    }
                });

                ui.separator();
                ui.label(brand_rich("Recent .slop Files", 13.0).color(TEXT_MUTED));
                let mut remove_idx: Option<usize> = None;
                let mut open_recent: Option<String> = None;
                egui::ScrollArea::vertical()
                    .id_salt("home_recent_slop_scroll")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        if state.readback().recent_slop_files().is_empty() {
                            ui.small(
                                egui::RichText::new(
                                    "No recent .slop projects yet.\nSave or open a .slop file and it will appear here.",
                                )
                                .color(TEXT_MUTED),
                            );
                        } else {
                            let recent_2d: Vec<String> =
                                state.readback().recent_slop_files().to_vec();
                            for (i, path_str) in recent_2d.iter().enumerate() {
                                let fname = std::path::Path::new(path_str)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(path_str);
                                let preview = state.launcher_previews.request_or_get(
                                    path_str,
                                    crate::launcher_previews::PreviewKind::Slop2D,
                                );
                                let (opened, removed) = draw_recent_project_row(
                                    ui,
                                    (col_w - 34.0).max(140.0),
                                    fname,
                                    path_str,
                                    "2D",
                                    preview,
                                );
                                if opened {
                                    open_recent = Some(path_str.clone());
                                }
                                if removed {
                                    remove_idx = Some(i);
                                }
                            }
                        }
                    });
                if let Some(p) = open_recent {
                    actions.load_slop = Some(p);
                }
                if let Some(i) = remove_idx {
                    actions.remove_recent_slop = Some(i);
                }
            };

            let draw_brushes_col = |ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions| {
                ui.label(brand_rich("Brush Import Menu", 14.0));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if draw_gradient_button(ui, "Import Brush File...", egui::vec2(142.0, 28.0), 8)
                        .on_hover_text("Import .abr, .sut, .brush, or .brushset")
                        .clicked()
                    {
                        actions.open_brush_dialog = true;
                    }
                    if ui
                        .button("Import Procreate Folder...")
                        .on_hover_text("Import extracted Procreate brush directory")
                        .clicked()
                    {
                        actions.open_brush_dir_dialog = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.view.brush_import_draft)
                            .hint_text("Path to .abr / .sut / .brush...")
                            .desired_width((col_w - 78.0).max(110.0)),
                    );
                    if ui.button("Import").clicked()
                        && !state.view.brush_import_draft.trim().is_empty()
                    {
                        actions.import_brush = Some(state.view.brush_import_draft.clone());
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Save Brush Library").clicked() {
                        actions.save_brush_settings = true;
                    }
                    if ui
                        .small_button("Export Brush...")
                        .on_hover_text("Export selected brush (.slopbrush or .brush)")
                        .clicked()
                    {
                        actions.save_brush_dialog = true;
                    }
                    if ui
                        .small_button("Export Pack...")
                        .on_hover_text("Export all loaded brushes (.slopbrush or .brushset)")
                        .clicked()
                    {
                        actions.save_brush_pack_dialog = true;
                    }
                    if let Some(src) = state
                        .active_preset
                        .and_then(|i| state.preset_sources.get(i))
                        .and_then(|s| s.clone())
                        && ui.small_button("Delete Selected Pack").clicked()
                    {
                        actions.delete_brush_pack = Some(src);
                    }
                });

                ui.separator();
                ui.label(
                    brand_rich(format!("Loaded Brushes ({})", state.presets.len()), 13.0)
                        .color(TEXT_MUTED),
                );
                egui::ScrollArea::vertical()
                    .id_salt("home_brush_import_scroll")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for (idx, preset) in state.presets.iter().enumerate() {
                            let sel = state.active_preset == Some(idx);
                            let tag = match preset.dynamics.source_format {
                                BrushSourceFormat::Abr => "ABR",
                                BrushSourceFormat::Sut => "SUT",
                                BrushSourceFormat::Procreate => "PRO",
                            };
                            ui.horizontal(|ui| {
                                if ui
                                    .add_sized(
                                        [col_w - 42.0, 24.0],
                                        egui::Button::selectable(
                                            sel,
                                            format!("[{tag}] {}", preset.name),
                                        )
                                        .truncate(),
                                    )
                                    .clicked()
                                {
                                    actions.select_brush_preset = Some(idx);
                                }
                                if ui.small_button("x").on_hover_text("Delete brush").clicked() {
                                    actions.delete_brush_preset = Some(idx);
                                }
                            });
                        }
                    });
            };

            if is_narrow {
                egui::ScrollArea::vertical()
                    .id_salt("home_mobile_scroll")
                    .max_height((max_h - 68.0).max(160.0))
                    .scroll_source(egui::scroll_area::ScrollSource::ALL)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .show(ui, |ui| {
                        draw_projects_col(ui, state, actions);
                        ui.separator();
                        draw_brushes_col(ui, state, actions);
                    });
            } else {
                ui.columns(2, |cols| {
                    draw_projects_col(&mut cols[0], state, actions);
                    draw_brushes_col(&mut cols[1], state, actions);
                });
            }

            if let Some(msg) = state.readback().toast().current() {
                ui.separator();
                // Errors keep the error treatment instead of the info accent.
                let col = if state.readback().toast().is_error() {
                    ERROR_TEXT
                } else {
                    ACCENT_INDIGO
                };
                ui.small(egui::RichText::new(msg).color(col));
            }
        });
}

// ── Color Conversion Utilities ───────────────────────────────────────────────────────────────────
