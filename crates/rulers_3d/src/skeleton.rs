//! Pure-Rust 3D mesh, articulated skeleton hierarchy, Forward Kinematics (FK),
//! 2-bone analytic Inverse Kinematics (IK), camera orbit/projection, and the
//! built-in artist mannequin.

use bytemuck::{Pod, Zeroable};
use glam::{EulerRot, Mat4, Quat, Vec3};

use crate::Ruler3dError;

/// Default material albedo (`sRGB/linear neutral warm gray`) used when an OBJ/FBX omits material diffuse color.
pub const DEFAULT_MATERIAL_COLOR: [f32; 4] = [0.80, 0.80, 0.82, 1.0];

/// Default upward surface normal used when smooth normal fallback initializes vertices.
pub const DEFAULT_NORMAL: [f32; 3] = [0.0, 1.0, 0.0];

/// Euler rotation composition convention for [`Transform3D`].
///
/// FBX declares the axis applied *first* (`Xyz` applies X, then Y, then Z -> matrix
/// product `Rz * Ry * Rx`), whereas [`RotationOrder::Zxy`] matches `glam`'s
/// intrinsic `EulerRot::YXZ` `(y, x, z)` convention used by interactive mannequin rigs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RotationOrder {
    /// Intrinsic `YXZ` (`glam` `(y, x, z)` == extrinsic `ZXY` / FBX `eEulerZXY`).
    #[default]
    Zxy,
    Xyz,
    Xzy,
    Yzx,
    Yxz,
    Zyx,
    /// FBX `eSphericXYZ` — not a true Euler composition; treated as `Xyz`.
    Spherical,
}

impl RotationOrder {
    /// Maps an FBX `eEulerRotationOrder` integer code (`0..=6`) into [`RotationOrder`].
    #[must_use]
    pub fn from_fbx_code(code: i64) -> Self {
        match code {
            1 => Self::Xzy,
            2 => Self::Yzx,
            3 => Self::Yxz,
            4 => Self::Zxy,
            5 => Self::Zyx,
            6 => Self::Spherical,
            _ => Self::Xyz,
        }
    }

    /// Evaluates Euler angles `(x, y, z)` in degrees into a column-major rotation matrix.
    #[must_use]
    pub fn to_matrix(self, deg: Vec3) -> Mat4 {
        let (x, y, z) = (deg.x.to_radians(), deg.y.to_radians(), deg.z.to_radians());
        match self {
            Self::Xyz | Self::Spherical => Mat4::from_euler(EulerRot::ZYX, z, y, x),
            Self::Xzy => Mat4::from_euler(EulerRot::YZX, y, z, x),
            Self::Yzx => Mat4::from_euler(EulerRot::XZY, x, z, y),
            Self::Yxz => Mat4::from_euler(EulerRot::ZXY, z, x, y),
            Self::Zxy => Mat4::from_euler(EulerRot::YXZ, y, x, z),
            Self::Zyx => Mat4::from_euler(EulerRot::XYZ, x, y, z),
        }
    }

    /// Evaluates Euler angles `(x, y, z)` in degrees into a unit quaternion.
    #[must_use]
    pub fn to_quat(self, deg: Vec3) -> Quat {
        let (x, y, z) = (deg.x.to_radians(), deg.y.to_radians(), deg.z.to_radians());
        match self {
            Self::Xyz | Self::Spherical => Quat::from_euler(EulerRot::ZYX, z, y, x),
            Self::Xzy => Quat::from_euler(EulerRot::YZX, y, z, x),
            Self::Yzx => Quat::from_euler(EulerRot::XZY, x, z, y),
            Self::Yxz => Quat::from_euler(EulerRot::ZXY, z, x, y),
            Self::Zxy => Quat::from_euler(EulerRot::YXZ, y, x, z),
            Self::Zyx => Quat::from_euler(EulerRot::XYZ, x, y, z),
        }
    }
}

/// Interleaved 3D vertex uploaded directly to the `reference_3d.wgsl` vertex buffer (`36` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct GpuVertex3D {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub ao: f32,
}

/// Linear blend skinning weights influencing a vertex (up to 4 joints).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkinWeight {
    pub joints: [u16; 4],
    pub weights: [f32; 4],
}

impl Default for SkinWeight {
    fn default() -> Self {
        Self {
            joints: [0; 4],
            weights: [1.0, 0.0, 0.0, 0.0],
        }
    }
}

/// Local TRS bone/model transform preserving FBX Euler order and Pre/Post rotations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform3D {
    pub translation: Vec3,
    pub rotation_euler_deg: Vec3,
    pub pre_rotation_deg: Vec3,
    pub post_rotation_deg: Vec3,
    pub rotation_order: RotationOrder,
    pub scale: Vec3,
}

impl Default for Transform3D {
    fn default() -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation_euler_deg: Vec3::ZERO,
            pre_rotation_deg: Vec3::ZERO,
            post_rotation_deg: Vec3::ZERO,
            rotation_order: RotationOrder::default(),
            scale: Vec3::ONE,
        }
    }
}

impl Transform3D {
    /// Computes the combined bind rotation quaternion (`R_pre * R_lcl(order) * R_post.inverse()`).
    #[must_use]
    pub fn rotation_quat(self) -> Quat {
        let q_pre = RotationOrder::Xyz.to_quat(self.pre_rotation_deg);
        let q_lcl = self.rotation_order.to_quat(self.rotation_euler_deg);
        let q_pst_inv = RotationOrder::Xyz.to_quat(self.post_rotation_deg).inverse();
        (q_pre * q_lcl * q_pst_inv).normalize()
    }

    /// Converts TRS components into a column-major 4x4 affine matrix (`T * R_bind * S`).
    #[must_use]
    pub fn to_matrix(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation_quat(), self.translation)
    }
}

/// One joint node inside a [`Skeleton3D`].
#[derive(Debug, Clone, PartialEq)]
pub struct Joint3D {
    pub name: String,
    pub parent: Option<usize>,
    pub local_bind: Transform3D,
    /// Interactive artist pose offset (degrees around X, Y, Z axes).
    pub pose_euler_deg: Vec3,
    /// Visual/IK distance along local `+Y` to child endpoint.
    pub bone_length: f32,
}

/// Hierarchical skeleton supporting Forward Kinematics and 2-bone analytic Inverse Kinematics.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Skeleton3D {
    pub joints: Vec<Joint3D>,
}

impl Skeleton3D {
    /// Computes world-space bind transforms (`pose_euler_deg = 0`) for every joint.
    #[must_use]
    pub fn compute_bind_world_matrices(&self) -> Vec<Mat4> {
        let mut world = Vec::with_capacity(self.joints.len());
        for (i, j) in self.joints.iter().enumerate() {
            let local = j.local_bind.to_matrix();
            let m = match j.parent {
                Some(p) if p < i => world[p] * local,
                _ => local,
            };
            world.push(m);
        }
        world
    }

    /// Computes posed world-space transforms combining `local_bind` and `pose_euler_deg`.
    #[must_use]
    pub fn compute_world_matrices(&self) -> Vec<Mat4> {
        let mut world = Vec::with_capacity(self.joints.len());
        for (i, j) in self.joints.iter().enumerate() {
            let bind_q = j.local_bind.rotation_quat();
            let pose_q = RotationOrder::Zxy.to_quat(j.pose_euler_deg);
            let local = Mat4::from_scale_rotation_translation(
                j.local_bind.scale,
                bind_q * pose_q,
                j.local_bind.translation,
            );
            let m = match j.parent {
                Some(p) if p < i => world[p] * local,
                _ => local,
            };
            world.push(m);
        }
        world
    }

    /// Resets every joint pose angle back to zero.
    pub fn reset_pose(&mut self) {
        for j in &mut self.joints {
            j.pose_euler_deg = Vec3::ZERO;
        }
    }

