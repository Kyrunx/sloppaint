//! 1-point, 2-point, 3-point, and curvilinear perspective rulers plus mirror
//! and radial symmetry guides with per-stroke ray locking.

use glam::Vec2;

/// Active vanishing-point perspective system.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PerspectiveMode {
    #[default]
    None,
    OnePoint,
    TwoPoint,
    ThreePoint,
    Curvilinear,
}

/// Active canvas mirroring / radial symmetry mode.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SymmetryMode {
    #[default]
    None,
    MirrorHorizontal,
    MirrorVertical,
    Quadrant,
    Radial {
        spokes: u32,
    },
}

/// Semantic type of generated viewport guide line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideKind {
    Horizon,
    VanishingRay(usize),
    CurvilinearArc,
    SymmetryAxis,
}

/// A 2D canvas-space line segment for rendering perspective/symmetry overlays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuideSegment {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub kind: GuideKind,
}

/// Per-stroke directional lock so snapping stays on a single vanishing ray once chosen.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct SnapStrokeLock {
    pub locked_dir: Option<Vec2>,
    pub anchor: Option<Vec2>,
}

/// Complete perspective + symmetry ruler state in document canvas coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct PerspectiveRuler {
    pub enabled: bool,
    pub mode: PerspectiveMode,
    pub snap_enabled: bool,
    /// Snapping strength (`0.0` = freehand, `1.0` = strict projection onto locked ray).
    pub snap_strength: f32,
    /// Vanishing points `[VP1, VP2, VP3]` in canvas pixel coordinates.
    pub vanishing_points: Vec<[f32; 2]>,
    pub horizon_y: f32,
    pub horizon_tilt_deg: f32,
    pub symmetry: SymmetryMode,
    pub symmetry_center: [f32; 2],
}

impl Default for PerspectiveRuler {
    fn default() -> Self {
        Self::for_canvas(1920.0, 1080.0)
    }
}

impl PerspectiveRuler {
    /// Creates sensible default vanishing points and symmetry center for a canvas size.
    #[must_use]
    pub fn for_canvas(width: f32, height: f32) -> Self {
        Self {
            enabled: false,
            mode: PerspectiveMode::TwoPoint,
            snap_enabled: true,
            snap_strength: 1.0,
            vanishing_points: vec![
                [-width * 0.15, height * 0.5],
                [width * 1.15, height * 0.5],
                [width * 0.5, height * 1.8],
            ],
            horizon_y: height * 0.5,
            horizon_tilt_deg: 0.0,
            symmetry: SymmetryMode::None,
            symmetry_center: [width * 0.5, height * 0.5],
        }
    }

    /// Resets vanishing points to natural studio positions for the active [`PerspectiveMode`].
    pub fn reset_mode_defaults(&mut self, width: f32, height: f32) {
        self.vanishing_points = match self.mode {
            PerspectiveMode::None => Vec::new(),
            PerspectiveMode::OnePoint => vec![[width * 0.5, self.horizon_y]],
            PerspectiveMode::TwoPoint => {
                vec![
                    [-width * 0.10, self.horizon_y],
                    [width * 1.10, self.horizon_y],
                ]
            }
            PerspectiveMode::ThreePoint | PerspectiveMode::Curvilinear => vec![
                [-width * 0.15, self.horizon_y],
                [width * 1.15, self.horizon_y],
                [width * 0.5, height * 1.65],
            ],
        };
    }

    /// Ensures the active mode has an appropriate number of vanishing points initialized.
    pub fn ensure_vp_count(&mut self, width: f32, height: f32) {
        self.reset_mode_defaults(width, height);
    }

    /// Returns the slice of vanishing points active for `self.mode`.
    #[must_use]
    pub fn active_vanishing_points(&self) -> &[[f32; 2]] {
        let count = match self.mode {
            PerspectiveMode::None => 0,
            PerspectiveMode::OnePoint => 1,
            PerspectiveMode::TwoPoint => 2,
            PerspectiveMode::ThreePoint | PerspectiveMode::Curvilinear => 3,
        };
        let n = count.min(self.vanishing_points.len());
        &self.vanishing_points[..n]
    }

