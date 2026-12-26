//! Non-blocking cross-platform native file explorer dialogs (Linux `zenity`/`kdialog`/`qarma`,
//! Windows PowerShell WinForms, macOS `osascript`, Android SAF) driven by one single-source [`DialogSpec`] table.

use std::fmt;
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;

/// Specific native file picker request kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DialogKind {
    /// Open `.abr`, `.sut`, `.brush`, or `.brushset` brush files.
    OpenBrush,
    /// Open an image file (`.png`, `.jpg`, `.jpeg`, `.webp`, `.bmp`) as the active brush tip texture.
    OpenBrushTipImage,
    /// Open an image file (`.png`, `.jpg`, `.jpeg`, `.webp`, `.bmp`) as the active brush grain texture.
    OpenBrushGrainImage,
    /// Open an extracted `.brush` / `.brushset` bundle folder or animation folder.
    PickBrushDir,
    /// Open a `.psd` document.
    OpenPsd,
    /// Save a `.psd` document.
    SavePsd,
    /// Open an `.aseprite`, `.ase`, or `.aesprite` layered sprite/animation file.
    OpenAseprite,
    /// Save a flattened `.png` image.
    SavePng,
    /// Open a `.slop` custom multi-frame project.
    OpenSlop,
    /// Save a `.slop` custom multi-frame project.
    SaveSlop,
    /// Export visible/selected layers as individual PNGs inside a `.zip`.
    ExportLayersZip,
    /// Open a `.obj` or `.fbx` 3D reference model.
    OpenModel3d,
    /// Pick a directory for PNG sequence or sprite sheet export.
    PickAnimDir,
    /// Import an image file onto a canvas raster layer.
    ImportCanvasImage,
    /// Open an image file into the Reference panel.
    OpenReferenceImage,
    /// Open an image file as the tiled canvas background texture.
    OpenCanvasBgTexture,
    /// Open a font file (`.ttf`, `.otf`, `.ttc`, `.otc`) for the Text tool.
    OpenFontFile,
    /// Open a `.3dslop` 3D texture-painting workspace project.
    Open3dSlop,
    /// Save a `.3dslop` 3D texture-painting workspace project.
    Save3dSlop,
    /// Choose a `.obj` or `.fbx` 3D model to create a new `.3dslop` texture-painting project.
    New3dSlopModel,
    /// Save an animated 3D turntable `.gif`.
    SaveGif,
    /// Save a rendered 3D viewport frame as `.png`.
    Save3dRenderPng,
    /// Export a single brush preset file (`.slopbrush`, `.brush`, `.brushset`, `.slopb`).
    SaveBrush,
    /// Export a multi-brush pack file (`.slopbrush`, `.brushset`, `.slopb`).
    SaveBrushPack,
    /// Open a `.sloppanel` PureRef-style reference board.
    OpenRefPanel,
    /// Save a `.sloppanel` PureRef-style reference board.
    SaveRefPanel,
    /// Save a recorded timelapse as a pure-Rust H.264 `.mp4`.
    SaveTimelapseMp4,
    /// Save a recorded timelapse as an animated `.gif`.
    SaveTimelapseGif,
}

/// Complete list of every [`DialogKind`] variant for exhaustive parity checks and spec lookup.
pub const ALL_DIALOG_KINDS: [DialogKind; 28] = [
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

/// Picker interaction mode encoded in [`DialogSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogMode {
    OpenFile,
    SaveFile,
    Directory,
}

/// Single-source specification driving desktop native pickers, the in-app browser,
/// extension validation, and Android SAF integer request IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogSpec {
    pub kind: DialogKind,
    pub mode: DialogMode,
    pub title: &'static str,
    pub filter_label: &'static str,
    pub extensions: &'static [&'static str],
    pub default_name: &'static str,
    pub android_id: i32,
    pub java_const: &'static str,
}

const EXT_BRUSH: &[&str] = &["slopbrush", "slopb", "abr", "sut", "brush", "brushset"];
const EXT_SAVE_BRUSH: &[&str] = &["slopbrush", "brush", "brushset", "slopb"];
const EXT_SAVE_BRUSH_PACK: &[&str] = &["slopbrush", "brushset", "slopb"];
const EXT_SLOPPANEL: &[&str] = &["sloppanel"];
const EXT_IMAGE: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp"];
const EXT_PSD: &[&str] = &["psd"];
const EXT_PNG: &[&str] = &["png"];
const EXT_ASEPRITE: &[&str] = &["aseprite", "ase", "aesprite"];
const EXT_SLOP: &[&str] = &["slop"];
const EXT_ZIP: &[&str] = &["zip"];
const EXT_MODEL_3D: &[&str] = &["obj", "fbx"];
const EXT_3DSLOP: &[&str] = &["3dslop"];
const EXT_GIF: &[&str] = &["gif"];
const EXT_MP4: &[&str] = &["mp4"];
const EXT_FONT: &[&str] = &["ttf", "otf", "ttc", "otc"];
const EXT_NONE: &[&str] = &[];

