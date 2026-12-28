//! Android JNI bindings, SAF dialog bridge, clipboard/file sync, and `android_main`.

#[cfg(target_os = "android")]
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
#[cfg(target_os = "android")]
use std::sync::{Mutex, mpsc};

#[cfg(target_os = "android")]
use winit::event::DeviceId;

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
pub(super) static ANDROID_TILT_RAD_BITS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
#[cfg(target_os = "android")]
pub(super) static ANDROID_ORIENT_RAD_BITS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
#[cfg(target_os = "android")]
pub(super) static ANDROID_TILT_ACTIVE: std::sync::atomic::AtomicBool =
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

#[cfg(any(target_os = "android", test))]
pub(super) fn parse_android_device_id_str(s: &str) -> Option<i32> {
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
pub(super) fn parse_winit_android_device_id(device_id: &DeviceId) -> Option<i32> {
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
pub(super) fn query_android_input_device_is_stylus(device_id: i32) -> Option<bool> {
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