    /// Applies analytic law-of-cosines 2-bone IK updating `root_idx` and `mid_idx` so `end_idx`
    /// points directly toward `target_world` with hinge bend steered toward `pole_dir`.
    pub fn solve_two_bone_ik(
        &mut self,
        root_idx: usize,
        mid_idx: usize,
        end_idx: usize,
        target_world: Vec3,
        pole_dir: Vec3,
    ) -> Result<(), Ruler3dError> {
        let len = self.joints.len();
        if root_idx >= len || mid_idx >= len || end_idx >= len {
            return Err(Ruler3dError::InvalidRig(
                "IK joint index out of bounds".to_string(),
            ));
        }
        if self.joints[mid_idx].parent != Some(root_idx)
            || self.joints[end_idx].parent != Some(mid_idx)
        {
            return Err(Ruler3dError::InvalidRig(
                "IK chain must satisfy mid.parent == root and end.parent == mid".to_string(),
            ));
        }

        // Start from bind/parent orientation, align root cleanly with law-of-cosines target plane.
        let world = self.compute_world_matrices();
        let root_pos = world[root_idx].transform_point3(Vec3::ZERO);
        let mid_pos = world[mid_idx].transform_point3(Vec3::ZERO);
        let end_pos = world[end_idx].transform_point3(Vec3::ZERO);

        let l1 = (mid_pos - root_pos).length().max(1e-4);
        let l2 = (end_pos - mid_pos).length().max(1e-4);
        let to_target = target_world - root_pos;
        let max_reach = (l1 + l2) * 0.999;
        let min_reach = (l1 - l2).abs().max(1e-4);
        let dist = to_target.length().clamp(min_reach, max_reach);
        let dir = to_target.normalize_or_zero();
        if dir.length_squared() < 1e-6 {
            return Ok(());
        }

        let cos_root = ((l1 * l1 + dist * dist - l2 * l2) / (2.0 * l1 * dist)).clamp(-1.0, 1.0);
        let sin_root = (1.0 - cos_root * cos_root).max(0.0).sqrt();
        let pole_ortho = (pole_dir - dir * pole_dir.dot(dir)).normalize_or_zero();
        let bend_axis = if pole_ortho.length_squared() > 1e-6 {
            pole_ortho
        } else {
            dir.any_orthogonal_vector().normalize_or_zero()
        };

        let upper_dir = (dir * cos_root + bend_axis * sin_root).normalize_or_zero();
        let new_mid_world = root_pos + upper_dir * l1;
        let lower_dir = ((root_pos + dir * dist) - new_mid_world).normalize_or_zero();

        // Convert desired bone directions into joint-local Euler pose offsets using parent world matrix.
        let parent_rot = match self.joints[root_idx].parent {
            Some(p) => Quat::from_mat4(&world[p]),
            None => Quat::IDENTITY,
        };
        let rest_upper_dir = (self.joints[mid_idx].local_bind.translation).normalize_or_zero();
        let desired_upper_local = (parent_rot.inverse() * upper_dir).normalize_or_zero();
        if rest_upper_dir.length_squared() > 1e-6 && desired_upper_local.length_squared() > 1e-6 {
            let bind_q = self.joints[root_idx].local_bind.rotation_quat();
            let q_root =
                Quat::from_rotation_arc(rest_upper_dir, desired_upper_local) * bind_q.inverse();
            let (y, x, z) = q_root.to_euler(EulerRot::YXZ);
            self.joints[root_idx].pose_euler_deg =
                Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees());
        }

        let updated_world = self.compute_world_matrices();
        let root_world_q = Quat::from_mat4(&updated_world[root_idx]);
        let rest_lower_dir = self.joints[end_idx]
            .local_bind
            .translation
            .normalize_or_zero();
        let desired_lower_local = (root_world_q.inverse() * lower_dir).normalize_or_zero();
        if rest_lower_dir.length_squared() > 1e-6 && desired_lower_local.length_squared() > 1e-6 {
            let q_mid = Quat::from_rotation_arc(rest_lower_dir, desired_lower_local);
            let (y, x, z) = q_mid.to_euler(EulerRot::YXZ);
            self.joints[mid_idx].pose_euler_deg =
                Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees());
        }
        Ok(())
    }
}

/// Named visibility sub-part within a [`Mesh3D`] covering an index range.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshPart3D {
    pub name: String,
    pub first_index: u32,
    pub index_count: u32,
    pub visible: bool,
}

/// Morph target / blendshape storing sparse position deltas relative to [`Mesh3D::bind_positions`].
#[derive(Debug, Clone, PartialEq)]
pub struct BlendShape3D {
    pub name: String,
    pub deltas: Vec<(u32, [f32; 3])>,
    pub weight: f32,
}

/// Complete 3D reference mesh plus optional skeleton rig, parts, blendshapes, and baked AO.
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh3D {
    pub name: String,
    pub bind_positions: Vec<[f32; 3]>,
    pub bind_normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub skin_weights: Vec<SkinWeight>,
    pub material_color: [f32; 4],
    pub skeleton: Skeleton3D,
    pub parts: Vec<MeshPart3D>,
    pub blendshapes: Vec<BlendShape3D>,
    pub vertex_ao: Vec<f32>,
}

impl Mesh3D {
    /// Builds an unskinned [`Mesh3D`] with default material color and empty skeleton/blendshapes/AO.
    #[must_use]
    pub fn unskinned(
        name: impl Into<String>,
        bind_positions: Vec<[f32; 3]>,
        bind_normals: Vec<[f32; 3]>,
        uvs: Vec<[f32; 2]>,
        indices: Vec<u32>,
        parts: Vec<MeshPart3D>,
    ) -> Self {
        Self {
            name: name.into(),
            bind_positions,
            bind_normals,
            uvs,
            indices,
            skin_weights: Vec::new(),
            material_color: DEFAULT_MATERIAL_COLOR,
            skeleton: Skeleton3D::default(),
            parts,
            blendshapes: Vec::new(),
            vertex_ao: Vec::new(),
        }
    }

    /// Returns active triangle indices respecting per-part visibility toggles.
    #[must_use]
    pub fn active_indices(&self) -> Vec<u32> {
        if self.parts.is_empty() {
            return self.indices.clone();
        }
        let mut out = Vec::with_capacity(self.indices.len());
        for part in &self.parts {
            if !part.visible {
                continue;
            }
            let start = part.first_index as usize;
            let end = start
                .saturating_add(part.index_count as usize)
                .min(self.indices.len());
            if start < end {
                out.extend_from_slice(&self.indices[start..end]);
            }
        }
        out
    }