const SPEC_OPEN_BRUSH: DialogSpec = DialogSpec {
    kind: DialogKind::OpenBrush,
    mode: DialogMode::OpenFile,
    title: "Import Brush (.slopbrush, .abr, .sut, .brush, .brushset)",
    filter_label: "Brush Files",
    extensions: EXT_BRUSH,
    default_name: "brush.slopbrush",
    android_id: 0,
    java_const: "KIND_OPEN_BRUSH",
};
const SPEC_PICK_BRUSH_DIR: DialogSpec = DialogSpec {
    kind: DialogKind::PickBrushDir,
    mode: DialogMode::Directory,
    title: "Select Procreate Brush Folder",
    filter_label: "Brush Folder",
    extensions: EXT_NONE,
    default_name: "",
    android_id: 1,
    java_const: "KIND_PICK_BRUSH_DIR",
};
const SPEC_OPEN_PSD: DialogSpec = DialogSpec {
    kind: DialogKind::OpenPsd,
    mode: DialogMode::OpenFile,
    title: "Open Photoshop PSD",
    filter_label: "Photoshop PSD",
    extensions: EXT_PSD,
    default_name: "artwork.psd",
    android_id: 2,
    java_const: "KIND_OPEN_PSD",
};
const SPEC_SAVE_PSD: DialogSpec = DialogSpec {
    kind: DialogKind::SavePsd,
    mode: DialogMode::SaveFile,
    title: "Export Photoshop PSD",
    filter_label: "Photoshop PSD",
    extensions: EXT_PSD,
    default_name: "artwork.psd",
    android_id: 3,
    java_const: "KIND_SAVE_PSD",
};
const SPEC_OPEN_SLOP: DialogSpec = DialogSpec {
    kind: DialogKind::OpenSlop,
    mode: DialogMode::OpenFile,
    title: "Open sloppaint Project (.slop)",
    filter_label: "sloppaint Project",
    extensions: EXT_SLOP,
    default_name: "project.slop",
    android_id: 4,
    java_const: "KIND_OPEN_SLOP",
};
const SPEC_SAVE_SLOP: DialogSpec = DialogSpec {
    kind: DialogKind::SaveSlop,
    mode: DialogMode::SaveFile,
    title: "Save sloppaint Project (.slop)",
    filter_label: "sloppaint Project",
    extensions: EXT_SLOP,
    default_name: "project.slop",
    android_id: 5,
    java_const: "KIND_SAVE_SLOP",
};
const SPEC_EXPORT_LAYERS_ZIP: DialogSpec = DialogSpec {
    kind: DialogKind::ExportLayersZip,
    mode: DialogMode::SaveFile,
    title: "Export Layers as ZIP Archive",
    filter_label: "ZIP Archive",
    extensions: EXT_ZIP,
    default_name: "layers.zip",
    android_id: 6,
    java_const: "KIND_EXPORT_LAYERS_ZIP",
};
const SPEC_OPEN_MODEL_3D: DialogSpec = DialogSpec {
    kind: DialogKind::OpenModel3d,
    mode: DialogMode::OpenFile,
    title: "Import 3D Model (.obj, .fbx)",
    filter_label: "3D Models",
    extensions: EXT_MODEL_3D,
    default_name: "model.obj",
    android_id: 7,
    java_const: "KIND_OPEN_MODEL_3D",
};
const SPEC_PICK_ANIM_DIR: DialogSpec = DialogSpec {
    kind: DialogKind::PickAnimDir,
    mode: DialogMode::Directory,
    title: "Choose Animation Export Folder",
    filter_label: "Animation Folder",
    extensions: EXT_NONE,
    default_name: "",
    android_id: 8,
    java_const: "KIND_PICK_ANIM_DIR",
};
const SPEC_IMPORT_CANVAS_IMAGE: DialogSpec = DialogSpec {
    kind: DialogKind::ImportCanvasImage,
    mode: DialogMode::OpenFile,
    title: "Import Image to Canvas (.png, .jpg, .webp, .bmp)",
    filter_label: "Image Files",
    extensions: EXT_IMAGE,
    default_name: "image.png",
    android_id: 9,
    java_const: "KIND_IMPORT_CANVAS_IMAGE",
};
const SPEC_OPEN_REFERENCE_IMAGE: DialogSpec = DialogSpec {
    kind: DialogKind::OpenReferenceImage,
    mode: DialogMode::OpenFile,
    title: "Open Reference Image (.png, .jpg, .webp, .bmp)",
    filter_label: "Image Files",
    extensions: EXT_IMAGE,
    default_name: "image.png",
    android_id: 10,
    java_const: "KIND_OPEN_REFERENCE_IMAGE",
};
const SPEC_SAVE_PNG: DialogSpec = DialogSpec {
    kind: DialogKind::SavePng,
    mode: DialogMode::SaveFile,
    title: "Export Flattened PNG",
    filter_label: "PNG Image",
    extensions: EXT_PNG,
    default_name: "artwork.png",
    android_id: 11,
    java_const: "KIND_SAVE_PNG",
};
const SPEC_OPEN_ASEPRITE: DialogSpec = DialogSpec {
    kind: DialogKind::OpenAseprite,
    mode: DialogMode::OpenFile,
    title: "Import Aseprite (.aseprite, .ase)",
    filter_label: "Aseprite",
    extensions: EXT_ASEPRITE,
    default_name: "sprite.aseprite",
    android_id: 12,
    java_const: "KIND_OPEN_ASEPRITE",
};
const SPEC_OPEN_3DSLOP: DialogSpec = DialogSpec {
    kind: DialogKind::Open3dSlop,
    mode: DialogMode::OpenFile,
    title: "Open 3D Texture Paint Project (.3dslop)",
    filter_label: "3D sloppaint Project",
    extensions: EXT_3DSLOP,
    default_name: "model.3dslop",
    android_id: 13,
    java_const: "KIND_OPEN_3DSLOP",
};
const SPEC_SAVE_3DSLOP: DialogSpec = DialogSpec {
    kind: DialogKind::Save3dSlop,
    mode: DialogMode::SaveFile,
    title: "Save 3D Texture Paint Project (.3dslop)",
    filter_label: "3D sloppaint Project",
    extensions: EXT_3DSLOP,
    default_name: "model.3dslop",
    android_id: 14,
    java_const: "KIND_SAVE_3DSLOP",
};
const SPEC_NEW_3DSLOP_MODEL: DialogSpec = DialogSpec {
    kind: DialogKind::New3dSlopModel,
    mode: DialogMode::OpenFile,
    title: "Pick .obj/.fbx Model for .3dslop",
    filter_label: "3D Models",
    extensions: EXT_MODEL_3D,
    default_name: "model.obj",
    android_id: 15,
    java_const: "KIND_NEW_3DSLOP_MODEL",
};
const SPEC_SAVE_GIF: DialogSpec = DialogSpec {
    kind: DialogKind::SaveGif,
    mode: DialogMode::SaveFile,
    title: "Export 3D Turntable GIF",
    filter_label: "GIF Animation",
    extensions: EXT_GIF,
    default_name: "turntable.gif",
    android_id: 16,
    java_const: "KIND_SAVE_GIF",
};
const SPEC_SAVE_3D_RENDER_PNG: DialogSpec = DialogSpec {
    kind: DialogKind::Save3dRenderPng,
    mode: DialogMode::SaveFile,
    title: "Export 3D Render PNG",
    filter_label: "PNG Image",
    extensions: EXT_PNG,
    default_name: "artwork.png",
    android_id: 17,
    java_const: "KIND_SAVE_3D_RENDER_PNG",
};
const SPEC_OPEN_BRUSH_TIP_IMAGE: DialogSpec = DialogSpec {
    kind: DialogKind::OpenBrushTipImage,
    mode: DialogMode::OpenFile,
    title: "Load Custom Brush Tip Image (.png, .jpg, .webp, .bmp)",
    filter_label: "Image Files",
    extensions: EXT_IMAGE,
    default_name: "tip.png",
    android_id: 18,
    java_const: "KIND_OPEN_BRUSH_TIP_IMAGE",
};
const SPEC_OPEN_BRUSH_GRAIN_IMAGE: DialogSpec = DialogSpec {
    kind: DialogKind::OpenBrushGrainImage,
    mode: DialogMode::OpenFile,
    title: "Load Custom Brush Grain Image (.png, .jpg, .webp, .bmp)",
    filter_label: "Image Files",
    extensions: EXT_IMAGE,
    default_name: "grain.png",
    android_id: 19,
    java_const: "KIND_OPEN_BRUSH_GRAIN_IMAGE",
};
const SPEC_OPEN_CANVAS_BG_TEXTURE: DialogSpec = DialogSpec {
    kind: DialogKind::OpenCanvasBgTexture,
    mode: DialogMode::OpenFile,
    title: "Load Canvas Background Texture (.png, .jpg, .webp, .bmp)",
    filter_label: "Image Files",
    extensions: EXT_IMAGE,
    default_name: "bg_texture.png",
    android_id: 20,
    java_const: "KIND_OPEN_CANVAS_BG_TEXTURE",
};
const SPEC_OPEN_FONT_FILE: DialogSpec = DialogSpec {
    kind: DialogKind::OpenFontFile,
    mode: DialogMode::OpenFile,
    title: "Open Font (.ttf, .otf, .ttc, .otc)",
    filter_label: "Font Files",
    extensions: EXT_FONT,
    default_name: "font.ttf",
    android_id: 21,
    java_const: "KIND_OPEN_FONT_FILE",
};
const SPEC_SAVE_BRUSH: DialogSpec = DialogSpec {
    kind: DialogKind::SaveBrush,
    mode: DialogMode::SaveFile,
    title: "Export Brush (.slopbrush, .brush)",
    filter_label: "Brush Export",
    extensions: EXT_SAVE_BRUSH,
    default_name: "brush.slopbrush",
    android_id: 22,
    java_const: "KIND_SAVE_BRUSH",
};
const SPEC_SAVE_BRUSH_PACK: DialogSpec = DialogSpec {
    kind: DialogKind::SaveBrushPack,
    mode: DialogMode::SaveFile,
    title: "Export Brush Pack (.slopbrush, .brushset)",
    filter_label: "Brush Pack Export",
    extensions: EXT_SAVE_BRUSH_PACK,
    default_name: "brushes.slopbrush",
    android_id: 23,
    java_const: "KIND_SAVE_BRUSH_PACK",
};
const SPEC_OPEN_REF_PANEL: DialogSpec = DialogSpec {
    kind: DialogKind::OpenRefPanel,
    mode: DialogMode::OpenFile,
    title: "Open Reference Board (.sloppanel)",
    filter_label: "Reference Board",
    extensions: EXT_SLOPPANEL,
    default_name: "board.sloppanel",
    android_id: 24,
    java_const: "KIND_OPEN_REF_PANEL",
};
const SPEC_SAVE_REF_PANEL: DialogSpec = DialogSpec {
    kind: DialogKind::SaveRefPanel,
    mode: DialogMode::SaveFile,
    title: "Save Reference Board (.sloppanel)",
    filter_label: "Reference Board",
    extensions: EXT_SLOPPANEL,
    default_name: "board.sloppanel",
    android_id: 25,
    java_const: "KIND_SAVE_REF_PANEL",
};
const SPEC_SAVE_TIMELAPSE_MP4: DialogSpec = DialogSpec {
    kind: DialogKind::SaveTimelapseMp4,
    mode: DialogMode::SaveFile,
    title: "Export Timelapse MP4",
    filter_label: "MP4 Video",
    extensions: EXT_MP4,
    default_name: "timelapse.mp4",
    android_id: 26,
    java_const: "KIND_SAVE_TIMELAPSE_MP4",
};
const SPEC_SAVE_TIMELAPSE_GIF: DialogSpec = DialogSpec {
    kind: DialogKind::SaveTimelapseGif,
    mode: DialogMode::SaveFile,
    title: "Export Timelapse GIF",
    filter_label: "GIF Animation",
    extensions: EXT_GIF,
    default_name: "timelapse.gif",
    android_id: 27,
    java_const: "KIND_SAVE_TIMELAPSE_GIF",
};

