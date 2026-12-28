//! Mobile platform layer: touch/stylus gesture recognition, Android JNI bridge, and iOS FFI.

mod android_jni;
mod gestures;
mod ios_ffi;

#[cfg(target_os = "android")]
pub use android_jni::{
    Java_com_sloppaint_app_SlopPaintActivity_nativeOnFileDialogResult,
    Java_com_sloppaint_app_SlopPaintActivity_nativeOnStylusTilt, android_main,
    run_android_native_dialog,
};
pub use android_jni::{
    android_id_to_dialog_kind, dialog_kind_to_android_id, get_system_clipboard_text,
    internal_config_dir, preferred_app_data_dir, set_android_storage_dirs,
    set_system_clipboard_text, sync_android_anim_file, sync_android_saved_file,
};
#[cfg(any(test, target_os = "android"))]
pub use gestures::stylus_from_android_motion;
#[cfg(test)]
pub use gestures::stylus_from_ios_touch;
pub use gestures::{
    GestureOutput, StylusReading, TouchGestureRecognizer, normalize_touch_force, pinch_zoom_factor,
    stylus_from_winit_force, two_finger_transform_delta,
};
pub use ios_ffi::run_ios;
#[cfg(target_os = "ios")]
pub use ios_ffi::sloppaint_ios_main;

#[cfg(test)]
mod tests {
    use super::android_jni::parse_android_device_id_str;
    use super::*;
    use crate::AppError;
    use crate::native_dialog::DialogKind;
    use winit::dpi::PhysicalPosition;
    use winit::event::{DeviceId, Force, Touch, TouchPhase};

    fn mk_touch(id: u64, phase: TouchPhase, x: f64, y: f64, force: Option<Force>) -> Touch {
        Touch {
            device_id: DeviceId::dummy(),
            phase,
            location: PhysicalPosition::new(x, y),
            force,
            id,
        }
    }

    #[test]
    fn host_stubs_return_typed_error_on_linux() {
        assert!(matches!(run_ios(), Err(AppError::MobileUnsupported)));
    }

    #[test]
    fn calibrated_and_normalized_force_clamp_cleanly() {
        assert_eq!(normalize_touch_force(Force::Normalized(0.0)), 0.05);
        assert_eq!(normalize_touch_force(Force::Normalized(0.75)), 0.75);
        assert_eq!(normalize_touch_force(Force::Normalized(2.0)), 1.0);
        assert!(
            (normalize_touch_force(Force::Calibrated {
                force: 1.5,
                max_possible_force: 3.0,
                altitude_angle: None,
            }) - 0.5)
                .abs()
                < 1e-6
        );
    }

    #[test]
    fn android_and_ios_stylus_tilt_normalize_accurately() {
        let a = stylus_from_android_motion(0.6, std::f32::consts::FRAC_PI_2, 0.5);
        assert!((a.pressure - 0.6).abs() < 1e-5);
        assert!(a.tilt_x > 0.45 && a.tilt_y.abs() < 1e-4);

        let i = stylus_from_ios_touch(2.0, 4.0, 0.0, 0.0);
        assert!((i.pressure - 0.5).abs() < 1e-5);
        assert!((i.tilt_x - 1.0).abs() < 1e-4);
    }

    #[test]
    fn pinch_zoom_and_two_finger_rotation_compute_expected_deltas() {
        let (factor, mid) = pinch_zoom_factor([0.0, 0.0], [100.0, 0.0], [0.0, 0.0], [110.0, 0.0]);
        assert!((factor - 1.1).abs() < 1e-5);
        assert_eq!(mid, [55.0, 0.0]);

        let (_pan, _piv, _z, rot) =
            two_finger_transform_delta([0.0, 0.0], [100.0, 0.0], [0.0, 0.0], [98.0, 20.0]);
        assert!(rot > 0.15 && rot < 0.25, "rot={rot}");
    }

