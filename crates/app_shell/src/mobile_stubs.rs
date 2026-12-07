//! Mobile (Android/iOS) entry points, Android storage lookup, hardware stylus
//! detection + palm rejection, and multi-touch gesture recognizer.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
#[cfg(any(target_os = "android", test))]
use winit::event::DeviceId;
use winit::event::{Force, Touch, TouchPhase};

use crate::AppError;

static ANDROID_STORAGE_DIRS: OnceLock<(Option<PathBuf>, Option<PathBuf>)> = OnceLock::new();

/// Stores Android `internal_data_path` and `external_data_path` at startup for file pickers & config.
pub fn set_android_storage_dirs(internal: Option<PathBuf>, external: Option<PathBuf>) {
    let _ = ANDROID_STORAGE_DIRS.set((internal, external));
}

/// Returns the preferred writable Android app data folder (`external` if mounted, else `internal`).
#[must_use]
pub fn preferred_app_data_dir() -> Option<PathBuf> {
    if let Some((internal, external)) = ANDROID_STORAGE_DIRS.get() {
        return external.clone().or_else(|| internal.clone());
    }
    None
}

/// Returns the Android app internal config folder for brushes & recent file history.
#[must_use]
pub fn internal_config_dir() -> Option<PathBuf> {
    if let Some((internal, external)) = ANDROID_STORAGE_DIRS.get() {
        return internal.clone().or_else(|| external.clone());
    }
    None
}

/// Unified normalized stylus telemetry extracted from Android `MotionEvent`, iOS `UITouch`,
/// or `winit::event::Force` / touch axes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StylusReading {
    /// Clamped contact pressure (`0.05..=1.0`).
    pub pressure: f32,
    /// Horizontal tilt angle normalized to `[-1.0, 1.0]`.
    pub tilt_x: f32,
    /// Vertical tilt angle normalized to `[-1.0, 1.0]`.
    pub tilt_y: f32,
    /// Azimuth orientation around surface normal in radians.
    pub azimuth_rad: f32,
    /// Pen elevation angle above glass in radians (`PI/2` = vertical, `0.0` = flat).
    pub altitude_rad: f32,
}

impl Default for StylusReading {
    fn default() -> Self {
        Self {
            pressure: 0.85,
            tilt_x: 0.0,
            tilt_y: 0.0,
            azimuth_rad: 0.0,
            altitude_rad: std::f32::consts::FRAC_PI_2,
        }
    }
}

/// Normalizes a `winit` touch/stylus force reading into `[0.05, 1.0]`.
#[must_use]
pub fn normalize_touch_force(force: Force) -> f32 {
    match force {
        Force::Normalized(v) => (v as f32).clamp(0.05, 1.0),
        Force::Calibrated {
            force,
            max_possible_force,
            ..
        } => {
            if max_possible_force > 0.0 {
                ((force / max_possible_force) as f32).clamp(0.05, 1.0)
            } else {
                0.5
            }
        }
    }
}

/// Extracts [`StylusReading`] from a `winit` touch event (`Force::Normalized` or
/// Apple Pencil / Android `Force::Calibrated { altitude_angle }`).
#[must_use]
pub fn stylus_from_winit_force(force: Option<Force>, azimuth_rad: f32) -> StylusReading {
    match force {
        Some(f @ Force::Calibrated { altitude_angle, .. }) => {
            let pressure = normalize_touch_force(f);
            let alt = altitude_angle
                .map(|a| (a as f32).clamp(0.0, std::f32::consts::FRAC_PI_2))
                .unwrap_or(std::f32::consts::FRAC_PI_2);
            let tilt_mag = alt.cos().clamp(0.0, 1.0);
            StylusReading {
                pressure,
                tilt_x: (tilt_mag * azimuth_rad.cos()).clamp(-1.0, 1.0),
                tilt_y: (tilt_mag * azimuth_rad.sin()).clamp(-1.0, 1.0),
                azimuth_rad,
                altitude_rad: alt,
            }
        }
        Some(f) => StylusReading {
            pressure: normalize_touch_force(f),
            ..StylusReading::default()
        },
        None => StylusReading::default(),
    }
}