/// Validation error returned when a picked file/directory fails the [`DialogSpec`] contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogPathError {
    ExpectedDirectory {
        kind: DialogKind,
        path: PathBuf,
    },
    InvalidExtension {
        kind: DialogKind,
        path: PathBuf,
        expected: &'static [&'static str],
    },
}

impl fmt::Display for DialogPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExpectedDirectory { kind, path } => write!(
                f,
                "Expected a folder for '{}', got '{}'",
                kind.spec().title,
                path.display()
            ),
            Self::InvalidExtension {
                kind,
                path,
                expected,
            } => {
                let got = path
                    .extension()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("<none>");
                write!(
                    f,
                    "Unsupported file type '.{got}' for '{}' (expected .{})",
                    kind.spec().title,
                    expected.join(", .")
                )
            }
        }
    }
}

impl std::error::Error for DialogPathError {}

impl DialogKind {
    /// Returns the single-source [`DialogSpec`] metadata for this dialog kind.
    #[must_use]
    pub const fn spec(self) -> &'static DialogSpec {
        match self {
            Self::OpenBrush => &SPEC_OPEN_BRUSH,
            Self::PickBrushDir => &SPEC_PICK_BRUSH_DIR,
            Self::OpenPsd => &SPEC_OPEN_PSD,
            Self::SavePsd => &SPEC_SAVE_PSD,
            Self::OpenSlop => &SPEC_OPEN_SLOP,
            Self::SaveSlop => &SPEC_SAVE_SLOP,
            Self::ExportLayersZip => &SPEC_EXPORT_LAYERS_ZIP,
            Self::OpenModel3d => &SPEC_OPEN_MODEL_3D,
            Self::PickAnimDir => &SPEC_PICK_ANIM_DIR,
            Self::ImportCanvasImage => &SPEC_IMPORT_CANVAS_IMAGE,
            Self::OpenReferenceImage => &SPEC_OPEN_REFERENCE_IMAGE,
            Self::SavePng => &SPEC_SAVE_PNG,
            Self::OpenAseprite => &SPEC_OPEN_ASEPRITE,
            Self::Open3dSlop => &SPEC_OPEN_3DSLOP,
            Self::Save3dSlop => &SPEC_SAVE_3DSLOP,
            Self::New3dSlopModel => &SPEC_NEW_3DSLOP_MODEL,
            Self::SaveGif => &SPEC_SAVE_GIF,
            Self::Save3dRenderPng => &SPEC_SAVE_3D_RENDER_PNG,
            Self::OpenBrushTipImage => &SPEC_OPEN_BRUSH_TIP_IMAGE,
            Self::OpenBrushGrainImage => &SPEC_OPEN_BRUSH_GRAIN_IMAGE,
            Self::OpenCanvasBgTexture => &SPEC_OPEN_CANVAS_BG_TEXTURE,
            Self::OpenFontFile => &SPEC_OPEN_FONT_FILE,
            Self::SaveBrush => &SPEC_SAVE_BRUSH,
            Self::SaveBrushPack => &SPEC_SAVE_BRUSH_PACK,
            Self::OpenRefPanel => &SPEC_OPEN_REF_PANEL,
            Self::SaveRefPanel => &SPEC_SAVE_REF_PANEL,
            Self::SaveTimelapseMp4 => &SPEC_SAVE_TIMELAPSE_MP4,
            Self::SaveTimelapseGif => &SPEC_SAVE_TIMELAPSE_GIF,
        }
    }

    /// Maps an Android SAF integer request ID back to its [`DialogKind`].
    #[must_use]
    pub fn from_android_id(id: i32) -> Option<Self> {
        ALL_DIALOG_KINDS
            .iter()
            .copied()
            .find(|k| k.spec().android_id == id)
    }

    /// Checks whether `path`'s extension matches this dialog's allowed file extensions
    /// (always `false` for directory pickers).
    #[must_use]
    pub fn matches_extension(self, path: &Path) -> bool {
        let spec = self.spec();
        if spec.mode == DialogMode::Directory || spec.extensions.is_empty() {
            return false;
        }
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            return false;
        };
        spec.extensions
            .iter()
            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
    }

    /// Validates a picked native or in-app dialog path against the spec.
    /// For `SaveFile`, appends the primary extension when none was provided, and rejects
    /// explicit mismatched extensions (e.g. `.txt` for `.slop`).
    pub fn validate_picked_path(self, path: PathBuf) -> Result<PathBuf, DialogPathError> {
        let spec = self.spec();
        match spec.mode {
            DialogMode::Directory => {
                if path.is_dir() {
                    Ok(path)
                } else {
                    Err(DialogPathError::ExpectedDirectory { kind: self, path })
                }
            }
            DialogMode::OpenFile => {
                if self.matches_extension(&path) {
                    Ok(path)
                } else {
                    Err(DialogPathError::InvalidExtension {
                        kind: self,
                        path,
                        expected: spec.extensions,
                    })
                }
            }
            DialogMode::SaveFile => {
                if path.extension().is_none()
                    && let Some(primary) = spec.extensions.first()
                {
                    return Ok(path.with_extension(primary));
                }
                if self.matches_extension(&path) {
                    Ok(path)
                } else {
                    Err(DialogPathError::InvalidExtension {
                        kind: self,
                        path,
                        expected: spec.extensions,
                    })
                }
            }
        }
    }
}