    #[test]
    fn palm_rejection_blocks_finger_drawing_and_ignores_palm_during_stylus_stroke() {
        let mut rec = TouchGestureRecognizer::default();
        rec.palm_rejection = true;

        // Finger touch (no force or Normalized(1.0)) is rejected for drawing.
        assert_eq!(
            rec.on_touch(
                &mk_touch(
                    1,
                    TouchPhase::Started,
                    50.0,
                    50.0,
                    Some(Force::Normalized(1.0))
                ),
                10
            ),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(
                &mk_touch(
                    1,
                    TouchPhase::Moved,
                    80.0,
                    80.0,
                    Some(Force::Normalized(1.0))
                ),
                25
            ),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(
                &mk_touch(
                    1,
                    TouchPhase::Ended,
                    80.0,
                    80.0,
                    Some(Force::Normalized(1.0))
                ),
                40
            ),
            GestureOutput::None
        );

        // Stylus touch begins stroke; concurrent palm rest does not interrupt it.
        let pen_force = Some(Force::Calibrated {
            force: 0.4,
            max_possible_force: 1.0,
            altitude_angle: Some(0.9),
        });
        assert!(matches!(
            rec.on_touch(
                &mk_touch(2, TouchPhase::Started, 100.0, 100.0, pen_force),
                100
            ),
            GestureOutput::BeginStroke { .. }
        ));
        assert_eq!(
            rec.on_touch(&mk_touch(3, TouchPhase::Started, 300.0, 400.0, None), 115),
            GestureOutput::None
        );
        assert!(matches!(
            rec.on_touch(
                &mk_touch(2, TouchPhase::Moved, 120.0, 120.0, pen_force),
                130
            ),
            GestureOutput::MoveStroke { .. }
        ));
        assert_eq!(
            rec.on_touch(
                &mk_touch(2, TouchPhase::Ended, 120.0, 120.0, pen_force),
                150
            ),
            GestureOutput::EndStroke
        );
    }

    #[test]
    fn multi_touch_recognizer_triggers_two_finger_undo_and_three_finger_redo() {
        let mut rec = TouchGestureRecognizer::default();
        assert!(matches!(
            rec.on_touch(&mk_touch(1, TouchPhase::Started, 100.0, 100.0, None), 10),
            GestureOutput::BeginStroke { .. }
        ));
        assert!(matches!(
            rec.on_touch(&mk_touch(2, TouchPhase::Started, 140.0, 100.0, None), 30),
            GestureOutput::CancelStrokeForGesture
        ));
        let _ = rec.on_touch(&mk_touch(1, TouchPhase::Ended, 100.0, 100.0, None), 90);
        assert_eq!(
            rec.on_touch(&mk_touch(2, TouchPhase::Ended, 140.0, 100.0, None), 110),
            GestureOutput::TwoFingerTapUndo
        );

        // Three-finger tap redo
        let _ = rec.on_touch(&mk_touch(1, TouchPhase::Started, 100.0, 100.0, None), 200);
        let _ = rec.on_touch(&mk_touch(2, TouchPhase::Started, 140.0, 100.0, None), 210);
        let _ = rec.on_touch(&mk_touch(3, TouchPhase::Started, 180.0, 100.0, None), 220);
        let _ = rec.on_touch(&mk_touch(1, TouchPhase::Ended, 100.0, 100.0, None), 270);
        let _ = rec.on_touch(&mk_touch(2, TouchPhase::Ended, 140.0, 100.0, None), 280);
        assert_eq!(
            rec.on_touch(&mk_touch(3, TouchPhase::Ended, 180.0, 100.0, None), 290),
            GestureOutput::ThreeFingerTapRedo
        );
    }