    /// Generates canvas-space overlay segments for active horizon, vanishing rays, arcs, and symmetry axes.
    #[must_use]
    pub fn guide_segments(&self, width: f32, height: f32) -> Vec<GuideSegment> {
        let mut segs = Vec::new();
        let diag = (width * width + height * height).sqrt().max(1000.0);

        if self.enabled && self.mode != PerspectiveMode::None {
            let tilt = self.horizon_tilt_deg.to_radians();
            let h_dir = Vec2::new(tilt.cos(), tilt.sin());
            let h_center = Vec2::new(width * 0.5, self.horizon_y);
            segs.push(GuideSegment {
                a: (h_center - h_dir * diag).to_array(),
                b: (h_center + h_dir * diag).to_array(),
                kind: GuideKind::Horizon,
            });

            let spokes = 12usize;
            for (vp_idx, &vp_arr) in self.active_vanishing_points().iter().enumerate() {
                let vp = Vec2::from_array(vp_arr);
                for s in 0..spokes {
                    let ang = (s as f32 / spokes as f32) * std::f32::consts::TAU;
                    let dir = Vec2::new(ang.cos(), ang.sin());
                    let far = vp + dir * (diag * 1.8);
                    segs.push(GuideSegment {
                        a: vp_arr,
                        b: far.to_array(),
                        kind: GuideKind::VanishingRay(vp_idx),
                    });
                }
            }

            if self.mode == PerspectiveMode::Curvilinear {
                let center = Vec2::new(width * 0.5, self.horizon_y);
                let steps = 28usize;
                for &band in &[-0.65f32, -0.35, 0.35, 0.65] {
                    let y_off = band * height * 0.45;
                    let sag = -y_off * 0.35;
                    let mut prev = Vec2::new(0.0, center.y + y_off);
                    for i in 1..=steps {
                        let u = i as f32 / steps as f32;
                        let x = u * width;
                        let arch = 4.0 * u * (1.0 - u) * sag;
                        let pt = Vec2::new(x, center.y + y_off + arch);
                        segs.push(GuideSegment {
                            a: prev.to_array(),
                            b: pt.to_array(),
                            kind: GuideKind::CurvilinearArc,
                        });
                        prev = pt;
                    }
                }
            }
        }

        match self.symmetry {
            SymmetryMode::None => {}
            SymmetryMode::MirrorHorizontal => {
                segs.push(GuideSegment {
                    a: [self.symmetry_center[0], -diag * 0.5],
                    b: [self.symmetry_center[0], height + diag * 0.5],
                    kind: GuideKind::SymmetryAxis,
                });
            }
            SymmetryMode::MirrorVertical => {
                segs.push(GuideSegment {
                    a: [-diag * 0.5, self.symmetry_center[1]],
                    b: [width + diag * 0.5, self.symmetry_center[1]],
                    kind: GuideKind::SymmetryAxis,
                });
            }
            SymmetryMode::Quadrant => {
                segs.push(GuideSegment {
                    a: [self.symmetry_center[0], -diag * 0.5],
                    b: [self.symmetry_center[0], height + diag * 0.5],
                    kind: GuideKind::SymmetryAxis,
                });
                segs.push(GuideSegment {
                    a: [-diag * 0.5, self.symmetry_center[1]],
                    b: [width + diag * 0.5, self.symmetry_center[1]],
                    kind: GuideKind::SymmetryAxis,
                });
            }
            SymmetryMode::Radial { spokes } => {
                let count = spokes.clamp(2, 16);
                let c = Vec2::from_array(self.symmetry_center);
                for i in 0..count {
                    let ang = (i as f32 / count as f32) * std::f32::consts::TAU;
                    let dir = Vec2::new(ang.cos(), ang.sin());
                    segs.push(GuideSegment {
                        a: c.to_array(),
                        b: (c + dir * diag).to_array(),
                        kind: GuideKind::SymmetryAxis,
                    });
                }
            }
        }

        segs
    }

