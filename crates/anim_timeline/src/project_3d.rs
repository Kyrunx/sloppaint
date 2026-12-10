//! Binary `.3dslop` project format storing an embedded `.obj`/`.fbx` 3D mesh,
//! orbit camera state, and a full multi-layer painted UV texture [`Document`].

use std::path::Path;

use layer_psd::Document;
use rulers_3d::{BlendShape3D, Camera3D, Mesh3D, MeshPart3D, Skeleton3D};

use crate::project::{Reader, decode_document, encode_document, write_f32, write_str, write_u32};
use crate::timeline::AnimError;

const PROJECT_3D_MAGIC_V1: &[u8; 8] = b"3DSLP001";
const PROJECT_3D_MAGIC_V2: &[u8; 8] = b"3DSLP002";

/// Texture dimension bounds for `.3dslop` projects. The paint texture is uploaded
/// as `Rgba32Float` (16 bytes/texel), so 8192² would need ~1 GiB of VRAM and can
/// exceed device limits; the app itself never creates documents beyond this range.
const MIN_TEX_DIM: u32 = 64;
const MAX_TEX_DIM: u32 = 4096;

/// Complete saveable 3D texture-painting workspace holding mesh geometry, UVs, camera, and texture layers.
#[derive(Debug, Clone)]
pub struct Slop3dProject {
    pub tex_width: u32,
    pub tex_height: u32,
    pub model_source: String,
    pub mesh: Mesh3D,
    pub camera: Camera3D,
    pub document: Document,
}