    /// Evaluates active blendshapes + Linear Blend Skinning across `self.skeleton` into GPU vertices.
    #[must_use]
    pub fn posed_vertices(&self) -> Vec<GpuVertex3D> {
        let count = self.bind_positions.len();
        if count == 0 {
            return Vec::new();
        }
        let mut shaped_pos = self.bind_positions.clone();
        for bs in &self.blendshapes {
            let w = bs.weight.clamp(-2.0, 2.0);
            if w.abs() <= 1e-5 {
                continue;
            }
            for &(vi, d) in &bs.deltas {
                if let Some(p) = shaped_pos.get_mut(vi as usize) {
                    p[0] += d[0] * w;
                    p[1] += d[1] * w;
                    p[2] += d[2] * w;
                }
            }
        }

        if self.skin_weights.len() != count || self.skeleton.joints.is_empty() {
            return (0..count)
                .map(|i| GpuVertex3D {
                    position: shaped_pos[i],
                    normal: self.bind_normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]),
                    uv: self.uvs.get(i).copied().unwrap_or([0.0, 0.0]),
                    ao: self.vertex_ao.get(i).copied().unwrap_or(1.0),
                })
                .collect();
        }

        let bind_world = self.skeleton.compute_bind_world_matrices();
        let posed_world = self.skeleton.compute_world_matrices();
        let skin_mats: Vec<Mat4> = posed_world
            .iter()
            .zip(bind_world.iter())
            .map(|(p, b)| *p * b.inverse())
            .collect();

        (0..count)
            .map(|i| {
                let bp = Vec3::from_array(shaped_pos[i]);
                let bn =
                    Vec3::from_array(self.bind_normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]));
                let sw = self.skin_weights[i];
                let mut pos = Vec3::ZERO;
                let mut norm = Vec3::ZERO;
                let mut weight_sum = 0.0f32;
                for k in 0..4 {
                    let w = sw.weights[k];
                    if w <= 0.0 {
                        continue;
                    }
                    if let Some(m) = skin_mats.get(usize::from(sw.joints[k])) {
                        pos += m.transform_point3(bp) * w;
                        norm += m.transform_vector3(bn) * w;
                        weight_sum += w;
                    }
                }
                if weight_sum <= 1e-5 {
                    pos = bp;
                    norm = bn;
                }
                GpuVertex3D {
                    position: pos.to_array(),
                    normal: norm.normalize_or_zero().to_array(),
                    uv: self.uvs.get(i).copied().unwrap_or([0.0, 0.0]),
                    ao: self.vertex_ao.get(i).copied().unwrap_or(1.0),
                }
            })
            .collect()
    }

    /// Computes bounding-box `(min, max)` across bind positions.
    #[must_use]
    pub fn bounding_box(&self) -> (Vec3, Vec3) {
        let mut min_p = Vec3::splat(f32::INFINITY);
        let mut max_p = Vec3::splat(f32::NEG_INFINITY);
        for &p in &self.bind_positions {
            let v = Vec3::from_array(p);
            if v.is_finite() {
                min_p = min_p.min(v);
                max_p = max_p.max(v);
            }
        }
        if !min_p.is_finite() || !max_p.is_finite() {
            (Vec3::splat(-1.0), Vec3::splat(1.0))
        } else {
            (min_p, max_p)
        }
    }

    /// Ensures every vertex has non-degenerate `[0, 1]` UV coordinates using 6-panel box
    /// projection whenever an imported model lacks usable UVs.
    pub fn ensure_valid_uvs(&mut self) {
        let n = self.bind_positions.len();
        if n == 0 {
            self.uvs.clear();
            return;
        }
        let has_authored = self.uvs.len() == n
            && self.uvs.iter().any(|uv| {
                uv[0].is_finite() && uv[1].is_finite() && (uv[0].abs() > 1e-4 || uv[1].abs() > 1e-4)
            });
        let (min_p, max_p) = self.bounding_box();
        let ext = (max_p - min_p).max(Vec3::splat(1e-4));

        if !has_authored {
            self.uvs = (0..n).map(|i| self.box_project_uv(i, min_p, ext)).collect();
            return;
        }

        // Authored mesh: keep real UVs, but repair degenerate ones (non-finite
        // or essentially zero) with box projection. A lone [0,0] UV in an
        // otherwise-mapped file is a lost-UV artifact, not a real corner
        // sample — leaving it pinned the vertex to the atlas origin, smearing
        // whatever texel lives there across the whole panel during painting.
        for i in 0..n {
            let uv = self.uvs[i];
            let degenerate = !uv[0].is_finite()
                || !uv[1].is_finite()
                || (uv[0].abs() <= 1e-4 && uv[1].abs() <= 1e-4);
            if degenerate {
                self.uvs[i] = self.box_project_uv(i, min_p, ext);
            }
        }
    }

    /// 6-panel box-projection UV for vertex `i`, packed into a non-overlapping 3x2 atlas.
    fn box_project_uv(&self, i: usize, min_p: Vec3, ext: Vec3) -> [f32; 2] {
        let p = (Vec3::from_array(self.bind_positions[i]) - min_p) / ext;
        let nm = Vec3::from_array(self.bind_normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]));
        let ax = nm.x.abs();
        let ay = nm.y.abs();
        let az = nm.z.abs();
        // Pack 6 projection directions cleanly into a non-overlapping 3x2 UV atlas.
        let (cell_u, cell_v, u_loc, v_loc) = if az >= ax && az >= ay {
            (if nm.z >= 0.0 { 0.0 } else { 1.0 }, 0.0, p.x, p.y)
        } else if ax >= ay {
            (
                if nm.x >= 0.0 { 2.0 } else { 0.0 },
                if nm.x >= 0.0 { 0.0 } else { 1.0 },
                p.z,
                p.y,
            )
        } else {
            (if nm.y >= 0.0 { 1.0 } else { 2.0 }, 1.0, p.x, p.z)
        };
        let margin = 0.06f32;
        let u = (cell_u + margin + u_loc.clamp(0.0, 1.0) * (1.0 - 2.0 * margin)) / 3.0;
        let v = (cell_v + margin + v_loc.clamp(0.0, 1.0) * (1.0 - 2.0 * margin)) / 2.0;
        [u, v]
    }

    /// Bakes soft per-vertex Ambient Occlusion (`0.0..=1.0`, `1.0` = unoccluded) over the current
    /// visible parts, active blendshapes, and posed skeleton using Fibonacci hemisphere rays + 1-ring smoothing.
    pub fn compute_ambient_occlusion(&mut self, samples: u32) {
        let count = self.bind_positions.len();
        if count == 0 {
            self.vertex_ao.clear();
            return;
        }
        let verts = self.posed_vertices();
        let active = self.active_indices();
        if active.len() < 3 {
            self.vertex_ao = vec![1.0; count];
            return;
        }

        let (min_p, max_p) = self.bounding_box();
        let ext = (max_p - min_p).max(Vec3::splat(1e-4));
        let diag = ext.length().max(1e-3);
        let max_dist = diag * 0.24;
        let bias = diag * 0.0018;

        const GRID: usize = 8;
        let inv_cell = Vec3::new(GRID as f32, GRID as f32, GRID as f32) / ext;
        let mut cells: Vec<Vec<usize>> = vec![Vec::new(); GRID * GRID * GRID];
        let mut tris: Vec<[Vec3; 3]> = Vec::with_capacity(active.len() / 3);
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); count];

        for tri in active.as_chunks::<3>().0.iter() {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let (Some(v0), Some(v1), Some(v2)) = (verts.get(i0), verts.get(i1), verts.get(i2))
            else {
                continue;
            };
            adj[i0].push(i1);
            adj[i0].push(i2);
            adj[i1].push(i0);
            adj[i1].push(i2);
            adj[i2].push(i0);
            adj[i2].push(i1);

            let p0 = Vec3::from_array(v0.position);
            let p1 = Vec3::from_array(v1.position);
            let p2 = Vec3::from_array(v2.position);
            let real_ti = tris.len();
            tris.push([p0, p1, p2]);

            let tmin = ((p0.min(p1).min(p2) - min_p) * inv_cell).floor();
            let tmax = ((p0.max(p1).max(p2) - min_p) * inv_cell).floor();
            let gx0 = (tmin.x as isize).clamp(0, (GRID - 1) as isize) as usize;
            let gy0 = (tmin.y as isize).clamp(0, (GRID - 1) as isize) as usize;
            let gz0 = (tmin.z as isize).clamp(0, (GRID - 1) as isize) as usize;
            let gx1 = (tmax.x as isize).clamp(0, (GRID - 1) as isize) as usize;
            let gy1 = (tmax.y as isize).clamp(0, (GRID - 1) as isize) as usize;
            let gz1 = (tmax.z as isize).clamp(0, (GRID - 1) as isize) as usize;
            for gz in gz0..=gz1 {
                for gy in gy0..=gy1 {
                    for gx in gx0..=gx1 {
                        cells[(gz * GRID + gy) * GRID + gx].push(real_ti);
                    }
                }
            }
        }

        let sample_count = samples.clamp(4, 64) as usize;
        let stride = if count > 16_000 { 2usize } else { 1usize };
        let mut ao = vec![1.0f32; count];
        let mut tri_stamp = vec![0u32; tris.len()];
        let mut stamp = 0u32;

        for vi in (0..count).step_by(stride) {
            let p = Vec3::from_array(verts[vi].position);
            let n = Vec3::from_array(verts[vi].normal).normalize_or_zero();
            if n.length_squared() < 1e-6 {
                continue;
            }
            let up = if n.y.abs() < 0.92 { Vec3::Y } else { Vec3::X };
            let tangent = up.cross(n).normalize_or_zero();
            let bitangent = n.cross(tangent).normalize_or_zero();
            let jitter = ((vi as f32) * 0.618_034).fract() * std::f32::consts::TAU;

            let mut occ_sum = 0.0f32;
            let origin = p + n * bias;

            for si in 0..sample_count {
                let u = (si as f32 + 0.5) / (sample_count as f32);
                let sin_theta = u.sqrt();
                let cos_theta = (1.0 - u).max(0.0).sqrt();
                let phi = (si as f32) * 2.399_963_2 + jitter;
                let dir = (tangent * (phi.cos() * sin_theta)
                    + bitangent * (phi.sin() * sin_theta)
                    + n * cos_theta)
                    .normalize_or_zero();

                stamp = stamp.wrapping_add(1);
                if stamp == 0 {
                    tri_stamp.fill(0);
                    stamp = 1;
                }

                // Sample 5 intervals along ray inside grid to keep traversal minimal and fast.
                let mut best_t = max_dist;
                for step in 0..=4 {
                    let frac = (step as f32) / 4.0;
                    let sample_pt = origin + dir * (max_dist * frac);
                    let g = ((sample_pt - min_p) * inv_cell).floor();
                    if g.x < 0.0 || g.y < 0.0 || g.z < 0.0 {
                        continue;
                    }
                    let (gx, gy, gz) = (g.x as usize, g.y as usize, g.z as usize);
                    if gx >= GRID || gy >= GRID || gz >= GRID {
                        continue;
                    }
                    for &ti in &cells[(gz * GRID + gy) * GRID + gx] {
                        if tri_stamp[ti] == stamp {
                            continue;
                        }
                        tri_stamp[ti] = stamp;
                        if let Some(t) = ray_triangle_hit(origin, dir, tris[ti], best_t) {
                            best_t = t;
                        }
                    }
                }
                if best_t < max_dist {
                    occ_sum += (1.0 - best_t / max_dist).clamp(0.0, 1.0);
                }
            }
            let val = (1.0 - occ_sum / sample_count as f32).clamp(0.05, 1.0);
            ao[vi] = val;
            if stride == 2 && vi + 1 < count {
                ao[vi + 1] = val;
            }
        }

        // Two-pass 1-ring smoothing softens sharp triangle creases without losing deep cavities.
        for _ in 0..2 {
            let prev = ao.clone();
            for vi in 0..count {
                let nbs = &adj[vi];
                if nbs.is_empty() {
                    continue;
                }
                let mut sum = 0.0f32;
                for &nb in nbs {
                    sum += prev[nb];
                }
                ao[vi] = prev[vi] * 0.55 + (sum / nbs.len() as f32) * 0.45;
            }
        }
        self.vertex_ao = ao;
    }

    /// Clears baked per-vertex AO (`vertex_ao`).
    pub fn clear_ambient_occlusion(&mut self) {
        self.vertex_ao.clear();
    }

    /// Raycasts `screen_pos` (pixels inside `viewport`) against visible `self` triangles.
    #[must_use]
    pub fn raycast_screen_to_uv(
        &self,
        screen_pos: [f32; 2],
        viewport: [f32; 2],
        camera: &Camera3D,
    ) -> Option<MeshHit3D> {
        let verts = self.posed_vertices();
        let active = self.active_indices();
        raycast_vertices_to_uv(&verts, &active, screen_pos, viewport, camera)
    }
}

