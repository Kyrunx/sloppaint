//! Wavefront `.obj` (+ `.mtl`) and Autodesk `.fbx` (ASCII + Binary) mesh loaders.

mod fbx_ascii;
mod fbx_assemble;
mod fbx_binary;
mod obj;

use std::collections::HashMap;
use std::path::Path;

use glam::{Mat4, Vec3};

use crate::Ruler3dError;
use crate::skeleton::{Mesh3D, RotationOrder, Transform3D};

use obj::{first_newmtl_name, first_usemtl_name};
pub use obj::{parse_mtl_str, parse_obj_str};

use fbx_ascii::parse_fbx_ascii_document;
use fbx_assemble::assemble_fbx_document;
use fbx_binary::parse_fbx_binary_document;

pub(super) const FBX_BINARY_MAGIC: &[u8; 21] = b"Kaydara FBX Binary  \0";

/// Maximum node nesting depth accepted by the binary FBX parser to avoid stack exhaustion on crafted inputs.
pub(super) const MAX_FBX_NODE_DEPTH: usize = 64;

/// Ancestor walk caps reflecting FBX connection hierarchy shapes:
/// - shape chain (`Shape -> BlendShapeChannel -> BlendShape -> Geometry`) maxes at 5 hops
/// - cluster chain (`Cluster -> Skin -> Geometry`) maxes at 8 hops
/// - material binding chain (`Geometry -> ancestor Model -> Material`) maxes at 16 hops
/// - world-transform walk stops at 64 ancestors (guarded against cycles via `HashSet`)
pub(super) const MAX_SHAPE_ANCESTOR_HOPS: usize = 5;
pub(super) const MAX_CLUSTER_ANCESTOR_HOPS: usize = 8;
pub(super) const MAX_MATERIAL_ANCESTOR_HOPS: usize = 16;
pub(super) const MAX_MODEL_WORLD_DEPTH: usize = 64;

/// Loads an `.obj` or `.fbx` file from disk, reading sidecar `.mtl` files automatically for `.obj`.
///
/// For ASCII `.fbx` payloads, semantic support is geometry-focused (UP axis assumes `+Y`,
/// default material color is applied, and skeletons/transforms are omitted).
pub fn load_mesh_file(path: impl AsRef<Path>) -> Result<Mesh3D, Ruler3dError> {
    let path = path.as_ref();
    let bytes = std::fs::read(path)?;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    let fallback_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Model3D")
        .to_string();

    match ext.as_deref() {
        Some("obj") => {
            let text = String::from_utf8(bytes).map_err(|_| {
                Ruler3dError::MalformedObj("OBJ file is not valid UTF-8".to_string())
            })?;
            let mut mtl_color = None;
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(mtl_rel) = trimmed.strip_prefix("mtllib ") {
                    if let Some(parent) = path.parent() {
                        let mtl_path = parent.join(mtl_rel.trim());
                        if let Ok(mtl_str) = std::fs::read_to_string(mtl_path) {
                            // Prefer the material the mesh actually references
                            // (first `usemtl`), falling back to the first
                            // material *defined* in the file. HashMap iteration
                            // order would make multi-material picks random.
                            let mats = parse_mtl_str(&mtl_str);
                            mtl_color = first_usemtl_name(&text)
                                .as_deref()
                                .and_then(|u| mats.get(u))
                                .or_else(|| {
                                    first_newmtl_name(&mtl_str)
                                        .as_deref()
                                        .and_then(|f| mats.get(f))
                                })
                                .copied();
                        }
                    }
                    break;
                }
            }
            let mut mesh = parse_obj_str(fallback_name, &text)?;
            if let Some(c) = mtl_color {
                mesh.material_color = c;
            }
            Ok(mesh)
        }
        Some("fbx") => parse_fbx_bytes(fallback_name, &bytes),
        _ => Err(Ruler3dError::UnsupportedFormat(format!(
            "unsupported 3D format: {}",
            path.display()
        ))),
    }
}

pub fn parse_fbx_bytes(name: impl Into<String>, bytes: &[u8]) -> Result<Mesh3D, Ruler3dError> {
    if bytes.len() >= 27 && &bytes[..21] == FBX_BINARY_MAGIC {
        let doc = parse_fbx_binary_document(bytes)?;
        assemble_fbx_document(name.into(), doc)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        let clean = text.trim_start_matches('\u{feff}');
        if clean.contains("Vertices:") {
            let doc = parse_fbx_ascii_document(clean)?;
            assemble_fbx_document(name.into(), doc)
        } else {
            Err(Ruler3dError::MalformedFbx(
                "unrecognized FBX header or missing Vertices geometry".to_string(),
            ))
        }
    } else {
        Err(Ruler3dError::MalformedFbx(
            "invalid FBX binary header".to_string(),
        ))
    }
}

// ── Shared FBX Document Model & Assembly ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FbxMappingMode {
    ByPolygonVertex,
    ByVertex,
    ByPolygon,
    AllSame,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FbxRefMode {
    Direct,
    IndexToDirect,
}

#[derive(Debug, Clone)]
pub(super) struct FbxLayerData {
    pub(super) mapping: FbxMappingMode,
    pub(super) ref_mode: FbxRefMode,
    pub(super) values: Vec<f64>,
    indices: Vec<i64>,
}

pub(super) struct FbxRawMesh {
    geom_id: i64,
    part_name: String,
    positions: Vec<[f32; 3]>,
    poly_indices: Vec<i64>,
    uv_layer: Option<FbxLayerData>,
    normal_layer: Option<FbxLayerData>,
}

pub(super) struct FbxRawShape {
    shape_id: i64,
    pub(super) name: String,
    vert_indices: Vec<i64>,
    deltas: Vec<[f32; 3]>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct FbxModelTransform {
    pub(super) lcl_translation: Vec3,
    pub(super) lcl_rotation_deg: Vec3,
    pub(super) lcl_scaling: Vec3,
    pub(super) pre_rotation_deg: Vec3,
    pub(super) post_rotation_deg: Vec3,
    pub(super) rotation_order: RotationOrder,
    geom_translation: Vec3,
    geom_rotation_deg: Vec3,
    geom_scaling: Vec3,
}

impl Default for FbxModelTransform {
    fn default() -> Self {
        Self {
            lcl_translation: Vec3::ZERO,
            lcl_rotation_deg: Vec3::ZERO,
            lcl_scaling: Vec3::ONE,
            pre_rotation_deg: Vec3::ZERO,
            post_rotation_deg: Vec3::ZERO,
            rotation_order: RotationOrder::Xyz,
            geom_translation: Vec3::ZERO,
            geom_rotation_deg: Vec3::ZERO,
            geom_scaling: Vec3::ONE,
        }
    }
}

impl FbxModelTransform {
    fn node_matrix(self) -> Mat4 {
        let r_pre = RotationOrder::Xyz.to_matrix(self.pre_rotation_deg);
        let r_lcl = self.rotation_order.to_matrix(self.lcl_rotation_deg);
        // Pre/Post rotations always compose in XYZ order regardless of the
        // node's RotationOrder (Blender import_fbx.py, assimp FBXConverter),
        // and PostRotation applies inverted (`pst_rot.inverted_safe()`).
        let r_pst = RotationOrder::Xyz
            .to_matrix(self.post_rotation_deg)
            .inverse();
        let t = Mat4::from_translation(self.lcl_translation);
        let s = Mat4::from_scale(safe_non_zero_scale(self.lcl_scaling));
        t * r_pre * r_lcl * r_pst * s
    }

