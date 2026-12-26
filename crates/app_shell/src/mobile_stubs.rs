//! Mobile (Android/iOS) entry points, Android storage lookup, hardware stylus
//! detection + palm rejection, and multi-touch gesture recognizer.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
#[cfg(target_os = "android")]
use std::sync::{Mutex, mpsc};
#[cfg(any(target_os = "android", test))]
use winit::event::DeviceId;
use winit::event::{Force, Touch, TouchPhase};

use crate::AppError;
use crate::native_dialog::DialogKind;
#[cfg(target_os = "android")]
use crate::native_dialog::DialogMode;

static ANDROID_STORAGE_DIRS: OnceLock<(Option<PathBuf>, Option<PathBuf>)> = OnceLock::new();

#[cfg(target_os = "android")]
static SLOP_ACTIVITY_CLASS: OnceLock<jni::refs::Global<jni::objects::JClass<'static>>> =
    OnceLock::new();

#[cfg(target_os = "android")]
static PENDING_ANDROID_DIALOG: Mutex<Option<(i32, mpsc::Sender<Result<Option<PathBuf>, String>>)>> =
    Mutex::new(None);

#[cfg(target_os = "android")]
static ANDROID_SAVE_URI_MAP: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);

#[cfg(target_os = "android")]
static ANDROID_ANIM_TREE_URI: Mutex<Option<String>> = Mutex::new(None);

#[cfg(target_os = "android")]
static ANDROID_TILT_RAD_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(target_os = "android")]
static ANDROID_ORIENT_RAD_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(target_os = "android")]
static ANDROID_TILT_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// JNI callback invoked by `SlopPaintActivity.dispatchTouchEvent` for hardware stylus tilt axes.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_sloppaint_app_SlopPaintActivity_nativeOnStylusTilt<'local>(
    _env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    tilt_rad: f32,
    orientation_rad: f32,
    active: u8,
) {
    use std::sync::atomic::Ordering;
    let is_active = active != 0 && tilt_rad.is_finite() && orientation_rad.is_finite();
    ANDROID_TILT_RAD_BITS.store(
        if is_active { tilt_rad.to_bits() } else { 0 },
        Ordering::Relaxed,
    );
    ANDROID_ORIENT_RAD_BITS.store(
        if is_active {
            orientation_rad.to_bits()
        } else {
            0
        },
        Ordering::Relaxed,
    );
    ANDROID_TILT_ACTIVE.store(is_active, Ordering::Release);
}

/// Maps [`DialogKind`] to the integer ID shared with `SlopPaintActivity.java`.
#[must_use]
pub const fn dialog_kind_to_android_id(kind: DialogKind) -> i32 {
    kind.spec().android_id
}

/// Maps an integer ID back to [`DialogKind`], returning `None` if unknown.
#[must_use]
pub fn android_id_to_dialog_kind(id: i32) -> Option<DialogKind> {
    DialogKind::from_android_id(id)
}

#[cfg(target_os = "android")]
fn init_android_activity_class(android_app: &winit::platform::android::activity::AndroidApp) {
    if SLOP_ACTIVITY_CLASS.get().is_some() {
        return;
    }
    let Ok(jvm) = jni::JavaVM::singleton() else {
        return;
    };
    let act_ptr = android_app.activity_as_ptr();
    if act_ptr.is_null() {
        return;
    }
    let _ = jvm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let borrowed = std::mem::ManuallyDrop::new(unsafe {
            jni::objects::JObject::from_raw(env, act_ptr as jni::sys::jobject)
        });
        let local_act = env.new_local_ref(&*borrowed)?;
        let cls = env.get_object_class(&local_act)?;
        let global_cls = env.new_global_ref(&cls)?;
        let _ = SLOP_ACTIVITY_CLASS.set(global_cls);
        Ok(())
    });
}

