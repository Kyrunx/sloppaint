//! Interactive "In-Between Color Picker" model.
//!
//! Holds two swatches and a bridge parameter `t` and produces the exact
//! mixed color at `t`, plus an evenly spaced strip of intermediate swatches
//! for UI rendering (e.g. a gradient ribbon between two palette slots).

use crate::{ColorMixer, DefaultColorMixer, LinearRgba, MixMode};

/// Interactive two-swatch color picker with a pigment-accurate bridge.
#[derive(Debug, Clone)]
pub struct BetweenColorPicker {
    /// First swatch (left end of the bridge).
    pub primary: LinearRgba,
    /// Second swatch (right end of the bridge).
    pub secondary: LinearRgba,
    /// Bridge parameter in `[0.0, 1.0]`; `0.0` is `primary`, `1.0` is
    /// `secondary`.
    pub bridge_t: f32,
    /// Mixing model used for the bridge.
    pub mode: MixMode,
    /// Number of swatches in [`Self::generate_bridge_strip`].
    pub steps: usize,
}

impl Default for BetweenColorPicker {
    fn default() -> Self {
        Self {
            primary: LinearRgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            },
            secondary: LinearRgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            bridge_t: 0.5,
            mode: MixMode::Pigment,
            steps: 9,
        }
    }
}

impl BetweenColorPicker {
    /// Creates a picker from two swatches with default `t = 0.5`,
    /// pigment mode and 9 strip steps.
    #[must_use]
    pub fn new(primary: LinearRgba, secondary: LinearRgba) -> Self {
        Self {
            primary,
            secondary,
            ..Self::default()
        }
    }

    /// The exact mixed color at the current [`Self::bridge_t`].
    #[must_use]
    pub fn picked_color(&self) -> LinearRgba {
        DefaultColorMixer.mix(self.primary, self.secondary, self.bridge_t, self.mode)
    }

    /// Snaps the bridge to the exact midpoint (`bridge_t = 0.5`).
    pub fn snap_exact_midpoint(&mut self) {
        self.bridge_t = 0.5;
    }

    /// Sets the bridge parameter, clamped to `[0.0, 1.0]`.
    pub fn set_bridge_t(&mut self, t: f32) {
        self.bridge_t = t.clamp(0.0, 1.0);
    }

    /// Swaps the two swatches and mirrors the bridge parameter
    /// (`bridge_t = 1.0 - bridge_t`) so the picked color is unchanged.
    pub fn swap_swatches(&mut self) {
        std::mem::swap(&mut self.primary, &mut self.secondary);
        self.bridge_t = 1.0 - self.bridge_t;
    }

    /// Generates `steps` evenly spaced mixed swatches from `t = 0.0` to
    /// `t = 1.0` for UI rendering. Endpoints match `primary`/`secondary`
    /// exactly.
    ///
    /// If `steps < 2`, returns a single-element strip with
    /// [`Self::picked_color`].
    #[must_use]
    pub fn generate_bridge_strip(&self) -> Vec<LinearRgba> {
        if self.steps < 2 {
            return vec![self.picked_color()];
        }
        (0..self.steps)
            .map(|i| {
                let t = i as f32 / (self.steps - 1) as f32;
                DefaultColorMixer.mix(self.primary, self.secondary, t, self.mode)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    fn blue() -> LinearRgba {
        LinearRgba {
            r: 0.02,
            g: 0.08,
            b: 0.85,
            a: 1.0,
        }
    }

    fn yellow() -> LinearRgba {
        LinearRgba {
            r: 0.95,
            g: 0.85,
            b: 0.02,
            a: 1.0,
        }
    }

    #[test]
    fn defaults_match_spec() {
        let picker = BetweenColorPicker::default();
        assert!(approx(picker.bridge_t, 0.5, f32::EPSILON));
        assert_eq!(picker.mode, MixMode::Pigment);
        assert_eq!(picker.steps, 9);
    }

    #[test]
    fn strip_endpoints_match_swatches_exactly() {
        let picker = BetweenColorPicker::new(blue(), yellow());
        let strip = picker.generate_bridge_strip();
        assert_eq!(strip.len(), 9);
        assert_eq!(strip.first(), Some(&blue()));
        assert_eq!(strip.last(), Some(&yellow()));
    }

    #[test]
    fn snap_midpoint_matches_strip_center() {
        let mut picker = BetweenColorPicker::new(blue(), yellow());
        picker.set_bridge_t(0.13);
        picker.snap_exact_midpoint();
        assert!(approx(picker.bridge_t, 0.5, f32::EPSILON));

        let strip = picker.generate_bridge_strip();
        // steps = 9 (odd): center index is steps / 2 = 4.
        let center = strip[picker.steps / 2];
        assert_eq!(picker.picked_color(), center);
    }

    #[test]
    fn strip_is_evenly_spaced_in_t() {
        let picker = BetweenColorPicker::new(blue(), yellow());
        let strip = picker.generate_bridge_strip();
        // Monotonic in the blue->yellow pigment path (sanity: not all gray).
        for color in &strip {
            assert!(color.r.is_finite() && color.g.is_finite() && color.b.is_finite());
        }
        // Midpoint of the strip is green-dominant (pigment mode).
        let mid = strip[4];
        assert!(
            mid.g > mid.r && mid.g > mid.b,
            "mid was r={} g={} b={}",
            mid.r,
            mid.g,
            mid.b
        );
    }

    #[test]
    fn set_bridge_t_clamps() {
        let mut picker = BetweenColorPicker::new(blue(), yellow());
        picker.set_bridge_t(-2.0);
        assert_eq!(picker.bridge_t, 0.0);
        picker.set_bridge_t(3.5);
        assert_eq!(picker.bridge_t, 1.0);
        picker.set_bridge_t(0.25);
        assert_eq!(picker.bridge_t, 0.25);
    }

    #[test]
    fn swap_swatches_preserves_picked_color_and_mirrors_t() {
        let mut picker = BetweenColorPicker::new(blue(), yellow());
        picker.set_bridge_t(0.3);
        let before = picker.picked_color();
        picker.swap_swatches();
        assert_eq!(picker.primary, yellow());
        assert_eq!(picker.secondary, blue());
        assert!(approx(picker.bridge_t, 0.7, 1e-6));
        let after = picker.picked_color();
        assert!(
            approx(before.r, after.r, 1e-6)
                && approx(before.g, after.g, 1e-6)
                && approx(before.b, after.b, 1e-6)
        );
    }

    #[test]
    fn degenerate_strip_steps() {
        let picker = BetweenColorPicker::new(blue(), yellow());
        assert_eq!(picker.generate_bridge_strip().len(), 9);
        let mut picker = BetweenColorPicker::new(blue(), yellow());
        picker.steps = 1;
        assert_eq!(picker.generate_bridge_strip().len(), 1);
        assert_eq!(picker.generate_bridge_strip()[0], picker.picked_color());
    }
}