    #[test]
    fn three_finger_tap_cancels_stray_dab_and_emits_redo_cleanly() {
        // Finger #1 starts a tentative stroke (stray dab would follow).
        let mut rec = TouchGestureRecognizer::default();
        assert!(matches!(
            rec.on_touch(&mk_touch(1, TouchPhase::Started, 100.0, 100.0, None), 10),
            GestureOutput::BeginStroke { .. }
        ));
        // Finger #2 lands inside the tap window -> the dab is cancelled, never
        // reaching the UndoStack (CancelStrokeForGesture, no EndStroke commit).
        assert_eq!(
            rec.on_touch(&mk_touch(2, TouchPhase::Started, 140.0, 100.0, None), 40),
            GestureOutput::CancelStrokeForGesture
        );
        // Finger #3 joins cleanly.
        assert_eq!(
            rec.on_touch(&mk_touch(3, TouchPhase::Started, 180.0, 100.0, None), 60),
            GestureOutput::None
        );

        // All three lift within 200 ms of touchdown with negligible movement.
        let _ = rec.on_touch(&mk_touch(1, TouchPhase::Ended, 100.0, 100.0, None), 150);
        let _ = rec.on_touch(&mk_touch(2, TouchPhase::Ended, 140.0, 100.0, None), 170);
        assert_eq!(
            rec.on_touch(&mk_touch(3, TouchPhase::Ended, 180.0, 100.0, None), 190),
            GestureOutput::ThreeFingerTapRedo
        );
    }

    #[test]
    fn three_finger_tap_preserves_palm_rejection_enabled() {
        let mut rec = TouchGestureRecognizer::default();
        rec.palm_rejection = true;
        // With palm rejection on, no finger may begin a stroke...
        assert_eq!(
            rec.on_touch(&mk_touch(1, TouchPhase::Started, 100.0, 100.0, None), 10),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(&mk_touch(2, TouchPhase::Started, 140.0, 100.0, None), 30),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(&mk_touch(3, TouchPhase::Started, 180.0, 100.0, None), 50),
            GestureOutput::None
        );
        // ...but the 3-finger tap is still recognized and leaves the palm
        // rejection state strictly untouched.
        let _ = rec.on_touch(&mk_touch(1, TouchPhase::Ended, 100.0, 100.0, None), 120);
        let _ = rec.on_touch(&mk_touch(2, TouchPhase::Ended, 140.0, 100.0, None), 140);
        assert_eq!(
            rec.on_touch(&mk_touch(3, TouchPhase::Ended, 180.0, 100.0, None), 160),
            GestureOutput::ThreeFingerTapRedo
        );
        assert!(
            rec.palm_rejection,
            "3-finger tap must not clear palm rejection"
        );
    }

    #[test]
    fn palm_contact_during_stylus_lock_is_rejected_and_never_triggers_false_tap() {
        let mut rec = TouchGestureRecognizer::default();
        rec.palm_rejection = true;
        let pen = Some(Force::Calibrated {
            force: 0.4,
            max_possible_force: 1.0,
            altitude_angle: Some(0.9),
        });
        // Stylus starts painting (stylus lock active).
        assert!(matches!(
            rec.on_touch(&mk_touch(1, TouchPhase::Started, 100.0, 100.0, pen), 100),
            GestureOutput::BeginStroke { .. }
        ));
        // Palm + two extra fingers land during the lock: all rejected before
        // tracking, so they can neither draw nor form a false multi-finger gesture.
        for (id, t) in [(2u64, 110u64), (3, 120), (4, 130)] {
            assert_eq!(
                rec.on_touch(
                    &mk_touch(id, TouchPhase::Started, 300.0 + id as f64, 400.0, None),
                    t
                ),
                GestureOutput::None
            );
        }
        // Stylus stroke continues uninterrupted...
        assert!(matches!(
            rec.on_touch(&mk_touch(1, TouchPhase::Moved, 120.0, 120.0, pen), 140),
            GestureOutput::MoveStroke { .. }
        ));
        // ...and ends cleanly.
        assert_eq!(
            rec.on_touch(&mk_touch(1, TouchPhase::Ended, 120.0, 120.0, pen), 150),
            GestureOutput::EndStroke
        );
        // The ignored contacts lifting late must not emit a false 3-finger tap.
        for (id, t) in [(2u64, 160u64), (3, 170), (4, 180)] {
            assert_eq!(
                rec.on_touch(
                    &mk_touch(id, TouchPhase::Ended, 300.0 + id as f64, 400.0, None),
                    t
                ),
                GestureOutput::None
            );
        }
        assert!(rec.palm_rejection);
    }

