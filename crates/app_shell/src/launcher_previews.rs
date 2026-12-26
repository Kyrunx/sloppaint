//! Asynchronous thumbnail preview cache for `.slop` and `.3dslop` files in the launcher.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::SystemTime;

use paint_core::CanvasBackground;
use paint_pigment::{LinearRgba, linear_to_srgb};

/// Project file flavor rendered by [`generate_project_preview_rgba`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewKind {
    Slop2D,
    Slop3D,
}

struct PreviewJob {
    path: String,
    kind: PreviewKind,
    mtime: Option<SystemTime>,
    max_w: u32,
    max_h: u32,
}

struct PreviewOutput {
    path: String,
    mtime: Option<SystemTime>,
    result: Result<(u32, u32, Vec<u8>), String>,
}

enum PreviewEntry {
    Loading {
        mtime: Option<SystemTime>,
    },
    Ready {
        mtime: Option<SystemTime>,
        texture: egui::TextureHandle,
    },
    Failed {
        mtime: Option<SystemTime>,
    },
}

/// Non-blocking, `mtime`-keyed thumbnail cache shared by the home launcher.
pub struct LauncherPreviewCache {
    entries: HashMap<String, PreviewEntry>,
    job_tx: Option<mpsc::Sender<PreviewJob>>,
    out_rx: Option<mpsc::Receiver<PreviewOutput>>,
}

impl std::fmt::Debug for LauncherPreviewCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LauncherPreviewCache")
            .field("cached_entries", &self.entries.len())
            .finish()
    }
}

