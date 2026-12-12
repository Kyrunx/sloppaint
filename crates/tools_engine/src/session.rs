//! High-level interactive tool session state machine wrapping stroke interpolation,
//! tool dab dispatch, lasso polygon collection, and tile history snapshots.

use std::collections::HashSet;

use glam::Vec2;
use paint_core::{TileCoord, TileGrid};
use paint_pigment::LinearRgba;

use crate::history::{HistoryBuilder, HistoryEntry};
use crate::tools::{
    ToolKind, ToolParams, apply_blur_dab, apply_eraser_dab, apply_lasso_fill, apply_liquify_dab,
    apply_smudge_dab, execute_bucket_fill, pick_color, plan_bucket_fill, tiles_in_radius,
    tiles_in_rect,
};

/// Outcome of a completed tool interaction.
#[derive(Debug)]
pub struct ToolCommit {
    pub history_entry: Option<HistoryEntry>,
    pub picked_color: Option<LinearRgba>,
    pub touched_tiles: Vec<TileCoord>,
}

/// Interactive tool session spanning `begin` -> `move_to` -> `end`.
#[derive(Debug)]
pub struct ToolSession {
    pub tool: ToolKind,
    pub params: ToolParams,
    pub doc_size: [u32; 2],
    pub fill_color: [f32; 4],
    active_builder: Option<HistoryBuilder>,
    last_pos: Option<Vec2>,
    lasso_points: Vec<Vec2>,
    touched_tiles: HashSet<TileCoord>,
}

impl ToolSession {
    /// Starts a new session on `layer_id` for `tool`.
    #[must_use]
    pub fn begin(
        tool: ToolKind,
        params: ToolParams,
        doc_size: [u32; 2],
        fill_color: [f32; 4],
        layer_id: u64,
        pos: Vec2,
        grid: &mut TileGrid,
    ) -> Self {
        let mut session = Self {
            tool,
            params,
            doc_size,
            fill_color,
            active_builder: Some(HistoryBuilder::new(format!("{tool:?}"), layer_id)),
            last_pos: Some(pos),
            lasso_points: Vec::new(),
            touched_tiles: HashSet::new(),
        };

        match tool {
            ToolKind::Eraser | ToolKind::Blur => {
                session.apply_dab_segment(pos, pos, grid);
            }
            ToolKind::Smudge | ToolKind::Liquify => {
                session.snapshot_radius(grid, pos);
            }
            ToolKind::LassoFill => {
                session.lasso_points.push(pos);
            }
            ToolKind::BucketFill => {
                let seed = (pos.x.floor() as i32, pos.y.floor() as i32);
                // Plan the flood fill before mutating so every affected tile —
                // including ones that do not exist yet — is snapshotted with its
                // true pre-fill state (`None` for newly allocated tiles), letting
                // undo cleanly restore existing pixels and clear new tiles.
                let plan = plan_bucket_fill(
                    grid,
                    seed,
                    doc_size[0],
                    doc_size[1],
                    fill_color,
                    params.fill_tolerance,
                );
                if let Some(builder) = &mut session.active_builder {
                    builder.snapshot_many(grid, plan.tiles());
                }
                execute_bucket_fill(grid, &plan, fill_color);
                session.touched_tiles.extend(plan.tiles().iter().copied());
            }
            ToolKind::Brush
            | ToolKind::Eyedropper
            | ToolKind::Select
            | ToolKind::Transform
            | ToolKind::Text => {}
        }

        session
    }

    /// Advances an active pointer drag to `pos`, returning any newly modified tiles.
    pub fn move_to(&mut self, pos: Vec2, grid: &mut TileGrid) -> Vec<TileCoord> {
        let prev = self.last_pos.unwrap_or(pos);
        self.last_pos = Some(pos);

        match self.tool {
            ToolKind::LassoFill => {
                if self
                    .lasso_points
                    .last()
                    .is_none_or(|p| p.distance_squared(pos) >= 2.0)
                {
                    self.lasso_points.push(pos);
                }
                Vec::new()
            }
            ToolKind::Eraser | ToolKind::Smudge | ToolKind::Blur | ToolKind::Liquify => {
                self.apply_dab_segment(prev, pos, grid)
            }
            ToolKind::Brush
            | ToolKind::Eyedropper
            | ToolKind::BucketFill
            | ToolKind::Select
            | ToolKind::Transform
            | ToolKind::Text => Vec::new(),
        }
    }