/// Asynchronous handle for an in-flight OS file dialog running on a worker thread.
pub struct PendingDialog {
    pub kind: DialogKind,
    rx: Receiver<Result<Option<PathBuf>, String>>,
}

impl PendingDialog {
    /// Spawns a native OS file picker dialog on a background thread so UI rendering never stalls.
    #[must_use]
    pub fn spawn(kind: DialogKind, default_name: &str) -> Self {
        let (tx, rx) = mpsc::channel();
        let default = default_name.to_string();
        thread::spawn(move || {
            let res = run_native_dialog(kind, &default);
            let _ = tx.send(res);
        });
        Self { kind, rx }
    }

    /// Non-blocking poll; returns `Some(result)` when the user confirms or cancels the dialog.
    pub fn try_recv(&self) -> Option<Result<Option<PathBuf>, String>> {
        self.rx.try_recv().ok()
    }

    #[cfg(test)]
    pub(crate) fn resolved_for_test(
        kind: DialogKind,
        result: Result<Option<PathBuf>, String>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(result);
        Self { kind, rx }
    }
}

fn run_native_dialog(kind: DialogKind, default_name: &str) -> Result<Option<PathBuf>, String> {
    #[cfg(target_os = "linux")]
    {
        run_linux_dialog(kind, default_name)
    }
    #[cfg(target_os = "windows")]
    {
        run_windows_dialog(kind, default_name)
    }
    #[cfg(target_os = "macos")]
    {
        run_macos_dialog(kind, default_name)
    }
    #[cfg(target_os = "android")]
    {
        crate::mobile_stubs::run_android_native_dialog(kind, default_name)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android"
    )))]
    {
        let _ = (kind, default_name);
        Err(
            "Native file explorer is unavailable on this platform; use drag & drop or path bar."
                .to_string(),
        )
    }
}