fn ray_triangle_hit(origin: Vec3, dir: Vec3, tri: [Vec3; 3], max_t: f32) -> Option<f32> {
    let e1 = tri[1] - tri[0];
    let e2 = tri[2] - tri[0];
    let h = dir.cross(e2);
    let det = e1.dot(h);
    if det.abs() < 1e-7 {
        return None;
    }
    let inv_det = 1.0 / det;
    let s = origin - tri[0];
    let b1 = s.dot(h) * inv_det;
    if !(0.0..=1.0).contains(&b1) {
        return None;
    }
    let q = s.cross(e1);
    let b2 = dir.dot(q) * inv_det;
    if b2 < 0.0 || b1 + b2 > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv_det;
    (t > 1e-5 && t < max_t).then_some(t)
}

/// Ray-triangle hit in world space with interpolated mesh UV coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshHit3D {
    pub distance_t: f32,
    pub world_pos: Vec3,
    pub world_normal: Vec3,
    pub uv: [f32; 2],
    pub tri_index: usize,
}

/// Raycasts a screen coordinate `(px, py)` through `camera` onto `verts`/`indices`.
#[must_use]
pub fn raycast_vertices_to_uv(
    verts: &[GpuVertex3D],
    indices: &[u32],
    screen_pos: [f32; 2],
    viewport: [f32; 2],
    camera: &Camera3D,
) -> Option<MeshHit3D> {
    let vw = viewport[0].max(1.0);
    let vh = viewport[1].max(1.0);
    let aspect = vw / vh;
    let vp = camera.view_proj_matrix(aspect);
    if vp.determinant().abs() < 1e-8 {
        return None;
    }
    let inv_vp = vp.inverse();

    let ndc_x = (2.0 * screen_pos[0] / vw) - 1.0;
    let ndc_y = 1.0 - (2.0 * screen_pos[1] / vh);

    let near_h = inv_vp * glam::Vec4::new(ndc_x, ndc_y, 0.0, 1.0);
    let far_h = inv_vp * glam::Vec4::new(ndc_x, ndc_y, 1.0, 1.0);
    if near_h.w.abs() < 1e-7 || far_h.w.abs() < 1e-7 {
        return None;
    }
    let origin = Vec3::new(near_h.x, near_h.y, near_h.z) / near_h.w;
    let far_pt = Vec3::new(far_h.x, far_h.y, far_h.z) / far_h.w;
    let dir = (far_pt - origin).normalize_or_zero();
    if dir.length_squared() < 1e-6 {
        return None;
    }

    let mut best: Option<MeshHit3D> = None;
    for (tri_idx, tri) in indices.as_chunks::<3>().0.iter().enumerate() {
        let Some(v0) = verts.get(tri[0] as usize) else {
            continue;
        };
        let Some(v1) = verts.get(tri[1] as usize) else {
            continue;
        };
        let Some(v2) = verts.get(tri[2] as usize) else {
            continue;
        };

        let p0 = Vec3::from_array(v0.position);
        let p1 = Vec3::from_array(v1.position);
        let p2 = Vec3::from_array(v2.position);
        let e1 = p1 - p0;
        let e2 = p2 - p0;
        let h = dir.cross(e2);
        let det = e1.dot(h);
        if det.abs() < 1e-7 {
            continue;
        }
        let inv_det = 1.0 / det;
        let s = origin - p0;
        let b1 = s.dot(h) * inv_det;
        if !(-1e-5..=1.0 + 1e-5).contains(&b1) {
            continue;
        }
        let q = s.cross(e1);
        let b2 = dir.dot(q) * inv_det;
        if b2 < -1e-5 || b1 + b2 > 1.0 + 1e-5 {
            continue;
        }
        let t = e2.dot(q) * inv_det;
        if t <= 0.0 || !t.is_finite() {
            continue;
        }
        if best.is_none_or(|b| t < b.distance_t) {
            let b0 = (1.0 - b1 - b2).max(0.0);
            let b1c = b1.max(0.0);
            let b2c = b2.max(0.0);
            let sum = (b0 + b1c + b2c).max(1e-6);
            let w0 = b0 / sum;
            let w1 = b1c / sum;
            let w2 = b2c / sum;
            let u = v0.uv[0] * w0 + v1.uv[0] * w1 + v2.uv[0] * w2;
            let v = v0.uv[1] * w0 + v1.uv[1] * w1 + v2.uv[1] * w2;
            let n = (Vec3::from_array(v0.normal) * w0
                + Vec3::from_array(v1.normal) * w1
                + Vec3::from_array(v2.normal) * w2)
                .normalize_or_zero();
            best = Some(MeshHit3D {
                distance_t: t,
                world_pos: origin + dir * t,
                world_normal: n,
                uv: [u, v],
                tri_index: tri_idx,
            });
        }
    }
    best
}