    /// Snaps `current` onto the best matching perspective ray / axis relative to `prev`,
    /// latching the direction in `lock` for the remainder of the stroke.
    #[must_use]
    pub fn snap_stroke_point(&self, prev: Vec2, current: Vec2, lock: &mut SnapStrokeLock) -> Vec2 {
        if !self.enabled
            || !self.snap_enabled
            || self.mode == PerspectiveMode::None
            || self.snap_strength <= 0.001
        {
            return current;
        }
        let anchor = *lock.anchor.get_or_insert(prev);
        let dir = if let Some(d) = lock.locked_dir {
            d
        } else {
            let delta = current - anchor;
            // Wait for 6 px of intentional movement so single-pixel mouse quantization
            // does not latch the wrong vanishing point or vertical axis.
            if delta.length_squared() < 36.0 {
                return current.lerp(anchor, self.snap_strength.clamp(0.0, 1.0));
            }
            let raw_dir = delta.normalize();
            let mut candidates: Vec<Vec2> = Vec::new();
            for &vp_arr in self.active_vanishing_points() {
                let to_vp = Vec2::from_array(vp_arr) - anchor;
                if to_vp.length_squared() > 1e-4 {
                    candidates.push(to_vp.normalize());
                }
            }
            // Add horizon and vertical axes for 1-point and 2-point horizon-aligned lines.
            let tilt = self.horizon_tilt_deg.to_radians();
            let horiz = Vec2::new(tilt.cos(), tilt.sin());
            let vert = Vec2::new(-tilt.sin(), tilt.cos());
            match self.mode {
                PerspectiveMode::OnePoint => {
                    candidates.push(horiz);
                    candidates.push(vert);
                }
                PerspectiveMode::TwoPoint => {
                    candidates.push(vert);
                }
                PerspectiveMode::ThreePoint
                | PerspectiveMode::Curvilinear
                | PerspectiveMode::None => {}
            }
            let Some(best) = candidates
                .into_iter()
                .max_by(|a, b| a.dot(raw_dir).abs().total_cmp(&b.dot(raw_dir).abs()))
            else {
                return current;
            };
            let chosen = if best.dot(raw_dir) < 0.0 { -best } else { best };
            lock.locked_dir = Some(chosen);
            chosen
        };

        let proj = anchor + dir * (current - anchor).dot(dir);
        current.lerp(proj, self.snap_strength.clamp(0.0, 1.0))
    }