    fn geometric_matrix(self) -> Mat4 {
        let t = Mat4::from_translation(self.geom_translation);
        let r = RotationOrder::Xyz.to_matrix(self.geom_rotation_deg);
        let s = Mat4::from_scale(safe_non_zero_scale(self.geom_scaling));
        t * r * s
    }

    fn to_joint_transform(self) -> Transform3D {
        Transform3D {
            translation: self.lcl_translation,
            rotation_euler_deg: self.lcl_rotation_deg,
            pre_rotation_deg: self.pre_rotation_deg,
            post_rotation_deg: self.post_rotation_deg,
            rotation_order: self.rotation_order,
            scale: safe_non_zero_scale(self.lcl_scaling),
        }
    }
}

pub(super) fn safe_non_zero_scale(s: Vec3) -> Vec3 {
    Vec3::new(
        if s.x.abs() > 1e-6 { s.x } else { 1.0 },
        if s.y.abs() > 1e-6 { s.y } else { 1.0 },
        if s.z.abs() > 1e-6 { s.z } else { 1.0 },
    )
}

/// Intermediate document extracted from binary or ASCII FBX prior to mesh/rig assembly.
#[derive(Default)]
pub(super) struct FbxDocument {
    pub(super) up_axis: i32,
    pub(super) raw_meshes: Vec<FbxRawMesh>,
    raw_shapes: Vec<FbxRawShape>,
    pub(super) model_names: HashMap<i64, String>,
    pub(super) model_transforms: HashMap<i64, FbxModelTransform>,
    pub(super) limb_models: HashMap<i64, (String, FbxModelTransform)>,
    pub(super) subdeformers: HashMap<i64, (Vec<i64>, Vec<f64>)>,
    pub(super) oo_links: Vec<(i64, i64)>,
    material_nodes: Vec<(i64, Option<[f32; 4]>)>,
}

// ── Binary FBX Parser ────────────────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub(super) struct FbxNode {
    pub(super) name: String,
    pub(super) props: Vec<FbxProp>,
    pub(super) children: Vec<FbxNode>,
}

#[derive(Debug)]
pub(super) enum FbxProp {
    Int(i64),
    Float(f64),
    Str(String),
    FloatArray(Vec<f64>),
    IntArray(Vec<i64>),
    Other,
}