    #[test]
    fn multi_touch_cancel_window_is_250ms_and_20px() {
        // Inside the window in time: cancel the tentative stroke.
        let mut rec = TouchGestureRecognizer::default();
        assert!(matches!(
            rec.on_touch(&mk_touch(1, TouchPhase::Started, 100.0, 100.0, None), 0),
            GestureOutput::BeginStroke { .. }
        ));
        assert_eq!(
            rec.on_touch(&mk_touch(2, TouchPhase::Started, 130.0, 100.0, None), 249),
            GestureOutput::CancelStrokeForGesture
        );

        // Outside the window in time (250 ms): commit the stroke instead.
        let mut rec2 = TouchGestureRecognizer::default();
        let _ = rec2.on_touch(&mk_touch(1, TouchPhase::Started, 100.0, 100.0, None), 0);
        assert_eq!(
            rec2.on_touch(&mk_touch(2, TouchPhase::Started, 130.0, 100.0, None), 250),
            GestureOutput::EndStroke
        );

        // Outside the window in drift (40 px > 20 px): commit instead.
        let mut rec3 = TouchGestureRecognizer::default();
        let _ = rec3.on_touch(&mk_touch(1, TouchPhase::Started, 100.0, 100.0, None), 0);
        let _ = rec3.on_touch(&mk_touch(1, TouchPhase::Moved, 140.0, 100.0, None), 50);
        assert_eq!(
            rec3.on_touch(&mk_touch(2, TouchPhase::Started, 130.0, 100.0, None), 100),
            GestureOutput::EndStroke
        );
    }

    #[test]
    fn three_finger_tap_rejects_slow_or_dirty_lifts() {
        // Movement beyond 24 px on any finger -> no tap.
        let mut rec = TouchGestureRecognizer::default();
        for (id, x, t) in [(1u64, 100.0f64, 0u64), (2, 140.0, 20), (3, 180.0, 40)] {
            let _ = rec.on_touch(&mk_touch(id, TouchPhase::Started, x, 100.0, None), t);
        }
        let _ = rec.on_touch(&mk_touch(2, TouchPhase::Moved, 175.0, 100.0, None), 60); // 35 px drift
        let _ = rec.on_touch(&mk_touch(1, TouchPhase::Ended, 100.0, 100.0, None), 80);
        let _ = rec.on_touch(&mk_touch(2, TouchPhase::Ended, 175.0, 100.0, None), 90);
        assert_eq!(
            rec.on_touch(&mk_touch(3, TouchPhase::Ended, 180.0, 100.0, None), 100),
            GestureOutput::None
        );

        // Cluster completing beyond 300 ms -> no tap.
        let mut rec2 = TouchGestureRecognizer::default();
        for (id, t) in [(1u64, 0u64), (2, 20), (3, 40)] {
            let _ = rec2.on_touch(
                &mk_touch(
                    id,
                    TouchPhase::Started,
                    100.0 + id as f64 * 40.0,
                    100.0,
                    None,
                ),
                t,
            );
        }
        let _ = rec2.on_touch(&mk_touch(1, TouchPhase::Ended, 100.0, 100.0, None), 200);
        let _ = rec2.on_touch(&mk_touch(2, TouchPhase::Ended, 140.0, 100.0, None), 300);
        assert_eq!(
            rec2.on_touch(&mk_touch(3, TouchPhase::Ended, 180.0, 100.0, None), 310),
            GestureOutput::None
        );
    }