/// Software-renders `mesh` painted with `tex_rgba8` (`tex_w x tex_h`) into an `RGBA8` `width x height` image.
#[must_use]
pub fn render_mesh_to_rgba(
    mesh: &Mesh3D,
    camera: &Camera3D,
    tex_rgba8: &[u8],
    tex_w: u32,
    tex_h: u32,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let w = width.clamp(16, 4096) as usize;
    let h = height.clamp(16, 4096) as usize;
    let mut out = [14u8, 18, 32, 255].repeat(w * h);
    let mut depth = vec![1.0f32; w * h];

    let verts = mesh.posed_vertices();
    let active_indices = mesh.active_indices();
    let vp = camera.view_proj_matrix(w as f32 / h as f32);
    let l = Vec3::from_array(camera.light_dir).normalize_or(Vec3::Y);
    let ao_strength = camera.ao_strength.clamp(0.0, 1.0);
    let base = mesh.material_color;
    let has_tex =
        tex_w > 0 && tex_h > 0 && tex_rgba8.len() == (tex_w as usize * tex_h as usize * 4);

    let proj_pts: Vec<(glam::Vec4, Vec3, [f32; 2], f32)> = verts
        .iter()
        .map(|v| {
            let clip = vp * glam::Vec4::new(v.position[0], v.position[1], v.position[2], 1.0);
            (clip, Vec3::from_array(v.normal), v.uv, v.ao)
        })
        .collect();

    for tri in active_indices.as_chunks::<3>().0 {
        let Some(&(c0, n0, uv0, ao0)) = proj_pts.get(tri[0] as usize) else {
            continue;
        };
        let Some(&(c1, n1, uv1, ao1)) = proj_pts.get(tri[1] as usize) else {
            continue;
        };
        let Some(&(c2, n2, uv2, ao2)) = proj_pts.get(tri[2] as usize) else {
            continue;
        };
        if c0.w <= 1e-4 || c1.w <= 1e-4 || c2.w <= 1e-4 {
            continue;
        }
        let inv_w0 = 1.0 / c0.w;
        let inv_w1 = 1.0 / c1.w;
        let inv_w2 = 1.0 / c2.w;

        let s0 = [
            ((c0.x * inv_w0 + 1.0) * 0.5) * w as f32,
            ((1.0 - c0.y * inv_w0) * 0.5) * h as f32,
            c0.z * inv_w0,
        ];
        let s1 = [
            ((c1.x * inv_w1 + 1.0) * 0.5) * w as f32,
            ((1.0 - c1.y * inv_w1) * 0.5) * h as f32,
            c1.z * inv_w1,
        ];
        let s2 = [
            ((c2.x * inv_w2 + 1.0) * 0.5) * w as f32,
            ((1.0 - c2.y * inv_w2) * 0.5) * h as f32,
            c2.z * inv_w2,
        ];

        let area = (s1[0] - s0[0]) * (s2[1] - s0[1]) - (s1[1] - s0[1]) * (s2[0] - s0[0]);
        if area.abs() < 1e-4 {
            continue;
        }
        let min_x = s0[0]
            .min(s1[0])
            .min(s2[0])
            .floor()
            .clamp(0.0, (w - 1) as f32) as usize;
        let max_x = s0[0]
            .max(s1[0])
            .max(s2[0])
            .ceil()
            .clamp(0.0, (w - 1) as f32) as usize;
        let min_y = s0[1]
            .min(s1[1])
            .min(s2[1])
            .floor()
            .clamp(0.0, (h - 1) as f32) as usize;
        let max_y = s0[1]
            .max(s1[1])
            .max(s2[1])
            .ceil()
            .clamp(0.0, (h - 1) as f32) as usize;
        let inv_area = 1.0 / area;

        for py in min_y..=max_y {
            let cy = py as f32 + 0.5;
            for px in min_x..=max_x {
                let cx = px as f32 + 0.5;
                let e0 =
                    ((s2[0] - s1[0]) * (cy - s1[1]) - (s2[1] - s1[1]) * (cx - s1[0])) * inv_area;
                let e1 =
                    ((s0[0] - s2[0]) * (cy - s2[1]) - (s0[1] - s2[1]) * (cx - s2[0])) * inv_area;
                let e2 = 1.0 - e0 - e1;
                if e0 < -1e-4 || e1 < -1e-4 || e2 < -1e-4 {
                    continue;
                }
                let z = e0 * s0[2] + e1 * s1[2] + e2 * s2[2];
                let idx = py * w + px;
                if !(0.0..=1.0).contains(&z) || z >= depth[idx] {
                    continue;
                }
                depth[idx] = z;

                let w0 = e0 * inv_w0;
                let w1 = e1 * inv_w1;
                let w2 = e2 * inv_w2;
                let w_sum = (w0 + w1 + w2).max(1e-6);
                let b0 = w0 / w_sum;
                let b1 = w1 / w_sum;
                let b2 = w2 / w_sum;

                let n = (n0 * b0 + n1 * b1 + n2 * b2).normalize_or(Vec3::Z);
                let ao_raw = (ao0 * b0 + ao1 * b1 + ao2 * b2).clamp(0.0, 1.0);
                let ao = 1.0 - (1.0 - ao_raw) * ao_strength;
                let ndotl = n.dot(l).max(0.0);
                let hemi = 0.5 + 0.5 * n.y;
                let amb_r = (0.24 * (1.0 - hemi) + 0.48 * hemi) * ao;
                let amb_g = (0.26 * (1.0 - hemi) + 0.50 * hemi) * ao;
                let amb_b = (0.34 * (1.0 - hemi) + 0.56 * hemi) * ao;
                let rim = (1.0 - n.z.abs()).clamp(0.0, 1.0).powf(2.4) * 0.18 * ao;

                let (mut ar, mut ag, mut ab) = (base[0], base[1], base[2]);
                if has_tex {
                    // Match `reference_3d.wgsl::sample_painted_bilinear` + linear lighting contract:
                    // sample sRGB paint texels bilinearly in linear color before shading, then
                    // encode lit result to display sRGB bytes below.
                    let u = (uv0[0] * b0 + uv1[0] * b1 + uv2[0] * b2).rem_euclid(1.0);
                    let v = 1.0 - (uv0[1] * b0 + uv1[1] * b1 + uv2[1] * b2).rem_euclid(1.0);
                    let fw = tex_w as f32;
                    let fh = tex_h as f32;
                    let px_f = (u * fw - 0.5).clamp(0.0, (fw - 1.0).max(0.0));
                    let py_f = (v * fh - 0.5).clamp(0.0, (fh - 1.0).max(0.0));
                    let max_x = tex_w as usize - 1;
                    let max_y = tex_h as usize - 1;
                    let x0 = (px_f.floor() as usize).min(max_x);
                    let y0 = (py_f.floor() as usize).min(max_y);
                    let x1 = (x0 + 1).min(max_x);
                    let y1 = (y0 + 1).min(max_y);
                    let fx = px_f - x0 as f32;
                    let fy = py_f - y0 as f32;
                    let sample_lin = |sx: usize, sy: usize| -> [f32; 4] {
                        let ti = (sy * tex_w as usize + sx) * 4;
                        [
                            paint_pigment::srgb_to_linear(f32::from(tex_rgba8[ti]) / 255.0),
                            paint_pigment::srgb_to_linear(f32::from(tex_rgba8[ti + 1]) / 255.0),
                            paint_pigment::srgb_to_linear(f32::from(tex_rgba8[ti + 2]) / 255.0),
                            f32::from(tex_rgba8[ti + 3]) / 255.0,
                        ]
                    };
                    let c00 = sample_lin(x0, y0);
                    let c10 = sample_lin(x1, y0);
                    let c01 = sample_lin(x0, y1);
                    let c11 = sample_lin(x1, y1);
                    let lerp4 = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] {
                        [
                            a[0] + (b[0] - a[0]) * t,
                            a[1] + (b[1] - a[1]) * t,
                            a[2] + (b[2] - a[2]) * t,
                            a[3] + (b[3] - a[3]) * t,
                        ]
                    };
                    let top = lerp4(c00, c10, fx);
                    let bot = lerp4(c01, c11, fx);
                    let painted = lerp4(top, bot, fy);
                    let ta = painted[3].clamp(0.0, 1.0);
                    ar = ar * (1.0 - ta) + painted[0] * ta;
                    ag = ag * (1.0 - ta) + painted[1] * ta;
                    ab = ab * (1.0 - ta) + painted[2] * ta;
                }

                let oi = idx * 4;
                let direct = ndotl * 0.72 * (0.35 + 0.65 * ao);
                let sr =
                    paint_pigment::linear_to_srgb((ar * (amb_r + direct) + rim).clamp(0.0, 1.0));
                let sg =
                    paint_pigment::linear_to_srgb((ag * (amb_g + direct) + rim).clamp(0.0, 1.0));
                let sb =
                    paint_pigment::linear_to_srgb((ab * (amb_b + direct) + rim).clamp(0.0, 1.0));
                out[oi] = (sr * 255.0).round() as u8;
                out[oi + 1] = (sg * 255.0).round() as u8;
                out[oi + 2] = (sb * 255.0).round() as u8;
                out[oi + 3] = 255;
            }
        }
    }
    out
}

