//! Perspective & symmetry drawing rulers, pure-Rust `.obj`/`.mtl` and `.fbx`
//! 3D mesh loaders, Forward/Inverse Kinematics skeleton posing, and built-in
//! artist mannequin geometry (Phase 6).

pub mod mesh_io;
pub mod perspective;
pub mod skeleton;

use thiserror::Error;

pub use mesh_io::load_mesh_file;
pub use perspective::{
    GuideKind, GuideSegment, PerspectiveMode, PerspectiveRuler, SnapStrokeLock, SymmetryMode,
};
pub use skeleton::{
    BlendShape3D, Camera3D, DEFAULT_MATERIAL_COLOR, DEFAULT_NORMAL, GpuVertex3D, Joint3D, Mesh3D,
    MeshHit3D, MeshPart3D, RotationOrder, Skeleton3D, SkinWeight, Transform3D, builtin_mannequin,
    raycast_vertices_to_uv, render_mesh_to_rgba, render_turntable_frames,
};

/// Typed errors returned by `rulers_3d` mesh parsers and rigging solvers.
#[derive(Debug, Error)]
pub enum Ruler3dError {
    /// Filesystem I/O error loading model or material file.
    #[error("I/O error reading 3D file: {0}")]
    Io(#[from] std::io::Error),

    /// Malformed or unsupported `.obj` / `.mtl` file.
    #[error("malformed OBJ/MTL data: {0}")]
    MalformedObj(String),

    /// Malformed, truncated, or unsupported `.fbx` payload.
    #[error("malformed FBX data: {0}")]
    MalformedFbx(String),

    /// Unsupported 3D model file extension.
    #[error("unsupported 3D format: {0}")]
    UnsupportedFormat(String),

    /// Invalid joint index or degenerate bone chain passed to FK/IK solver.
    #[error("invalid skeleton rig operation: {0}")]
    InvalidRig(String),
}