    #[test]
    fn android_dialog_kind_round_trips_all_variants() {
        let all = [
            DialogKind::OpenBrush,
            DialogKind::PickBrushDir,
            DialogKind::OpenPsd,
            DialogKind::SavePsd,
            DialogKind::OpenSlop,
            DialogKind::SaveSlop,
            DialogKind::ExportLayersZip,
            DialogKind::OpenModel3d,
            DialogKind::PickAnimDir,
            DialogKind::ImportCanvasImage,
            DialogKind::OpenReferenceImage,
            DialogKind::SavePng,
            DialogKind::OpenAseprite,
            DialogKind::Open3dSlop,
            DialogKind::Save3dSlop,
            DialogKind::New3dSlopModel,
            DialogKind::SaveGif,
            DialogKind::Save3dRenderPng,
            DialogKind::OpenBrushTipImage,
            DialogKind::OpenBrushGrainImage,
            DialogKind::OpenCanvasBgTexture,
            DialogKind::OpenFontFile,
            DialogKind::SaveBrush,
            DialogKind::SaveBrushPack,
            DialogKind::OpenRefPanel,
            DialogKind::SaveRefPanel,
            DialogKind::SaveTimelapseMp4,
            DialogKind::SaveTimelapseGif,
        ];
        for kind in all {
            let id = dialog_kind_to_android_id(kind);
            assert_eq!(android_id_to_dialog_kind(id), Some(kind));
        }
        assert_eq!(android_id_to_dialog_kind(-1), None);
        assert_eq!(android_id_to_dialog_kind(99), None);

        let java_src =
            include_str!("../../../../android/src/com/sloppaint/app/SlopPaintActivity.java");
        assert!(java_src.contains("KIND_OPEN_FONT_FILE = 21;"));
        assert!(java_src.contains("KIND_SAVE_BRUSH = 22;"));
        assert!(java_src.contains("KIND_SAVE_BRUSH_PACK = 23;"));
        assert!(java_src.contains("KIND_OPEN_REF_PANEL = 24;"));
        assert!(java_src.contains("KIND_SAVE_REF_PANEL = 25;"));
        assert!(java_src.contains("KIND_SAVE_TIMELAPSE_MP4 = 26;"));
        assert!(java_src.contains("KIND_SAVE_TIMELAPSE_GIF = 27;"));
        assert!(java_src.contains("MAX_DIALOG_KIND = KIND_SAVE_TIMELAPSE_GIF;"));
        assert!(java_src.contains("requestCode > REQUEST_BASE + MAX_DIALOG_KIND"));
        assert!(
            java_src.contains("case KIND_OPEN_FONT_FILE:\n                return name + \".ttf\";")
        );
        assert!(
            java_src.contains("case KIND_OPEN_FONT_FILE:\n                return \"font.ttf\";")
        );
    }

    #[test]
    fn palm_before_stylus_touchdown_still_begins_stylus_stroke() {
        let mut rec = TouchGestureRecognizer::default();
        rec.palm_rejection = true;
        // Palm/finger lands first and must be ignored without drawing.
        assert_eq!(
            rec.on_touch(&mk_touch(1, TouchPhase::Started, 220.0, 220.0, None), 10),
            GestureOutput::None
        );
        let pen_force = Some(winit::event::Force::Normalized(0.5));
        // Stylus lands while palm is still resting: must start stylus stroke, not pinch/pan.
        assert!(matches!(
            rec.on_touch(
                &mk_touch(2, TouchPhase::Started, 100.0, 100.0, pen_force),
                25
            ),
            GestureOutput::BeginStroke { .. }
        ));
        assert!(matches!(
            rec.on_touch(&mk_touch(2, TouchPhase::Moved, 120.0, 110.0, pen_force), 40),
            GestureOutput::MoveStroke { .. }
        ));
        assert_eq!(
            rec.on_touch(&mk_touch(1, TouchPhase::Ended, 225.0, 225.0, None), 55),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(&mk_touch(2, TouchPhase::Ended, 120.0, 110.0, pen_force), 70),
            GestureOutput::EndStroke
        );
    }