/// Renders a 360-degree yaw turntable sequence of `frame_count` RGBA8 frames.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn render_turntable_frames(
    mesh: &Mesh3D,
    base_camera: &Camera3D,
    tex_rgba8: &[u8],
    tex_w: u32,
    tex_h: u32,
    width: u32,
    height: u32,
    frame_count: u32,
) -> Vec<Vec<u8>> {
    let count = frame_count.clamp(1, 180);
    let mut frames = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mut cam = *base_camera;
        let deg = base_camera.yaw_deg + (i as f32 / count as f32) * 360.0;
        cam.yaw_deg = ((deg + 180.0).rem_euclid(360.0)) - 180.0;
        frames.push(render_mesh_to_rgba(
            mesh, &cam, tex_rgba8, tex_w, tex_h, width, height,
        ));
    }
    frames
}

/// Interactive orbit + pan + FOV studio camera for rendering 3D references over the 2D canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera3D {
    pub enabled: bool,
    pub target: [f32; 3],
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub roll_deg: f32,
    pub distance: f32,
    pub fov_y_deg: f32,
    pub light_dir: [f32; 3],
    /// Ambient occlusion darkening intensity (`0.0` = off, `1.0` = full).
    pub ao_strength: f32,
    /// Opacity of the rendered 3D reference overlay (`0.05..=1.0`).
    pub opacity: f32,
    /// `true` renders reference softly underneath active painting layers (canvas guide mode).
    pub behind_paint: bool,
}

impl Default for Camera3D {
    fn default() -> Self {
        Self {
            enabled: false,
            target: [0.0, 0.95, 0.0],
            yaw_deg: 24.0,
            pitch_deg: 12.0,
            roll_deg: 0.0,
            distance: 3.4,
            fov_y_deg: 38.0,
            light_dir: [0.45, 0.78, 0.42],
            ao_strength: 0.75,
            opacity: 0.72,
            behind_paint: true,
        }
    }
}

impl Camera3D {
    /// Computes column-major perspective * look_at view-projection matrix for `wgpu` `[0,1]` depth,
    /// supporting full `±180°` Yaw, Pitch, and Roll without gimbal lock at the poles.
    #[must_use]
    pub fn view_proj_matrix(&self, aspect: f32) -> Mat4 {
        let yaw = self.yaw_deg.clamp(-180.0, 180.0).to_radians();
        let pitch = self.pitch_deg.clamp(-180.0, 180.0).to_radians();
        let roll = self.roll_deg.clamp(-180.0, 180.0).to_radians();
        let dist = self.distance.max(0.002);
        let tgt = Vec3::from_array(self.target);
        let q_cam = Quat::from_rotation_y(yaw)
            * Quat::from_rotation_x(-pitch)
            * Quat::from_rotation_z(roll);
        let eye = tgt + q_cam * Vec3::new(0.0, 0.0, dist);
        let s = (q_cam * Vec3::X).normalize_or_zero();
        let u = (q_cam * Vec3::Y).normalize_or_zero();
        let f = -(q_cam * Vec3::Z).normalize_or_zero();
        let view = Mat4::from_cols(
            glam::Vec4::new(s.x, u.x, -f.x, 0.0),
            glam::Vec4::new(s.y, u.y, -f.y, 0.0),
            glam::Vec4::new(s.z, u.z, -f.z, 0.0),
            glam::Vec4::new(-s.dot(eye), -u.dot(eye), f.dot(eye), 1.0),
        );
        let fov_rad = self.fov_y_deg.clamp(2.0, 120.0).to_radians();
        let f_proj = 1.0 / (0.5 * fov_rad).tan();
        let near = (dist * 0.002).clamp(0.0001, 0.25);
        let far = (dist * 100.0).max(20_000.0);
        let nf = 1.0 / (near - far);
        let proj = Mat4::from_cols(
            glam::Vec4::new(f_proj / aspect.max(0.1), 0.0, 0.0, 0.0),
            glam::Vec4::new(0.0, f_proj, 0.0, 0.0),
            glam::Vec4::new(0.0, 0.0, far * nf, -1.0),
            glam::Vec4::new(0.0, 0.0, near * far * nf, 0.0),
        );
        proj * view
    }

    /// Centers and distances `self` nicely to fit `mesh` inside the viewport.
    pub fn frame_mesh(&mut self, mesh: &Mesh3D) {
        let (min_p, max_p) = mesh.bounding_box();
        let center = (min_p + max_p) * 0.5;
        let radius = ((max_p - min_p) * 0.5).length().max(0.15);
        self.target = center.to_array();
        let half_fov = (self.fov_y_deg.clamp(5.0, 120.0) * 0.5).to_radians();
        self.distance = ((radius / half_fov.sin().max(0.1)) * 1.15).clamp(0.01, 2500.0);
        self.opacity = 1.0;
        self.behind_paint = false;
    }

    /// Orbits camera yaw/pitch from pixel drag deltas.
    pub fn orbit_by(&mut self, dx_px: f32, dy_px: f32) {
        let next_yaw = self.yaw_deg - dx_px * 0.35;
        self.yaw_deg = ((next_yaw + 180.0).rem_euclid(360.0)) - 180.0;
        self.pitch_deg = (self.pitch_deg - dy_px * 0.35).clamp(-89.0, 89.0);
    }

    /// Pans camera target laterally in view-aligned X/Y space from pixel drag deltas.
    pub fn pan_screen(&mut self, dx_px: f32, dy_px: f32) {
        let yaw = self.yaw_deg.to_radians();
        let pitch = self.pitch_deg.to_radians();
        let roll = self.roll_deg.to_radians();
        let q = Quat::from_rotation_y(yaw)
            * Quat::from_rotation_x(-pitch)
            * Quat::from_rotation_z(roll);
        let scale = self.distance.max(0.005) * 0.0022;
        let right = q * Vec3::X;
        let up = q * Vec3::Y;
        let tgt = Vec3::from_array(self.target) - right * (dx_px * scale) + up * (dy_px * scale);
        self.target = tgt.to_array();
    }

    /// Zooms camera distance multiplicatively around target (`factor > 1.0` moves closer).
    pub fn zoom_by(&mut self, factor: f32) {
        if factor.is_finite() && factor > 0.0 {
            self.distance = (self.distance / factor).clamp(0.005, 5000.0);
        }
    }
}

#[derive(Default)]
struct MannequinBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    skin: Vec<SkinWeight>,
}

impl MannequinBuilder {
    fn append_box(&mut self, center: Vec3, half: Vec3, joint_idx: u16) {
        let base = self.positions.len() as u32;
        let corners = [
            Vec3::new(-half.x, -half.y, half.z),
            Vec3::new(half.x, -half.y, half.z),
            Vec3::new(half.x, half.y, half.z),
            Vec3::new(-half.x, half.y, half.z),
            Vec3::new(-half.x, -half.y, -half.z),
            Vec3::new(half.x, -half.y, -half.z),
            Vec3::new(half.x, half.y, -half.z),
            Vec3::new(-half.x, half.y, -half.z),
        ];
        let faces: [([usize; 4], [f32; 3]); 6] = [
            ([0, 1, 2, 3], [0.0, 0.0, 1.0]),
            ([5, 4, 7, 6], [0.0, 0.0, -1.0]),
            ([4, 0, 3, 7], [-1.0, 0.0, 0.0]),
            ([1, 5, 6, 2], [1.0, 0.0, 0.0]),
            ([3, 2, 6, 7], [0.0, 1.0, 0.0]),
            ([4, 5, 1, 0], [0.0, -1.0, 0.0]),
        ];
        let sw = SkinWeight {
            joints: [joint_idx, 0, 0, 0],
            weights: [1.0, 0.0, 0.0, 0.0],
        };
        for (idx_offset, (quad, n)) in faces.into_iter().enumerate() {
            let vbase = base + (idx_offset as u32) * 4;
            for (q_idx, &ci) in quad.iter().enumerate() {
                self.positions.push((center + corners[ci]).to_array());
                self.normals.push(n);
                let uv = match q_idx {
                    0 => [0.0, 0.0],
                    1 => [1.0, 0.0],
                    2 => [1.0, 1.0],
                    _ => [0.0, 1.0],
                };
                self.uvs.push(uv);
                self.skin.push(sw);
            }
            self.indices.extend_from_slice(&[
                vbase,
                vbase + 1,
                vbase + 2,
                vbase,
                vbase + 2,
                vbase + 3,
            ]);
        }
    }
}