/// Converts Android `AMotionEvent` axis readings (`PRESSURE`, `ORIENTATION` radians, `TILT` radians
/// away from vertical) into [`StylusReading`] for `paint_core::StylusPoint`.
#[must_use]
pub fn stylus_from_android_motion(
    pressure: f32,
    orientation_rad: f32,
    tilt_rad: f32,
) -> StylusReading {
    let clamped_tilt = tilt_rad.clamp(0.0, std::f32::consts::FRAC_PI_2);
    let mag = clamped_tilt.sin().clamp(0.0, 1.0);
    let tilt_x = (mag * orientation_rad.sin()).clamp(-1.0, 1.0);
    let tilt_y = (-mag * orientation_rad.cos()).clamp(-1.0, 1.0);
    StylusReading {
        pressure: pressure.clamp(0.05, 1.0),
        tilt_x,
        tilt_y,
        azimuth_rad: orientation_rad,
        altitude_rad: (std::f32::consts::FRAC_PI_2 - clamped_tilt)
            .clamp(0.0, std::f32::consts::FRAC_PI_2),
    }
}

/// Converts iOS Apple Pencil `UITouch` values (`force`, `maximumPossibleForce`,
/// `azimuthAngle`, `altitudeAngle`) into [`StylusReading`].
#[must_use]
pub fn stylus_from_ios_touch(
    force: f32,
    max_possible_force: f32,
    azimuth_rad: f32,
    altitude_rad: f32,
) -> StylusReading {
    let pressure = if max_possible_force > 0.0 {
        (force / max_possible_force).clamp(0.05, 1.0)
    } else {
        force.clamp(0.05, 1.0)
    };
    let alt = altitude_rad.clamp(0.0, std::f32::consts::FRAC_PI_2);
    let mag = alt.cos().clamp(0.0, 1.0);
    StylusReading {
        pressure,
        tilt_x: (mag * azimuth_rad.cos()).clamp(-1.0, 1.0),
        tilt_y: (mag * azimuth_rad.sin()).clamp(-1.0, 1.0),
        azimuth_rad,
        altitude_rad: alt,
    }
}

/// Computes pinch-zoom scale factor and midpoint between two touch points.
#[must_use]
pub fn pinch_zoom_factor(
    prev_a: [f32; 2],
    prev_b: [f32; 2],
    curr_a: [f32; 2],
    curr_b: [f32; 2],
) -> (f32, [f32; 2]) {
    let prev_dist =
        ((prev_a[0] - prev_b[0]).powi(2) + (prev_a[1] - prev_b[1]).powi(2)).sqrt();
    let curr_dist =
        ((curr_a[0] - curr_b[0]).powi(2) + (curr_a[1] - curr_b[1]).powi(2)).sqrt();
    let factor = if prev_dist > 4.0 && curr_dist > 4.0 {
        (curr_dist / prev_dist).clamp(0.85, 1.2)
    } else {
        1.0
    };
    let mid = [(curr_a[0] + curr_b[0]) * 0.5, (curr_a[1] + curr_b[1]) * 0.5];
    (factor, mid)
}

/// Computes shortest signed rotation delta (radians) and pan delta between two finger pairs.
#[must_use]
pub fn two_finger_transform_delta(
    prev_a: [f32; 2],
    prev_b: [f32; 2],
    curr_a: [f32; 2],
    curr_b: [f32; 2],
) -> ([f32; 2], [f32; 2], f32, f32) {
    let prev_mid = [(prev_a[0] + prev_b[0]) * 0.5, (prev_a[1] + prev_b[1]) * 0.5];
    let curr_mid = [(curr_a[0] + curr_b[0]) * 0.5, (curr_a[1] + curr_b[1]) * 0.5];
    let pan = [curr_mid[0] - prev_mid[0], curr_mid[1] - prev_mid[1]];
    let (scale, _) = pinch_zoom_factor(prev_a, prev_b, curr_a, curr_b);

    let pv = [prev_b[0] - prev_a[0], prev_b[1] - prev_a[1]];
    let cv = [curr_b[0] - curr_a[0], curr_b[1] - curr_a[1]];
    let prev_len2 = pv[0] * pv[0] + pv[1] * pv[1];
    let curr_len2 = cv[0] * cv[0] + cv[1] * cv[1];
    let mut rot_rad = 0.0f32;
    if prev_len2 > 36.0 && curr_len2 > 36.0 {
        let a0 = pv[1].atan2(pv[0]);
        let a1 = cv[1].atan2(cv[0]);
        let mut diff = a1 - a0;
        while diff > std::f32::consts::PI {
            diff -= std::f32::consts::TAU;
        }
        while diff < -std::f32::consts::PI {
            diff += std::f32::consts::TAU;
        }
        rot_rad = diff.clamp(-0.45, 0.45);
    }
    (pan, curr_mid, scale, rot_rad)
}

