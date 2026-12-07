//! Pure-Rust 3D mesh, articulated skeleton hierarchy, Forward Kinematics (FK),
//! 2-bone analytic Inverse Kinematics (IK), camera orbit/projection, and the
//! built-in artist mannequin.

use bytemuck::{Pod, Zeroable};
use glam::{EulerRot, Mat4, Quat, Vec3};

use crate::Ruler3dError;

/// Interleaved 3D vertex uploaded directly to the `reference_3d.wgsl` vertex buffer (`32` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct GpuVertex3D {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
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

/// Local TRS bone/model transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform3D {
    pub translation: Vec3,
    pub rotation_euler_deg: Vec3,
    pub scale: Vec3,
}

impl Default for Transform3D {
    fn default() -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation_euler_deg: Vec3::ZERO,
            scale: Vec3::ONE,
        }
    }
}

impl Transform3D {
    /// Converts TRS components into a column-major 4x4 affine matrix (`YXZ` Euler).
    #[must_use]
    pub fn to_matrix(self) -> Mat4 {
        let q = Quat::from_euler(
            EulerRot::YXZ,
            self.rotation_euler_deg.y.to_radians(),
            self.rotation_euler_deg.x.to_radians(),
            self.rotation_euler_deg.z.to_radians(),
        );
        Mat4::from_scale_rotation_translation(self.scale, q, self.translation)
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
            let bind_q = Quat::from_euler(
                EulerRot::YXZ,
                j.local_bind.rotation_euler_deg.y.to_radians(),
                j.local_bind.rotation_euler_deg.x.to_radians(),
                j.local_bind.rotation_euler_deg.z.to_radians(),
            );
            let pose_q = Quat::from_euler(
                EulerRot::YXZ,
                j.pose_euler_deg.y.to_radians(),
                j.pose_euler_deg.x.to_radians(),
                j.pose_euler_deg.z.to_radians(),
            );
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

    /// Returns `(start_world, end_world, joint_idx)` line segments for bone gizmo overlays.
    #[must_use]
    pub fn bone_segments_world(&self) -> Vec<([f32; 3], [f32; 3], usize)> {
        let world = self.compute_world_matrices();
        let mut segs = Vec::with_capacity(self.joints.len());
        for (idx, j) in self.joints.iter().enumerate() {
            let start = world[idx].transform_point3(Vec3::ZERO);
            if let Some(p) = j.parent
                && p < world.len()
            {
                let parent_pos = world[p].transform_point3(Vec3::ZERO);
                segs.push((parent_pos.to_array(), start.to_array(), idx));
            } else {
                let tip = world[idx].transform_point3(Vec3::new(0.0, j.bone_length.max(0.1), 0.0));
                segs.push((start.to_array(), tip.to_array(), idx));
            }
        }
        segs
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
            let bind_q = Quat::from_euler(
                EulerRot::YXZ,
                self.joints[root_idx].local_bind.rotation_euler_deg.y.to_radians(),
                self.joints[root_idx].local_bind.rotation_euler_deg.x.to_radians(),
                self.joints[root_idx].local_bind.rotation_euler_deg.z.to_radians(),
            );
            let q_root = Quat::from_rotation_arc(rest_upper_dir, desired_upper_local) * bind_q.inverse();
            let (y, x, z) = q_root.to_euler(EulerRot::YXZ);
            self.joints[root_idx].pose_euler_deg =
                Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees());
        }

        let updated_world = self.compute_world_matrices();
        let root_world_q = Quat::from_mat4(&updated_world[root_idx]);
        let rest_lower_dir = self.joints[end_idx].local_bind.translation.normalize_or_zero();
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

/// Complete 3D reference mesh plus optional skeleton rig.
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
}

