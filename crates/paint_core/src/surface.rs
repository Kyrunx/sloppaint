//! Per-pixel wet-paint surface medium and pigment pickup math.

use bytemuck::{Pod, Zeroable};
use paint_pigment::{DefaultColorMixer, LinearRgba, MixMode};

/// Per-pixel surface state stored alongside each canvas pixel.
///
/// The layout mirrors the GPU storage buffer used by the compute paint
/// pipeline: four `f32`s, 16 bytes, [`Pod`] + [`Zeroable`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct SurfaceMedium {
    /// How wet the paint is, `[0.0, 1.0]`. Wet paint mixes with fresh dabs
    /// (see [`wet_pickup`]).
    pub wetness: f32,
    /// Paint thickness / texture height accumulated by dabs.
    pub impasto: f32,
    /// How much pigment is loaded into the medium (drives pickup tint).
    pub pigment_load: f32,
    /// Explicit padding so the struct is exactly 16 bytes and stable across
    /// the CPU/GPU boundary.
    pub _pad: f32,
}

impl Default for SurfaceMedium {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// State of the canvas surface directly under the brush tip.
///
/// Built by the renderer from the tile medium plus the wet pixel color
/// before each pickup step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WetSurface {
    /// Wetness of the surface under the brush, `[0.0, 1.0]`.
    pub wetness: f32,
    /// Linear-RGBA pigment color currently wet on the surface.
    pub pigment: [f32; 4],
}

/// Mixes the wet pigment under the brush into the brush color.
///
/// Returns `brush` unchanged when the surface is dry (`wetness <= 0`) or
/// `pickup_rate` is zero; otherwise performs a Kubelka-Munk pigment mix
/// weighted by `wetness * pickup_rate`. This is what makes a blue brush
/// crossing a wet yellow stroke come out green.
pub fn wet_pickup(brush: [f32; 4], surface: &WetSurface, pickup_rate: f32) -> [f32; 4] {
    let amount = surface.wetness.clamp(0.0, 1.0) * pickup_rate.clamp(0.0, 1.0);
    if amount <= 0.0 {
        return brush;
    }
    let mixed = DefaultColorMixer.mix(
        LinearRgba {
            r: brush[0],
            g: brush[1],
            b: brush[2],
            a: brush[3],
        },
        LinearRgba {
            r: surface.pigment[0],
            g: surface.pigment[1],
            b: surface.pigment[2],
            a: surface.pigment[3],
        },
        amount,
        MixMode::Pigment,
    );
    [mixed.r, mixed.g, mixed.b, mixed.a]
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLUE: [f32; 4] = [0.02, 0.08, 0.85, 1.0];
    const YELLOW: [f32; 4] = [0.95, 0.85, 0.02, 1.0];

    #[test]
    fn surface_medium_is_16_byte_pod() {
        assert_eq!(std::mem::size_of::<SurfaceMedium>(), 16);
        assert_eq!(std::mem::align_of::<SurfaceMedium>(), 4);
        let m = SurfaceMedium::default();
        assert_eq!(
            (m.wetness, m.impasto, m.pigment_load, m._pad),
            (0.0, 0.0, 0.0, 0.0)
        );
        assert_eq!(m, SurfaceMedium::zeroed());
    }

    #[test]
    fn partial_pickup_blends_partway() {
        let surface = WetSurface {
            wetness: 0.5,
            pigment: YELLOW,
        };
        let full = wet_pickup(BLUE, &surface, 1.0);
        let half = wet_pickup(BLUE, &surface, 0.5);
        assert!(full[1] > half[1], "more pickup should add green");
        assert!(full[2] < half[2], "more pickup should consume blue");
        for c in [full, half] {
            assert!(c.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        }
    }
}