#[cfg(target_os = "android")]
fn parse_winit_android_device_id(device_id: &DeviceId) -> Option<i32> {
    let s = format!("{device_id:?}");
    let mut digits = String::new();
    let mut in_num = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() || (ch == '-' && !in_num) {
            digits.push(ch);
            in_num = true;
        } else if in_num {
            digits.clear();
            in_num = false;
        }
    }
    digits.parse::<i32>().ok()
}

#[cfg(target_os = "android")]
jni::bind_java_type! {
    JInputDevice => "android.view.InputDevice",
    methods {
        static fn get_device(id: jint) -> JInputDevice,
        fn supports_source(source: jint) -> jboolean,
    }
}

#[cfg(target_os = "android")]
fn query_android_input_device_is_stylus(device_id: i32) -> Option<bool> {
    const SOURCE_STYLUS: i32 = 0x0000_4002;
    if device_id <= 0 {
        return None;
    }
    let jvm = jni::JavaVM::singleton().ok()?;
    let res = jvm.attach_current_thread(|env| -> jni::errors::Result<bool> {
        let dev = JInputDevice::get_device(env, device_id)?;
        if dev.is_null() {
            return Ok(false);
        }
        dev.supports_source(env, SOURCE_STYLUS)
    });
    res.ok()
}

/// High-level canvas or brush command emitted by [`TouchGestureRecognizer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GestureOutput {
    None,
    BeginStroke { pos: [f32; 2], stylus: StylusReading },
    MoveStroke { pos: [f32; 2], stylus: StylusReading },
    EndStroke,
    /// Two+ fingers arrived right after finger-1 touchdown: cancel tentative stroke before transforming.
    CancelStrokeForGesture,
    ViewportTransform {
        pan: [f32; 2],
        pivot: [f32; 2],
        zoom_factor: f32,
        rotate_rad: f32,
    },
    TwoFingerTapUndo,
    ThreeFingerTapRedo,
}

#[derive(Debug, Clone, Copy)]
struct TrackedTouch {
    start_pos: [f32; 2],
    curr_pos: [f32; 2],
    prev_pos: [f32; 2],
}

/// Stateful multi-touch gesture state machine supporting stylus-only palm rejection,
/// pinch-zoom, two-finger canvas pan & rotate, two-finger tap Undo, and three-finger tap Redo.
#[derive(Debug, Default)]
pub struct TouchGestureRecognizer {
    touches: HashMap<u64, TrackedTouch>,
    primary_id: Option<u64>,
    primary_is_stylus: bool,
    gesture_start_ms: u64,
    max_fingers: usize,
    painting: bool,
    multi_touch_active: bool,
    max_drift_px: f32,
    /// When `true`, only hardware stylus / calibrated pen touches can start or draw brush strokes.
    pub palm_rejection: bool,
    stylus_device_cache: HashMap<i32, bool>,
}

impl TouchGestureRecognizer {
    /// Clears all touch tracking state (used on mobile surface suspend/resume).
    pub fn reset(&mut self) {
        self.touches.clear();
        self.primary_id = None;
        self.primary_is_stylus = false;
        self.painting = false;
        self.multi_touch_active = false;
        self.max_fingers = 0;
        self.max_drift_px = 0.0;
    }