impl Mesh3D {
    /// Evaluates Linear Blend Skinning across `self.skeleton` and returns GPU vertices.
    #[must_use]
    pub fn posed_vertices(&self) -> Vec<GpuVertex3D> {
        let count = self.bind_positions.len();
        if count == 0 {
            return Vec::new();
        }
        if self.skin_weights.len() != count || self.skeleton.joints.is_empty() {
            return (0..count)
                .map(|i| GpuVertex3D {
                    position: self.bind_positions[i],
                    normal: self.bind_normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]),
                    uv: self.uvs.get(i).copied().unwrap_or([0.0, 0.0]),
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
                let bp = Vec3::from_array(self.bind_positions[i]);
                let bn = Vec3::from_array(
                    self.bind_normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]),
                );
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
                }
            })
            .collect()
    }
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
        let dist = self.distance.max(0.02);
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
        let near = (dist * 0.01).clamp(0.001, 0.25);
        let far = (dist * 50.0).max(2000.0);
        let nf = 1.0 / (near - far);
        let proj = Mat4::from_cols(
            glam::Vec4::new(f_proj / aspect.max(0.1), 0.0, 0.0, 0.0),
            glam::Vec4::new(0.0, f_proj, 0.0, 0.0),
            glam::Vec4::new(0.0, 0.0, far * nf, -1.0),
            glam::Vec4::new(0.0, 0.0, near * far * nf, 0.0),
        );
        proj * view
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
            self.indices
                .extend_from_slice(&[vbase, vbase + 1, vbase + 2, vbase, vbase + 2, vbase + 3]);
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

    // Pelvis (0), Torso (1), Head (2)
    b.append_box(bind[0].transform_point3(Vec3::new(0.0, 0.05, 0.0)), Vec3::new(0.14, 0.09, 0.09), 0);
    b.append_box(bind[1].transform_point3(Vec3::new(0.0, 0.11, 0.0)), Vec3::new(0.17, 0.17, 0.10), 1);
    b.append_box(bind[2].transform_point3(Vec3::new(0.0, 0.14, 0.0)), Vec3::new(0.095, 0.115, 0.105), 2);
    // Arms (3..=8)
    b.append_box(bind[3].transform_point3(Vec3::new(0.0, -0.14, 0.0)), Vec3::new(0.045, 0.135, 0.045), 3);
    b.append_box(bind[4].transform_point3(Vec3::new(0.0, -0.13, 0.0)), Vec3::new(0.038, 0.125, 0.038), 4);
    b.append_box(bind[5].transform_point3(Vec3::new(0.0, -0.05, 0.0)), Vec3::new(0.03, 0.05, 0.02), 5);
    b.append_box(bind[6].transform_point3(Vec3::new(0.0, -0.14, 0.0)), Vec3::new(0.045, 0.135, 0.045), 6);
    b.append_box(bind[7].transform_point3(Vec3::new(0.0, -0.13, 0.0)), Vec3::new(0.038, 0.125, 0.038), 7);
    b.append_box(bind[8].transform_point3(Vec3::new(0.0, -0.05, 0.0)), Vec3::new(0.03, 0.05, 0.02), 8);
    // Legs (9..=14)
    b.append_box(bind[9].transform_point3(Vec3::new(0.0, -0.21, 0.0)), Vec3::new(0.062, 0.20, 0.062), 9);
    b.append_box(bind[10].transform_point3(Vec3::new(0.0, -0.21, 0.0)), Vec3::new(0.048, 0.20, 0.048), 10);
    b.append_box(bind[11].transform_point3(Vec3::new(0.0, -0.04, 0.05)), Vec3::new(0.048, 0.035, 0.10), 11);
    b.append_box(bind[12].transform_point3(Vec3::new(0.0, -0.21, 0.0)), Vec3::new(0.062, 0.20, 0.062), 12);
    b.append_box(bind[13].transform_point3(Vec3::new(0.0, -0.21, 0.0)), Vec3::new(0.048, 0.20, 0.048), 13);
    b.append_box(bind[14].transform_point3(Vec3::new(0.0, -0.04, 0.05)), Vec3::new(0.048, 0.035, 0.10), 14);

    Mesh3D {
        name: "Artist Mannequin".to_string(),
        bind_positions: b.positions,
        bind_normals: b.normals,
        uvs: b.uvs,
        indices: b.indices,
        skin_weights: b.skin,
        material_color: [0.82, 0.80, 0.78, 1.0],
        skeleton,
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
        assert!(err < 0.12, "IK error too high: {err} (hand={hand_pos:?}, tgt={tgt:?})");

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
    }
}