#[cfg(target_os = "linux")]
fn run_linux_dialog(kind: DialogKind, default_name: &str) -> Result<Option<PathBuf>, String> {
    let mut last_failure: Option<String> = None;

    // 1. Try zenity / qarma (GTK/Qt native XDG portal-backed pickers).
    let z_args = zenity_args(kind, default_name);
    for bin in ["zenity", "qarma"] {
        match Command::new(bin).args(&z_args).output() {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                return Ok((!text.is_empty()).then(|| PathBuf::from(text)));
            }
            // Exit status 1 = user clicked Cancel cleanly.
            Ok(output) if output.status.code() == Some(1) => return Ok(None),
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                last_failure = Some(if stderr.is_empty() {
                    format!("{bin} failed (exit {:?})", output.status.code())
                } else {
                    format!("{bin} failed: {stderr}")
                });
            }
            Err(_) => {}
        }
    }

    // 2. Fallback to KDE `kdialog`.
    let k_args = kdialog_args(kind, default_name);
    match Command::new("kdialog").args(&k_args).output() {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Ok((!text.is_empty()).then(|| PathBuf::from(text)));
        }
        Ok(output) if output.status.code() == Some(1) => return Ok(None),
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            last_failure = Some(if stderr.is_empty() {
                format!("kdialog failed (exit {:?})", output.status.code())
            } else {
                format!("kdialog failed: {stderr}")
            });
        }
        Err(_) => {}
    }

    Err(last_failure.unwrap_or_else(|| {
        "No native file picker (`zenity`, `qarma`, or `kdialog`) found on PATH; drag & drop or use path box.".to_string()
    }))
}

#[cfg(any(not(any(target_os = "android", target_os = "ios")), test))]
fn resolved_default_name<'a>(spec: &'static DialogSpec, default_name: &'a str) -> &'a str {
    let trimmed = default_name.trim();
    if trimmed.is_empty() {
        spec.default_name
    } else {
        trimmed
    }
}