impl Clone for LauncherPreviewCache {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl Default for LauncherPreviewCache {
    fn default() -> Self {
        Self::new()
    }
}

impl LauncherPreviewCache {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            job_tx: None,
            out_rx: None,
        }
    }

    fn ensure_worker(&mut self) {
        if self.job_tx.is_some() {
            return;
        }
        let (job_tx, job_rx) = mpsc::channel::<PreviewJob>();
        let (out_tx, out_rx) = mpsc::channel::<PreviewOutput>();
        let _ = thread::Builder::new()
            .name("sloppaint-preview-worker".to_string())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let result = generate_project_preview_rgba(
                        Path::new(&job.path),
                        job.kind,
                        job.max_w,
                        job.max_h,
                    );
                    if out_tx
                        .send(PreviewOutput {
                            path: job.path,
                            mtime: job.mtime,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        self.job_tx = Some(job_tx);
        self.out_rx = Some(out_rx);
    }

    /// Drains completed background thumbnail decodes into egui textures.
    /// Returns `true` if any new preview became ready.
    pub fn poll_ready(&mut self, ctx: &egui::Context) -> bool {
        let mut any_ready = false;
        let Some(rx) = &self.out_rx else {
            return false;
        };
        while let Ok(out) = rx.try_recv() {
            match out.result {
                Ok((w, h, rgba)) if w > 0 && h > 0 && rgba.len() == (w * h * 4) as usize => {
                    let image =
                        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    let tex = ctx.load_texture(
                        format!("launcher_preview_{}", out.path),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.entries.insert(
                        out.path,
                        PreviewEntry::Ready {
                            mtime: out.mtime,
                            texture: tex,
                        },
                    );
                    any_ready = true;
                }
                Ok(_) | Err(_) => {
                    self.entries
                        .insert(out.path, PreviewEntry::Failed { mtime: out.mtime });
                }
            }
        }
        any_ready
    }

    /// Returns a cached thumbnail handle if ready and fresh; otherwise enqueues
    /// an asynchronous decode on the background worker thread.
    pub fn request_or_get(
        &mut self,
        path: &str,
        kind: PreviewKind,
    ) -> Option<(egui::TextureId, egui::Vec2)> {
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some(entry) = self.entries.get(path) {
            match entry {
                PreviewEntry::Ready {
                    mtime: cached_mtime,
                    texture,
                } if *cached_mtime == mtime => {
                    return Some((texture.id(), texture.resolution_vec2()));
                }
                PreviewEntry::Loading {
                    mtime: cached_mtime,
                }
                | PreviewEntry::Failed {
                    mtime: cached_mtime,
                } if *cached_mtime == mtime => {
                    return None;
                }
                _ => {}
            }
        }

        self.ensure_worker();
        self.entries
            .insert(path.to_string(), PreviewEntry::Loading { mtime });
        if let Some(tx) = &self.job_tx {
            let (max_w, max_h) = match kind {
                PreviewKind::Slop2D => (160, 120),
                PreviewKind::Slop3D => (144, 108),
            };
            let _ = tx.send(PreviewJob {
                path: path.to_string(),
                kind,
                mtime,
                max_w,
                max_h,
            });
        }
        None
    }
}

/// Generates an sRGB RGBA8 thumbnail preview for a `.slop` or `.3dslop` project file.
pub fn generate_project_preview_rgba(
    path: &Path,
    kind: PreviewKind,
    max_w: u32,
    max_h: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    let max_w = max_w.max(16);
    let max_h = max_h.max(16);

    match kind {
        PreviewKind::Slop2D => {
            let project = anim_timeline::load_slop_project(path)
                .map_err(|e| format!("Failed reading .slop preview: {e}"))?;
            let frame = project.timeline.playback.current_frame;
            let doc = project
                .frame_docs
                .get(&frame)
                .or_else(|| project.frame_docs.values().next())
                .ok_or_else(|| "Project contains no frames".to_string())?;
            let src_w = doc.width.max(1);
            let src_h = doc.height.max(1);
            let composed = doc.flatten_rgba();
            let scale = (max_w as f32 / src_w as f32)
                .min(max_h as f32 / src_h as f32)
                .min(1.0);
            let dst_w = ((src_w as f32 * scale).round() as u32).clamp(1, max_w);
            let dst_h = ((src_h as f32 * scale).round() as u32).clamp(1, max_h);
            let bg_solid = match doc.background {
                CanvasBackground::SolidColor { tint } => Some([tint[0], tint[1], tint[2]]),
                _ => None,
            };

            let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
            for y in 0..dst_h {
                let sy0 = ((y * src_h) / dst_h).min(src_h - 1);
                let sy1 = (((y + 1) * src_h) / dst_h).clamp(sy0 + 1, src_h);
                for x in 0..dst_w {
                    let sx0 = ((x * src_w) / dst_w).min(src_w - 1);
                    let sx1 = (((x + 1) * src_w) / dst_w).clamp(sx0 + 1, src_w);
                    // Sample up to 4x4 grid inside the footprint for crisp downsampling.
                    let step_y = ((sy1 - sy0) / 4).max(1);
                    let step_x = ((sx1 - sx0) / 4).max(1);
                    let mut acc = [0.0f32; 4];
                    let mut n = 0.0f32;
                    let mut sy = sy0;
                    while sy < sy1 {
                        let mut sx = sx0;
                        while sx < sx1 {
                            let px = composed[(sy * src_w + sx) as usize];
                            acc[0] += px[0] * px[3];
                            acc[1] += px[1] * px[3];
                            acc[2] += px[2] * px[3];
                            acc[3] += px[3];
                            n += 1.0;
                            sx += step_x;
                        }
                        sy += step_y;
                    }
                    let inv_n = 1.0 / n.max(1.0);
                    let a = (acc[3] * inv_n).clamp(0.0, 1.0);
                    let bg = bg_solid.unwrap_or_else(|| {
                        let checker = ((x / 8) + (y / 8)) % 2 == 0;
                        if checker {
                            [0.86, 0.85, 0.83]
                        } else {
                            [0.74, 0.73, 0.71]
                        }
                    });
                    let out_lin = [
                        (acc[0] * inv_n + bg[0] * (1.0 - a)).clamp(0.0, 1.0),
                        (acc[1] * inv_n + bg[1] * (1.0 - a)).clamp(0.0, 1.0),
                        (acc[2] * inv_n + bg[2] * (1.0 - a)).clamp(0.0, 1.0),
                    ];
                    let idx = ((y * dst_w + x) * 4) as usize;
                    out[idx] = (linear_to_srgb(out_lin[0]) * 255.0).round() as u8;
                    out[idx + 1] = (linear_to_srgb(out_lin[1]) * 255.0).round() as u8;
                    out[idx + 2] = (linear_to_srgb(out_lin[2]) * 255.0).round() as u8;
                    out[idx + 3] = 255;
                }
            }
            Ok((dst_w, dst_h, out))
        }
        PreviewKind::Slop3D => {
            let proj = anim_timeline::load_slop3d_project(path)
                .map_err(|e| format!("Failed reading .3dslop preview: {e}"))?;
            let tw = proj.document.width.max(1);
            let th = proj.document.height.max(1);
            let composed = proj.document.flatten_rgba();
            let mut srgb_tex = Vec::with_capacity(composed.len() * 4);
            for px in composed {
                let srgba = LinearRgba {
                    r: px[0],
                    g: px[1],
                    b: px[2],
                    a: px[3],
                }
                .to_srgb_u8();
                srgb_tex.extend_from_slice(&srgba);
            }
            let rw = max_w.clamp(32, 256);
            let rh = max_h.clamp(32, 256);
            let rgba =
                rulers_3d::render_mesh_to_rgba(&proj.mesh, &proj.camera, &srgb_tex, tw, th, rw, rh);
            Ok((rw, rh, rgba))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashSet};

    #[test]
    fn generates_slop_2d_preview_preserving_aspect_and_color() {
        let dir =
            std::env::temp_dir().join(format!("sloppaint_preview_2d_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.slop");

        let mut doc = layer_psd::Document::new(200, 100).unwrap();
        let active = doc.active_layer;
        if let Some(layer_psd::LayerKind::Raster(grid)) =
            doc.find_layer_mut(active).map(|l| &mut l.kind)
        {
            for y in 0..100 {
                for x in 0..200 {
                    grid.set_pixel(x, y, [0.9, 0.1, 0.1, 1.0]);
                }
            }
        }
        let project = anim_timeline::SlopProject {
            width: 200,
            height: 100,
            timeline: anim_timeline::Timeline::new(1, 12.0).unwrap(),
            frame_docs: BTreeMap::from([(0, doc)]),
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };
        anim_timeline::save_slop_project(&project, &path).unwrap();

        let (w, h, rgba) =
            generate_project_preview_rgba(&path, PreviewKind::Slop2D, 160, 120).unwrap();
        assert_eq!(w, 160);
        assert_eq!(h, 80);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        // Center pixel should be strongly red.
        let mid = ((h / 2) * w + (w / 2)) as usize * 4;
        assert!(rgba[mid] > 200 && rgba[mid + 1] < 120);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generates_slop_3d_preview_for_mannequin() {
        let dir =
            std::env::temp_dir().join(format!("sloppaint_preview_3d_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.3dslop");

        let proj = anim_timeline::Slop3dProject {
            tex_width: 64,
            tex_height: 64,
            model_source: "mannequin".to_string(),
            mesh: rulers_3d::builtin_mannequin(),
            camera: rulers_3d::Camera3D::default(),
            document: layer_psd::Document::new(64, 64).unwrap(),
        };
        anim_timeline::save_slop3d_project(&proj, &path).unwrap();

        let (w, h, rgba) =
            generate_project_preview_rgba(&path, PreviewKind::Slop3D, 144, 108).unwrap();
        assert_eq!((w, h), (144, 108));
        assert_eq!(rgba.len(), (w * h * 4) as usize);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_returns_error_cleanly() {
        let path = Path::new("/nonexistent/sloppaint_missing_preview.slop");
        assert!(generate_project_preview_rgba(path, PreviewKind::Slop2D, 160, 120).is_err());
        assert!(generate_project_preview_rgba(path, PreviewKind::Slop3D, 144, 108).is_err());
    }
}
