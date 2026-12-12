//! Non-blocking cross-platform native file explorer dialogs (Linux `zenity`/`kdialog`/`qarma`,
//! Windows PowerShell WinForms, macOS `osascript`) without external C dependencies.

use std::path::PathBuf;
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;

/// Specific native file picker request kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// Import an image file (`.png`, `.jpg`, `.jpeg`, `.webp`) onto a canvas raster layer.
    ImportCanvasImage,
    /// Open an image file (`.png`, `.jpg`, `.jpeg`, `.webp`) into the Reference panel.
    OpenReferenceImage,
    /// Open an image file (`.png`, `.jpg`, `.jpeg`, `.webp`, `.bmp`) as the tiled
    /// canvas background texture.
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
    // 1. Try zenity / qarma (GTK/Qt native XDG portal-backed pickers on Ubuntu, Arch, GNOME, etc.).
    for bin in ["zenity", "qarma"] {
        let args = zenity_args(kind, default_name);
        if let Ok(output) = Command::new(bin).args(&args).output() {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                return Ok((!text.is_empty()).then(|| PathBuf::from(text)));
            }
            // Exit status 1 = user clicked Cancel cleanly.
            if output.status.code() == Some(1) {
                return Ok(None);
            }
        }
    }

    // 2. Fallback to KDE `kdialog`.
    let k_args = kdialog_args(kind, default_name);
    if let Ok(output) = Command::new("kdialog").args(&k_args).output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Ok((!text.is_empty()).then(|| PathBuf::from(text)));
        }
        if output.status.code() == Some(1) {
            return Ok(None);
        }
    }

    Err("No native file picker (`zenity`, `qarma`, or `kdialog`) found on PATH; drag & drop or use path box.".to_string())
}

