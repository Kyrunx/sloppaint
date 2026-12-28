//! Touch gesture recognition, palm rejection, and stylus pressure/tilt normalization.

use std::collections::HashMap;

#[cfg(target_os = "android")]
use winit::event::DeviceId;
use winit::event::{Force, Touch, TouchPhase};

#[cfg(target_os = "android")]
use super::android_jni::{
    ANDROID_ORIENT_RAD_BITS, ANDROID_TILT_ACTIVE, ANDROID_TILT_RAD_BITS,
    query_android_input_device_is_stylus,
};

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
#[cfg(any(test, target_os = "android"))]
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
#[cfg(test)]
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
    let prev_dist = ((prev_a[0] - prev_b[0]).powi(2) + (prev_a[1] - prev_b[1]).powi(2)).sqrt();
    let curr_dist = ((curr_a[0] - curr_b[0]).powi(2) + (curr_a[1] - curr_b[1]).powi(2)).sqrt();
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GestureOutput {
    None,
    BeginStroke {
        pos: [f32; 2],
        stylus: StylusReading,
    },
    MoveStroke {
        pos: [f32; 2],
        stylus: StylusReading,
    },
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

/// A second/third finger landing within this many ms of finger #1 — and before
/// finger #1 drifts beyond [`STROKE_CANCEL_MAX_DRIFT_PX`] — cancels the tentative
/// single-finger stroke (stray dab) instead of letting it reach the undo history.
const STROKE_CANCEL_WINDOW_MS: u64 = 250;
/// Maximum finger-#1 drift (px) that keeps a multi-touch stroke cancel eligible.
const STROKE_CANCEL_MAX_DRIFT_PX: f32 = 20.0;
/// Two-finger tap undo must complete (first touchdown -> last lift) within this window.
const TWO_FINGER_TAP_WINDOW_MS: u64 = 340;
/// Three-finger tap redo must complete (first touchdown -> last lift) within this window.
const THREE_FINGER_TAP_WINDOW_MS: u64 = 300;
/// Every finger of a tap must move less than this many pixels for it to count.
const TAP_MAX_DRIFT_PX: f32 = 24.0;

/// Stateful multi-touch gesture state machine supporting stylus-only palm rejection,
/// pinch-zoom, two-finger canvas pan & rotate, two-finger tap Undo, and three-finger tap Redo.
///
/// Gesture recognition is strictly decoupled from the `palm_rejection` flag: taps are
/// recognized without reading or mutating it, so a 3-finger tap never clears palm
/// rejection, and contacts ignored by stylus-lock palm rejection are never tracked
/// (they cannot draw nor form a false multi-finger gesture).
#[derive(Debug, Default)]
pub struct TouchGestureRecognizer {
    touches: HashMap<u64, TrackedTouch>,
    cluster_ids: Vec<u64>,
    primary_id: Option<u64>,
    primary_is_stylus: bool,
    gesture_start_ms: u64,
    /// Peak simultaneous finger count across the current touch cluster
    /// (from first finger down until all fingers lift).
    peak_fingers: usize,
    painting: bool,
    multi_touch_active: bool,
    had_cancelled: bool,
    max_drift_px: f32,
    /// When `true`, only hardware stylus / calibrated pen touches can start or draw brush strokes.
    pub palm_rejection: bool,
    stylus_device_cache: HashMap<i32, bool>,
}

impl TouchGestureRecognizer {
    /// Clears all touch tracking state (used on mobile surface suspend/resume).
    pub fn reset(&mut self) {
        self.touches.clear();
        self.cluster_ids.clear();
        self.primary_id = None;
        self.primary_is_stylus = false;
        self.painting = false;
        self.multi_touch_active = false;
        self.had_cancelled = false;
        self.peak_fingers = 0;
        self.max_drift_px = 0.0;
    }

    fn record_cluster_touch(&mut self, id: u64) {
        if !self.cluster_ids.contains(&id) && self.cluster_ids.len() < 16 {
            self.cluster_ids.push(id);
        }
        self.peak_fingers = self
            .peak_fingers
            .max(self.touches.len())
            .max(self.cluster_ids.len());
    }

    /// Returns `true` when an active paint stroke or multi-finger canvas drag is running.
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.painting || self.multi_touch_active
    }

    /// Returns `true` if `touch` originates from a stylus/pen rather than a finger/palm.
    pub fn is_stylus_touch(&mut self, touch: &Touch) -> bool {
        if let Some(Force::Calibrated { altitude_angle, .. }) = touch.force {
            // On iOS, Apple Pencil provides altitude_angle; 3D Touch fingers pass None.
            return altitude_angle.is_some();
        }
        #[cfg(target_os = "android")]
        if let Some(dev_id) = parse_winit_android_device_id(&touch.device_id) {
            if let Some(&cached) = self.stylus_device_cache.get(&dev_id) {
                return cached;
            }
            if let Some(is_sty) = query_android_input_device_is_stylus(dev_id) {
                log::debug!("Android input device {dev_id} supports SOURCE_STYLUS={is_sty}");
                self.stylus_device_cache.insert(dev_id, is_sty);
                return is_sty;
            }
            return false;
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let _ = &self.stylus_device_cache;
            false
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let _ = (&touch.device_id, &self.stylus_device_cache);
            // Fallback when OS device query is unavailable: finger contacts send None or constant 1.0 pressure.
            matches!(touch.force, Some(Force::Normalized(v)) if (0.001..0.995).contains(&v))
        }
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
        #[allow(unused_mut)]
        let mut stylus = stylus_from_winit_force(touch.force, azimuth);
        #[cfg(target_os = "android")]
        if stylus.tilt_x == 0.0
            && stylus.tilt_y == 0.0
            && ANDROID_TILT_ACTIVE.load(std::sync::atomic::Ordering::Acquire)
        {
            let tilt_rad =
                f32::from_bits(ANDROID_TILT_RAD_BITS.load(std::sync::atomic::Ordering::Relaxed));
            let orient_rad =
                f32::from_bits(ANDROID_ORIENT_RAD_BITS.load(std::sync::atomic::Ordering::Relaxed));
            let live = stylus_from_android_motion(stylus.pressure, orient_rad, tilt_rad);
            stylus.tilt_x = live.tilt_x;
            stylus.tilt_y = live.tilt_y;
            stylus.azimuth_rad = live.azimuth_rad;
            stylus.altitude_rad = live.altitude_rad;
        }
        let touch_is_stylus = self.is_stylus_touch(touch);

        // When Palm Rejection is enabled and the stylus is already painting on canvas,
        // completely ignore secondary palm/finger resting touches so strokes never interrupt.
        if self.palm_rejection
            && self.painting
            && self.primary_is_stylus
            && Some(touch.id) != self.primary_id
            && !touch_is_stylus
        {
            return GestureOutput::None;
        }

        match touch.phase {
            TouchPhase::Started => {
                // If palm touches down before the stylus under palm rejection, clear the stale
                // palm touch(es) so stylus touchdown starts drawing instead of a 2-finger gesture.
                if self.palm_rejection && touch_is_stylus && !self.painting {
                    self.touches.clear();
                    self.cluster_ids.clear();
                    self.had_cancelled = false;
                }
                if self.touches.is_empty() {
                    self.gesture_start_ms = now_ms;
                    self.peak_fingers = 1;
                    self.max_drift_px = 0.0;
                    self.multi_touch_active = false;
                    self.had_cancelled = false;
                    self.cluster_ids.clear();
                    self.touches.insert(
                        touch.id,
                        TrackedTouch {
                            start_pos: pos,
                            curr_pos: pos,
                            prev_pos: pos,
                        },
                    );
                    self.record_cluster_touch(touch.id);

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
                    self.record_cluster_touch(touch.id);
                    let was_painting = self.painting;
                    self.painting = false;
                    self.primary_is_stylus = false;
                    self.multi_touch_active = true;
                    if was_painting {
                        // Finger #1 started a tentative stroke. A second/third finger
                        // landing inside the tap window cancels it (rollback without an
                        // undo entry); anything later commits it as a normal stroke end.
                        let dt = now_ms.saturating_sub(self.gesture_start_ms);
                        if dt < STROKE_CANCEL_WINDOW_MS
                            && self.max_drift_px < STROKE_CANCEL_MAX_DRIFT_PX
                        {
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
                let is_cancelled = matches!(touch.phase, TouchPhase::Cancelled);
                if is_cancelled {
                    self.had_cancelled = true;
                }
                self.touches.remove(&touch.id);
                let cancelled_primary =
                    is_cancelled && self.painting && self.primary_id == Some(touch.id);
                if cancelled_primary {
                    self.painting = false;
                    self.primary_id = None;
                    self.primary_is_stylus = false;
                    if self.touches.is_empty() {
                        self.reset();
                    }
                    return GestureOutput::CancelStrokeForGesture;
                }
                if self.touches.is_empty() {
                    let was_painting = self.painting;
                    let dt = now_ms.saturating_sub(self.gesture_start_ms);
                    // `max_drift_px` is the per-finger maximum movement across the
                    // cluster, so `< TAP_MAX_DRIFT_PX` means every finger moved less
                    // than the tap threshold. Tap recognition never reads or mutates
                    // `palm_rejection`.
                    let ended_clean = !self.had_cancelled
                        && !is_cancelled
                        && self.max_drift_px < TAP_MAX_DRIFT_PX;
                    let fingers = self.peak_fingers.max(self.cluster_ids.len());
                    self.reset();

                    if was_painting {
                        return if is_cancelled {
                            GestureOutput::CancelStrokeForGesture
                        } else {
                            GestureOutput::EndStroke
                        };
                    }
                    if ended_clean && fingers == 2 && dt <= TWO_FINGER_TAP_WINDOW_MS {
                        return GestureOutput::TwoFingerTapUndo;
                    }
                    // Three-finger tap: three fingers, the whole cluster
                    // (first touchdown -> last lift) inside the window, every finger
                    // still (moved < TAP_MAX_DRIFT_PX). Emits Redo cleanly.
                    if ended_clean && fingers == 3 && dt < THREE_FINGER_TAP_WINDOW_MS {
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