    /// Returns `true` when an active paint stroke or multi-finger canvas drag is running.
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.painting || self.multi_touch_active
    }

    /// Returns `true` if `touch` originates from a stylus/pen rather than a finger/palm.
    pub fn is_stylus_touch(&mut self, touch: &Touch) -> bool {
        if matches!(touch.force, Some(Force::Calibrated { .. })) {
            return true;
        }
        #[cfg(target_os = "android")]
        if let Some(dev_id) = parse_winit_android_device_id(&touch.device_id) {
            if let Some(&cached) = self.stylus_device_cache.get(&dev_id) {
                return cached;
            }
            if let Some(is_sty) = query_android_input_device_is_stylus(dev_id) {
                self.stylus_device_cache.insert(dev_id, is_sty);
                return is_sty;
            }
        }
        #[cfg(not(target_os = "android"))]
        let _ = (&touch.device_id, &self.stylus_device_cache);
        // Fallback when OS device query is unavailable: finger contacts send None or constant 1.0 pressure.
        matches!(touch.force, Some(Force::Normalized(v)) if (0.001..0.995).contains(&v))
    }

    /// Processes a `winit` touch event and returns the resulting stroke or viewport gesture.
    pub fn on_touch(&mut self, touch: &Touch, now_ms: u64) -> GestureOutput {
        let pos = [touch.location.x as f32, touch.location.y as f32];
        let prev_pos = self.touches.get(&touch.id).map_or(pos, |t| t.curr_pos);
        let dx = pos[0] - prev_pos[0];
        let dy = pos[1] - prev_pos[1];
        let azimuth = if dx * dx + dy * dy > 0.25 {
            dy.atan2(dx)
        } else {
            0.0
        };
        let stylus = stylus_from_winit_force(touch.force, azimuth);
        let touch_is_stylus = self.is_stylus_touch(touch);

        // When Palm Rejection is enabled and the stylus is already painting on canvas,
        // completely ignore secondary palm/finger resting touches so strokes never interrupt.
        if self.palm_rejection && self.painting && self.primary_is_stylus && Some(touch.id) != self.primary_id && !touch_is_stylus {
            return GestureOutput::None;
        }

        match touch.phase {
            TouchPhase::Started => {
                if self.touches.is_empty() {
                    self.gesture_start_ms = now_ms;
                    self.max_fingers = 1;
                    self.max_drift_px = 0.0;
                    self.multi_touch_active = false;
                    self.touches.insert(
                        touch.id,
                        TrackedTouch {
                            start_pos: pos,
                            curr_pos: pos,
                            prev_pos: pos,
                        },
                    );

                    if self.palm_rejection && !touch_is_stylus {
                        // Finger/palm never begins drawing when stylus-only palm rejection is on.
                        self.primary_id = None;
                        self.primary_is_stylus = false;
                        self.painting = false;
                        return GestureOutput::None;
                    }

                    self.primary_id = Some(touch.id);
                    self.primary_is_stylus = touch_is_stylus;
                    self.painting = true;
                    GestureOutput::BeginStroke { pos, stylus }
                } else {
                    self.touches.entry(touch.id).or_insert(TrackedTouch {
                        start_pos: pos,
                        curr_pos: pos,
                        prev_pos: pos,
                    });
                    self.max_fingers = self.max_fingers.max(self.touches.len());
                    let was_painting = self.painting;
                    self.painting = false;
                    self.primary_is_stylus = false;
                    self.multi_touch_active = true;
                    if was_painting {
                        let dt = now_ms.saturating_sub(self.gesture_start_ms);
                        if dt <= 160 && self.max_drift_px < 18.0 {
                            return GestureOutput::CancelStrokeForGesture;
                        }
                        return GestureOutput::EndStroke;
                    }
                    GestureOutput::None
                }
            }
            TouchPhase::Moved => {
                if let Some(entry) = self.touches.get_mut(&touch.id) {
                    entry.prev_pos = entry.curr_pos;
                    entry.curr_pos = pos;
                    let drift = ((pos[0] - entry.start_pos[0]).powi(2)
                        + (pos[1] - entry.start_pos[1]).powi(2))
                    .sqrt();
                    self.max_drift_px = self.max_drift_px.max(drift);
                }

                if self.touches.len() >= 2 && self.multi_touch_active {
                    let mut ids: Vec<u64> = self.touches.keys().copied().collect();
                    ids.sort_unstable();
                    let a = self.touches[&ids[0]];
                    let b = self.touches[&ids[1]];
                    let (pan, pivot, zoom_factor, rotate_rad) =
                        two_finger_transform_delta(a.prev_pos, b.prev_pos, a.curr_pos, b.curr_pos);
                    if let Some(t) = self.touches.get_mut(&ids[0]) {
                        t.prev_pos = t.curr_pos;
                    }
                    if let Some(t) = self.touches.get_mut(&ids[1]) {
                        t.prev_pos = t.curr_pos;
                    }
                    GestureOutput::ViewportTransform {
                        pan,
                        pivot,
                        zoom_factor,
                        rotate_rad,
                    }
                } else if self.painting && self.primary_id == Some(touch.id) {
                    GestureOutput::MoveStroke { pos, stylus }
                } else {
                    GestureOutput::None
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.touches.remove(&touch.id);
                if self.touches.is_empty() {
                    let was_painting = self.painting;
                    let dt = now_ms.saturating_sub(self.gesture_start_ms);
                    let tap_eligible = matches!(touch.phase, TouchPhase::Ended)
                        && dt <= 340
                        && self.max_drift_px < 24.0;
                    let fingers = self.max_fingers;
                    self.reset();

                    if was_painting {
                        return GestureOutput::EndStroke;
                    }
                    if tap_eligible && fingers == 2 {
                        return GestureOutput::TwoFingerTapUndo;
                    }
                    if tap_eligible && fingers >= 3 {
                        return GestureOutput::ThreeFingerTapRedo;
                    }
                    GestureOutput::None
                } else {
                    GestureOutput::None
                }
            }
        }
    }
}