#[cfg(any(target_os = "linux", test))]
fn zenity_args(kind: DialogKind, default_name: &str) -> Vec<String> {
    let mut args = vec!["--file-selection".to_string()];
    match kind {
        DialogKind::OpenBrush => {
            args.push("--title=Import Brush (.abr, .sut, .brush, .brushset)".to_string());
            args.push(
                "--file-filter=Brush Files (*.abr, *.sut, *.brush, *.brushset) | *.abr *.sut *.brush *.brushset *.ABR *.SUT *.BRUSH *.BRUSHSET".to_string(),
            );
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::OpenBrushTipImage | DialogKind::OpenBrushGrainImage => {
            let title = if kind == DialogKind::OpenBrushTipImage {
                "--title=Load Custom Brush Tip Image (.png, .jpg, .webp, .bmp)"
            } else {
                "--title=Load Custom Brush Grain Image (.png, .jpg, .webp, .bmp)"
            };
            args.push(title.to_string());
            args.push(
                "--file-filter=Image Files (*.png, *.jpg, *.jpeg, *.webp, *.bmp) | *.png *.jpg *.jpeg *.webp *.bmp *.PNG *.JPG *.JPEG *.WEBP *.BMP".to_string(),
            );
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::PickBrushDir => {
            args.push("--directory".to_string());
            args.push("--title=Select Procreate Brush Folder".to_string());
        }
        DialogKind::OpenPsd => {
            args.push("--title=Open Photoshop PSD".to_string());
            args.push("--file-filter=Photoshop PSD (*.psd) | *.psd *.PSD".to_string());
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::SavePsd => {
            args.push("--save".to_string());
            args.push("--confirm-overwrite".to_string());
            args.push("--title=Export Photoshop PSD".to_string());
            args.push(format!("--filename={default_name}"));
            args.push("--file-filter=Photoshop PSD (*.psd) | *.psd *.PSD".to_string());
        }
        DialogKind::SavePng => {
            args.push("--save".to_string());
            args.push("--confirm-overwrite".to_string());
            args.push("--title=Export Flattened PNG".to_string());
            args.push(format!("--filename={default_name}"));
            args.push("--file-filter=PNG Image (*.png) | *.png *.PNG".to_string());
        }
        DialogKind::OpenAseprite => {
            args.push("--title=Import Aseprite (.aseprite, .ase)".to_string());
            args.push("--file-filter=Aseprite (*.aseprite, *.ase, *.aesprite) | *.aseprite *.ase *.aesprite *.ASEPRITE *.ASE".to_string());
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::OpenSlop => {
            args.push("--title=Open sloppaint Project (.slop)".to_string());
            args.push("--file-filter=sloppaint Project (*.slop) | *.slop *.SLOP".to_string());
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::SaveSlop => {
            args.push("--save".to_string());
            args.push("--confirm-overwrite".to_string());
            args.push("--title=Save sloppaint Project (.slop)".to_string());
            args.push(format!("--filename={default_name}"));
            args.push("--file-filter=sloppaint Project (*.slop) | *.slop *.SLOP".to_string());
        }
        DialogKind::ExportLayersZip => {
            args.push("--save".to_string());
            args.push("--confirm-overwrite".to_string());
            args.push("--title=Export Layers as ZIP Archive".to_string());
            args.push(format!("--filename={default_name}"));
            args.push("--file-filter=ZIP Archive (*.zip) | *.zip *.ZIP".to_string());
        }
        DialogKind::OpenModel3d | DialogKind::New3dSlopModel => {
            args.push("--title=Import 3D Model (.obj, .fbx)".to_string());
            args.push(
                "--file-filter=3D Models (*.obj, *.fbx) | *.obj *.fbx *.OBJ *.FBX".to_string(),
            );
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::Open3dSlop => {
            args.push("--title=Open 3D Texture Paint Project (.3dslop)".to_string());
            args.push(
                "--file-filter=3D sloppaint Project (*.3dslop) | *.3dslop *.3DSLOP".to_string(),
            );
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::Save3dSlop => {
            args.push("--save".to_string());
            args.push("--confirm-overwrite".to_string());
            args.push("--title=Save 3D Texture Paint Project (.3dslop)".to_string());
            args.push(format!("--filename={default_name}"));
            args.push(
                "--file-filter=3D sloppaint Project (*.3dslop) | *.3dslop *.3DSLOP".to_string(),
            );
        }
        DialogKind::SaveGif => {
            args.push("--save".to_string());
            args.push("--confirm-overwrite".to_string());
            args.push("--title=Export 3D Turntable GIF".to_string());
            args.push(format!("--filename={default_name}"));
            args.push("--file-filter=GIF Animation (*.gif) | *.gif *.GIF".to_string());
        }
        DialogKind::Save3dRenderPng => {
            args.push("--save".to_string());
            args.push("--confirm-overwrite".to_string());
            args.push("--title=Export 3D Render PNG".to_string());
            args.push(format!("--filename={default_name}"));
            args.push("--file-filter=PNG Image (*.png) | *.png *.PNG".to_string());
        }
        DialogKind::PickAnimDir => {
            args.push("--directory".to_string());
            args.push("--title=Choose Animation Export Folder".to_string());
        }
        DialogKind::ImportCanvasImage | DialogKind::OpenReferenceImage => {
            let title = if kind == DialogKind::ImportCanvasImage {
                "--title=Import Image to Canvas (.png, .jpg)"
            } else {
                "--title=Open Reference Image (.png, .jpg)"
            };
            args.push(title.to_string());
            args.push("--file-filter=Image Files (*.png, *.jpg, *.jpeg) | *.png *.jpg *.jpeg *.PNG *.JPG *.JPEG".to_string());
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::OpenCanvasBgTexture => {
            args.push(
                "--title=Load Canvas Background Texture (.png, .jpg, .webp, .bmp)".to_string(),
            );
            args.push(
                "--file-filter=Image Files (*.png, *.jpg, *.jpeg, *.webp, *.bmp) | *.png *.jpg *.jpeg *.webp *.bmp *.PNG *.JPG *.JPEG *.WEBP *.BMP".to_string(),
            );
            args.push("--file-filter=All files | *".to_string());
        }
        DialogKind::OpenFontFile => {
            args.push("--title=Open Font (.ttf, .otf, .ttc, .otc)".to_string());
            args.push(
                "--file-filter=Font Files (*.ttf, *.otf, *.ttc, *.otc) | *.ttf *.otf *.ttc *.otc *.TTF *.OTF *.TTC *.OTC".to_string(),
            );
            args.push("--file-filter=All files | *".to_string());
        }
    }
    args
}

#[cfg(any(target_os = "linux", test))]
fn kdialog_args(kind: DialogKind, default_name: &str) -> Vec<String> {
    match kind {
        DialogKind::OpenBrush => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.abr *.sut *.brush *.brushset|Brush Files".into(),
        ],
        DialogKind::OpenBrushTipImage | DialogKind::OpenBrushGrainImage => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.png *.jpg *.jpeg *.webp *.bmp|Image Files".into(),
        ],
        DialogKind::PickBrushDir | DialogKind::PickAnimDir => {
            vec!["--getexistingdirectory".into(), ".".into()]
        }
        DialogKind::OpenPsd => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.psd|Photoshop Document".into(),
        ],
        DialogKind::SavePsd => vec![
            "--getsavefilename".into(),
            default_name.into(),
            "*.psd|Photoshop Document".into(),
        ],
        DialogKind::SavePng => vec![
            "--getsavefilename".into(),
            default_name.into(),
            "*.png|PNG Image".into(),
        ],
        DialogKind::OpenAseprite => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.aseprite *.ase *.aesprite|Aseprite Sprite".into(),
        ],
        DialogKind::OpenSlop => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.slop|sloppaint Project".into(),
        ],
        DialogKind::SaveSlop => vec![
            "--getsavefilename".into(),
            default_name.into(),
            "*.slop|sloppaint Project".into(),
        ],
        DialogKind::ExportLayersZip => vec![
            "--getsavefilename".into(),
            default_name.into(),
            "*.zip|ZIP Archive".into(),
        ],
        DialogKind::OpenModel3d | DialogKind::New3dSlopModel => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.obj *.fbx|3D Model Files".into(),
        ],
        DialogKind::Open3dSlop => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.3dslop|3D sloppaint Project".into(),
        ],
        DialogKind::Save3dSlop => vec![
            "--getsavefilename".into(),
            default_name.into(),
            "*.3dslop|3D sloppaint Project".into(),
        ],
        DialogKind::SaveGif => vec![
            "--getsavefilename".into(),
            default_name.into(),
            "*.gif|Animated GIF".into(),
        ],
        DialogKind::Save3dRenderPng => vec![
            "--getsavefilename".into(),
            default_name.into(),
            "*.png|PNG Image".into(),
        ],
        DialogKind::ImportCanvasImage | DialogKind::OpenReferenceImage => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.png *.jpg *.jpeg *.webp|Image Files".into(),
        ],
        DialogKind::OpenCanvasBgTexture => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.png *.jpg *.jpeg *.webp *.bmp|Image Files".into(),
        ],
        DialogKind::OpenFontFile => vec![
            "--getopenfilename".into(),
            ".".into(),
            "*.ttf *.otf *.ttc *.otc|Font Files".into(),
        ],
    }
}