#[cfg(any(target_os = "linux", test))]
fn zenity_args(kind: DialogKind, default_name: &str) -> Vec<String> {
    let spec = kind.spec();
    let mut args = vec!["--file-selection".to_string()];
    match spec.mode {
        DialogMode::Directory => {
            args.push("--directory".to_string());
            args.push(format!("--title={}", spec.title));
        }
        DialogMode::OpenFile => {
            args.push(format!("--title={}", spec.title));
            args.push(zenity_filter_arg(spec));
            args.push("--file-filter=All files | *".to_string());
        }
        DialogMode::SaveFile => {
            args.push("--save".to_string());
            args.push("--confirm-overwrite".to_string());
            args.push(format!("--title={}", spec.title));
            args.push(format!(
                "--filename={}",
                resolved_default_name(spec, default_name)
            ));
            args.push(zenity_filter_arg(spec));
        }
    }
    args
}

#[cfg(any(target_os = "linux", test))]
fn zenity_filter_arg(spec: &DialogSpec) -> String {
    let dots: Vec<String> = spec.extensions.iter().map(|e| format!("*.{e}")).collect();
    let mut patterns = Vec::with_capacity(spec.extensions.len() * 2);
    for ext in spec.extensions {
        patterns.push(format!("*.{ext}"));
    }
    for ext in spec.extensions {
        patterns.push(format!("*.{}", ext.to_ascii_uppercase()));
    }
    format!(
        "--file-filter={} ({}) | {}",
        spec.filter_label,
        dots.join(", "),
        patterns.join(" ")
    )
}

#[cfg(any(target_os = "linux", test))]
fn kdialog_args(kind: DialogKind, default_name: &str) -> Vec<String> {
    let spec = kind.spec();
    let kfilter = || {
        let patterns: Vec<String> = spec.extensions.iter().map(|e| format!("*.{e}")).collect();
        format!("{}|{}", patterns.join(" "), spec.filter_label)
    };
    match spec.mode {
        DialogMode::Directory => vec![
            "--getexistingdirectory".into(),
            ".".into(),
            "--title".into(),
            spec.title.into(),
        ],
        DialogMode::OpenFile => vec![
            "--getopenfilename".into(),
            ".".into(),
            kfilter(),
            "--title".into(),
            spec.title.into(),
        ],
        DialogMode::SaveFile => vec![
            "--getsavefilename".into(),
            resolved_default_name(spec, default_name).into(),
            kfilter(),
            "--title".into(),
            spec.title.into(),
        ],
    }
}

/// Escapes text for insertion inside a PowerShell single-quoted literal `'...'`.
/// Strips NUL/CR/LF and Unicode smart single-quotes, doubles ASCII `'`, and neutralizes
/// `$`/backticks by ensuring callers only use single-quoted context alongside stripped control chars.
#[cfg(any(target_os = "windows", test))]
fn escape_powershell_single_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\0' | '\r' | '\n' => out.push(' '),
            // PowerShell treats Unicode curly single quotes as single-quote string terminators.
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\'' => out.push_str("''"),
            _ => out.push(ch),
        }
    }
    out
}

/// Encodes arbitrary UTF-8 bytes to Base64 (RFC 4648) so untrusted strings (`default_name`)
/// are passed into PowerShell as `[Convert]::FromBase64String('...')` without ever entering
/// PowerShell lexing/interpolation.
#[cfg(any(target_os = "windows", test))]
fn encode_base64_utf8(input: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) & 0x3F] as char);
        out.push(TABLE[(triple >> 12) & 0x3F] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) & 0x3F] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[triple & 0x3F] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn sanitize_filename_for_dialog(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '\0' | '\r' | '\n'))
        .collect()
}

#[cfg(any(target_os = "windows", test))]
fn powershell_script(kind: DialogKind, default_name: &str) -> String {
    let spec = kind.spec();
    let title = escape_powershell_single_quoted(spec.title);
    if spec.mode == DialogMode::Directory {
        return format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = '{title}'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.SelectedPath }}"
        );
    }

    let patterns: Vec<String> = spec.extensions.iter().map(|e| format!("*.{e}")).collect();
    let semi = patterns.join(";");
    let filter = escape_powershell_single_quoted(&format!(
        "{} ({semi})|{semi}|All files (*.*)|*.*",
        spec.filter_label
    ));

    match spec.mode {
        DialogMode::OpenFile => format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Title = '{title}'; $d.Filter = '{filter}'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ),
        DialogMode::SaveFile => {
            let clean_default =
                sanitize_filename_for_dialog(resolved_default_name(spec, default_name));
            let b64 = encode_base64_utf8(&clean_default);
            format!(
                "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.Title = '{title}'; $d.FileName = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{b64}')); $d.Filter = '{filter}'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
            )
        }
        DialogMode::Directory => unreachable_dir_handled_above(),
    }
}

#[cfg(any(target_os = "windows", test))]
fn unreachable_dir_handled_above() -> String {
    String::new()
}

#[cfg(target_os = "windows")]
fn run_windows_dialog(kind: DialogKind, default_name: &str) -> Result<Option<PathBuf>, String> {
    let script = powershell_script(kind, default_name);
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script])
        .output()
        .map_err(|e| format!("failed to launch Windows file dialog: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!(
                "Windows file dialog failed (exit {:?})",
                output.status.code()
            )
        } else {
            format!("Windows file dialog failed: {stderr}")
        });
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!path.is_empty()).then(|| PathBuf::from(path)))
}