    #[test]
    fn ios_stylus_force_and_altitude_normalize() {
        let s = stylus_from_ios_touch(1.0, 2.0, std::f32::consts::FRAC_PI_4, 0.25);
        assert!((s.pressure - 0.5).abs() < 1e-4);
        assert!(s.tilt_x.abs() <= 1.0 && s.tilt_y.abs() <= 1.0);
        assert!((s.altitude_rad - 0.25).abs() < 1e-4);
    }

    #[test]
    fn calibrated_finger_without_altitude_and_cancelled_touch_respect_palm_rejection() {
        let mut rec = TouchGestureRecognizer::default();
        rec.palm_rejection = true;
        // iOS 3D Touch finger has Calibrated force with altitude_angle: None -> rejected under palm rejection.
        let finger_3d = Some(Force::Calibrated {
            force: 0.4,
            max_possible_force: 1.0,
            altitude_angle: None,
        });
        assert_eq!(
            rec.on_touch(
                &mk_touch(1, TouchPhase::Started, 100.0, 100.0, finger_3d),
                10
            ),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(
                &mk_touch(2, TouchPhase::Started, 140.0, 100.0, finger_3d),
                25
            ),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(
                &mk_touch(3, TouchPhase::Started, 180.0, 100.0, finger_3d),
                40
            ),
            GestureOutput::None
        );
        let _ = rec.on_touch(&mk_touch(1, TouchPhase::Ended, 100.0, 100.0, finger_3d), 90);
        let _ = rec.on_touch(
            &mk_touch(2, TouchPhase::Ended, 140.0, 100.0, finger_3d),
            100,
        );
        assert_eq!(
            rec.on_touch(
                &mk_touch(3, TouchPhase::Ended, 180.0, 100.0, finger_3d),
                110
            ),
            GestureOutput::ThreeFingerTapRedo
        );
        assert!(rec.palm_rejection);

        // Cancelled primary touch must roll back the tentative stroke, never EndStroke.
        rec.palm_rejection = false;
        assert!(matches!(
            rec.on_touch(&mk_touch(10, TouchPhase::Started, 50.0, 50.0, None), 200),
            GestureOutput::BeginStroke { .. }
        ));
        assert_eq!(
            rec.on_touch(&mk_touch(10, TouchPhase::Cancelled, 52.0, 52.0, None), 210),
            GestureOutput::CancelStrokeForGesture
        );

        // Staggered 3-finger tap (finger 1 lifts slightly before finger 3 lands) still triggers Redo.
        rec.palm_rejection = true;
        let _ = rec.on_touch(&mk_touch(20, TouchPhase::Started, 100.0, 100.0, None), 300);
        let _ = rec.on_touch(&mk_touch(21, TouchPhase::Started, 140.0, 100.0, None), 315);
        let _ = rec.on_touch(&mk_touch(20, TouchPhase::Ended, 100.0, 100.0, None), 330);
        let _ = rec.on_touch(&mk_touch(22, TouchPhase::Started, 180.0, 100.0, None), 340);
        let _ = rec.on_touch(&mk_touch(21, TouchPhase::Ended, 140.0, 100.0, None), 370);
        assert_eq!(
            rec.on_touch(&mk_touch(22, TouchPhase::Ended, 180.0, 100.0, None), 390),
            GestureOutput::ThreeFingerTapRedo
        );
        assert!(rec.palm_rejection);
    }

    #[test]
    fn android_device_id_debug_parser_handles_nested_parentheses() {
        assert_eq!(
            parse_android_device_id_str("DeviceId(DeviceId(5))"),
            Some(5)
        );
        assert_eq!(
            parse_android_device_id_str("DeviceId(DeviceId(7))"),
            Some(7)
        );
        assert_eq!(
            parse_android_device_id_str("DeviceId(DeviceId(-1))"),
            Some(-1)
        );
        assert_eq!(parse_android_device_id_str("DeviceId(Dummy)"), None);
    }
}
