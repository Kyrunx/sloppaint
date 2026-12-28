//! Frame-by-frame / cel-based animation timeline, customizable onion skinning,
//! playback transport, PNG sequence export, and sprite sheet packing.
//!
//! Kept pure Rust without GPU or windowing dependencies so timeline behavior and
//! exporters run headlessly across all platforms.

pub mod aseprite;
pub(crate) mod binio;
pub mod error;
pub mod export;
pub mod gif;
pub mod mp4;
pub mod onion_skin;
pub mod project;
pub mod project_3d;
pub(crate) mod project_v2;
pub mod timelapse;
pub mod timeline;

pub use aseprite::{ImportedAseprite, load_aseprite_file};
pub use error::AnimError;

pub use export::{
    LayerSpriteSheetOutput, RenderedFrame, SpriteFrameRect, SpriteSheetConfig, SpriteSheetLayout,
    SpriteSheetManifest, SpriteSheetOutput, build_per_layer_sprite_sheets, build_sprite_sheet,
    encode_rgba8_png, export_3d_png_sequence, export_3d_turntable_gif, export_layers_zip,
    export_png_sequence, render_per_frame_animation_frames,
};
pub use mp4::{encode_mp4_h264, export_mp4_file, export_mp4_from_frames};
pub use onion_skin::{
    OnionSkinConfig, OnionSlice, OnionStepMode, compute_onion_slices, render_clean_frame_rgba,
    render_frame_with_onion_skin,
};
pub use project::{
    SlopProject, decode_slop_project, encode_slop_project, encode_slop_project_v1,
    load_slop_project, save_slop_project, slop_font_asset_id,
};
pub use project_3d::{
    Slop3dProject, decode_slop3d_project, encode_slop3d_project, load_slop3d_project,
    save_slop3d_project,
};
pub use timelapse::{TimelapseConfig, TimelapseRecorder};
pub use timeline::{
    AnimCel, AnimTrack, AudioCueMarker, FrameTag, PlaybackLoopMode, PlaybackState, Timeline,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{export_sprite_sheet_files, render_animation_frames};
    use layer_psd::{Document, LayerKind};
    use paint_pigment::LinearRgba;

    #[test]
    fn timeline_holds_and_playback_modes_behave_accurately() {
        let mut tl = Timeline::new(5, 10.0).unwrap();
        let track_id = tl.tracks[0].id;
        tl.add_cel(track_id, 0, 2, Some(layer_psd::LayerId(1)))
            .unwrap();
        tl.add_cel(track_id, 2, 3, Some(layer_psd::LayerId(2)))
            .unwrap();

        // Multi-frame holds span [start, start + duration).
        assert_eq!(tl.active_layer_ids_at(0), vec![layer_psd::LayerId(1)]);
        assert_eq!(tl.active_layer_ids_at(1), vec![layer_psd::LayerId(1)]);
        assert_eq!(tl.active_layer_ids_at(2), vec![layer_psd::LayerId(2)]);
        assert_eq!(tl.active_layer_ids_at(4), vec![layer_psd::LayerId(2)]);

        // Overlapping cel rejected with typed error.
        let err = tl
            .add_cel(track_id, 1, 2, Some(layer_psd::LayerId(3)))
            .unwrap_err();
        assert!(matches!(err, AnimError::OverlappingCel { .. }));

        // Loop mode wraps cleanly over sub-range [1, 3].
        tl.playback.play_range = Some((1, 3));
        tl.playback.current_frame = 1;
        tl.playback.loop_mode = PlaybackLoopMode::Loop;
        tl.playback.play();
        assert_eq!(tl.tick(0.1), Some(2));
        assert_eq!(tl.tick(0.1), Some(3));
        assert_eq!(tl.tick(0.1), Some(1));

        // PingPong reverses at range endpoints.
        tl.playback.loop_mode = PlaybackLoopMode::PingPong;
        tl.playback.current_frame = 2;
        assert_eq!(tl.tick(0.1), Some(3));
        assert_eq!(tl.tick(0.1), Some(2));
        assert_eq!(tl.tick(0.1), Some(1));
        assert_eq!(tl.tick(0.1), Some(2));

        // Once stops at end frame.
        tl.playback.loop_mode = PlaybackLoopMode::Once;
        assert_eq!(tl.tick(0.1), Some(3));
        tl.tick(0.1);
        assert!(!tl.playback.playing);
        assert_eq!(tl.playback.current_frame, 3);

        // Delete frame 1 (shrinks hold on frame 0 from duration 2 -> 1, shifts layer 2 to frame 1).
        tl.delete_frame(1).unwrap();
        assert_eq!(tl.total_frames, 4);
        assert_eq!(tl.active_layer_ids_at(0), vec![layer_psd::LayerId(1)]);
        assert_eq!(tl.active_layer_ids_at(1), vec![layer_psd::LayerId(2)]);
    }

    #[test]
    fn onion_skin_renders_tinted_past_and_future_frames_with_step_modes() {
        let mut doc = Document::new(32, 32).unwrap();
        let l1 = doc.active_layer;
        let l2 = doc.add_raster_layer("Frame 2");
        let l3 = doc.add_raster_layer("Frame 3");

        if let Some(LayerKind::Raster(g)) = doc.find_layer_mut(l1).map(|l| &mut l.kind) {
            g.set_pixel(4, 16, [1.0, 1.0, 1.0, 1.0]);
        }
        if let Some(LayerKind::Raster(g)) = doc.find_layer_mut(l2).map(|l| &mut l.kind) {
            g.set_pixel(16, 16, [0.9, 0.9, 0.2, 1.0]);
        }
        if let Some(LayerKind::Raster(g)) = doc.find_layer_mut(l3).map(|l| &mut l.kind) {
            g.set_pixel(28, 16, [1.0, 1.0, 1.0, 1.0]);
        }

        let mut tl = Timeline::new(4, 12.0).unwrap();
        let tid = tl.tracks[0].id;
        tl.add_cel(tid, 0, 2, Some(l1)).unwrap(); // holds frames 0..=1
        tl.add_cel(tid, 2, 1, Some(l2)).unwrap(); // frame 2
        tl.add_cel(tid, 3, 1, Some(l3)).unwrap(); // frame 3

        tl.onion_skin.enabled = true;
        tl.onion_skin.prev_frames = 2;
        tl.onion_skin.next_frames = 1;
        tl.onion_skin.prev_tint = LinearRgba {
            r: 0.0,
            g: 0.5,
            b: 1.0,
            a: 1.0,
        };
        tl.onion_skin.next_tint = LinearRgba {
            r: 1.0,
            g: 0.1,
            b: 0.5,
            a: 1.0,
        };
        tl.onion_skin.tint_strength = 1.0;

        // With AllFrames at frame 2: prev shows frames 0 & 1, next shows frame 3.
        let all_slices = compute_onion_slices(&tl, 2);
        assert_eq!(all_slices.len(), 3);
        assert!(all_slices[0].opacity < all_slices[1].opacity);

        // With KeyframesOnly at frame 2: prev keyframe starts only at frame 0 (skips hold frame 1).
        tl.onion_skin.step_mode = OnionStepMode::KeyframesOnly;
        let kf_slices = compute_onion_slices(&tl, 2);
        assert_eq!(kf_slices.len(), 2);
        assert_eq!(kf_slices[0].frame, 0);
        assert_eq!(kf_slices[1].frame, 3);

        let rgba = render_frame_with_onion_skin(&tl, &doc, 2);
        let px_past = rgba[16 * 32 + 4];
        let px_curr = rgba[16 * 32 + 16];
        let px_next = rgba[16 * 32 + 28];
        assert!(
            px_past[2] > px_past[0] && px_past[3] > 0.1,
            "past cyan tint: {px_past:?}"
        );
        assert!(
            px_curr[0] > 0.8 && px_curr[3] > 0.99,
            "active frame crisp: {px_curr:?}"
        );
        assert!(
            px_next[0] > px_next[1] && px_next[3] > 0.1,
            "future magenta tint: {px_next:?}"
        );
    }

    #[test]
    fn sprite_sheet_packing_pot_trim_and_png_sequence_export() {
        let mut doc = Document::new(16, 16).unwrap();
        let l1 = doc.active_layer;
        let l2 = doc.add_raster_layer("F2");
        if let Some(LayerKind::Raster(g)) = doc.find_layer_mut(l1).map(|l| &mut l.kind) {
            g.set_pixel(2, 2, [0.9, 0.1, 0.1, 1.0]);
            g.set_pixel(5, 5, [0.9, 0.1, 0.1, 1.0]);
        }
        if let Some(LayerKind::Raster(g)) = doc.find_layer_mut(l2).map(|l| &mut l.kind) {
            g.set_pixel(10, 10, [0.1, 0.8, 0.2, 1.0]);
        }

        let mut tl = Timeline::new(2, 24.0).unwrap();
        let tid = tl.tracks[0].id;
        tl.add_cel(tid, 0, 1, Some(l1)).unwrap();
        tl.add_cel(tid, 1, 1, Some(l2)).unwrap();
        tl.add_tag(FrameTag {
            name: "Blink".into(),
            start_frame: 0,
            end_frame: 1,
            color: [255, 200, 40, 255],
        })
        .unwrap();

        let frames = render_animation_frames(&tl, &doc, None).unwrap();
        assert_eq!(frames.len(), 2);

        // Packed shelf + trim + POT padding.
        let sheet_cfg = SpriteSheetConfig {
            layout: SpriteSheetLayout::PackedShelf,
            padding_px: 2,
            power_of_two: true,
            frame_range: None,
            trim_transparent: true,
        };
        let sheet = build_sprite_sheet(&tl, &frames, &sheet_cfg).unwrap();
        assert!(sheet.width.is_power_of_two() && sheet.height.is_power_of_two());
        assert_eq!(sheet.manifest.frames[0].width, 4);
        assert_eq!(sheet.manifest.frames[0].height, 4);
        assert_eq!(sheet.manifest.frames[0].trimmed_offset_x, 2);
        assert_eq!(sheet.manifest.frames[1].width, 1);
        assert_eq!(sheet.manifest.frames[1].trimmed_offset_x, 10);

        let json = sheet.manifest.to_json();
        assert!(json.contains("\"name\": \"Blink\""));
        assert!(json.contains("\"duration_ms\": 42"));

        // Verify valid PNG encoding + sequence/sheet disk export into temp dir.
        let tmp = std::env::temp_dir().join("anim_timeline_phase5_test");
        let _ = std::fs::remove_dir_all(&tmp);
        let seq = export_png_sequence(&frames, &tmp, "shot").unwrap();
        assert_eq!(seq.len(), 2);
        assert!(
            std::fs::read(&seq[0])
                .unwrap()
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );

        let (png_p, json_p, _) =
            export_sprite_sheet_files(&tl, &doc, &sheet_cfg, &tmp, "atlas").unwrap();
        assert!(
            std::fs::read(&png_p)
                .unwrap()
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );
        assert!(
            std::fs::read_to_string(&json_p)
                .unwrap()
                .contains("\"frames\"")
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn slop_project_round_trips_per_frame_layers_and_export_zip_honors_group_toggles() {
        use layer_psd::Layer;
        use std::collections::{BTreeMap, HashSet};

        let mut doc0 = Document::new(16, 16).unwrap();
        let l0 = doc0.active_layer;
        if let Some(l) = doc0.find_layer_mut(l0) {
            l.name = "Sketch".to_string();
        }
        let child_a = Layer::new_raster(doc0.alloc_id(), "Flat Color");
        let child_b = Layer::new_raster(doc0.alloc_id(), "Shadows");
        let grp_id = doc0.alloc_id();
        doc0.layers.push(Layer::new_group(
            grp_id,
            "Character",
            vec![child_a, child_b],
        ));

        let mut doc1 = Document::new(16, 16).unwrap();
        if let Some(l) = doc1.find_layer_mut(doc1.active_layer) {
            l.name = "Frame2_Pose".to_string();
            if let LayerKind::Raster(ref mut g) = l.kind {
                g.set_pixel(4, 4, [0.9, 0.2, 0.3, 1.0]);
            }
        }

        let tl = Timeline::new(2, 12.0).unwrap();
        let mut frame_docs = BTreeMap::new();
        frame_docs.insert(0, doc0);
        frame_docs.insert(1, doc1);

        let mut excluded = HashSet::new();
        excluded.insert(grp_id);

        let proj = SlopProject {
            width: 16,
            height: 16,
            timeline: tl,
            frame_docs,
            export_excluded: excluded.clone(),
            fonts: BTreeMap::new(),
        };

        let encoded = encode_slop_project(&proj).unwrap();
        let decoded = decode_slop_project(&encoded).unwrap();
        assert_eq!(decoded.frame_docs.len(), 2);
        assert_eq!(decoded.frame_docs[&0].layers[0].name, "Sketch");
        assert_eq!(decoded.frame_docs[&1].layers[0].name, "Frame2_Pose");
        assert!(decoded.export_excluded.contains(&grp_id));

        // Verify ZIP export skips `Character` group and its children when `grp_id` is excluded.
        let tmp = std::env::temp_dir().join("sloppaint_zip_export_test.zip");
        let _ = std::fs::remove_file(&tmp);
        let exported = export_layers_zip(&decoded.frame_docs[&0], &excluded, true, &tmp).unwrap();
        assert_eq!(exported, vec!["Sketch.png".to_string()]);

        let zip_bytes = std::fs::read(&tmp).unwrap();
        assert!(zip_bytes.starts_with(b"PK\x03\x04"));
        let _ = std::fs::remove_file(&tmp);

        // Now turn group ON -> exports all 3 named PNGs (`Sketch.png`, `Flat Color.png`, `Shadows.png`).
        let tmp2 = std::env::temp_dir().join("sloppaint_zip_export_all.zip");
        let all = export_layers_zip(&decoded.frame_docs[&0], &HashSet::new(), true, &tmp2).unwrap();
        assert_eq!(
            all,
            vec![
                "Sketch.png".to_string(),
                "Flat Color.png".to_string(),
                "Shadows.png".to_string()
            ]
        );
        let _ = std::fs::remove_file(&tmp2);
    }

    #[test]
    fn per_layer_sprite_sheets_share_identical_dimensions_even_when_trimmed() {
        let mut tl = Timeline::new(2, 12.0).unwrap();
        let tid = tl.tracks[0].id;
        tl.add_cel(tid, 0, 1, None).unwrap();
        tl.add_cel(tid, 1, 1, None).unwrap();

        let mut frame0 = Document::new(32, 32).unwrap();
        let bg0 = frame0.active_layer;
        frame0.find_layer_mut(bg0).unwrap().name = "Body".to_string();
        if let LayerKind::Raster(g) = &mut frame0.find_layer_mut(bg0).unwrap().kind {
            g.set_pixel(2, 2, [1.0, 0.0, 0.0, 1.0]);
        }
        let fx0 = frame0.add_raster_layer("Glow");
        if let LayerKind::Raster(g) = &mut frame0.find_layer_mut(fx0).unwrap().kind {
            g.set_pixel(20, 22, [0.0, 1.0, 0.0, 1.0]);
        }

        let mut frame1 = Document::new(32, 32).unwrap();
        let bg1 = frame1.active_layer;
        frame1.find_layer_mut(bg1).unwrap().name = "Body".to_string();
        if let LayerKind::Raster(g) = &mut frame1.find_layer_mut(bg1).unwrap().kind {
            g.set_pixel(3, 3, [1.0, 0.0, 0.0, 1.0]);
        }

        let mut docs = std::collections::BTreeMap::new();
        docs.insert(0, frame0.clone());
        docs.insert(1, frame1);

        let cfg = SpriteSheetConfig {
            layout: SpriteSheetLayout::PackedShelf,
            padding_px: 2,
            power_of_two: false,
            frame_range: None,
            trim_transparent: true,
        };
        let sheets = build_per_layer_sprite_sheets(&tl, &docs, &frame0, &cfg).unwrap();
        assert_eq!(sheets.len(), 2);
        assert_eq!(sheets[0].sheet.width, sheets[1].sheet.width);
        assert_eq!(sheets[0].sheet.height, sheets[1].sheet.height);
        assert_eq!(
            sheets[0].sheet.manifest.frames,
            sheets[1].sheet.manifest.frames
        );
    }

    #[test]
    fn sprite_sheet_custom_grid_columns_and_rows_work() {
        let doc = Document::new(10, 8).unwrap();
        let tl = Timeline::new(5, 24.0).unwrap();
        let frames = render_animation_frames(&tl, &doc, None).unwrap();

        // Explicit W=4, H=3 holds all 5 frames inside 4x3 cells of (10x8) with pad=0.
        let cfg_wh = SpriteSheetConfig {
            layout: SpriteSheetLayout::Grid {
                columns: Some(4),
                rows: Some(3),
            },
            padding_px: 0,
            power_of_two: false,
            frame_range: None,
            trim_transparent: false,
        };
        let sheet_wh = build_sprite_sheet(&tl, &frames, &cfg_wh).unwrap();
        assert_eq!(sheet_wh.width, 40);
        assert_eq!(sheet_wh.height, 24);

        // Explicit H=2 with Auto W chooses ceil(5/2) = 3 columns x 2 rows.
        let cfg_h = SpriteSheetConfig {
            layout: SpriteSheetLayout::Grid {
                columns: None,
                rows: Some(2),
            },
            padding_px: 0,
            power_of_two: false,
            frame_range: None,
            trim_transparent: false,
        };
        let sheet_h = build_sprite_sheet(&tl, &frames, &cfg_h).unwrap();
        assert_eq!(sheet_h.width, 30);
        assert_eq!(sheet_h.height, 16);
    }
}