/// Escapes backslashes, double quotes, tabs, and newlines for an AppleScript `"..."` literal.
#[cfg(any(target_os = "macos", test))]
fn escape_applescript_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\0' => {}
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn applescript_script(kind: DialogKind, default_name: &str) -> String {
    let spec = kind.spec();
    let prompt = escape_applescript_string(spec.title);
    match spec.mode {
        DialogMode::Directory => {
            format!("POSIX path of (choose folder with prompt \"{prompt}\")")
        }
        DialogMode::OpenFile => {
            format!("POSIX path of (choose file with prompt \"{prompt}\")")
        }
        DialogMode::SaveFile => {
            let def = escape_applescript_string(resolved_default_name(spec, default_name));
            format!(
                "POSIX path of (choose file name with prompt \"{prompt}\" default name \"{def}\")"
            )
        }
    }
}

/// AppleScript throws error `-128` ("User canceled.") when Cancel is clicked; all other
/// non-zero exit statuses represent execution/dialog failures.
#[cfg(any(target_os = "macos", test))]
fn is_applescript_user_cancel(stderr: &str) -> bool {
    stderr.contains("-128") || stderr.contains("User canceled")
}

#[cfg(target_os = "macos")]
fn run_macos_dialog(kind: DialogKind, default_name: &str) -> Result<Option<PathBuf>, String> {
    let script = applescript_script(kind, default_name);
    let output = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("failed to launch macOS file dialog: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_applescript_user_cancel(&stderr) {
            return Ok(None);
        }
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            format!("macOS file dialog failed (exit {:?})", output.status.code())
        } else {
            format!("macOS file dialog failed: {msg}")
        });
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!path.is_empty()).then(|| PathBuf::from(path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_dialog_kinds_table_is_complete_and_renders_all_platforms() {
        let mut seen_ids = HashSet::new();
        let mut seen_consts = HashSet::new();

        for kind in ALL_DIALOG_KINDS {
            let spec = kind.spec();
            assert_eq!(spec.kind, kind);
            assert!(!spec.title.is_empty(), "{kind:?} missing title");
            assert!(!spec.filter_label.is_empty(), "{kind:?} missing filter");
            assert!(!spec.java_const.is_empty(), "{kind:?} missing java_const");
            assert!(
                seen_ids.insert(spec.android_id),
                "duplicate android_id {} on {kind:?}",
                spec.android_id
            );
            assert!(
                seen_consts.insert(spec.java_const),
                "duplicate java_const {} on {kind:?}",
                spec.java_const
            );
            assert_eq!(DialogKind::from_android_id(spec.android_id), Some(kind));

            match spec.mode {
                DialogMode::Directory => {
                    assert!(
                        spec.extensions.is_empty(),
                        "{kind:?} dir should have no exts"
                    );
                }
                DialogMode::OpenFile | DialogMode::SaveFile => {
                    assert!(
                        !spec.extensions.is_empty(),
                        "{kind:?} file dialog missing extensions"
                    );
                    assert!(
                        !spec.default_name.is_empty(),
                        "{kind:?} file dialog missing default_name"
                    );
                }
            }

            let z = zenity_args(kind, "custom_name");
            assert!(z.iter().any(|a| a.starts_with("--title=")));
            let k = kdialog_args(kind, "custom_name");
            assert!(!k.is_empty());
            let ps = powershell_script(kind, "custom_name");
            assert!(ps.contains("System.Windows.Forms"));
            let apple = applescript_script(kind, "custom_name");
            assert!(apple.contains("POSIX path of"));

            match spec.mode {
                DialogMode::Directory => {
                    assert!(z.contains(&"--directory".to_string()));
                    assert!(k.contains(&"--getexistingdirectory".to_string()));
                    assert!(ps.contains("FolderBrowserDialog"));
                    assert!(apple.contains("choose folder"));
                }
                DialogMode::OpenFile => {
                    assert!(z.iter().any(|a| a.starts_with("--file-filter=")));
                    assert!(k.contains(&"--getopenfilename".to_string()));
                    assert!(ps.contains("OpenFileDialog"));
                    assert!(apple.contains("choose file with prompt"));
                }
                DialogMode::SaveFile => {
                    assert!(z.contains(&"--save".to_string()));
                    assert!(k.contains(&"--getsavefilename".to_string()));
                    assert!(ps.contains("SaveFileDialog"));
                    assert!(apple.contains("choose file name with prompt"));
                }
            }
        }
        assert_eq!(seen_ids.len(), ALL_DIALOG_KINDS.len());
    }

    #[test]
    fn extension_validation_matches_and_rejects_all_kinds() {
        let tmp = std::env::temp_dir().join("sloppaint_dialog_spec_dir_test");
        let _ = std::fs::create_dir_all(&tmp);

        for kind in ALL_DIALOG_KINDS {
            let spec = kind.spec();
            match spec.mode {
                DialogMode::Directory => {
                    assert!(!kind.matches_extension(Path::new("anything.slop")));
                    assert!(kind.validate_picked_path(tmp.clone()).is_ok());
                    assert!(matches!(
                        kind.validate_picked_path(tmp.join("not_a_dir.slop")),
                        Err(DialogPathError::ExpectedDirectory { .. })
                    ));
                }
                DialogMode::OpenFile => {
                    for ext in spec.extensions {
                        let lower = PathBuf::from(format!("sample.{ext}"));
                        let upper = PathBuf::from(format!("SAMPLE.{}", ext.to_ascii_uppercase()));
                        assert!(kind.matches_extension(&lower), "{kind:?} failed {ext}");
                        assert!(
                            kind.matches_extension(&upper),
                            "{kind:?} failed {ext} upper"
                        );
                        assert!(kind.validate_picked_path(lower).is_ok());
                    }
                    let bogus = PathBuf::from("malicious.txt");
                    assert!(!kind.matches_extension(&bogus));
                    assert!(matches!(
                        kind.validate_picked_path(bogus),
                        Err(DialogPathError::InvalidExtension { .. })
                    ));
                }
                DialogMode::SaveFile => {
                    let primary = spec.extensions[0];
                    let valid = PathBuf::from(format!("out.{primary}"));
                    assert_eq!(kind.validate_picked_path(valid.clone()).unwrap(), valid);

                    // Save without an extension appends the primary extension cleanly.
                    let bare = PathBuf::from("untitled_save");
                    assert_eq!(
                        kind.validate_picked_path(bare).unwrap(),
                        PathBuf::from(format!("untitled_save.{primary}"))
                    );

                    // Explicit wrong extension is rejected cleanly.
                    assert!(matches!(
                        kind.validate_picked_path(PathBuf::from("wrong.txt")),
                        Err(DialogPathError::InvalidExtension { .. })
                    ));
                }
            }
        }
    }

    #[test]
    fn escaping_and_error_classification_handle_injection_inputs() {
        // AppleScript escaping: backslash, double quote, tabs, newlines, NUL.
        let nasty = "foo\\\"bar\nbaz\r\t\0";
        let escaped = escape_applescript_string(nasty);
        assert_eq!(escaped, "foo\\\\\\\"bar\\nbaz\\r\\t");

        let apple = applescript_script(DialogKind::SavePsd, "a\"b\\c.psd");
        assert!(apple.contains("default name \"a\\\"b\\\\c.psd\""));

        assert!(is_applescript_user_cancel(
            "execution error: User canceled. (-128)"
        ));
        assert!(!is_applescript_user_cancel(
            "syntax error: Expected expression (-2741)"
        ));

        // PowerShell: single quote doubling, smart quotes, no raw $HOME/backtick/newline leak.
        let ps_escaped = escape_powershell_single_quoted("o'hare\u{2019}s\nline\0");
        assert_eq!(ps_escaped, "o''hare''s line ");

        let ps_nasty = powershell_script(DialogKind::SaveSlop, "art'$HOME`evil\n.slop");
        assert!(!ps_nasty.contains("$HOME"));
        assert!(!ps_nasty.contains('`'));
        assert!(!ps_nasty.contains('\n'));
        assert!(ps_nasty.contains("FromBase64String"));
    }

    #[test]
    fn java_android_dialog_constants_match_rust_spec_one_to_one() {
        let java_src =
            include_str!("../../../android/src/com/sloppaint/app/SlopPaintActivity.java");

        let mut java_consts: Vec<(String, i32)> = Vec::new();
        for line in java_src.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("private static final int KIND_") {
                let (name_part, val_part) = rest.split_once('=').expect("constant initializer");
                let val_str = val_part.trim().trim_end_matches(';').trim();
                let id: i32 = val_str.parse().expect("integer KIND_* ID");
                java_consts.push((format!("KIND_{}", name_part.trim()), id));
            }
        }

        assert_eq!(
            java_consts.len(),
            ALL_DIALOG_KINDS.len(),
            "Java KIND_* count ({}) drifted from Rust ALL_DIALOG_KINDS ({})",
            java_consts.len(),
            ALL_DIALOG_KINDS.len()
        );

        let max_expected = ALL_DIALOG_KINDS
            .iter()
            .map(|k| k.spec().android_id)
            .max()
            .unwrap_or(0);
        let max_expected_name = ALL_DIALOG_KINDS
            .iter()
            .find(|k| k.spec().android_id == max_expected)
            .map(|k| k.spec().java_const)
            .unwrap_or("");
        assert!(
            java_src.contains(&format!("MAX_DIALOG_KIND = {max_expected}"))
                || java_src.contains(&format!("MAX_DIALOG_KIND = {max_expected_name}")),
            "SlopPaintActivity.java MAX_DIALOG_KIND must match max android_id ({max_expected})"
        );

        for kind in ALL_DIALOG_KINDS {
            let spec = kind.spec();
            let found = java_consts
                .iter()
                .find(|(name, _)| name == spec.java_const)
                .unwrap_or_else(|| {
                    panic!("Missing Java constant {} for {kind:?}", spec.java_const)
                });
            assert_eq!(
                found.1, spec.android_id,
                "Java constant {}={} does not match Rust {} android_id={}",
                found.0, found.1, spec.java_const, spec.android_id
            );
            assert!(
                java_src.contains(&format!("case {}:", spec.java_const)),
                "SlopPaintActivity.java must switch/dispatch on {}",
                spec.java_const
            );
        }
    }
}