/// Saves `project` to `path` in the lossless binary `.3dslop` format.
pub fn save_slop3d_project(project: &Slop3dProject, path: &Path) -> Result<(), AnimError> {
    let bytes = encode_slop3d_project(project)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Loads a [`Slop3dProject`] from disk, validating headers and bounds.
pub fn load_slop3d_project(path: &Path) -> Result<Slop3dProject, AnimError> {
    let bytes = std::fs::read(path)?;
    decode_slop3d_project(&bytes)
}

/// Serializes a `.3dslop` project to an in-memory buffer.
pub fn encode_slop3d_project(project: &Slop3dProject) -> Result<Vec<u8>, AnimError> {
    let mut w = Vec::with_capacity(64 * 1024);
    w.extend_from_slice(PROJECT_3D_MAGIC_V2);
    write_u32(&mut w, project.tex_width);
    write_u32(&mut w, project.tex_height);
    write_str(&mut w, &project.model_source);

    // Camera state.
    let cam = &project.camera;
    for f in cam.target {
        write_f32(&mut w, f);
    }
    write_f32(&mut w, cam.yaw_deg);
    write_f32(&mut w, cam.pitch_deg);
    write_f32(&mut w, cam.roll_deg);
    write_f32(&mut w, cam.distance);
    write_f32(&mut w, cam.fov_y_deg);
    for f in cam.light_dir {
        write_f32(&mut w, f);
    }

    // Mesh geometry.
    let m = &project.mesh;
    write_str(&mut w, &m.name);
    for f in m.material_color {
        write_f32(&mut w, f);
    }
    write_u32(&mut w, m.bind_positions.len() as u32);
    for p in &m.bind_positions {
        for f in p {
            write_f32(&mut w, *f);
        }
    }
    write_u32(&mut w, m.bind_normals.len() as u32);
    for n in &m.bind_normals {
        for f in n {
            write_f32(&mut w, *f);
        }
    }
    write_u32(&mut w, m.uvs.len() as u32);
    for uv in &m.uvs {
        write_f32(&mut w, uv[0]);
        write_f32(&mut w, uv[1]);
    }
    write_u32(&mut w, m.indices.len() as u32);
    for &idx in &m.indices {
        write_u32(&mut w, idx);
    }

    // V2 metadata: camera AO strength, parts visibility, blendshapes, and baked vertex AO.
    write_f32(&mut w, cam.ao_strength);
    write_u32(&mut w, m.parts.len() as u32);
    for pt in &m.parts {
        write_str(&mut w, &pt.name);
        write_u32(&mut w, pt.first_index);
        write_u32(&mut w, pt.index_count);
        w.push(u8::from(pt.visible));
    }
    write_u32(&mut w, m.blendshapes.len() as u32);
    for bs in &m.blendshapes {
        write_str(&mut w, &bs.name);
        write_f32(&mut w, bs.weight);
        write_u32(&mut w, bs.deltas.len() as u32);
        for &(vi, d) in &bs.deltas {
            write_u32(&mut w, vi);
            write_f32(&mut w, d[0]);
            write_f32(&mut w, d[1]);
            write_f32(&mut w, d[2]);
        }
    }
    write_u32(&mut w, m.vertex_ao.len() as u32);
    for &ao in &m.vertex_ao {
        write_f32(&mut w, ao);
    }

    // Multi-layer texture document.
    encode_document(&mut w, &project.document)?;
    Ok(w)
}

/// Deserializes a `.3dslop` project buffer safely with explicit bounds checking.
pub fn decode_slop3d_project(bytes: &[u8]) -> Result<Slop3dProject, AnimError> {
    let mut r = Reader::new(bytes);
    let magic = r.read_bytes(8)?;
    let is_v2 = match magic {
        m if m == PROJECT_3D_MAGIC_V1 => false,
        m if m == PROJECT_3D_MAGIC_V2 => true,
        _ => {
            return Err(AnimError::InvalidConfig(
                "invalid .3dslop project magic header",
            ));
        }
    };
    let tex_width = r.read_u32()?;
    let tex_height = r.read_u32()?;
    if !(MIN_TEX_DIM..=MAX_TEX_DIM).contains(&tex_width)
        || !(MIN_TEX_DIM..=MAX_TEX_DIM).contains(&tex_height)
    {
        return Err(AnimError::InvalidConfig(
            ".3dslop texture dimensions outside the supported 64..=4096 range",
        ));
    }
    let model_source = r.read_str()?;

    let target = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
    let yaw_deg = r.read_f32()?;
    let pitch_deg = r.read_f32()?;
    let roll_deg = r.read_f32()?;
    let distance = r.read_f32()?;
    let fov_y_deg = r.read_f32()?;
    let light_dir = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
    let mut camera = Camera3D {
        enabled: true,
        target,
        yaw_deg,
        pitch_deg,
        roll_deg,
        distance,
        fov_y_deg,
        light_dir,
        ao_strength: 0.75,
        opacity: 1.0,
        behind_paint: false,
    };

    let name = r.read_str()?;
    let material_color = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
    let pos_count = (r.read_u32()? as usize).min(2_000_000);
    let mut bind_positions = Vec::with_capacity(pos_count);
    for _ in 0..pos_count {
        bind_positions.push([r.read_f32()?, r.read_f32()?, r.read_f32()?]);
    }
    let norm_count = (r.read_u32()? as usize).min(2_000_000);
    let mut bind_normals = Vec::with_capacity(norm_count);
    for _ in 0..norm_count {
        bind_normals.push([r.read_f32()?, r.read_f32()?, r.read_f32()?]);
    }
    let uv_count = (r.read_u32()? as usize).min(2_000_000);
    let mut uvs = Vec::with_capacity(uv_count);
    for _ in 0..uv_count {
        uvs.push([r.read_f32()?, r.read_f32()?]);
    }
    let idx_count = (r.read_u32()? as usize).min(6_000_000);
    let mut indices = Vec::with_capacity(idx_count);
    for _ in 0..idx_count {
        indices.push(r.read_u32()?);
    }

    let mut parts = Vec::new();
    let mut blendshapes = Vec::new();
    let mut vertex_ao = Vec::new();
    if is_v2 {
        camera.ao_strength = r.read_f32()?.clamp(0.0, 1.0);
        let p_cnt = (r.read_u32()? as usize).min(100_000);
        for _ in 0..p_cnt {
            let pname = r.read_str()?;
            let first_index = r.read_u32()?;
            let index_count = r.read_u32()?;
            let vis_b = r.read_bytes(1)?[0];
            parts.push(MeshPart3D {
                name: pname,
                first_index,
                index_count,
                visible: vis_b != 0,
            });
        }
        let bs_cnt = (r.read_u32()? as usize).min(10_000);
        for _ in 0..bs_cnt {
            let bname = r.read_str()?;
            let weight = r.read_f32()?;
            let d_cnt = (r.read_u32()? as usize).min(2_000_000);
            let mut deltas = Vec::with_capacity(d_cnt);
            for _ in 0..d_cnt {
                let vi = r.read_u32()?;
                deltas.push((vi, [r.read_f32()?, r.read_f32()?, r.read_f32()?]));
            }
            blendshapes.push(BlendShape3D {
                name: bname,
                deltas,
                weight,
            });
        }
        let ao_cnt = (r.read_u32()? as usize).min(2_000_000);
        vertex_ao.reserve(ao_cnt);
        for _ in 0..ao_cnt {
            vertex_ao.push(r.read_f32()?.clamp(0.0, 1.0));
        }
    }

    let mut mesh = Mesh3D {
        name,
        bind_positions,
        bind_normals,
        uvs,
        indices,
        skin_weights: Vec::new(),
        material_color,
        skeleton: Skeleton3D::default(),
        parts,
        blendshapes,
        vertex_ao,
    };
    mesh.ensure_valid_uvs();

    let document = decode_document(&mut r, tex_width, tex_height)?;

    Ok(Slop3dProject {
        tex_width,
        tex_height,
        model_source,
        mesh,
        camera,
        document,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use layer_psd::LayerKind;
    use paint_core::TileGrid;

    #[test]
    fn slop3d_project_round_trips_mesh_camera_and_layered_document() {
        let mut doc = Document::new(256, 256).unwrap();
        let l2 = doc.add_raster_layer("Paint");
        if let Some(LayerKind::Raster(grid)) = doc.find_layer_mut(l2).map(|l| &mut l.kind) {
            grid.set_pixel(12, 24, [0.9, 0.3, 0.2, 1.0]);
        }
        let mut mesh = Mesh3D {
            name: "TestBox".to_string(),
            bind_positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            bind_normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.1, 0.1], [0.9, 0.1], [0.1, 0.9]],
            indices: vec![0, 1, 2],
            skin_weights: Vec::new(),
            material_color: [0.85, 0.85, 0.88, 1.0],
            skeleton: Skeleton3D::default(),
            parts: vec![MeshPart3D {
                name: "Box".to_string(),
                first_index: 0,
                index_count: 3,
                visible: true,
            }],
            blendshapes: vec![BlendShape3D {
                name: "Stretch".to_string(),
                deltas: vec![(2, [0.0, 0.5, 0.0])],
                weight: 0.4,
            }],
            vertex_ao: vec![0.9, 0.8, 0.7],
        };
        mesh.ensure_valid_uvs();

        let proj = Slop3dProject {
            tex_width: 256,
            tex_height: 256,
            model_source: "box.obj".to_string(),
            mesh,
            camera: Camera3D {
                enabled: true,
                yaw_deg: 45.0,
                pitch_deg: -15.0,
                distance: 5.0,
                ..Camera3D::default()
            },
            document: doc,
        };

        let bytes = encode_slop3d_project(&proj).unwrap();
        let dec = decode_slop3d_project(&bytes).unwrap();
        assert_eq!(dec.tex_width, 256);
        assert_eq!(dec.tex_height, 256);
        assert_eq!(dec.model_source, "box.obj");
        assert_eq!(dec.mesh.bind_positions.len(), 3);
        assert_eq!(dec.mesh.indices, vec![0, 1, 2]);
        assert!((dec.camera.yaw_deg - 45.0).abs() < 1e-4);
        let LayerKind::Raster(g) = &dec.document.layers[1].kind else {
            panic!("expected raster layer");
        };
        let (c, lx, ly) = TileGrid::canvas_to_tile(12, 24);
        assert_eq!(
            g.get_tile(c).unwrap().get_pixel(lx, ly).unwrap(),
            [0.9, 0.3, 0.2, 1.0]
        );
    }

    #[test]
    fn decode_rejects_texture_dims_outside_64_to_4096() {
        let header = |w: u32, h: u32| {
            let mut b = Vec::from(&b"3DSLP002"[..]);
            b.extend_from_slice(&w.to_le_bytes());
            b.extend_from_slice(&h.to_le_bytes());
            b
        };
        // 8192² Rgba32Float would need ~1 GiB VRAM and desynced the paint texture
        // from `ensure_paint_texture`'s 4096 clamp — must reject instead of clamp.
        let err = decode_slop3d_project(&header(8192, 256)).unwrap_err();
        let AnimError::InvalidConfig(msg) = &err else {
            panic!("expected InvalidConfig, got {err:?}");
        };
        assert!(
            msg.contains("outside the supported"),
            "unexpected msg: {msg}"
        );

        // Too-small dims are rejected the same way.
        let err = decode_slop3d_project(&header(32, 256)).unwrap_err();
        assert!(matches!(err, AnimError::InvalidConfig(_)));

        // Boundary values pass the dimension check (they then fail on the truncated
        // buffer with the EOF error, which proves the dims were accepted).
        let err = decode_slop3d_project(&header(64, 64)).unwrap_err();
        let AnimError::InvalidConfig(msg) = &err else {
            panic!("expected InvalidConfig, got {err:?}");
        };
        assert!(msg.contains("unexpected EOF"), "unexpected msg: {msg}");
        let err = decode_slop3d_project(&header(4096, 4096)).unwrap_err();
        let AnimError::InvalidConfig(msg) = &err else {
            panic!("expected InvalidConfig, got {err:?}");
        };
        assert!(msg.contains("unexpected EOF"), "unexpected msg: {msg}");
    }
}