    /// Finishes the tool interaction (e.g., closes & fills lasso polygon) and produces
    /// the finalized [`ToolCommit`].
    #[must_use]
    pub fn end(mut self, grid: &mut TileGrid) -> ToolCommit {
        let mut picked_color = None;

        match self.tool {
            ToolKind::LassoFill => {
                if self.lasso_points.len() >= 3 {
                    let mut min_x = f32::INFINITY;
                    let mut max_x = f32::NEG_INFINITY;
                    let mut min_y = f32::INFINITY;
                    let mut max_y = f32::NEG_INFINITY;
                    for p in &self.lasso_points {
                        if !p.is_finite() {
                            continue;
                        }
                        min_x = min_x.min(p.x);
                        max_x = max_x.max(p.x);
                        min_y = min_y.min(p.y);
                        max_y = max_y.max(p.y);
                    }
                    if min_x.is_finite()
                        && max_x.is_finite()
                        && min_y.is_finite()
                        && max_y.is_finite()
                    {
                        let x0 = min_x.floor() as i32;
                        let x1 = (max_x.ceil() as i32 + 1).min(x0.saturating_add(8192));
                        let y0 = min_y.floor() as i32;
                        let y1 = (max_y.ceil() as i32 + 1).min(y0.saturating_add(8192));
                        let region = tiles_in_rect(x0, y0, x1, y1);
                        if let Some(builder) = &mut self.active_builder {
                            builder.snapshot_many(grid, &region);
                        }
                        let coords = apply_lasso_fill(
                            grid,
                            &self.lasso_points,
                            self.fill_color,
                            self.params.alpha_lock,
                        );
                        self.touched_tiles.extend(coords);
                    }
                }
            }
            ToolKind::Eyedropper => {
                if let Some(pos) = self.last_pos {
                    picked_color = pick_color(grid, pos.x.floor() as i32, pos.y.floor() as i32);
                }
            }
            _ => {}
        }

        let touched_tiles: Vec<TileCoord> = self.touched_tiles.into_iter().collect();
        let history_entry = if matches!(self.tool, ToolKind::Eyedropper | ToolKind::Brush) {
            None
        } else {
            self.active_builder.map(|b| b.finish(grid))
        };

        ToolCommit {
            history_entry,
            picked_color,
            touched_tiles,
        }
    }

    /// Current unclosed lasso polygon points for UI preview overlay.
    #[must_use]
    pub fn lasso_preview(&self) -> &[Vec2] {
        &self.lasso_points
    }

    fn snapshot_radius(&mut self, grid: &TileGrid, pos: Vec2) {
        let coords = tiles_in_radius(pos, self.params.radius_px + 8.0);
        if let Some(builder) = &mut self.active_builder {
            builder.snapshot_many(grid, &coords);
        }
    }

    fn apply_dab_segment(&mut self, from: Vec2, to: Vec2, grid: &mut TileGrid) -> Vec<TileCoord> {
        let dist = from.distance(to);
        if !dist.is_finite() {
            return Vec::new();
        }
        // Use a brisk spacing floor for CPU kernel tools (Blur/Liquify/Smudge) to stay at high FPS.
        let spacing_scale = match self.tool {
            ToolKind::Blur | ToolKind::Liquify => self.params.spacing_ratio.max(0.45),
            _ => self.params.spacing_ratio.max(0.25),
        };
        let max_steps = match self.tool {
            ToolKind::Liquify | ToolKind::Blur => 16,
            _ => 32,
        };
        let step = (self.params.radius_px * spacing_scale).max(2.0);
        let steps = ((dist / step).ceil() as usize).clamp(1, max_steps);

        self.snapshot_radius(grid, from);

        let mut newly_touched = HashSet::new();
        let mut prev = from;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let curr = if steps == 1 && dist < 1e-4 {
                to
            } else {
                from.lerp(to, t)
            };
            self.snapshot_radius(grid, curr);

            let coords = match self.tool {
                ToolKind::Eraser => apply_eraser_dab(grid, curr, &self.params),
                ToolKind::Smudge => apply_smudge_dab(grid, prev, curr, &self.params),
                ToolKind::Blur => apply_blur_dab(grid, curr, &self.params),
                ToolKind::Liquify => apply_liquify_dab(grid, prev, curr, &self.params),
                _ => Vec::new(),
            };
            for c in coords {
                newly_touched.insert(c);
                self.touched_tiles.insert(c);
            }
            prev = curr;
        }
        newly_touched.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistoryStack;
    use paint_core::wet_paint::SurfaceMedium;

    fn distinctive_medium() -> SurfaceMedium {
        SurfaceMedium {
            wetness: 0.5,
            impasto: 0.25,
            pigment_load: 0.75,
            _pad: 0.0,
        }
    }