/// Writes plain text to the system clipboard (Android JNI bridge; no-op on other targets).
pub fn set_system_clipboard_text(text: &str) {
    #[cfg(target_os = "android")]
    {
        let Some(cls) = SLOP_ACTIVITY_CLASS.get() else {
            return;
        };
        let Ok(jvm) = jni::JavaVM::singleton() else {
            return;
        };
        let owned = text.to_string();
        let _ = jvm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let j_text = jni::objects::JString::from_str(env, &owned)?;
            let _ = env.call_static_method(
                &**cls,
                jni::jni_str!("setClipboardText"),
                jni::jni_sig!("(Ljava/lang/String;)V"),
                &[jni::objects::JValue::Object(j_text.as_ref())],
            )?;
            Ok(())
        });
    }
    #[cfg(not(target_os = "android"))]
    let _ = text;
}

/// Reads plain text from the system clipboard (Android JNI bridge; returns `None` elsewhere).
#[must_use]
pub fn get_system_clipboard_text() -> Option<String> {
    #[cfg(target_os = "android")]
    {
        let cls = SLOP_ACTIVITY_CLASS.get()?;
        let jvm = jni::JavaVM::singleton().ok()?;
        let text = jvm
            .attach_current_thread(|env| -> jni::errors::Result<String> {
                let val = env.call_static_method(
                    &**cls,
                    jni::jni_str!("getClipboardText"),
                    jni::jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?;
                let obj = val.l()?;
                if obj.is_null() {
                    return Ok(String::new());
                }
                let jstr = env.cast_local::<jni::objects::JString>(obj)?;
                jstr.try_to_string(env)
            })
            .ok()?;
        if text.is_empty() { None } else { Some(text) }
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

/// Launches the Android native Storage Access Framework (`ACTION_OPEN_DOCUMENT` /
/// `ACTION_CREATE_DOCUMENT` / `ACTION_OPEN_DOCUMENT_TREE`) picker via `SlopPaintActivity`.
#[cfg(target_os = "android")]
pub fn run_android_native_dialog(
    kind: DialogKind,
    default_name: &str,
) -> Result<Option<PathBuf>, String> {
    let Some(cls) = SLOP_ACTIVITY_CLASS.get() else {
        return Err("Android file picker bridge not initialized".to_string());
    };
    let jvm = jni::JavaVM::singleton().map_err(|e| format!("JNI VM error: {e}"))?;
    let kind_id = dialog_kind_to_android_id(kind);
    let (tx, rx) = mpsc::channel();
    {
        let mut slot = PENDING_ANDROID_DIALOG
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some((kind_id, tx));
    }

    let default_owned = default_name.to_string();
    let launch_err = jvm
        .attach_current_thread(|env| -> jni::errors::Result<String> {
            let j_default = jni::objects::JString::from_str(env, &default_owned)?;
            let val = env.call_static_method(
                &**cls,
                jni::jni_str!("launchFilePicker"),
                jni::jni_sig!("(ILjava/lang/String;)Ljava/lang/String;"),
                &[
                    jni::objects::JValue::Int(kind_id),
                    jni::objects::JValue::Object(j_default.as_ref()),
                ],
            )?;
            let obj = val.l()?;
            if obj.is_null() {
                return Ok(String::new());
            }
            let msg_str = env.cast_local::<jni::objects::JString>(obj)?;
            msg_str.try_to_string(env)
        })
        .map_err(|e| format!("Failed to invoke Android file picker: {e}"))?;

    if !launch_err.is_empty() {
        let mut slot = PENDING_ANDROID_DIALOG
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = None;
        return Err(launch_err);
    }

    rx.recv()
        .map_err(|_| "Android file picker channel closed unexpectedly".to_string())?
}

/// JNI callback invoked by `SlopPaintActivity.onActivityResult` after staging a SAF URI.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_sloppaint_app_SlopPaintActivity_nativeOnFileDialogResult<'local>(
    mut unowned_env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    kind_id: jni::sys::jint,
    cancelled: u8,
    local_path: jni::objects::JString<'local>,
    content_uri: jni::objects::JString<'local>,
    error_message: jni::objects::JString<'local>,
) {
    let parsed = unowned_env
        .with_env(
            |env| -> jni::errors::Result<Option<(String, String, String)>> {
                let lp = if local_path.is_null() {
                    String::new()
                } else {
                    local_path.try_to_string(env)?
                };
                let uri = if content_uri.is_null() {
                    String::new()
                } else {
                    content_uri.try_to_string(env)?
                };
                let err = if error_message.is_null() {
                    String::new()
                } else {
                    error_message.try_to_string(env)?
                };
                Ok(Some((lp, uri, err)))
            },
        )
        .resolve::<jni::errors::LogErrorAndDefault>();

    let sender = {
        let mut slot = PENDING_ANDROID_DIALOG
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match slot.as_ref() {
            Some((pending_id, _)) if *pending_id == kind_id => slot.take().map(|(_, tx)| tx),
            _ => None,
        }
    };
    let Some(tx) = sender else {
        return;
    };

    if cancelled != 0 {
        let _ = tx.send(Ok(None));
        return;
    }

    let Some((lp, uri, err)) = parsed else {
        let _ = tx.send(Err("Failed reading Android file picker result".to_string()));
        return;
    };

    if !err.is_empty() {
        let _ = tx.send(Err(err));
        return;
    }

    if lp.is_empty() {
        let _ = tx.send(Ok(None));
        return;
    }

    let path = PathBuf::from(&lp);
    if !uri.is_empty() {
        if let Some(kind) = android_id_to_dialog_kind(kind_id) {
            if kind.spec().mode == DialogMode::SaveFile {
                let mut map_guard = ANDROID_SAVE_URI_MAP
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let map = map_guard.get_or_insert_with(HashMap::new);
                map.insert(path.clone(), uri);
            } else if kind == DialogKind::PickAnimDir {
                let mut tree_guard = ANDROID_ANIM_TREE_URI
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *tree_guard = Some(uri);
            }
        }
    }
    let _ = tx.send(Ok(Some(path)));
}

/// Flushes a locally saved project/PSD/ZIP staging file back to its Android SAF destination URI.
pub fn sync_android_saved_file(path: &std::path::Path) -> Result<bool, String> {
    #[cfg(target_os = "android")]
    {
        let uri_opt = {
            let guard = ANDROID_SAVE_URI_MAP
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.as_ref().and_then(|m| m.get(path).cloned())
        };
        let Some(uri) = uri_opt else {
            return Ok(false);
        };
        let Some(cls) = SLOP_ACTIVITY_CLASS.get() else {
            return Err("Android activity unavailable for SAF write".to_string());
        };
        let jvm = jni::JavaVM::singleton().map_err(|e| format!("JNI VM error: {e}"))?;
        let local_str = path.to_string_lossy().into_owned();
        let err = jvm
            .attach_current_thread(|env| -> jni::errors::Result<String> {
                let j_local = jni::objects::JString::from_str(env, &local_str)?;
                let j_uri = jni::objects::JString::from_str(env, &uri)?;
                let val = env.call_static_method(
                    &**cls,
                    jni::jni_str!("writeFileToContentUri"),
                    jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
                    &[
                        jni::objects::JValue::Object(j_local.as_ref()),
                        jni::objects::JValue::Object(j_uri.as_ref()),
                    ],
                )?;
                let obj = val.l()?;
                if obj.is_null() {
                    return Ok(String::new());
                }
                env.cast_local::<jni::objects::JString>(obj)?
                    .try_to_string(env)
            })
            .map_err(|e| format!("Failed flushing Android file: {e}"))?;
        if err.is_empty() { Ok(true) } else { Err(err) }
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = path;
        Ok(false)
    }
}

/// Copies an exported animation frame or manifest into the selected Android SAF folder tree, if set.
pub fn sync_android_anim_file(path: &std::path::Path, mime_type: &str) -> Result<bool, String> {
    #[cfg(target_os = "android")]
    {
        let tree_opt = {
            let guard = ANDROID_ANIM_TREE_URI
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(tree_uri) = tree_opt else {
            return Ok(false);
        };
        let Some(cls) = SLOP_ACTIVITY_CLASS.get() else {
            return Err("Android activity unavailable for folder export".to_string());
        };
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("frame.png")
            .to_string();
        let local_str = path.to_string_lossy().into_owned();
        let mime_owned = mime_type.to_string();
        let jvm = jni::JavaVM::singleton().map_err(|e| format!("JNI VM error: {e}"))?;
        let err = jvm
            .attach_current_thread(|env| -> jni::errors::Result<String> {
                let j_tree = jni::objects::JString::from_str(env, &tree_uri)?;
                let j_name = jni::objects::JString::from_str(env, &file_name)?;
                let j_mime = jni::objects::JString::from_str(env, &mime_owned)?;
                let j_local = jni::objects::JString::from_str(env, &local_str)?;
                let val = env.call_static_method(
                    &**cls,
                    jni::jni_str!("writeFileToTreeUri"),
                    jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
                    &[
                        jni::objects::JValue::Object(j_tree.as_ref()),
                        jni::objects::JValue::Object(j_name.as_ref()),
                        jni::objects::JValue::Object(j_mime.as_ref()),
                        jni::objects::JValue::Object(j_local.as_ref()),
                    ],
                )?;
                let obj = val.l()?;
                if obj.is_null() {
                    return Ok(String::new());
                }
                env.cast_local::<jni::objects::JString>(obj)?.try_to_string(env)
            })
            .map_err(|e| format!("Failed copying animation export to Android folder: {e}"))?;
        if err.is_empty() { Ok(true) } else { Err(err) }
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (path, mime_type);
        Ok(false)
    }
}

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

#[cfg(any(target_os = "android", test))]
fn parse_android_device_id_str(s: &str) -> Option<i32> {
    let mut last: Option<i32> = None;
    let mut digits = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() || (ch == '-' && digits.is_empty()) {
            digits.push(ch);
        } else if !digits.is_empty() {
            if let Ok(v) = digits.parse::<i32>() {
                last = Some(v);
            }
            digits.clear();
        }
    }
    if !digits.is_empty()
        && let Ok(v) = digits.parse::<i32>()
    {
        last = Some(v);
    }
    last
}

#[cfg(target_os = "android")]
fn parse_winit_android_device_id(device_id: &DeviceId) -> Option<i32> {
    let s = format!("{device_id:?}");
    parse_android_device_id_str(&s)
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

#[cfg(target_os = "android")]
fn install_android_panic_hook() {
    unsafe extern "C" {
        fn __android_log_write(
            prio: std::ffi::c_int,
            tag: *const std::ffi::c_char,
            text: *const std::ffi::c_char,
        ) -> std::ffi::c_int;
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let (Ok(tag), Ok(msg)) = (
            std::ffi::CString::new("sloppaint"),
            std::ffi::CString::new(format!("PANIC: {info}")),
        ) {
            unsafe {
                __android_log_write(6, tag.as_ptr(), msg.as_ptr());
            }
        }
        prev(info);
    }));
}

/// Android entry point invoked by `android-activity` / `NativeActivity`.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(android_app: winit::platform::android::activity::AndroidApp) {
    use winit::platform::android::EventLoopBuilderExtAndroid;
    install_android_panic_hook();
    set_android_storage_dirs(
        android_app.internal_data_path(),
        android_app.external_data_path(),
    );
    init_android_activity_class(&android_app);
    let mut builder = winit::event_loop::EventLoop::builder();
    builder.with_android_app(android_app);
    if let Ok(event_loop) = builder.build() {
        let mut app = crate::App::new();
        let _ = event_loop.run_app(&mut app);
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

/// C-ABI entry point invoked by the Swift `AppShellFFI` wrapper
/// (`ios/Sources/SlopPaintApp/SlopPaintApp.swift`).
#[cfg(target_os = "ios")]
#[unsafe(no_mangle)]
pub extern "C" fn sloppaint_ios_main() -> i32 {
    let _ = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,app_shell=debug"),
    )
    .try_init();
    match run_ios() {
        Ok(()) => 0,
        Err(err) => {
            log::error!("iOS shell failed: {err}");
            1
        }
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
        let mut rec = TouchGestureRecognizer {
            palm_rejection: true,
            ..Default::default()
        };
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
        let mut rec = TouchGestureRecognizer {
            palm_rejection: true,
            ..Default::default()
        };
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
            include_str!("../../../android/src/com/sloppaint/app/SlopPaintActivity.java");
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
        let mut rec = TouchGestureRecognizer {
            palm_rejection: true,
            ..TouchGestureRecognizer::default()
        };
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
        let mut rec = TouchGestureRecognizer {
            palm_rejection: true,
            ..Default::default()
        };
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
