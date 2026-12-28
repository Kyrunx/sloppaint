//! Multiplayer collab host/join window and peer moderation controls.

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

pub(super) fn draw_collab_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &Document,
    actions: &mut UiActions,
) {
    let mut open = state.view.show_collab_window;
    let t = active_theme();
    let is_connected = state.collab.status == crate::collab::CollabStatus::Connected
        && state.collab.room_code.is_some();
    let is_host = state.collab.role == Some(collab_proto::CollabRole::Host);

    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Collab Room",
            width: 300.0,
            max_width: 360.0,
            default_pos: Some([84.0, 62.0]),
            resizable: false,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            if !is_connected {
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.preferences.collab_display_name)
                            .desired_width(180.0)
                            .hint_text("Artist"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Server:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.preferences.collab_server_url)
                            .desired_width(if cfg!(target_os = "android") {
                                150.0
                            } else {
                                180.0
                            })
                            .hint_text("wss://... (blank = LAN auto)"),
                    );
                    #[cfg(target_os = "android")]
                    if ui.small_button("Paste").clicked()
                        && let Some(text) = crate::mobile::get_system_clipboard_text()
                    {
                        state.preferences.collab_server_url = text.trim().to_string();
                    }
                });
                ui.add_space(6.0);

                if ui
                    .add_sized(
                        [ui.available_width(), 28.0],
                        egui::Button::new("Host Room (Current Canvas)"),
                    )
                    .clicked()
                {
                    actions.collab_host_room = true;
                }
                ui.separator();
                ui.label("Join with 6-hex code:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.collab_join_code_draft)
                            .desired_width(120.0)
                            .hint_text("A3F91C"),
                    );
                    #[cfg(target_os = "android")]
                    if ui.small_button("Paste").clicked()
                        && let Some(text) = crate::mobile::get_system_clipboard_text()
                    {
                        state.collab_join_code_draft = text.trim().to_string();
                    }
                    if ui.button("Join").clicked() {
                        actions.collab_join_room = Some(state.collab_join_code_draft.clone());
                    }
                });
                if !state.collab.status_line.is_empty() && state.collab.status_line != "Offline" {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&state.collab.status_line)
                                .small()
                                .color(egui::Color32::from_rgb(251, 191, 36)),
                        )
                        .wrap(),
                    );
                }
                return;
            }

            let code = state.collab.room_code.clone().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label("Room Code:");
                ui.strong(
                    egui::RichText::new(&code)
                        .size(18.0)
                        .color(t.accent_primary),
                );
                if ui.small_button("Copy").clicked() {
                    ctx.copy_text(code.clone());
                    actions.push_toast(format!("Copied room code {code}"));
                }
            });
            ui.label(
                egui::RichText::new(if is_host {
                    "Role: Host (can edit all layers)"
                } else {
                    "Role: Guest (paint on your own layers)"
                })
                .small()
                .color(t.text_muted),
            );
            ui.separator();

            ui.label(egui::RichText::new("Participants").strong());
            let self_pid = state.collab.self_peer_id;
            let active_layer = doc.active_layer;
            for peer in &state.collab.peers {
                let col = egui::Color32::from_rgb(
                    peer.color_rgb[0],
                    peer.color_rgb[1],
                    peer.color_rgb[2],
                );
                ui.horizontal(|ui| {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 4.5, col);
                    let suffix = if peer.role == collab_proto::CollabRole::Host {
                        " (Host)"
                    } else if self_pid == Some(peer.id) {
                        " (You)"
                    } else {
                        ""
                    };
                    ui.label(format!("{}{suffix}", peer.name));
                    if is_host && self_pid != Some(peer.id) {
                        if ui
                            .small_button("Give Layer")
                            .on_hover_text("Assign active layer to this peer")
                            .clicked()
                        {
                            actions.collab_reassign_layer = Some((active_layer, peer.id));
                        }
                        if ui.small_button("Kick").clicked() {
                            actions.collab_kick_peer = Some(peer.id);
                        }
                    }
                });
            }

            if is_host {
                ui.separator();
                let mut locked = state.collab.locked;
                if ui
                    .checkbox(&mut locked, "Lock room (block new joins)")
                    .changed()
                {
                    actions.collab_set_locked = Some(locked);
                }
            }

            ui.separator();
            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::new(if is_host { "Close Room" } else { "Leave Room" }),
                )
                .clicked()
            {
                actions.collab_leave_room = true;
            }
        },
    );

    state.view.show_collab_window = open;
}