    #[test]
    fn lasso_session_commits_undoable_fill() {
        let mut grid = TileGrid::new();
        let params = ToolParams::default();
        let mut session = ToolSession::begin(
            ToolKind::LassoFill,
            params,
            [256, 256],
            [0.8, 0.2, 0.1, 1.0],
            1,
            Vec2::new(10.0, 10.0),
            &mut grid,
        );
        session.move_to(Vec2::new(40.0, 10.0), &mut grid);
        session.move_to(Vec2::new(25.0, 40.0), &mut grid);
        let commit = session.end(&mut grid);

        assert!(!commit.touched_tiles.is_empty());
        let entry = commit.history_entry.unwrap();
        let mut history = HistoryStack::default();
        history.push(entry);

        let (c, lx, ly) = TileGrid::canvas_to_tile(25, 20);
        assert!(grid.get_tile(c).unwrap().get_pixel(lx, ly).unwrap()[3] > 0.9);

        let undone = history.pop_undo().unwrap();
        HistoryStack::apply_entry(&mut grid, &undone, true);
        assert!(grid.get_tile(c).is_none());
    }

    #[test]
    fn bucket_fill_multi_tile_undo_redo_restores_pixels_medium_and_clears_new_tiles() {
        let mut grid = TileGrid::new();
        // Pre-painted band inside tile (0,0) with a distinctive surface medium.
        // Tile (1,0) is unallocated before the fill.
        let patch = [0.8f32, 0.2, 0.1, 1.0];
        for y in 60..=200 {
            for x in 200..=255 {
                grid.set_pixel(x, y, patch);
            }
        }
        let (c0, lx0, ly0) = TileGrid::canvas_to_tile(220, 128);
        grid.get_or_create_tile(c0)
            .set_medium(lx0, ly0, distinctive_medium())
            .unwrap();

        // Bucket fill from inside the band with a tolerance wide enough to also
        // absorb the transparent (unallocated) pixels of tile (1,0), spanning both tiles.
        let fill = [0.1f32, 0.9, 0.4, 1.0];
        let session = ToolSession::begin(
            ToolKind::BucketFill,
            ToolParams {
                fill_tolerance: 0.7,
                ..Default::default()
            },
            [512, 256],
            fill,
            1,
            Vec2::new(220.0, 128.0),
            &mut grid,
        );
        let commit = session.end(&mut grid);

        assert_eq!(commit.touched_tiles.len(), 2);
        let entry = commit.history_entry.unwrap();
        // The newly allocated tile snapshots as absent before and filled after.
        let new_patch = entry
            .patches
            .iter()
            .find(|p| p.coord == TileCoord { x: 1, y: 0 })
            .unwrap();
        assert!(new_patch.before.is_none());
        assert!(new_patch.after.is_some());

        let (c1, lx1, ly1) = TileGrid::canvas_to_tile(300, 128);
        assert_eq!(
            grid.get_tile(c0).unwrap().get_pixel(lx0, ly0).unwrap(),
            fill
        );
        assert_eq!(
            grid.get_tile(c1).unwrap().get_pixel(lx1, ly1).unwrap(),
            fill
        );

        let mut history = HistoryStack::default();
        history.push(entry);

        // --- Undo: pre-fill pixels + medium restored exactly, new tile cleared. ---
        let undone = history.pop_undo().unwrap();
        let restored = HistoryStack::apply_entry(&mut grid, &undone, true);
        history.push_redo(undone);
        assert!(restored.contains(&TileCoord { x: 1, y: 0 }));
        assert!(
            grid.get_tile(TileCoord { x: 1, y: 0 }).is_none(),
            "undo must remove the newly allocated tile"
        );
        assert_eq!(
            grid.get_tile(c0).unwrap().get_pixel(lx0, ly0).unwrap(),
            patch,
            "undo must restore exact pre-fill pixels"
        );
        let (c0b, lxb, lyb) = TileGrid::canvas_to_tile(10, 10);
        assert_eq!(
            grid.get_tile(c0b).unwrap().get_pixel(lxb, lyb).unwrap(),
            [0.0; 4],
            "transparent pixels inside the pre-existing tile must come back"
        );
        assert_eq!(
            grid.get_medium_at(220, 128),
            Some(distinctive_medium()),
            "undo must restore the exact SurfaceMedium"
        );

        // --- Redo: filled pixels + medium restored exactly, new tile re-created. ---
        let redone = history.pop_redo().unwrap();
        HistoryStack::apply_entry(&mut grid, &redone, false);
        assert_eq!(
            grid.get_tile(c0).unwrap().get_pixel(lx0, ly0).unwrap(),
            fill,
            "redo must restore exact filled pixels"
        );
        let t1 = grid.get_tile(c1).unwrap();
        assert_eq!(t1.get_pixel(lx1, ly1).unwrap(), fill);
        assert_eq!(
            grid.get_medium_at(300, 128),
            Some(SurfaceMedium {
                wetness: 0.0,
                impasto: 0.0,
                pigment_load: 0.0,
                _pad: 0.0,
            }),
            "re-created tile carries a zeroed medium"
        );
        assert_eq!(
            grid.get_medium_at(220, 128),
            Some(distinctive_medium()),
            "fill never touches the medium; redo keeps it exact"
        );
    }

