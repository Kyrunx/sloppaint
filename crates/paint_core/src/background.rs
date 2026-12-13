//! Canvas background options rendered underneath Layer 0 of the document.
//!
//! The background is the workspace surface visible beneath the painted layer
//! stack: the default neutral checkerboard paper, a flat solid color, or a
//! seamless texture tiled across the canvas. Pure data only — no `wgpu` or UI
//! types — so it stays headless-testable and serializable by `.slop` codecs.

/// Maximum background texture height-map impasto strength (`paper_tooth`).
pub const MAX_PAPER_TOOTH: f32 = 2.0;

/// Background painted beneath the document's Layer 0 (the workspace canvas).
///
/// The renderer maps each variant onto the `fs_bg` mode in
/// `canvas_compose.wgsl` (`0` = checkerboard, `1` = solid tint, `2` = tiled
/// texture) and uploads the optional texture to a dedicated GPU sampler.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum CanvasBackground {
    /// Default neutral paper workspace: a subtle parity checkerboard that reads
    /// as a transparent canvas surface.
    #[default]
    TransparentCheckerboard,
    /// A flat solid color fill covering the whole document.
    SolidColor {
        /// Linear-RGBA fill color; alpha is normally `1.0`.
        tint: [f32; 4],
    },
    /// A seamless texture tiled across the document.
    TiledTexture {
        /// Tightly packed 8-bit **sRGB** RGBA pixels of the texture.
        rgba: Vec<u8>,
        /// Texture width in pixels.
        width: u32,
        /// Texture height in pixels.
        height: u32,
        /// Canvas pixels covered by one texture repeat (larger = more repeats).
        tile_scale: f32,
        /// Linear-RGBA tint multiplied over the sampled texture.
        tint: [f32; 4],
        /// Height-map impasto coupling strength `[0.0, MAX_PAPER_TOOTH]` solved from texture values.
        paper_tooth: f32,
    },
}

impl CanvasBackground {
    /// Shader `bg_mode` discriminant: `0` checkerboard, `1` solid, `2` tiled.
    #[must_use]
    pub fn mode(&self) -> u32 {
        match self {
            Self::TransparentCheckerboard => 0,
            Self::SolidColor { .. } => 1,
            Self::TiledTexture { .. } => 2,
        }
    }

    /// Linear-RGBA tint used by the solid and tiled modes.
    #[must_use]
    pub fn tint(&self) -> [f32; 4] {
        match self {
            Self::TransparentCheckerboard => [1.0, 1.0, 1.0, 1.0],
            Self::SolidColor { tint } => *tint,
            Self::TiledTexture { tint, .. } => *tint,
        }
    }

    /// Canvas pixels per texture repeat (tiled mode only; `1.0` otherwise).
    #[must_use]
    pub fn tile_scale(&self) -> f32 {
        match self {
            Self::TiledTexture { tile_scale, .. } => *tile_scale,
            _ => 1.0,
        }
    }

    /// Paper-tooth height-map strength coupled into impasto shading (tiled mode only).
    #[must_use]
    pub fn paper_tooth(&self) -> f32 {
        match self {
            Self::TiledTexture { paper_tooth, .. } => paper_tooth.clamp(0.0, MAX_PAPER_TOOTH),
            _ => 0.0,
        }
    }

    /// Returns `self` with `tile_scale` (`>= 1.0`) and `paper_tooth` (`0.0..=MAX_PAPER_TOOTH`) clamped.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        if let Self::TiledTexture {
            tile_scale,
            paper_tooth,
            ..
        } = &mut self
        {
            *tile_scale = if tile_scale.is_finite() {
                tile_scale.max(1.0)
            } else {
                1.0
            };
            *paper_tooth = if paper_tooth.is_finite() {
                paper_tooth.clamp(0.0, MAX_PAPER_TOOTH)
            } else {
                0.0
            };
        }
        self
    }

    /// Borrow the tiled texture as `(srgb_rgba, width, height)`, if present.
    #[must_use]
    pub fn texture(&self) -> Option<(&[u8], u32, u32)> {
        match self {
            Self::TiledTexture {
                rgba,
                width,
                height,
                ..
            } => Some((rgba, *width, *height)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_transparent_checkerboard() {
        assert_eq!(
            CanvasBackground::default(),
            CanvasBackground::TransparentCheckerboard
        );
        assert_eq!(CanvasBackground::default().mode(), 0);
    }

    #[test]
    fn mode_and_accessors_map_variants() {
        let checker = CanvasBackground::TransparentCheckerboard;
        assert_eq!(checker.mode(), 0);
        assert_eq!(checker.tint(), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(checker.tile_scale(), 1.0);
        assert_eq!(checker.paper_tooth(), 0.0);
        assert!(checker.texture().is_none());

        let solid = CanvasBackground::SolidColor {
            tint: [0.2, 0.4, 0.6, 1.0],
        };
        assert_eq!(solid.mode(), 1);
        assert_eq!(solid.tint(), [0.2, 0.4, 0.6, 1.0]);
        assert_eq!(solid.tile_scale(), 1.0);
        assert_eq!(solid.paper_tooth(), 0.0);
        assert!(solid.texture().is_none());

        let rgba = vec![10u8, 20, 30, 40];
        let tiled = CanvasBackground::TiledTexture {
            rgba: rgba.clone(),
            width: 1,
            height: 1,
            tile_scale: 256.0,
            tint: [1.0, 1.0, 1.0, 1.0],
            paper_tooth: 0.7,
        };
        assert_eq!(tiled.mode(), 2);
        assert_eq!(tiled.tile_scale(), 256.0);
        assert!((tiled.paper_tooth() - 0.7).abs() < 1e-6);
        let (bytes, w, h) = tiled.texture().unwrap();
        assert_eq!(bytes, &rgba);
        assert_eq!((w, h), (1, 1));
    }

    #[test]
    fn paper_tooth_clamps_out_of_range() {
        let tiled = CanvasBackground::TiledTexture {
            rgba: vec![0; 4],
            width: 1,
            height: 1,
            tile_scale: 0.2,
            tint: [1.0; 4],
            paper_tooth: 5.0,
        }
        .sanitized();
        assert!((tiled.paper_tooth() - MAX_PAPER_TOOTH).abs() < 1e-6);
        assert!((tiled.tile_scale() - 1.0).abs() < 1e-6);
        let nan_bg = CanvasBackground::TiledTexture {
            rgba: vec![0; 4],
            width: 1,
            height: 1,
            tile_scale: f32::NAN,
            tint: [1.0; 4],
            paper_tooth: f32::INFINITY,
        }
        .sanitized();
        assert_eq!(nan_bg.paper_tooth(), 0.0);
        assert_eq!(nan_bg.tile_scale(), 1.0);
    }

    #[test]
    fn clone_and_partial_eq_work() {
        let a = CanvasBackground::TiledTexture {
            rgba: vec![1, 2, 3, 4],
            width: 1,
            height: 1,
            tile_scale: 128.0,
            tint: [0.5; 4],
            paper_tooth: 0.25,
        };
        let b = a.clone();
        assert_eq!(a, b);
        let c = CanvasBackground::SolidColor { tint: [0.5; 4] };
        assert_ne!(a, c);
    }
}