#[cfg(target_os = "windows")]
fn run_windows_dialog(kind: DialogKind, default_name: &str) -> Result<Option<PathBuf>, String> {
    let escaped_default = default_name.replace('\'', "''");
    let script = match kind {
        DialogKind::OpenBrush => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Brush Files (*.abr;*.sut;*.brush;*.brushset)|*.abr;*.sut;*.brush;*.brushset|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
        DialogKind::OpenBrushTipImage | DialogKind::OpenBrushGrainImage => {
            let prompt = if kind == DialogKind::OpenBrushTipImage {
                "Load Custom Brush Tip Image"
            } else {
                "Load Custom Brush Grain Image"
            };
            format!("Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Image Files (*.png;*.jpg;*.jpeg;*.webp;*.bmp)|*.png;*.jpg;*.jpeg;*.webp;*.bmp|All files (*.*)|*.*'; $d.Title = '{prompt}'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}")
        }
        DialogKind::OpenPsd => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Photoshop PSD (*.psd)|*.psd|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
        DialogKind::SavePsd => format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.FileName = '{escaped_default}'; $d.Filter = 'Photoshop PSD (*.psd)|*.psd|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ),
        DialogKind::SavePng => format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.FileName = '{escaped_default}'; $d.Filter = 'PNG Image (*.png)|*.png|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ),
        DialogKind::OpenAseprite => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Aseprite (*.aseprite;*.ase;*.aesprite)|*.aseprite;*.ase;*.aesprite|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
        DialogKind::OpenSlop => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'sloppaint Project (*.slop)|*.slop|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
        DialogKind::SaveSlop => format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.FileName = '{escaped_default}'; $d.Filter = 'sloppaint Project (*.slop)|*.slop|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ),
        DialogKind::ExportLayersZip => format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.FileName = '{escaped_default}'; $d.Filter = 'ZIP Archive (*.zip)|*.zip|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ),
        DialogKind::OpenModel3d | DialogKind::New3dSlopModel => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = '3D Models (*.obj;*.fbx)|*.obj;*.fbx|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
        DialogKind::Open3dSlop => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = '3D sloppaint (*.3dslop)|*.3dslop|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
        DialogKind::Save3dSlop => format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.FileName = '{escaped_default}'; $d.Filter = '3D sloppaint (*.3dslop)|*.3dslop|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ),
        DialogKind::SaveGif => format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.FileName = '{escaped_default}'; $d.Filter = 'Animated GIF (*.gif)|*.gif|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ),
        DialogKind::Save3dRenderPng => format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.FileName = '{escaped_default}'; $d.Filter = 'PNG Image (*.png)|*.png|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ),
        DialogKind::PickBrushDir | DialogKind::PickAnimDir => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.SelectedPath }".to_string()
        }
        DialogKind::ImportCanvasImage | DialogKind::OpenReferenceImage => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Images (*.png;*.jpg;*.jpeg;*.webp)|*.png;*.jpg;*.jpeg;*.webp|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
        DialogKind::OpenCanvasBgTexture => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Image Files (*.png;*.jpg;*.jpeg;*.webp;*.bmp)|*.png;*.jpg;*.jpeg;*.webp;*.bmp|All files (*.*)|*.*'; $d.Title = 'Load Canvas Background Texture'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
        DialogKind::OpenFontFile => {
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Font Files (*.ttf;*.otf;*.ttc;*.otc)|*.ttf;*.otf;*.ttc;*.otc|All files (*.*)|*.*'; $d.Title = 'Open Font'; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }".to_string()
        }
    };
    let output = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", &script])
        .output()
        .map_err(|e| format!("failed to launch Windows file dialog: {e}"))?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!path.is_empty()).then(|| PathBuf::from(path)))
}