    /// Returns all stroke sample coordinates under the active symmetry rule (`out[0] == pos`).
    #[must_use]
    pub fn transform_symmetry_points(&self, pos: Vec2) -> Vec<Vec2> {
        let c = Vec2::from_array(self.symmetry_center);
        match self.symmetry {
            SymmetryMode::None => vec![pos],
            SymmetryMode::MirrorHorizontal => {
                vec![pos, Vec2::new(2.0 * c.x - pos.x, pos.y)]
            }
            SymmetryMode::MirrorVertical => {
                vec![pos, Vec2::new(pos.x, 2.0 * c.y - pos.y)]
            }
            SymmetryMode::Quadrant => {
                let mx = 2.0 * c.x - pos.x;
                let my = 2.0 * c.y - pos.y;
                vec![
                    pos,
                    Vec2::new(mx, pos.y),
                    Vec2::new(pos.x, my),
                    Vec2::new(mx, my),
                ]
            }
            SymmetryMode::Radial { spokes } => {
                let n = spokes.clamp(2, 16);
                let rel = pos - c;
                let mut out = Vec::with_capacity(n as usize);
                for i in 0..n {
                    let ang = (i as f32 / n as f32) * std::f32::consts::TAU;
                    let (s, cs) = ang.sin_cos();
                    out.push(c + Vec2::new(rel.x * cs - rel.y * s, rel.x * s + rel.y * cs));
                }
                out
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perspective_ruler_snaps_strokes_to_vanishing_ray() {
        let mut ruler = PerspectiveRuler::for_canvas(1000.0, 1000.0);
        ruler.enabled = true;
        ruler.mode = PerspectiveMode::OnePoint;
        ruler.vanishing_points = vec![[500.0, 500.0]];

        let mut lock = SnapStrokeLock::default();
        let start = Vec2::new(100.0, 100.0);
        let moved = Vec2::new(210.0, 195.0);
        let snapped = ruler.snap_stroke_point(start, moved, &mut lock);
        // Locked ray from (100, 100) toward VP (500, 500) lies along x == y diagonal.
        assert!((snapped.x - snapped.y).abs() < 1e-3, "snapped={snapped:?}");
        assert!(lock.locked_dir.is_some());

        // Switching from 2-Pt to 1-Pt centers VP1 instead of reusing left off-screen VP.
        ruler.mode = PerspectiveMode::TwoPoint;
        ruler.ensure_vp_count(1000.0, 1000.0);
        ruler.mode = PerspectiveMode::OnePoint;
        ruler.ensure_vp_count(1000.0, 1000.0);
        assert_eq!(ruler.active_vanishing_points()[0], [500.0, 500.0]);
    }

    #[test]
    fn symmetry_modes_emit_exact_mirrors_and_radial_spokes() {
        let mut ruler = PerspectiveRuler::for_canvas(800.0, 600.0);
        ruler.symmetry = SymmetryMode::Quadrant;
        let q = ruler.transform_symmetry_points(Vec2::new(100.0, 50.0));
        assert_eq!(q.len(), 4);
        assert_eq!(q[1], Vec2::new(700.0, 50.0));
        assert_eq!(q[2], Vec2::new(100.0, 550.0));
        assert_eq!(q[3], Vec2::new(700.0, 550.0));

        ruler.symmetry = SymmetryMode::Radial { spokes: 6 };
        let rad = ruler.transform_symmetry_points(Vec2::new(500.0, 300.0));
        assert_eq!(rad.len(), 6);
    }

    #[test]
    fn guide_segments_cover_all_modes_and_two_point_snap_latches_axis() {
        let mut ruler = PerspectiveRuler::for_canvas(800.0, 600.0);
        ruler.enabled = true;
        for (mode, sym) in [
            (PerspectiveMode::OnePoint, SymmetryMode::MirrorHorizontal),
            (PerspectiveMode::TwoPoint, SymmetryMode::MirrorVertical),
            (PerspectiveMode::ThreePoint, SymmetryMode::Quadrant),
            (
                PerspectiveMode::Curvilinear,
                SymmetryMode::Radial { spokes: 4 },
            ),
        ] {
            ruler.mode = mode;
            ruler.symmetry = sym;
            ruler.ensure_vp_count(800.0, 600.0);
            let segs = ruler.guide_segments(800.0, 600.0);
            assert!(segs.iter().any(|s| s.kind == GuideKind::Horizon));
            assert!(segs.iter().any(|s| s.kind == GuideKind::SymmetryAxis));
            if mode == PerspectiveMode::Curvilinear {
                assert!(segs.iter().any(|s| s.kind == GuideKind::CurvilinearArc));
            }
        }

        // TwoPoint snap latches near-vertical drags strictly along vertical axis.
        ruler.mode = PerspectiveMode::TwoPoint;
        ruler.ensure_vp_count(800.0, 600.0);
        let mut lock = SnapStrokeLock::default();
        let snapped =
            ruler.snap_stroke_point(Vec2::new(400.0, 200.0), Vec2::new(402.0, 280.0), &mut lock);
        assert!((snapped.x - 400.0).abs() < 1e-2, "got {snapped:?}");
        assert!(lock.locked_dir.is_some());
    }
}