/// Builds an articulated 15-joint stylized artist mannequin for immediate posing and lighting studies.
#[must_use]
pub fn builtin_mannequin() -> Mesh3D {
    let joints = vec![
        Joint3D {
            name: "Pelvis".to_string(),
            parent: None,
            local_bind: Transform3D {
                translation: Vec3::new(0.0, 0.92, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.20,
        },
        Joint3D {
            name: "Torso".to_string(),
            parent: Some(0),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, 0.24, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.34,
        },
        Joint3D {
            name: "Head".to_string(),
            parent: Some(1),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, 0.34, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.24,
        },
        Joint3D {
            name: "L Upper Arm".to_string(),
            parent: Some(1),
            local_bind: Transform3D {
                translation: Vec3::new(-0.24, 0.24, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.28,
        },
        Joint3D {
            name: "L Forearm".to_string(),
            parent: Some(3),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, -0.28, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.26,
        },
        Joint3D {
            name: "L Hand".to_string(),
            parent: Some(4),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, -0.26, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.12,
        },
        Joint3D {
            name: "R Upper Arm".to_string(),
            parent: Some(1),
            local_bind: Transform3D {
                translation: Vec3::new(0.24, 0.24, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.28,
        },
        Joint3D {
            name: "R Forearm".to_string(),
            parent: Some(6),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, -0.28, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.26,
        },
        Joint3D {
            name: "R Hand".to_string(),
            parent: Some(7),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, -0.26, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.12,
        },
        Joint3D {
            name: "L Thigh".to_string(),
            parent: Some(0),
            local_bind: Transform3D {
                translation: Vec3::new(-0.11, -0.06, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.42,
        },
        Joint3D {
            name: "L Shin".to_string(),
            parent: Some(9),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, -0.42, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.42,
        },
        Joint3D {
            name: "L Foot".to_string(),
            parent: Some(10),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, -0.42, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.14,
        },
        Joint3D {
            name: "R Thigh".to_string(),
            parent: Some(0),
            local_bind: Transform3D {
                translation: Vec3::new(0.11, -0.06, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.42,
        },
        Joint3D {
            name: "R Shin".to_string(),
            parent: Some(12),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, -0.42, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.42,
        },
        Joint3D {
            name: "R Foot".to_string(),
            parent: Some(13),
            local_bind: Transform3D {
                translation: Vec3::new(0.0, -0.42, 0.0),
                ..Transform3D::default()
            },
            pose_euler_deg: Vec3::ZERO,
            bone_length: 0.14,
        },
    ];

    let skeleton = Skeleton3D { joints };
    let bind = skeleton.compute_bind_world_matrices();
    let mut b = MannequinBuilder::default();

    let mut parts = Vec::new();
    let mut track = |label: &str, f: &dyn Fn(&mut MannequinBuilder)| {
        let start = b.indices.len() as u32;
        f(&mut b);
        let len = b.indices.len() as u32 - start;
        parts.push(MeshPart3D {
            name: label.to_string(),
            first_index: start,
            index_count: len,
            visible: true,
        });
    };

    track("Torso & Pelvis", &|b| {
        b.append_box(
            bind[0].transform_point3(Vec3::new(0.0, 0.05, 0.0)),
            Vec3::new(0.14, 0.09, 0.09),
            0,
        );
        b.append_box(
            bind[1].transform_point3(Vec3::new(0.0, 0.11, 0.0)),
            Vec3::new(0.17, 0.17, 0.10),
            1,
        );
    });
    track("Head", &|b| {
        b.append_box(
            bind[2].transform_point3(Vec3::new(0.0, 0.14, 0.0)),
            Vec3::new(0.095, 0.115, 0.105),
            2,
        );
    });
    track("Left Arm", &|b| {
        b.append_box(
            bind[3].transform_point3(Vec3::new(0.0, -0.14, 0.0)),
            Vec3::new(0.045, 0.135, 0.045),
            3,
        );
        b.append_box(
            bind[4].transform_point3(Vec3::new(0.0, -0.13, 0.0)),
            Vec3::new(0.038, 0.125, 0.038),
            4,
        );
        b.append_box(
            bind[5].transform_point3(Vec3::new(0.0, -0.05, 0.0)),
            Vec3::new(0.03, 0.05, 0.02),
            5,
        );
    });
    track("Right Arm", &|b| {
        b.append_box(
            bind[6].transform_point3(Vec3::new(0.0, -0.14, 0.0)),
            Vec3::new(0.045, 0.135, 0.045),
            6,
        );
        b.append_box(
            bind[7].transform_point3(Vec3::new(0.0, -0.13, 0.0)),
            Vec3::new(0.038, 0.125, 0.038),
            7,
        );
        b.append_box(
            bind[8].transform_point3(Vec3::new(0.0, -0.05, 0.0)),
            Vec3::new(0.03, 0.05, 0.02),
            8,
        );
    });
    track("Left Leg", &|b| {
        b.append_box(
            bind[9].transform_point3(Vec3::new(0.0, -0.21, 0.0)),
            Vec3::new(0.062, 0.20, 0.062),
            9,
        );
        b.append_box(
            bind[10].transform_point3(Vec3::new(0.0, -0.21, 0.0)),
            Vec3::new(0.048, 0.20, 0.048),
            10,
        );
        b.append_box(
            bind[11].transform_point3(Vec3::new(0.0, -0.04, 0.05)),
            Vec3::new(0.048, 0.035, 0.10),
            11,
        );
    });
    track("Right Leg", &|b| {
        b.append_box(
            bind[12].transform_point3(Vec3::new(0.0, -0.21, 0.0)),
            Vec3::new(0.062, 0.20, 0.062),
            12,
        );
        b.append_box(
            bind[13].transform_point3(Vec3::new(0.0, -0.21, 0.0)),
            Vec3::new(0.048, 0.20, 0.048),
            13,
        );
        b.append_box(
            bind[14].transform_point3(Vec3::new(0.0, -0.04, 0.05)),
            Vec3::new(0.048, 0.035, 0.10),
            14,
        );
    });

    // Built-in hero-chest & broad-shoulders morph targets (vert indices 24..48 = torso box).
    let broad_deltas: Vec<(u32, [f32; 3])> = b
        .positions
        .iter()
        .enumerate()
        .skip(24)
        .take(24)
        .map(|(i, p)| {
            (
                i as u32,
                [p[0].signum() * 0.055, 0.02, p[2].signum() * 0.03],
            )
        })
        .collect();

    Mesh3D {
        name: "Artist Mannequin".to_string(),
        bind_positions: b.positions,
        bind_normals: b.normals,
        uvs: b.uvs,
        indices: b.indices,
        skin_weights: b.skin,
        material_color: [0.82, 0.80, 0.78, 1.0],
        skeleton,
        parts,
        blendshapes: vec![BlendShape3D {
            name: "Broad Torso".to_string(),
            deltas: broad_deltas,
            weight: 0.0,
        }],
        vertex_ao: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fk_pose_and_two_bone_ik_solve_reach_target() {
        let mut mesh = builtin_mannequin();
        assert_eq!(mesh.skeleton.joints.len(), 15);
        assert!(!mesh.indices.is_empty());

        // Reach right hand (root=6, mid=7, end=8) forward-upward cleanly.
        let tgt = Vec3::new(0.45, 1.35, 0.28);
        mesh.skeleton
            .solve_two_bone_ik(6, 7, 8, tgt, Vec3::new(0.0, -0.3, -1.0))
            .unwrap();
        let world = mesh.skeleton.compute_world_matrices();
        let hand_pos = world[8].transform_point3(Vec3::ZERO);
        let err = (hand_pos - tgt).length();
        assert!(
            err < 0.12,
            "IK error too high: {err} (hand={hand_pos:?}, tgt={tgt:?})"
        );

        let verts = mesh.posed_vertices();
        assert_eq!(verts.len(), mesh.bind_positions.len());
    }

    #[test]
    fn camera_orbit_supports_full_180_yaw_pitch_roll() {
        for (yaw, pitch, roll) in [
            (0.0, 90.0, 0.0),
            (-180.0, -180.0, 180.0),
            (180.0, 180.0, -90.0),
        ] {
            let cam = Camera3D {
                yaw_deg: yaw,
                pitch_deg: pitch,
                roll_deg: roll,
                ..Camera3D::default()
            };
            let m = cam.view_proj_matrix(16.0 / 9.0);
            assert!(m.to_cols_array().iter().all(|v| v.is_finite()));
            assert!(m.determinant().abs() > 1e-4);
        }
        let mut cam = Camera3D::default();
        cam.zoom_by(1000.0);
        assert!((cam.distance - 0.005).abs() < 1e-6);
        assert!(cam.view_proj_matrix(16.0 / 9.0).determinant().abs() > 1e-8);
        cam.zoom_by(1e-7);
        assert!((cam.distance - 5000.0).abs() < 1e-3);
        assert!(cam.view_proj_matrix(16.0 / 9.0).determinant().abs() > 1e-8);
    }

    #[test]
    fn raycast_screen_to_uv_hits_centered_quad_and_auto_uvs_work() {
        let mut mesh = Mesh3D::unskinned(
            "Quad",
            vec![
                [-1.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
                [1.0, 1.0, 0.0],
                [-1.0, 1.0, 0.0],
            ],
            vec![[0.0, 0.0, 1.0]; 4],
            Vec::new(),
            vec![0, 1, 2, 0, 2, 3],
            Vec::new(),
        );
        mesh.ensure_valid_uvs();
        assert_eq!(mesh.uvs.len(), 4);
        assert!(mesh.uvs.iter().any(|uv| uv[0] > 0.05 || uv[1] > 0.05));

        let cam = Camera3D {
            enabled: true,
            target: [0.0, 0.0, 0.0],
            yaw_deg: 0.0,
            pitch_deg: 0.0,
            roll_deg: 0.0,
            distance: 4.0,
            ..Camera3D::default()
        };
        let hit = mesh
            .raycast_screen_to_uv([400.0, 300.0], [800.0, 600.0], &cam)
            .expect("center screen ray must hit quad");
        assert!((hit.world_pos.x).abs() < 1e-3);
        assert!((hit.world_pos.y).abs() < 1e-3);
        assert!(hit.uv[0] > 0.0 && hit.uv[0] < 1.0);
        // Miss corner outside quad cleanly.
        assert!(
            mesh.raycast_screen_to_uv([5.0, 5.0], [800.0, 600.0], &cam)
                .is_none()
        );

        // Software turntable renderer outputs distinct valid RGBA8 frames.
        let tex = [240u8, 60, 40, 255].repeat(16 * 16);
        let frames = render_turntable_frames(&mesh, &cam, &tex, 16, 16, 64, 64, 4);
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0].len(), 64 * 64 * 4);
        let mid = (32 * 64 + 32) * 4;
        assert!(frames[0][mid] > frames[0][mid + 2]);
        assert_ne!(frames[0], frames[1]);
    }

    #[test]
    fn parts_blendshapes_and_auto_ao_compute_cleanly() {
        let mut man = builtin_mannequin();
        assert!(!man.parts.is_empty());
        assert!(!man.blendshapes.is_empty());

        let full_tris = man.active_indices().len();
        man.parts[1].visible = false; // Hide Head
        assert!(man.active_indices().len() < full_tris);
        man.parts[1].visible = true;

        let before = man.posed_vertices()[24].position;
        man.blendshapes[0].weight = 1.0;
        let after = man.posed_vertices()[24].position;
        assert_ne!(before, after);

        man.compute_ambient_occlusion(12);
        assert_eq!(man.vertex_ao.len(), man.bind_positions.len());
        assert!(
            man.vertex_ao
                .iter()
                .all(|&v| v.is_finite() && (0.0..=1.0).contains(&v))
        );
        // Enclosed crevice joints must darken below unoccluded crown (1.0).
        let min_ao = man.vertex_ao.iter().copied().fold(1.0f32, f32::min);
        assert!(
            min_ao < 0.99,
            "expected crevice darkening in mannequin AO, got min={min_ao}"
        );
    }

    #[test]
    fn ensure_valid_uvs_repairs_degenerate_zero_uvs_in_authored_meshes() {
        // Authored mesh where two vertices lost their UVs (degenerate [0,0])
        // and one is non-finite: the authored UVs must survive, and the
        // degenerate ones must be box-projected instead of staying pinned to
        // the atlas origin.
        let mut mesh = Mesh3D::unskinned(
            "Mixed",
            vec![
                [-1.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
                [1.0, 1.0, 0.0],
                [-1.0, 1.0, 0.0],
            ],
            vec![[0.0, 0.0, 1.0]; 4],
            vec![[0.0, 0.0], [0.0, 0.0], [0.5, 0.5], [f32::NAN, 0.25]],
            vec![0, 1, 2, 0, 2, 3],
            Vec::new(),
        );
        mesh.ensure_valid_uvs();
        assert_eq!(mesh.uvs.len(), 4);
        // Authored UV untouched.
        assert_eq!(mesh.uvs[2], [0.5, 0.5]);
        // Degenerate + non-finite UVs are replaced with finite, in-range,
        // non-origin values.
        for i in [0usize, 1, 3] {
            let uv = mesh.uvs[i];
            assert!(
                uv[0].is_finite() && uv[1].is_finite(),
                "vert {i} non-finite"
            );
            assert!(
                uv[0] >= 0.0 && uv[0] <= 1.0 && uv[1] >= 0.0 && uv[1] <= 1.0,
                "vert {i} out of range"
            );
            assert!(
                uv[0].abs() > 1e-4 || uv[1].abs() > 1e-4,
                "vert {i} still degenerate: {uv:?}"
            );
        }
        // The two zero-UV vertices share a normal, so they land on distinct
        // panel cells based on position — they must not both sit at [0,0].
        assert_ne!(mesh.uvs[0], mesh.uvs[1]);
    }

    #[test]
    fn degenerate_rig_cases_behave_safely() {
        // 1. Zero-bone skeleton with non-empty skin_weights falls back cleanly to rest pose.
        let mut zero_bone = Mesh3D::unskinned(
            "ZeroBone",
            vec![[1.0, 2.0, 3.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            vec![DEFAULT_NORMAL; 3],
            vec![[0.0, 0.0]; 3],
            vec![0, 1, 2],
            Vec::new(),
        );
        zero_bone.skin_weights = vec![SkinWeight::default(); 3];
        let verts = zero_bone.posed_vertices();
        assert_eq!(verts[0].position, [1.0, 2.0, 3.0]);

        // 2. Rigged mesh with all-zero vertex weight preserves rest vertex position.
        let mut rigged = zero_bone.clone();
        rigged.skeleton = Skeleton3D {
            joints: vec![
                Joint3D {
                    name: "Root".to_string(),
                    parent: None,
                    local_bind: Transform3D::default(),
                    pose_euler_deg: Vec3::new(0.0, 0.0, 45.0),
                    bone_length: 1.0,
                },
                Joint3D {
                    name: "Mid".to_string(),
                    parent: Some(0),
                    local_bind: Transform3D {
                        translation: Vec3::new(0.0, 1.0, 0.0),
                        ..Transform3D::default()
                    },
                    pose_euler_deg: Vec3::ZERO,
                    bone_length: 1.0,
                },
                Joint3D {
                    name: "End".to_string(),
                    parent: Some(1),
                    local_bind: Transform3D {
                        translation: Vec3::new(0.0, 1.0, 0.0),
                        ..Transform3D::default()
                    },
                    pose_euler_deg: Vec3::ZERO,
                    bone_length: 0.5,
                },
            ],
        };
        rigged.skin_weights = vec![
            SkinWeight {
                joints: [0; 4],
                weights: [0.0; 4],
            };
            3
        ];
        assert_eq!(rigged.posed_vertices()[0].position, [1.0, 2.0, 3.0]);

        // 3. Coincident IK root/target returns Ok without NaNs; bad chain returns InvalidRig.
        let root_world = rigged.skeleton.compute_world_matrices()[0].transform_point3(Vec3::ZERO);
        rigged
            .skeleton
            .solve_two_bone_ik(0, 1, 2, root_world, Vec3::Z)
            .unwrap();
        for j in &rigged.skeleton.joints {
            assert!(j.pose_euler_deg.is_finite());
        }
        assert!(matches!(
            rigged.skeleton.solve_two_bone_ik(0, 2, 1, Vec3::Y, Vec3::Z),
            Err(Ruler3dError::InvalidRig(_))
        ));
        assert!(matches!(
            rigged
                .skeleton
                .solve_two_bone_ik(0, 1, 99, Vec3::Y, Vec3::Z),
            Err(Ruler3dError::InvalidRig(_))
        ));
    }
}