#[cfg(target_os = "macos")]
fn run_macos_dialog(kind: DialogKind, default_name: &str) -> Result<Option<PathBuf>, String> {
    let escaped_default = default_name.replace('"', "\\\"");
    let script = match kind {
        DialogKind::OpenBrush => {
            "POSIX path of (choose file with prompt \"Import Brush (.abr, .sut, .brush, .brushset)\")"
                .to_string()
        }
        DialogKind::OpenBrushTipImage | DialogKind::OpenBrushGrainImage => {
            let prompt = if kind == DialogKind::OpenBrushTipImage {
                "Load Custom Brush Tip Image"
            } else {
                "Load Custom Brush Grain Image"
            };
            format!("POSIX path of (choose file with prompt \"{prompt}\")")
        }
        DialogKind::OpenPsd => "POSIX path of (choose file with prompt \"Open PSD\")".to_string(),
        DialogKind::SavePsd => format!(
            "POSIX path of (choose file name with prompt \"Export PSD\" default name \"{escaped_default}\")"
        ),
        DialogKind::SavePng => format!(
            "POSIX path of (choose file name with prompt \"Export PNG\" default name \"{escaped_default}\")"
        ),
        DialogKind::OpenAseprite => {
            "POSIX path of (choose file with prompt \"Import Aseprite (.aseprite, .ase)\")"
                .to_string()
        }
        DialogKind::OpenSlop => {
            "POSIX path of (choose file with prompt \"Open sloppaint Project (.slop)\")"
                .to_string()
        }
        DialogKind::SaveSlop => format!(
            "POSIX path of (choose file name with prompt \"Save sloppaint Project\" default name \"{escaped_default}\")"
        ),
        DialogKind::ExportLayersZip => format!(
            "POSIX path of (choose file name with prompt \"Export Layers ZIP\" default name \"{escaped_default}\")"
        ),
        DialogKind::OpenModel3d | DialogKind::New3dSlopModel => {
            "POSIX path of (choose file with prompt \"Import 3D Model (.obj, .fbx)\")".to_string()
        }
        DialogKind::Open3dSlop => {
            "POSIX path of (choose file with prompt \"Open .3dslop Project\")".to_string()
        }
        DialogKind::Save3dSlop => format!(
            "POSIX path of (choose file name with prompt \"Save .3dslop Project\" default name \"{escaped_default}\")"
        ),
        DialogKind::SaveGif => format!(
            "POSIX path of (choose file name with prompt \"Export 3D Turntable GIF\" default name \"{escaped_default}\")"
        ),
        DialogKind::Save3dRenderPng => format!(
            "POSIX path of (choose file name with prompt \"Export 3D Render PNG\" default name \"{escaped_default}\")"
        ),
        DialogKind::PickBrushDir | DialogKind::PickAnimDir => {
            "POSIX path of (choose folder with prompt \"Select Folder\")".to_string()
        }
        DialogKind::ImportCanvasImage | DialogKind::OpenReferenceImage => {
            "POSIX path of (choose file with prompt \"Select Image (.png, .jpg, .webp)\")".to_string()
        }
        DialogKind::OpenCanvasBgTexture => {
            "POSIX path of (choose file with prompt \"Load Canvas Background Texture\")".to_string()
        }
        DialogKind::OpenFontFile => {
            "POSIX path of (choose file with prompt \"Open Font (.ttf, .otf, .ttc, .otc)\")"
                .to_string()
        }
    };
    let output = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("failed to launch macOS file dialog: {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!path.is_empty()).then(|| PathBuf::from(path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zenity_and_kdialog_args_include_expected_filters() {
        let z_brush = zenity_args(DialogKind::OpenBrush, "");
        assert!(z_brush.iter().any(|a| a.contains("*.brushset")));
        let z_save = zenity_args(DialogKind::SavePsd, "art.psd");
        assert!(z_save.contains(&"--save".to_string()));
        assert!(z_save.contains(&"--filename=art.psd".to_string()));

        let k_psd = kdialog_args(DialogKind::OpenPsd, "");
        assert!(k_psd.iter().any(|a| a.contains("*.psd")));

        let z_slop = zenity_args(DialogKind::OpenSlop, "");
        assert!(z_slop.iter().any(|a| a.contains("*.slop")));
        let z_save_slop = zenity_args(DialogKind::SaveSlop, "my.slop");
        assert!(z_save_slop.contains(&"--save".to_string()));
        assert!(z_save_slop.contains(&"--filename=my.slop".to_string()));
        let z_zip = zenity_args(DialogKind::ExportLayersZip, "layers.zip");
        assert!(z_zip.contains(&"--save".to_string()));
        assert!(z_zip.iter().any(|a| a.contains("*.zip")));

        let z_3d = zenity_args(DialogKind::OpenModel3d, "");
        assert!(
            z_3d.iter()
                .any(|a| a.contains("*.obj") && a.contains("*.fbx"))
        );

        let z_font = zenity_args(DialogKind::OpenFontFile, "");
        assert!(
            z_font
                .iter()
                .any(|a| a.contains("*.ttf") && a.contains("*.otf"))
        );
        let k_font = kdialog_args(DialogKind::OpenFontFile, "");
        assert!(k_font.iter().any(|a| a.contains("*.ttf")));
    }
}