/// Android entry point invoked by `android-activity` / `NativeActivity`.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(android_app: winit::platform::android::activity::AndroidApp) {
    use winit::platform::android::EventLoopBuilderExtAndroid;
    set_android_storage_dirs(
        android_app.internal_data_path(),
        android_app.external_data_path(),
    );
    let mut builder = winit::event_loop::EventLoop::builder();
    builder.with_android_app(android_app);
    if let Ok(event_loop) = builder.build() {
        let mut app = crate::App::new();
        let _ = event_loop.run_app(&mut app);
    }
}

/// Android runner callable from Rust wrappers on Android, returning
/// [`AppError::MobileUnsupported`] on non-Android host platforms.
pub fn run_android() -> Result<(), AppError> {
    #[cfg(not(target_os = "android"))]
    {
        log::warn!("run_android called on non-Android platform");
        Err(AppError::MobileUnsupported)
    }
    #[cfg(target_os = "android")]
    {
        Err(AppError::MobileUnsupported)
    }
}

/// iOS entry point running the `winit` event loop on `UIApplication`.
pub fn run_ios() -> Result<(), AppError> {
    #[cfg(target_os = "ios")]
    {
        let event_loop = winit::event_loop::EventLoop::new()?;
        let mut app = crate::App::new();
        event_loop.run_app(&mut app)?;
        Ok(())
    }
    #[cfg(not(target_os = "ios"))]
    {
        log::warn!("run_ios called on non-iOS platform");
        Err(AppError::MobileUnsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;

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
        assert!(matches!(run_android(), Err(AppError::MobileUnsupported)));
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
        let mut rec = TouchGestureRecognizer {
            palm_rejection: true,
            ..Default::default()
        };

        // Finger touch (no force or Normalized(1.0)) is rejected for drawing.
        assert_eq!(
            rec.on_touch(&mk_touch(1, TouchPhase::Started, 50.0, 50.0, Some(Force::Normalized(1.0))), 10),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(&mk_touch(1, TouchPhase::Moved, 80.0, 80.0, Some(Force::Normalized(1.0))), 25),
            GestureOutput::None
        );
        assert_eq!(
            rec.on_touch(&mk_touch(1, TouchPhase::Ended, 80.0, 80.0, Some(Force::Normalized(1.0))), 40),
            GestureOutput::None
        );

        // Stylus touch begins stroke; concurrent palm rest does not interrupt it.
        let pen_force = Some(Force::Calibrated {
            force: 0.4,
            max_possible_force: 1.0,
            altitude_angle: Some(0.9),
        });
        assert!(matches!(
            rec.on_touch(&mk_touch(2, TouchPhase::Started, 100.0, 100.0, pen_force), 100),
            GestureOutput::BeginStroke { .. }
        ));
        assert_eq!(
            rec.on_touch(&mk_touch(3, TouchPhase::Started, 300.0, 400.0, None), 115),
            GestureOutput::None
        );
        assert!(matches!(
            rec.on_touch(&mk_touch(2, TouchPhase::Moved, 120.0, 120.0, pen_force), 130),
            GestureOutput::MoveStroke { .. }
        ));
        assert_eq!(
            rec.on_touch(&mk_touch(2, TouchPhase::Ended, 120.0, 120.0, pen_force), 150),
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
}