    #[test]
    fn lasso_fill_multi_tile_undo_redo_restores_pixels_and_clears_new_tiles() {
        let mut grid = TileGrid::new();
        // Pre-painted band inside tile (0,0); tile (1,0) stays unallocated.
        let patch = [0.8f32, 0.2, 0.1, 1.0];
        for y in 80..=170 {
            for x in 150..=250 {
                grid.set_pixel(x, y, patch);
            }
        }
        let (c0, lx0, ly0) = TileGrid::canvas_to_tile(200, 120);
        grid.get_or_create_tile(c0)
            .set_medium(lx0, ly0, distinctive_medium())
            .unwrap();

        let fill = [0.1f32, 0.9, 0.4, 1.0];
        let mut session = ToolSession::begin(
            ToolKind::LassoFill,
            ToolParams::default(),
            [512, 256],
            fill,
            1,
            Vec2::new(100.0, 50.0),
            &mut grid,
        );
        session.move_to(Vec2::new(400.0, 50.0), &mut grid);
        session.move_to(Vec2::new(400.0, 200.0), &mut grid);
        session.move_to(Vec2::new(100.0, 200.0), &mut grid);
        let commit = session.end(&mut grid);

        // Polygon spans the pre-existing tile (0,0) and newly allocated tile (1,0).
        assert!(commit.touched_tiles.contains(&TileCoord { x: 0, y: 0 }));
        assert!(commit.touched_tiles.contains(&TileCoord { x: 1, y: 0 }));
        let entry = commit.history_entry.unwrap();
        let new_patch = entry
            .patches
            .iter()
            .find(|p| p.coord == TileCoord { x: 1, y: 0 })
            .unwrap();
        assert!(new_patch.before.is_none());
        assert!(new_patch.after.is_some());

        let (c1, lx1, ly1) = TileGrid::canvas_to_tile(300, 128);
        let inside = grid.get_tile(c1).unwrap().get_pixel(lx1, ly1).unwrap();
        assert!(inside[3] > 0.99 && (inside[1] - 0.9).abs() < 1e-3);

        let mut history = HistoryStack::default();
        history.push(entry);

        // --- Undo: new tile cleared, pre-existing pixels + medium restored exactly. ---
        let undone = history.pop_undo().unwrap();
        HistoryStack::apply_entry(&mut grid, &undone, true);
        history.push_redo(undone);
        assert!(grid.get_tile(TileCoord { x: 1, y: 0 }).is_none());
        assert_eq!(
            grid.get_tile(c0).unwrap().get_pixel(lx0, ly0).unwrap(),
            patch,
            "undo must restore exact pre-fill pixels"
        );
        let (c0o, lxo, lyo) = TileGrid::canvas_to_tile(60, 60);
        assert_eq!(
            grid.get_tile(c0o).unwrap().get_pixel(lxo, lyo).unwrap(),
            [0.0; 4],
            "pixels outside the polygon must be transparent again"
        );
        assert_eq!(
            grid.get_medium_at(200, 120),
            Some(distinctive_medium()),
            "undo must restore the exact SurfaceMedium"
        );

        // --- Redo: fill restored on both tiles. ---
        let redone = history.pop_redo().unwrap();
        HistoryStack::apply_entry(&mut grid, &redone, false);
        let inside1 = grid.get_tile(c1).unwrap().get_pixel(lx1, ly1).unwrap();
        assert!(inside1[3] > 0.99 && (inside1[1] - 0.9).abs() < 1e-3);
        let inside0 = grid.get_tile(c0).unwrap().get_pixel(lx0, ly0).unwrap();
        assert!(inside0[3] > 0.99 && (inside0[1] - 0.9).abs() < 1e-3);
        assert_eq!(
            grid.get_medium_at(200, 120),
            Some(distinctive_medium()),
            "lasso fill never touches the medium"
        );
    }
}