pub(super) fn recompute_smooth_normals(
    positions: &[[f32; 3]],
    indices: &[u32],
    normals: &mut [[f32; 3]],
) {
    let mut acc = vec![Vec3::ZERO; positions.len()];
    for tri in indices.as_chunks::<3>().0 {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        let a = Vec3::from_array(positions[i0]);
        let b = Vec3::from_array(positions[i1]);
        let c = Vec3::from_array(positions[i2]);
        let fn_vec = (b - a).cross(c - a);
        acc[i0] += fn_vec;
        acc[i1] += fn_vec;
        acc[i2] += fn_vec;
    }
    for (dst, v) in normals.iter_mut().zip(acc) {
        *dst = v.normalize_or_zero().to_array();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn write_prop_i64(buf: &mut Vec<u8>, v: i64) {
        buf.push(b'L');
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_prop_str(buf: &mut Vec<u8>, s: &str) {
        buf.push(b'S');
        buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
    }

    fn write_prop_f64_zlib(buf: &mut Vec<u8>, vals: &[f64]) {
        let mut raw = Vec::with_capacity(vals.len() * 8);
        for v in vals {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw).unwrap();
        let comp = enc.finish().unwrap();
        buf.push(b'd');
        buf.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        buf.extend_from_slice(&comp);
    }

    fn write_prop_i32_arr(buf: &mut Vec<u8>, vals: &[i32]) {
        let mut raw = Vec::with_capacity(vals.len() * 4);
        for v in vals {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        buf.push(b'i');
        buf.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        buf.extend_from_slice(&raw);
    }

    fn write_fbx_node_32(
        buf: &mut Vec<u8>,
        base_offset: usize,
        name: &str,
        props: &[u8],
        num_props: u32,
        children: &[u8],
    ) {
        let start = base_offset + buf.len();
        let has_children = !children.is_empty();
        let sentinel = if has_children { 13 } else { 0 };
        let end_offset = start + 13 + name.len() + props.len() + children.len() + sentinel;
        buf.extend_from_slice(&(end_offset as u32).to_le_bytes());
        buf.extend_from_slice(&num_props.to_le_bytes());
        buf.extend_from_slice(&(props.len() as u32).to_le_bytes());
        buf.push(name.len() as u8);
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(props);
        buf.extend_from_slice(children);
        if has_children {
            buf.extend_from_slice(&[0u8; 13]);
        }
    }

    #[test]
    fn parses_obj_with_quads_negative_indices_and_mtl() {
        let mtl = "newmtl Clay\nKd 0.9 0.4 0.2\n";
        let mats = parse_mtl_str(mtl);
        assert_eq!(mats.get("Clay"), Some(&[0.9, 0.4, 0.2, 1.0]));

        let obj = "\
v 0 0 0
v 1 0 0
v 1 1 0
v 0 1 0
f -4 -3 -2 -1
";
        let mesh = parse_obj_str("Quad", obj).unwrap();
        assert_eq!(mesh.bind_positions.len(), 4);
        assert_eq!(mesh.indices, vec![0, 1, 2, 0, 2, 3]);
    }

    #[test]
    fn parses_ascii_6x_7x_and_binary_fbx_with_uvs_and_multi_mesh() {
        // ASCII 7.4 with UVs
        let ascii7 = "\
; FBX 7.4.0 project file
Objects:  {
    Geometry: 1, \"Geometry::\", \"Mesh\" {
        Vertices: *9 { a: 0,0,0, 1,0,0, 0,1,0 }
        PolygonVertexIndex: *3 { a: 0,1,-3 }
        LayerElementUV: 0 {
            MappingInformationType: \"ByPolygonVertex\"
            ReferenceInformationType: \"IndexToDirect\"
            UV: *6 { a: 0.0,0.0, 1.0,0.0, 0.5,1.0 }
            UVIndex: *3 { a: 0,1,2 }
        }
    }
}
";
        let m7 = parse_fbx_bytes("Tri7", ascii7.as_bytes()).unwrap();
        assert_eq!(m7.bind_positions.len(), 3);
        assert_eq!(m7.indices, vec![0, 1, 2]);
        assert!((m7.uvs[2][1] - 1.0).abs() < 1e-5);

        // ASCII 6.1 (no `a:` prefix inside Vertices/PolygonVertexIndex)
        let ascii6 = "\
Objects:  {
    Model: \"Model::Plane\", \"Mesh\" {
        Vertices: 0,0,0, 2,0,0, 2,2,0, 0,2,0
        PolygonVertexIndex: 0,1,2,-4
        LayerElementUV: 0 {
            MappingInformationType: \"ByPolygonVertex\"
            ReferenceInformationType: \"Direct\"
            UV: 0,0, 1,0, 1,1, 0,1
        }
    }
}
";
        let m6 = parse_fbx_bytes("Quad6", ascii6.as_bytes()).unwrap();
        assert_eq!(m6.bind_positions.len(), 4);
        assert_eq!(m6.indices, vec![0, 1, 2, 0, 2, 3]);
        assert!((m6.uvs[2][0] - 1.0).abs() < 1e-5 && (m6.uvs[2][1] - 1.0).abs() < 1e-5);

        // Binary FBX 7400 with zlib-compressed vertices + LayerElementUV + Model translation + Shape skip
        let mut fbx = Vec::from(&b"Kaydara FBX Binary  \x00\x1a\x00"[..]);
        fbx.extend_from_slice(&7400u32.to_le_bytes()); // header = 27 bytes

        let mut vp = Vec::new();
        write_prop_f64_zlib(&mut vp, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let mut pp = Vec::new();
        write_prop_i32_arr(&mut pp, &[0, 1, -3]);
        let mut uvp = Vec::new();
        write_prop_f64_zlib(&mut uvp, &[0.0, 0.0, 0.75, 0.0, 0.25, 0.9]);
        let mut uv_map_p = Vec::new();
        write_prop_str(&mut uv_map_p, "ByPolygonVertex");
        let mut uv_ref_p = Vec::new();
        write_prop_str(&mut uv_ref_p, "Direct");

        // Precompute exact child offsets by staging under each container:
        fn finish_node(
            start_off: usize,
            name: &str,
            props: &[u8],
            num_props: u32,
            build_children: impl FnOnce(usize) -> Vec<u8>,
        ) -> Vec<u8> {
            let child_start = start_off + 13 + name.len() + props.len();
            let children = build_children(child_start);
            let mut out = Vec::new();
            write_fbx_node_32(&mut out, start_off, name, props, num_props, &children);
            out
        }

        let objects_node = finish_node(27, "Objects", &[], 0, |mut cur| {
            let mut obj_buf = Vec::new();
            // Shape blendshape node first (extracted into Mesh3D::blendshapes and never mistaken for main mesh)
            let mut sp = Vec::new();
            write_prop_i64(&mut sp, 99);
            write_prop_str(&mut sp, "Shape::Lift");
            write_prop_str(&mut sp, "Shape");
            let mut s_idx = Vec::new();
            write_prop_i32_arr(&mut s_idx, &[2]);
            let shape = finish_node(cur, "Geometry", &sp, 3, |mut c| {
                let mut sv = Vec::new();
                write_prop_f64_zlib(&mut sv, &[0.0, 0.5, 0.0]);
                let n1 = finish_node(c, "Indexes", &s_idx, 1, |_| Vec::new());
                c += n1.len();
                let n2 = finish_node(c, "Vertices", &sv, 1, |_| Vec::new());
                let mut both = n1;
                both.extend_from_slice(&n2);
                both
            });
            cur += shape.len();
            obj_buf.extend_from_slice(&shape);

            // Real Mesh Geometry node
            let mut gp = Vec::new();
            write_prop_i64(&mut gp, 1001);
            write_prop_str(&mut gp, "Geometry::Tri");
            write_prop_str(&mut gp, "Mesh");
            let geom = finish_node(cur, "Geometry", &gp, 3, |mut c| {
                let mut g = Vec::new();
                let n1 = finish_node(c, "Vertices", &vp, 1, |_| Vec::new());
                c += n1.len();
                g.extend_from_slice(&n1);
                let n2 = finish_node(c, "PolygonVertexIndex", &pp, 1, |_| Vec::new());
                c += n2.len();
                g.extend_from_slice(&n2);
                let n3 = finish_node(c, "LayerElementUV", &[], 0, |mut uc| {
                    let mut u = Vec::new();
                    let m = finish_node(uc, "MappingInformationType", &uv_map_p, 1, |_| Vec::new());
                    uc += m.len();
                    u.extend_from_slice(&m);
                    let r =
                        finish_node(uc, "ReferenceInformationType", &uv_ref_p, 1, |_| Vec::new());
                    uc += r.len();
                    u.extend_from_slice(&r);
                    let cnode = finish_node(uc, "UV", &uvp, 1, |_| Vec::new());
                    u.extend_from_slice(&cnode);
                    u
                });
                g.extend_from_slice(&n3);
                g
            });
            obj_buf.extend_from_slice(&geom);
            obj_buf
        });
        fbx.extend_from_slice(&objects_node);
        fbx.extend_from_slice(&[0u8; 13]);

        let mut bin_mesh = parse_fbx_bytes("BinTri", &fbx).unwrap();
        assert_eq!(bin_mesh.bind_positions.len(), 3);
        assert_eq!(bin_mesh.indices, vec![0, 1, 2]);
        assert!((bin_mesh.uvs[1][0] - 0.75).abs() < 1e-5);
        assert!((bin_mesh.uvs[2][1] - 0.9).abs() < 1e-5);
        assert_eq!(bin_mesh.parts.len(), 1);
        assert_eq!(bin_mesh.blendshapes.len(), 1);
        assert_eq!(bin_mesh.blendshapes[0].name, "Lift");
        bin_mesh.blendshapes[0].weight = 1.0;
        assert!((bin_mesh.posed_vertices()[2].position[1] - 1.5).abs() < 1e-5);

        assert!(parse_fbx_bytes("Bad", b"not fbx").is_err());

        // Crafted binary FBX claiming huge array element count must reject cleanly without OOM.
        let mut fake_fbx = Vec::from(&b"Kaydara FBX Binary  \x00\x1a\x00"[..]);
        fake_fbx.extend_from_slice(&7400u32.to_le_bytes());
        fake_fbx.extend_from_slice(&60u32.to_le_bytes());
        fake_fbx.extend_from_slice(&1u32.to_le_bytes());
        fake_fbx.extend_from_slice(&20u32.to_le_bytes());
        fake_fbx.push(1);
        fake_fbx.push(b'X');
        fake_fbx.push(b'f');
        fake_fbx.extend_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
        fake_fbx.extend_from_slice(&0u32.to_le_bytes());
        fake_fbx.extend_from_slice(&0u32.to_le_bytes());
        assert!(parse_fbx_bytes("CorruptArray", &fake_fbx).is_err());

        // Missing referenced .mtl on disk falls back gracefully for .obj loading.
        let tmp_dir = std::env::temp_dir().join("sloppaint_obj_missing_mtl");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let obj_path = tmp_dir.join("missing_mtl.obj");
        std::fs::write(
            &obj_path,
            "mtllib nonexistent.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
        )
        .unwrap();
        let obj_mesh = load_mesh_file(&obj_path).unwrap();
        assert_eq!(obj_mesh.indices, vec![0, 1, 2]);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    // ── Binary FBX fixture helpers (skinning / dedup / transform tests) ─────────────────

    fn write_prop_d(buf: &mut Vec<u8>, v: f64) {
        buf.push(b'D');
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fn fbx_leaf(start: usize, name: &str, props: &[u8], nprops: u32) -> Vec<u8> {
        let mut out = Vec::new();
        write_fbx_node_32(&mut out, start, name, props, nprops, &[]);
        out
    }

    fn fbx_container(
        start: usize,
        name: &str,
        props: &[u8],
        nprops: u32,
        build: impl FnOnce(usize) -> Vec<u8>,
    ) -> Vec<u8> {
        let child_start = start + 13 + name.len() + props.len();
        let children = build(child_start);
        let mut out = Vec::new();
        write_fbx_node_32(&mut out, start, name, props, nprops, &children);
        out
    }

    fn fbx_p_node(start: usize, pname: &str, xyz: [f64; 3]) -> Vec<u8> {
        let mut props = Vec::new();
        write_prop_str(&mut props, pname);
        write_prop_str(&mut props, "Vector3");
        write_prop_str(&mut props, "");
        write_prop_str(&mut props, "A+");
        for v in xyz {
            write_prop_d(&mut props, v);
        }
        fbx_leaf(start, "P", &props, 7)
    }

    fn fbx_p_i64_node(start: usize, pname: &str, v: i64) -> Vec<u8> {
        let mut props = Vec::new();
        write_prop_str(&mut props, pname);
        write_prop_str(&mut props, "Integer");
        write_prop_str(&mut props, "");
        write_prop_str(&mut props, "A+");
        write_prop_i64(&mut props, v);
        fbx_leaf(start, "P", &props, 5)
    }

    fn fbx_material_node(start: usize, id: i64, name: &str, kd: [f64; 3]) -> Vec<u8> {
        let mut mp = Vec::new();
        write_prop_i64(&mut mp, id);
        write_prop_str(&mut mp, name);
        write_prop_str(&mut mp, "Material");
        fbx_container(start, "Material", &mp, 3, |c| {
            fbx_properties70(c, &[("DiffuseColor", kd)])
        })
    }

    fn fbx_properties70_mixed(
        start: usize,
        vecs: &[(&str, [f64; 3])],
        ints: &[(&str, i64)],
    ) -> Vec<u8> {
        fbx_container(start, "Properties70", &[], 0, |mut pc| {
            let mut ps = Vec::new();
            for (pname, xyz) in vecs {
                let p = fbx_p_node(pc, pname, *xyz);
                pc += p.len();
                ps.extend_from_slice(&p);
            }
            for (pname, v) in ints {
                let p = fbx_p_i64_node(pc, pname, *v);
                pc += p.len();
                ps.extend_from_slice(&p);
            }
            ps
        })
    }

    fn fbx_model_node_mixed(
        start: usize,
        id: i64,
        name: &str,
        mtype: &str,
        vecs: &[(&str, [f64; 3])],
        ints: &[(&str, i64)],
    ) -> Vec<u8> {
        let mut mp = Vec::new();
        write_prop_i64(&mut mp, id);
        write_prop_str(&mut mp, name);
        write_prop_str(&mut mp, mtype);
        fbx_container(start, "Model", &mp, 3, |c| {
            fbx_properties70_mixed(c, vecs, ints)
        })
    }

    fn fbx_properties70(start: usize, entries: &[(&str, [f64; 3])]) -> Vec<u8> {
        fbx_container(start, "Properties70", &[], 0, |mut pc| {
            let mut ps = Vec::new();
            for (pname, xyz) in entries {
                let p = fbx_p_node(pc, pname, *xyz);
                pc += p.len();
                ps.extend_from_slice(&p);
            }
            ps
        })
    }

    fn fbx_geometry_node(
        start: usize,
        id: i64,
        name: &str,
        verts: &[f64],
        poly: &[i32],
        normals: Option<(&str, &[f64])>,
    ) -> Vec<u8> {
        let mut gp = Vec::new();
        write_prop_i64(&mut gp, id);
        write_prop_str(&mut gp, name);
        write_prop_str(&mut gp, "Mesh");
        fbx_container(start, "Geometry", &gp, 3, |mut c| {
            let mut g = Vec::new();
            let mut vp = Vec::new();
            write_prop_f64_zlib(&mut vp, verts);
            let n1 = fbx_leaf(c, "Vertices", &vp, 1);
            c += n1.len();
            g.extend_from_slice(&n1);
            let mut pp = Vec::new();
            write_prop_i32_arr(&mut pp, poly);
            let n2 = fbx_leaf(c, "PolygonVertexIndex", &pp, 1);
            c += n2.len();
            g.extend_from_slice(&n2);
            if let Some((mapping, vecs)) = normals {
                let mut mp = Vec::new();
                write_prop_str(&mut mp, mapping);
                let mut rp = Vec::new();
                write_prop_str(&mut rp, "Direct");
                let mut np = Vec::new();
                write_prop_f64_zlib(&mut np, vecs);
                let le = fbx_container(c, "LayerElementNormal", &[], 0, |mut uc| {
                    let mut u = Vec::new();
                    let m = fbx_leaf(uc, "MappingInformationType", &mp, 1);
                    uc += m.len();
                    u.extend_from_slice(&m);
                    let r = fbx_leaf(uc, "ReferenceInformationType", &rp, 1);
                    uc += r.len();
                    u.extend_from_slice(&r);
                    let v = fbx_leaf(uc, "Normals", &np, 1);
                    u.extend_from_slice(&v);
                    u
                });
                g.extend_from_slice(&le);
            }
            g
        })
    }

    fn fbx_model_node(
        start: usize,
        id: i64,
        name: &str,
        mtype: &str,
        trs: &[(&str, [f64; 3])],
    ) -> Vec<u8> {
        let mut mp = Vec::new();
        write_prop_i64(&mut mp, id);
        write_prop_str(&mut mp, name);
        write_prop_str(&mut mp, mtype);
        if trs.is_empty() {
            return fbx_leaf(start, "Model", &mp, 3);
        }
        fbx_container(start, "Model", &mp, 3, |c| fbx_properties70(c, trs))
    }

    fn fbx_cluster_node(
        start: usize,
        id: i64,
        name: &str,
        indexes: &[i32],
        weights: &[f64],
    ) -> Vec<u8> {
        let mut cp = Vec::new();
        write_prop_i64(&mut cp, id);
        write_prop_str(&mut cp, name);
        write_prop_str(&mut cp, "Cluster");
        fbx_container(start, "Deformer", &cp, 3, |mut c| {
            let mut out = Vec::new();
            let mut ip = Vec::new();
            write_prop_i32_arr(&mut ip, indexes);
            let n1 = fbx_leaf(c, "Indexes", &ip, 1);
            c += n1.len();
            out.extend_from_slice(&n1);
            let mut wp = Vec::new();
            write_prop_f64_zlib(&mut wp, weights);
            let n2 = fbx_leaf(c, "Weights", &wp, 1);
            out.extend_from_slice(&n2);
            out
        })
    }

    fn fbx_conn(start: usize, child: i64, parent: i64) -> Vec<u8> {
        let mut props = Vec::new();
        write_prop_str(&mut props, "OO");
        write_prop_i64(&mut props, child);
        write_prop_i64(&mut props, parent);
        fbx_leaf(start, "C", &props, 3)
    }

    fn build_conn_nodes(cs: usize, links: &[(i64, i64)]) -> Vec<u8> {
        let mut conns = Vec::new();
        let mut cc = cs;
        for &(child, parent) in links {
            let c = fbx_conn(cc, child, parent);
            cc += c.len();
            conns.extend_from_slice(&c);
        }
        conns
    }

    fn fbx_file(objects_blob: Vec<u8>, conns: impl FnOnce(usize) -> Vec<u8>) -> Vec<u8> {
        let objects = fbx_container(27, "Objects", &[], 0, |_| objects_blob);
        let conns_start = 27 + objects.len();
        let connections = fbx_container(conns_start, "Connections", &[], 0, conns);
        let mut fbx = Vec::from(&b"Kaydara FBX Binary  \x00\x1a\x00"[..]);
        fbx.extend_from_slice(&7400u32.to_le_bytes());
        fbx.extend_from_slice(&objects);
        fbx.extend_from_slice(&connections);
        fbx.extend_from_slice(&[0u8; 13]);
        fbx
    }

    fn assert_rest_pose_identity(mesh: &Mesh3D) {
        let posed = mesh.posed_vertices();
        assert_eq!(posed.len(), mesh.bind_positions.len());
        for (p, b) in posed.iter().zip(mesh.bind_positions.iter()) {
            assert!(
                (p.position[0] - b[0]).abs() < 1e-4
                    && (p.position[1] - b[1]).abs() < 1e-4
                    && (p.position[2] - b[2]).abs() < 1e-4,
                "rest pose drifted: {:?} vs {:?}",
                p.position,
                b
            );
        }
    }

    #[test]
    fn binary_fbx_applies_skin_weights_per_mesh_and_renormalizes() {
        // Two meshes, each skinned by its own bone. Mesh B's cluster is nested
        // under a `Skin` deformer wrapper (FBX 7.x style); mesh A's links
        // directly. Cluster indexes are mesh-local, so they must land on the
        // right slice of the concatenated raw-weight array, and weights beyond
        // the 4 stored slots must be renormalized instead of dropped.
        let mut cur = 27 + 13 + "Objects".len();
        let mut objects = Vec::new();
        let tri = [0.0f64, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

        let g = fbx_geometry_node(cur, 1001, "Geometry::MeshA", &tri, &[0, 1, -3], None);
        cur += g.len();
        objects.extend_from_slice(&g);
        let g = fbx_geometry_node(cur, 1002, "Geometry::MeshB", &tri, &[0, 1, -3], None);
        cur += g.len();
        objects.extend_from_slice(&g);

        let m = fbx_model_node(cur, 2001, "Model::MeshA", "Mesh", &[]);
        cur += m.len();
        objects.extend_from_slice(&m);
        let m = fbx_model_node(cur, 2002, "Model::MeshB", "Mesh", &[]);
        cur += m.len();
        objects.extend_from_slice(&m);

        let b = fbx_model_node(
            cur,
            4001,
            "Model::Bone1",
            "LimbNode",
            &[("Lcl Translation", [0.0, 1.0, 0.0])],
        );
        cur += b.len();
        objects.extend_from_slice(&b);
        let b = fbx_model_node(
            cur,
            4002,
            "Model::Bone2",
            "LimbNode",
            &[("Lcl Translation", [0.0, 1.0, 0.0])],
        );
        cur += b.len();
        objects.extend_from_slice(&b);

        // Skin wrapper (3001) with Cluster1 (3002) nested inside its subtree.
        let mut skp = Vec::new();
        write_prop_i64(&mut skp, 3001);
        write_prop_str(&mut skp, "Armature::Deformer");
        write_prop_str(&mut skp, "Skin");
        let cluster1 = fbx_cluster_node(
            cur + 13 + "Deformer".len() + skp.len(),
            3002,
            "Bone1::SubDeformer",
            &[0, 1],
            &[0.7, 0.3],
        );
        let skin = fbx_container(cur, "Deformer", &skp, 3, |_| {
            let mut v = Vec::new();
            v.extend_from_slice(&cluster1);
            v
        });
        cur += skin.len();
        objects.extend_from_slice(&skin);

        // Cluster2 linked directly to Geometry B.
        let c2 = fbx_cluster_node(cur, 3003, "Bone2::SubDeformer", &[0, 1], &[1.0, 0.5]);
        objects.extend_from_slice(&c2);

        let fbx = fbx_file(objects, |cs| {
            build_conn_nodes(
                cs,
                &[
                    (1001, 2001), // GeoA → ModelA
                    (1002, 2002), // GeoB → ModelB
                    (2001, 0),
                    (2002, 0),
                    (3001, 1001), // Skin → GeoA
                    (3002, 3001), // Cluster1 → Skin (wrapper hop)
                    (3003, 1002), // Cluster2 → GeoB (direct)
                    (4001, 3002), // Bone1 → Cluster1
                    (4002, 3003), // Bone2 → Cluster2
                    (4002, 4001), // Bone2 → Bone1 (hierarchy)
                ],
            )
        });

        let mesh = parse_fbx_bytes("MultiSkin", &fbx).unwrap();
        assert_eq!(mesh.bind_positions.len(), 6);
        assert_eq!(mesh.parts.len(), 2);
        assert_eq!(mesh.skin_weights.len(), 6);
        assert_eq!(mesh.skeleton.joints.len(), 2);
        assert_eq!(mesh.skeleton.joints[0].name, "Bone1");
        assert_eq!(mesh.skeleton.joints[0].parent, None);
        assert_eq!(mesh.skeleton.joints[1].name, "Bone2");
        assert_eq!(mesh.skeleton.joints[1].parent, Some(0));

        // Mesh A verts 0-1 follow Bone1 (joint 0), renormalized 0.7/0.3 → 1.0.
        for (v, sw) in mesh.skin_weights.iter().enumerate().take(2) {
            assert_eq!(sw.joints[0], 0, "mesh A vert {v}");
            assert!((sw.weights[0] - 1.0).abs() < 1e-6, "mesh A vert {v} weight");
        }
        // Mesh B verts 3-4 follow Bone2 (joint 1) — previously these read
        // mesh A's weight slot because cluster indexes collided.
        for (v, sw) in mesh.skin_weights.iter().enumerate().skip(3).take(2) {
            assert_eq!(sw.joints[0], 1, "mesh B vert {v}");
            assert!((sw.weights[0] - 1.0).abs() < 1e-6, "mesh B vert {v} weight");
        }
        // Unweighted vertices stay zero-weight (posed_vertices keeps them put).
        assert!(mesh.skin_weights[2].weights.iter().all(|&w| w == 0.0));
        assert!(mesh.skin_weights[5].weights.iter().all(|&w| w == 0.0));
        assert_rest_pose_identity(&mesh);
    }

    #[test]
    fn binary_fbx_keeps_hard_normals_as_separate_vertices() {
        // Open-book mesh: two triangles sharing vertex 0 with opposite normals.
        // The dedup key must include the normal so the hard edge survives.
        let mut cur = 27 + 13 + "Objects".len();
        let mut objects = Vec::new();
        let g = fbx_geometry_node(
            cur,
            5001,
            "Geometry::Book",
            &[
                0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, -1.0, 0.0,
            ],
            &[0, 1, -3, 0, 3, -5],
            Some((
                "ByPolygonVertex",
                &[
                    0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, -1.0,
                    0.0, 0.0, -1.0,
                ],
            )),
        );
        cur += g.len();
        objects.extend_from_slice(&g);
        let m = fbx_model_node(cur, 5002, "Model::Book", "Mesh", &[]);
        objects.extend_from_slice(&m);

        let fbx = fbx_file(objects, |cs| {
            build_conn_nodes(cs, &[(5001, 5002), (5002, 0)])
        });
        let mesh = parse_fbx_bytes("Book", &fbx).unwrap();
        // Vertex 0 appears in both faces; differing normals must not dedup it.
        assert_eq!(mesh.bind_positions.len(), 6);
        assert_eq!(mesh.bind_normals.len(), 6);
        assert!((mesh.bind_normals[0][2] - 1.0).abs() < 1e-5);
        assert!((mesh.bind_normals[3][2] + 1.0).abs() < 1e-5);
        assert_eq!(mesh.bind_positions[0], mesh.bind_positions[3]);
    }

    #[test]
    fn binary_fbx_bakes_model_transform_for_single_skinned_mesh() {
        // Single skinned mesh with a non-trivial model node transform: the
        // world matrix must be baked into bind positions (old heuristic
        // skipped baking here), and skinning must still apply.
        let mut cur = 27 + 13 + "Objects".len();
        let mut objects = Vec::new();
        let g = fbx_geometry_node(
            cur,
            6001,
            "Geometry::SkinMesh",
            &[1.0, 0.0, 0.0, 2.0, 0.0, 0.0, 1.0, 1.0, 0.0],
            &[0, 1, -3],
            None,
        );
        cur += g.len();
        objects.extend_from_slice(&g);
        let m = fbx_model_node(
            cur,
            6002,
            "Model::SkinMesh",
            "Mesh",
            &[
                ("Lcl Translation", [10.0, 0.0, 0.0]),
                ("Lcl Scaling", [2.0, 2.0, 2.0]),
            ],
        );
        cur += m.len();
        objects.extend_from_slice(&m);
        let c = fbx_cluster_node(cur, 6003, "Bone::SubDeformer", &[0], &[1.0]);
        cur += c.len();
        objects.extend_from_slice(&c);
        let b = fbx_model_node(
            cur,
            6004,
            "Model::Bone",
            "LimbNode",
            &[("Lcl Translation", [0.0, 1.0, 0.0])],
        );
        objects.extend_from_slice(&b);

        let fbx = fbx_file(objects, |cs| {
            build_conn_nodes(cs, &[(6001, 6002), (6003, 6001), (6004, 6003), (6002, 0)])
        });
        let mesh = parse_fbx_bytes("SkinXform", &fbx).unwrap();
        // World = T(10,0,0) · S(2,2,2): (1,0,0) → (12,0,0), (2,0,0) → (14,0,0).
        assert!((mesh.bind_positions[0][0] - 12.0).abs() < 1e-4);
        assert!((mesh.bind_positions[1][0] - 14.0).abs() < 1e-4);
        assert!((mesh.bind_positions[2][1] - 2.0).abs() < 1e-4);
        assert_eq!(mesh.skeleton.joints.len(), 1);
        assert_eq!(mesh.skin_weights.len(), 3);
        assert_eq!(mesh.skin_weights[0].joints[0], 0);
        assert!((mesh.skin_weights[0].weights[0] - 1.0).abs() < 1e-6);
        assert_rest_pose_identity(&mesh);
    }

    fn assert_close3(actual: [f32; 3], expected: [f32; 3]) {
        for (a, e) in actual.iter().zip(expected) {
            assert!(
                (a - e).abs() < 1e-4,
                "got {actual:?}, expected {expected:?}"
            );
        }
    }

    #[test]
    fn fbx_euler_matrix_matches_axis_rotation_products() {
        let deg = Vec3::new(30.0, 50.0, 70.0);
        let (x, y, z) = (deg.x.to_radians(), deg.y.to_radians(), deg.z.to_radians());
        let rx = Mat4::from_rotation_x(x);
        let ry = Mat4::from_rotation_y(y);
        let rz = Mat4::from_rotation_z(z);
        // FBX declares the axis applied *first*, so the column-vector product
        // is the declared order reversed. Verified against assimp
        // GetRotationMatrix (its `order` array reverses for left-multiplication)
        // and Blender's intrinsic Euler modes ('ABC' == extrinsic 'CBA').
        let cases = [
            (RotationOrder::Xyz, rz * ry * rx),
            (RotationOrder::Xzy, ry * rz * rx),
            (RotationOrder::Yzx, rx * rz * ry),
            (RotationOrder::Yxz, rz * rx * ry),
            (RotationOrder::Zxy, ry * rx * rz),
            (RotationOrder::Zyx, rx * ry * rz),
        ];
        for (order, expected) in cases {
            let got = order.to_matrix(deg);
            for col in 0..4 {
                for row in 0..4 {
                    assert!(
                        (got.col(col)[row] - expected.col(col)[row]).abs() < 1e-5,
                        "{order:?} element (col {col}, row {row}): got {} expected {}",
                        got.col(col)[row],
                        expected.col(col)[row]
                    );
                }
            }
        }
        // Spherical is not a real Euler composition; treat it as XYZ.
        assert_eq!(
            RotationOrder::Spherical.to_matrix(deg),
            RotationOrder::Xyz.to_matrix(deg)
        );
    }

    #[test]
    fn binary_fbx_honors_rotation_order_and_post_rotation() {
        // One-triangle file whose Model node carries Lcl Rotation plus
        // optional RotationOrder / PostRotation properties.
        let build = |lcl_rot: [f64; 3], post: Option<[f64; 3]>, order: Option<i64>| -> Vec<u8> {
            let mut cur = 27 + 13 + "Objects".len();
            let mut objects = Vec::new();
            let g = fbx_geometry_node(
                cur,
                7001,
                "Geometry::Tri",
                &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                &[0, 1, -3],
                None,
            );
            cur += g.len();
            objects.extend_from_slice(&g);
            let mut vecs = vec![("Lcl Rotation", lcl_rot)];
            if let Some(p) = post {
                vecs.push(("PostRotation", p));
            }
            let mut ints = Vec::new();
            if let Some(o) = order {
                ints.push(("RotationOrder", o));
            }
            let m = fbx_model_node_mixed(cur, 7002, "Model::Tri", "Mesh", &vecs, &ints);
            objects.extend_from_slice(&m);
            fbx_file(objects, |cs| {
                build_conn_nodes(cs, &[(7001, 7002), (7002, 0)])
            })
        };

        // Default Xyz: Rz(90)·(1,0,0) → (0,1,0).
        let mesh = parse_fbx_bytes("RotXyz", &build([0.0, 0.0, 90.0], None, None)).unwrap();
        assert_close3(mesh.bind_positions[0], [0.0, 1.0, 0.0]);

        // PostRotation (0,90,0) composes inverted: Rz(90)·Ry(-90)·(1,0,0) → (0,0,1).
        let mesh = parse_fbx_bytes(
            "RotPst",
            &build([0.0, 0.0, 90.0], Some([0.0, 90.0, 0.0]), None),
        )
        .unwrap();
        assert_close3(mesh.bind_positions[0], [0.0, 0.0, 1.0]);

        // Order Xzy (X, then Z, then Y): Ry(90)·Rz(90)·Rx(90)·(1,0,0) → (0,1,0);
        // the naive Xyz reading (Rz·Ry·Rx) would give (0,0,-1) instead.
        let mesh = parse_fbx_bytes("RotXzy", &build([90.0, 90.0, 90.0], None, Some(1))).unwrap();
        assert_close3(mesh.bind_positions[0], [0.0, 1.0, 0.0]);
        let mesh = parse_fbx_bytes("RotXyz2", &build([90.0, 90.0, 90.0], None, Some(0))).unwrap();
        assert_close3(mesh.bind_positions[0], [0.0, 0.0, -1.0]);
    }

    #[test]
    fn ascii_fbx_extracts_hard_normals_from_layer_element_normal() {
        // Open-book mesh in ASCII form: two triangles sharing vertex 0 with
        // opposite per-face normals. The ASCII parser must extract the normal
        // layer (it previously discarded it and smooth-recomputed).
        let ascii = "\
; FBX 7.4.0 project file
Objects:  {
    Geometry: 1, \"Geometry::Book\", \"Mesh\" {
        Vertices: *18 { a: 0,0,0, 1,0,0, 0,1,0, 0,0,0, -1,0,0, 0,-1,0 }
        PolygonVertexIndex: *6 { a: 0,1,-3, 0,3,-5 }
        LayerElementNormal: 0 {
            MappingInformationType: \"ByPolygonVertex\"
            ReferenceInformationType: \"Direct\"
            Normals: *18 { a: 0,0,1, 0,0,1, 0,0,1, 0,0,-1, 0,0,-1, 0,0,-1 }
        }
    }
}
";
        let mesh = parse_fbx_bytes("BookAscii", ascii.as_bytes()).unwrap();
        // Vertex 0 appears in both faces; differing normals must not dedup it.
        assert_eq!(mesh.bind_positions.len(), 6);
        assert_eq!(mesh.bind_normals.len(), 6);
        assert!((mesh.bind_normals[0][2] - 1.0).abs() < 1e-5);
        assert!((mesh.bind_normals[3][2] + 1.0).abs() < 1e-5);
        assert_eq!(mesh.bind_positions[0], mesh.bind_positions[3]);
    }

    #[test]
    fn mtl_color_prefers_referenced_material_over_file_order() {
        let mtl = "newmtl Blue\nKd 0 0 1\nnewmtl Red\nKd 1 0 0\n";
        let obj = "usemtl Red\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
        let mats = parse_mtl_str(mtl);
        let used = first_usemtl_name(obj);
        let defined = first_newmtl_name(mtl);
        assert_eq!(used.as_deref(), Some("Red"));
        assert_eq!(defined.as_deref(), Some("Blue"));
        // The referenced material wins over the first-defined one.
        let picked = used
            .as_deref()
            .and_then(|u| mats.get(u))
            .or_else(|| defined.as_deref().and_then(|f| mats.get(f)))
            .copied();
        assert_eq!(picked, Some([1.0, 0.0, 0.0, 1.0]));
    }

    #[test]
    fn binary_fbx_picks_material_linked_to_first_mesh() {
        // Two materials in document order; the first mesh is OO-linked to the
        // *second* one, so the global color must come from the linked material
        // instead of whichever Material node appears first.
        let mut cur = 27 + 13 + "Objects".len();
        let mut objects = Vec::new();
        let g = fbx_geometry_node(
            cur,
            8001,
            "Geometry::Tri",
            &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            &[0, 1, -3],
            None,
        );
        cur += g.len();
        objects.extend_from_slice(&g);
        let m = fbx_model_node(cur, 8002, "Model::Tri", "Mesh", &[]);
        cur += m.len();
        objects.extend_from_slice(&m);
        // Material 9001 (green) comes first in document order but links to nothing.
        let mat1 = fbx_material_node(cur, 9001, "Mat::Green", [0.0, 1.0, 0.0]);
        cur += mat1.len();
        objects.extend_from_slice(&mat1);
        // Material 9002 (blue) is linked to Geometry::Tri.
        let mat2 = fbx_material_node(cur, 9002, "Mat::Blue", [0.0, 0.0, 1.0]);
        objects.extend_from_slice(&mat2);

        let fbx = fbx_file(objects, |cs| {
            build_conn_nodes(cs, &[(8001, 8002), (8002, 0), (8001, 9002)])
        });
        let mesh = parse_fbx_bytes("MatLink", &fbx).unwrap();
        assert!(
            (mesh.material_color[2] - 1.0).abs() < 1e-5,
            "expected linked blue material, got {:?}",
            mesh.material_color
        );
        assert!(mesh.material_color[0] < 1e-5 && mesh.material_color[1] < 1e-5);
    }

    #[test]
    fn binary_fbx_limb_joint_preserves_rotation_order_and_pre_post_rest_pose() {
        let mut cur = 27 + 13 + "Objects".len();
        let mut objects = Vec::new();
        let g = fbx_geometry_node(
            cur,
            9101,
            "Geometry::Arm",
            &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            &[0, 1, -3],
            None,
        );
        cur += g.len();
        objects.extend_from_slice(&g);
        let m = fbx_model_node(cur, 9102, "Model::Arm", "Mesh", &[]);
        cur += m.len();
        objects.extend_from_slice(&m);
        let c = fbx_cluster_node(cur, 9103, "LimbRoot::SubDeformer", &[0, 1], &[1.0, 1.0]);
        cur += c.len();
        objects.extend_from_slice(&c);

        // LimbNode carrying non-YXZ RotationOrder (1 = Xzy), PreRotation, PostRotation, Lcl Rotation.
        let limb_vecs = [
            ("Lcl Translation", [1.5, 2.0, -0.5]),
            ("Lcl Rotation", [35.0, -50.0, 75.0]),
            ("PreRotation", [15.0, 25.0, -10.0]),
            ("PostRotation", [20.0, 45.0, -30.0]),
        ];
        let b = fbx_model_node_mixed(
            cur,
            9104,
            "Model::LimbRoot",
            "LimbNode",
            &limb_vecs,
            &[("RotationOrder", 1)],
        );
        objects.extend_from_slice(&b);

        let fbx = fbx_file(objects, |cs| {
            build_conn_nodes(cs, &[(9101, 9102), (9103, 9101), (9104, 9103), (9102, 0)])
        });
        let mesh = parse_fbx_bytes("LimbOrder", &fbx).unwrap();
        assert_eq!(mesh.skeleton.joints.len(), 1);
        let joint = &mesh.skeleton.joints[0];
        assert_eq!(joint.local_bind.rotation_order, RotationOrder::Xzy);

        let expected_trs = FbxModelTransform {
            lcl_translation: Vec3::new(1.5, 2.0, -0.5),
            lcl_rotation_deg: Vec3::new(35.0, -50.0, 75.0),
            pre_rotation_deg: Vec3::new(15.0, 25.0, -10.0),
            post_rotation_deg: Vec3::new(20.0, 45.0, -30.0),
            rotation_order: RotationOrder::Xzy,
            ..FbxModelTransform::default()
        };
        let expected_mat = expected_trs.node_matrix();
        let bind_mats = mesh.skeleton.compute_bind_world_matrices();
        let world_mats = mesh.skeleton.compute_world_matrices();
        for col in 0..4 {
            for row in 0..4 {
                assert!(
                    (bind_mats[0].col(col)[row] - expected_mat.col(col)[row]).abs() < 1e-4,
                    "bind_mats[0] ({col},{row}) drifted: {} vs {}",
                    bind_mats[0].col(col)[row],
                    expected_mat.col(col)[row]
                );
                assert!(
                    (world_mats[0].col(col)[row] - bind_mats[0].col(col)[row]).abs() < 1e-4,
                    "rest world_mats[0] ({col},{row}) drifted from bind"
                );
            }
        }
        assert_rest_pose_identity(&mesh);
    }

    #[test]
    fn malformed_inputs_and_depth_caps_return_typed_errors() {
        // 1. Truncated FBX node bounds
        let mut trunc_fbx = Vec::from(&b"Kaydara FBX Binary  \x00\x1a\x00"[..]);
        trunc_fbx.extend_from_slice(&7400u32.to_le_bytes());
        trunc_fbx.extend_from_slice(&9999u32.to_le_bytes());
        trunc_fbx.extend_from_slice(&0u32.to_le_bytes());
        trunc_fbx.extend_from_slice(&0u32.to_le_bytes());
        trunc_fbx.push(4);
        trunc_fbx.extend_from_slice(b"Node");
        assert!(matches!(
            parse_fbx_bytes("TruncNode", &trunc_fbx),
            Err(Ruler3dError::MalformedFbx(_))
        ));

        // 2. Unsupported FBX property type byte
        let mut bad_prop_fbx = Vec::from(&b"Kaydara FBX Binary  \x00\x1a\x00"[..]);
        bad_prop_fbx.extend_from_slice(&7400u32.to_le_bytes());
        let end = 27 + 13 + 1 + 1;
        bad_prop_fbx.extend_from_slice(&(end as u32).to_le_bytes());
        bad_prop_fbx.extend_from_slice(&1u32.to_le_bytes());
        bad_prop_fbx.extend_from_slice(&1u32.to_le_bytes());
        bad_prop_fbx.push(1);
        bad_prop_fbx.push(b'X');
        bad_prop_fbx.push(b'?');
        assert!(matches!(
            parse_fbx_bytes("BadProp", &bad_prop_fbx),
            Err(Ruler3dError::MalformedFbx(_))
        ));

        // 3. Corrupted zlib payload
        let mut bad_zlib = Vec::from(&b"Kaydara FBX Binary  \x00\x1a\x00"[..]);
        bad_zlib.extend_from_slice(&7400u32.to_le_bytes());
        let mut node = Vec::new();
        let mut props = Vec::new();
        props.push(b'd');
        props.extend_from_slice(&3u32.to_le_bytes());
        props.extend_from_slice(&1u32.to_le_bytes()); // zlib encoded
        props.extend_from_slice(&4u32.to_le_bytes());
        props.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        write_fbx_node_32(&mut node, 27, "Vertices", &props, 1, &[]);
        bad_zlib.extend_from_slice(&node);
        assert!(matches!(
            parse_fbx_bytes("BadZlib", &bad_zlib),
            Err(Ruler3dError::MalformedFbx(_))
        ));

        // 4. Polygon vertex index out of bounds in binary FBX
        let cur = 27 + 13 + "Objects".len();
        let g = fbx_geometry_node(
            cur,
            9201,
            "Geometry::Oob",
            &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            &[0, 1, -10],
            None,
        );
        let oob_fbx = fbx_file(g, |cs| build_conn_nodes(cs, &[]));
        assert!(matches!(
            parse_fbx_bytes("PolyOob", &oob_fbx),
            Err(Ruler3dError::MalformedFbx(_))
        ));

        // 5. Unclosed ASCII FBX blocks (*count and `a:`)
        let unclosed_star =
            "Vertices: *9 { a: 0,0,0, 1,0,0, 0,1,0 }\nPolygonVertexIndex: *3 { a: 0,1,-3";
        assert!(matches!(
            parse_fbx_bytes("UnclosedStar", unclosed_star.as_bytes()),
            Err(Ruler3dError::MalformedFbx(_))
        ));
        let unclosed_a =
            "Vertices: *9 { a: 0,0,0, 1,0,0, 0,1,0 }\nPolygonVertexIndex: \n a: 0,1,-3";
        assert!(matches!(
            parse_fbx_bytes("UnclosedA", unclosed_a.as_bytes()),
            Err(Ruler3dError::MalformedFbx(_))
        ));

        // 6. Malformed OBJ face (< 3 vertices) & UnsupportedFormat
        assert!(matches!(
            parse_obj_str("BadObj", "v 0 0 0\nv 1 0 0\nf 1 2\n"),
            Err(Ruler3dError::MalformedObj(_))
        ));
        let tmp_bad_ext = std::env::temp_dir().join("sloppaint_unsupported_fmt_test.gltf");
        std::fs::write(&tmp_bad_ext, b"{}").unwrap();
        let err = load_mesh_file(&tmp_bad_ext).unwrap_err();
        let _ = std::fs::remove_file(&tmp_bad_ext);
        assert!(matches!(err, Ruler3dError::UnsupportedFormat(_)));

        // 7. Crafted deep nesting exceeding MAX_FBX_NODE_DEPTH rejects cleanly
        let depth_count = MAX_FBX_NODE_DEPTH + 4;
        let leaf_start = 27 + depth_count * 14;
        let mut nodes_tail = fbx_leaf(leaf_start, "L", &[], 0);
        for d in (0..depth_count).rev() {
            let start = 27 + d * 14;
            let mut wrapped = Vec::new();
            write_fbx_node_32(&mut wrapped, start, "N", &[], 0, &nodes_tail);
            nodes_tail = wrapped;
        }
        let mut deep_fbx = Vec::from(&b"Kaydara FBX Binary  \x00\x1a\x00"[..]);
        deep_fbx.extend_from_slice(&7400u32.to_le_bytes());
        deep_fbx.extend_from_slice(&nodes_tail);
        assert!(matches!(
            parse_fbx_bytes("TooDeep", &deep_fbx),
            Err(Ruler3dError::MalformedFbx(_))
        ));
    }

    #[test]
    fn multi_mesh_unresolvable_cluster_skips_without_corrupting_other_mesh() {
        let mut cur = 27 + 13 + "Objects".len();
        let mut objects = Vec::new();
        let g1 = fbx_geometry_node(
            cur,
            9301,
            "Geometry::MeshA",
            &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            &[0, 1, -3],
            None,
        );
        cur += g1.len();
        objects.extend_from_slice(&g1);
        let g2 = fbx_geometry_node(
            cur,
            9302,
            "Geometry::MeshB",
            &[2.0, 0.0, 0.0, 3.0, 0.0, 0.0, 2.0, 1.0, 0.0],
            &[0, 1, -3],
            None,
        );
        cur += g2.len();
        objects.extend_from_slice(&g2);
        let c_orphan = fbx_cluster_node(cur, 9303, "Orphan::Cluster", &[0, 1, 2], &[1.0, 1.0, 1.0]);
        cur += c_orphan.len();
        objects.extend_from_slice(&c_orphan);
        let bone = fbx_model_node(cur, 9304, "Model::Bone", "LimbNode", &[]);
        objects.extend_from_slice(&bone);

        // Link bone -> orphan cluster only; no cluster -> mesh OO link exists.
        let fbx = fbx_file(objects, |cs| build_conn_nodes(cs, &[(9304, 9303)]));
        let mesh = parse_fbx_bytes("UnresolvedCluster", &fbx).unwrap();
        assert_eq!(mesh.parts.len(), 2);
        // Orphan cluster was skipped cleanly, so every vertex retains zero skin weight.
        assert!(
            mesh.skin_weights.iter().all(|sw| sw.weights == [0.0; 4]),
            "expected all-zero weights after skipping orphan cluster"
        );
    }
}
