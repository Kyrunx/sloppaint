//! Pure-Rust `.obj`/`.mtl` text parser and `.fbx` (binary v6100–v7700 + ASCII 6.x/7.x)
//! multi-mesh, UV, normal, material, transform-hierarchy, skin-weight, and `LimbNode` importer.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use flate2::read::{DeflateDecoder, ZlibDecoder};
use glam::{EulerRot, Mat4, Vec3};

use crate::Ruler3dError;
use crate::skeleton::{
    BlendShape3D, Joint3D, Mesh3D, MeshPart3D, Skeleton3D, SkinWeight, Transform3D,
};

const FBX_BINARY_MAGIC: &[u8; 21] = b"Kaydara FBX Binary  \0";

/// Loads an `.obj` or `.fbx` file from disk, reading sidecar `.mtl` files automatically for `.obj`.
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
        _ => Err(Ruler3dError::MalformedObj(format!(
            "unsupported 3D format: {}",
            path.display()
        ))),
    }
}

/// Name after the first `usemtl` statement in an OBJ document, if any.
fn first_usemtl_name(obj_src: &str) -> Option<String> {
    obj_src.lines().find_map(|line| {
        let t = line.trim();
        t.strip_prefix("usemtl ")
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
    })
}

/// Name after the first `newmtl` statement in an MTL document, if any.
fn first_newmtl_name(mtl_src: &str) -> Option<String> {
    mtl_src.lines().find_map(|line| {
        let t = line.trim();
        t.strip_prefix("newmtl ")
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
    })
}

/// Parses Wavefront `.mtl` diffuse colors (`Kd r g b`) keyed by material name.
#[must_use]
pub fn parse_mtl_str(src: &str) -> HashMap<String, [f32; 4]> {
    let mut mats = HashMap::new();
    let mut current: Option<String> = None;
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        match parts.next() {
            Some("newmtl") => {
                if let Some(name) = parts.next() {
                    current = Some(name.to_string());
                }
            }
            Some("Kd") => {
                if let Some(ref mat_name) = current {
                    let r = parts
                        .next()
                        .and_then(|s| s.parse::<f32>().ok())
                        .unwrap_or(0.8);
                    let g = parts
                        .next()
                        .and_then(|s| s.parse::<f32>().ok())
                        .unwrap_or(0.8);
                    let b = parts
                        .next()
                        .and_then(|s| s.parse::<f32>().ok())
                        .unwrap_or(0.8);
                    mats.insert(mat_name.clone(), [r, g, b, 1.0]);
                }
            }
            _ => {}
        }
    }
    mats
}

/// Parses a Wavefront `.obj` string into an indexed [`Mesh3D`], computing normals if missing.
pub fn parse_obj_str(name: impl Into<String>, src: &str) -> Result<Mesh3D, Ruler3dError> {
    let mut raw_pos: Vec<[f32; 3]> = Vec::new();
    let mut raw_uv: Vec<[f32; 2]> = Vec::new();
    let mut raw_norm: Vec<[f32; 3]> = Vec::new();

    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut parts: Vec<MeshPart3D> = Vec::new();
    let mut cur_part_name = "Mesh".to_string();
    let mut cur_part_start = 0u32;
    let mut dedup: HashMap<(usize, usize, usize), u32> = HashMap::new();
    let mut had_normals = false;

    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut p_split = trimmed.split_whitespace();
        match p_split.next() {
            Some("g" | "o") => {
                let next_name = trimmed[1..].trim();
                if !next_name.is_empty() {
                    let now = indices.len() as u32;
                    if now > cur_part_start {
                        parts.push(MeshPart3D {
                            name: cur_part_name.clone(),
                            first_index: cur_part_start,
                            index_count: now - cur_part_start,
                            visible: true,
                        });
                        cur_part_start = now;
                    }
                    cur_part_name = next_name.to_string();
                }
            }
            Some("v") => {
                let x = parse_f32_next(&mut p_split, "vertex x")?;
                let y = parse_f32_next(&mut p_split, "vertex y")?;
                let z = parse_f32_next(&mut p_split, "vertex z")?;
                raw_pos.push([x, y, z]);
            }
            Some("vt") => {
                let u = p_split
                    .next()
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(0.0);
                let v = p_split
                    .next()
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(0.0);
                raw_uv.push([u, v]);
            }
            Some("vn") => {
                let x = parse_f32_next(&mut p_split, "normal x")?;
                let y = parse_f32_next(&mut p_split, "normal y")?;
                let z = parse_f32_next(&mut p_split, "normal z")?;
                raw_norm.push(Vec3::new(x, y, z).normalize_or_zero().to_array());
            }
            Some("f") => {
                let face_tokens: Vec<&str> = p_split.collect();
                if face_tokens.len() < 3 {
                    return Err(Ruler3dError::MalformedObj(
                        "face requires at least 3 vertices".to_string(),
                    ));
                }
                let mut face_verts = Vec::with_capacity(face_tokens.len());
                for tok in face_tokens {
                    let v_idx =
                        parse_obj_triplet(tok, raw_pos.len(), raw_uv.len(), raw_norm.len())?;
                    if v_idx.2 > 0 {
                        had_normals = true;
                    }
                    let out_idx = if let Some(&existing) = dedup.get(&v_idx) {
                        existing
                    } else {
                        let p = raw_pos[v_idx.0 - 1];
                        let uv = if v_idx.1 > 0 {
                            raw_uv[v_idx.1 - 1]
                        } else {
                            [0.0, 0.0]
                        };
                        let n = if v_idx.2 > 0 {
                            raw_norm[v_idx.2 - 1]
                        } else {
                            [0.0, 1.0, 0.0]
                        };
                        let idx = u32::try_from(positions.len()).map_err(|_| {
                            Ruler3dError::MalformedObj("vertex count exceeded u32".to_string())
                        })?;
                        positions.push(p);
                        uvs.push(uv);
                        normals.push(n);
                        dedup.insert(v_idx, idx);
                        idx
                    };
                    face_verts.push(out_idx);
                }
                for i in 1..(face_verts.len() - 1) {
                    indices.push(face_verts[0]);
                    indices.push(face_verts[i]);
                    indices.push(face_verts[i + 1]);
                }
            }
            _ => {}
        }
    }

    if positions.is_empty() || indices.is_empty() {
        return Err(Ruler3dError::MalformedObj(
            "OBJ contains no renderable triangles".to_string(),
        ));
    }
    if !had_normals {
        recompute_smooth_normals(&positions, &indices, &mut normals);
    }

    let end_idx = indices.len() as u32;
    if end_idx > cur_part_start {
        parts.push(MeshPart3D {
            name: cur_part_name,
            first_index: cur_part_start,
            index_count: end_idx - cur_part_start,
            visible: true,
        });
    }

    Ok(Mesh3D {
        name: name.into(),
        bind_positions: positions,
        bind_normals: normals,
        uvs,
        indices,
        skin_weights: Vec::new(),
        material_color: [0.80, 0.80, 0.82, 1.0],
        skeleton: Skeleton3D::default(),
        parts,
        blendshapes: Vec::new(),
        vertex_ao: Vec::new(),
    })
}

/// Parses binary (v6100–v7700+) or ASCII (6.x / 7.x) `.fbx` bytes into a [`Mesh3D`] with optional skeleton.
pub fn parse_fbx_bytes(name: impl Into<String>, bytes: &[u8]) -> Result<Mesh3D, Ruler3dError> {
    if bytes.len() >= 27 && &bytes[..21] == FBX_BINARY_MAGIC {
        parse_fbx_binary(name.into(), bytes)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        let clean = text.trim_start_matches('\u{feff}');
        if clean.contains("Vertices:") {
            parse_fbx_ascii(name.into(), clean)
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

// ── Shared FBX Mesh Construction Types ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FbxMappingMode {
    ByPolygonVertex,
    ByVertex,
    ByPolygon,
    AllSame,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FbxRefMode {
    Direct,
    IndexToDirect,
}

#[derive(Debug, Clone)]
struct FbxLayerUv {
    mapping: FbxMappingMode,
    ref_mode: FbxRefMode,
    coords: Vec<f64>,
    indices: Vec<i64>,
}

#[derive(Debug, Clone)]
struct FbxLayerNormals {
    mapping: FbxMappingMode,
    ref_mode: FbxRefMode,
    vecs: Vec<f64>,
    indices: Vec<i64>,
}

struct FbxRawMesh {
    geom_id: i64,
    part_name: String,
    positions: Vec<[f32; 3]>,
    poly_indices: Vec<i64>,
    uv_layer: Option<FbxLayerUv>,
    normal_layer: Option<FbxLayerNormals>,
}

struct FbxRawShape {
    shape_id: i64,
    name: String,
    vert_indices: Vec<i64>,
    deltas: Vec<[f32; 3]>,
}

#[derive(Debug, Clone, Copy)]
struct FbxModelTransform {
    lcl_translation: Vec3,
    lcl_rotation_deg: Vec3,
    lcl_scaling: Vec3,
    pre_rotation_deg: Vec3,
    post_rotation_deg: Vec3,
    rotation_order: FbxRotationOrder,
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
            rotation_order: FbxRotationOrder::default(),
            geom_translation: Vec3::ZERO,
            geom_rotation_deg: Vec3::ZERO,
            geom_scaling: Vec3::ONE,
        }
    }
}

impl FbxModelTransform {
    fn node_matrix(self) -> Mat4 {
        let r_pre = fbx_euler_xyz_matrix(self.pre_rotation_deg);
        let r_lcl = fbx_euler_matrix(self.rotation_order, self.lcl_rotation_deg);
        // Pre/Post rotations always compose in XYZ order regardless of the
        // node's RotationOrder (Blender import_fbx.py, assimp FBXConverter),
        // and PostRotation applies inverted (`pst_rot.inverted_safe()`).
        let r_pst = fbx_euler_xyz_matrix(self.post_rotation_deg).inverse();
        let t = Mat4::from_translation(self.lcl_translation);
        let s = Mat4::from_scale(safe_non_zero_scale(self.lcl_scaling));
        t * r_pre * r_lcl * r_pst * s
    }

    fn geometric_matrix(self) -> Mat4 {
        let t = Mat4::from_translation(self.geom_translation);
        let r = fbx_euler_xyz_matrix(self.geom_rotation_deg);
        let s = Mat4::from_scale(safe_non_zero_scale(self.geom_scaling));
        t * r * s
    }
}

fn safe_non_zero_scale(s: Vec3) -> Vec3 {
    Vec3::new(
        if s.x.abs() > 1e-6 { s.x } else { 1.0 },
        if s.y.abs() > 1e-6 { s.y } else { 1.0 },
        if s.z.abs() > 1e-6 { s.z } else { 1.0 },
    )
}

fn fbx_euler_xyz_matrix(deg: Vec3) -> Mat4 {
    Mat4::from_euler(
        EulerRot::ZYX,
        deg.z.to_radians(),
        deg.y.to_radians(),
        deg.x.to_radians(),
    )
}

/// FBX `eEulerRotationOrder` codes (0-5 Euler, 6 spherical).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FbxRotationOrder {
    #[default]
    Xyz,
    Xzy,
    Yzx,
    Yxz,
    Zxy,
    Zyx,
    /// FBX `eSphericXYZ` — not a real Euler composition; Blender treats it as XYZ.
    Spherical,
}

impl FbxRotationOrder {
    fn from_code(v: i64) -> Self {
        match v {
            1 => Self::Xzy,
            2 => Self::Yzx,
            3 => Self::Yxz,
            4 => Self::Zxy,
            5 => Self::Zyx,
            6 => Self::Spherical,
            _ => Self::Xyz,
        }
    }
}

/// Column-convention Euler composition for one FBX rotation order. FBX declares
/// the axis applied *first* (`eulXYZ` applies X, then Y, then Z — matrix product
/// Rz·Ry·Rx); glam's `from_euler` takes its arguments positionally per the order
/// string, so each FBX order maps to the reversed glam order. Verified against
/// assimp `GetRotationMatrix` (its `order` array is the declared order reversed
/// for left-multiplication) and Blender's identity code→mode map with intrinsic
/// Euler modes (`'ABC'` ≡ extrinsic `'CBA'` ≡ column product R_C·R_B·R_A).
fn fbx_euler_matrix(order: FbxRotationOrder, deg: Vec3) -> Mat4 {
    let (x, y, z) = (deg.x.to_radians(), deg.y.to_radians(), deg.z.to_radians());
    match order {
        FbxRotationOrder::Xyz | FbxRotationOrder::Spherical => {
            Mat4::from_euler(EulerRot::ZYX, z, y, x)
        }
        FbxRotationOrder::Xzy => Mat4::from_euler(EulerRot::YZX, y, z, x),
        FbxRotationOrder::Yzx => Mat4::from_euler(EulerRot::XZY, x, z, y),
        FbxRotationOrder::Yxz => Mat4::from_euler(EulerRot::ZXY, z, x, y),
        FbxRotationOrder::Zxy => Mat4::from_euler(EulerRot::YXZ, y, x, z),
        FbxRotationOrder::Zyx => Mat4::from_euler(EulerRot::XYZ, x, y, z),
    }
}

// ── Binary FBX Parser ────────────────────────────────────────────────────────────────────────────

#[derive(Debug)]
struct FbxNode {
    name: String,
    props: Vec<FbxProp>,
    children: Vec<FbxNode>,
}

#[derive(Debug)]
enum FbxProp {
    Int(i64),
    Float(f64),
    Str(String),
    FloatArray(Vec<f64>),
    IntArray(Vec<i64>),
    Other,
}

fn parse_fbx_binary(name: String, bytes: &[u8]) -> Result<Mesh3D, Ruler3dError> {
    let version = u32::from_le_bytes([bytes[23], bytes[24], bytes[25], bytes[26]]);
    let is_64 = version >= 7500;
    let mut pos = 27usize;
    let mut top_nodes = Vec::new();
    while pos < bytes.len() {
        let Some(node) = read_fbx_node(bytes, &mut pos, is_64)? else {
            break;
        };
        top_nodes.push(node);
    }

    let mut up_axis: i32 = 1;
    let mut raw_meshes: Vec<FbxRawMesh> = Vec::new();
    let mut raw_shapes: Vec<FbxRawShape> = Vec::new();
    let mut model_names: HashMap<i64, String> = HashMap::new();
    let mut model_transforms: HashMap<i64, FbxModelTransform> = HashMap::new();
    let mut limb_models: HashMap<i64, (String, Vec3, Vec3)> = HashMap::new();
    let mut subdeformers: HashMap<i64, (Vec<i64>, Vec<f64>)> = HashMap::new();
    let mut oo_links: Vec<(i64, i64)> = Vec::new();
    let mut material_color: Option<[f32; 4]> = None;
    // All Material nodes in document order: (id, diffuse). The global color is
    // resolved after Connections are parsed, preferring the material OO-linked
    // to the first mesh instead of whichever node happens to come first.
    let mut material_nodes: Vec<(i64, Option<[f32; 4]>)> = Vec::new();

    for top in &top_nodes {
        match top.name.as_str() {
            "GlobalSettings" => {
                up_axis = extract_fbx_up_axis(top);
            }
            "Objects" => {
                for obj in &top.children {
                    match obj.name.as_str() {
                        "Geometry" => {
                            let id = obj.props.first().and_then(as_i64).unwrap_or(0);
                            let raw_name = obj.props.get(1).and_then(as_str).unwrap_or("Part");
                            let clean_name = clean_fbx_object_name(raw_name, "Part");
                            let subtype = obj.props.get(2).and_then(as_str).unwrap_or("");
                            if subtype.eq_ignore_ascii_case("Shape") {
                                if let Some(sh) = extract_fbx_raw_shape(obj, id, clean_name) {
                                    raw_shapes.push(sh);
                                }
                                continue;
                            }
                            if let Some(m) = extract_fbx_raw_mesh(obj, id, clean_name)? {
                                raw_meshes.push(m);
                            }
                        }
                        "Model" => {
                            let id = obj.props.first().and_then(as_i64).unwrap_or(0);
                            let mname = obj.props.get(1).and_then(as_str).unwrap_or("Bone");
                            let clean = clean_fbx_object_name(mname, "Bone");
                            let mtype = obj.props.get(2).and_then(as_str).unwrap_or("");
                            let trs = extract_fbx_model_transform(obj);
                            model_names.insert(id, clean.clone());
                            model_transforms.insert(id, trs);
                            if mtype == "LimbNode" {
                                limb_models.insert(
                                    id,
                                    (clean.clone(), trs.lcl_translation, trs.lcl_rotation_deg),
                                );
                            }
                            // FBX 6.x binary stores Vertices/PolygonVertexIndex directly on Model nodes.
                            if let Some(m) = extract_fbx_raw_mesh(obj, id, clean)? {
                                raw_meshes.push(m);
                            }
                        }
                        "Material" => {
                            let mid = obj.props.first().and_then(as_i64).unwrap_or(0);
                            material_nodes.push((mid, extract_fbx_material_diffuse(obj)));
                        }
                        "Deformer" => {
                            // Clusters may be nested (e.g. under a `Skin` deformer
                            // node in FBX 7.x files), so scan the whole subtree.
                            collect_fbx_subdeformers(obj, &mut subdeformers, 0);
                        }
                        _ => {}
                    }
                }
            }
            "Connections" => {
                for conn in &top.children {
                    if conn.name == "C"
                        && let (Some(FbxProp::Str(kind)), Some(child), Some(parent)) = (
                            conn.props.first(),
                            conn.props.get(1).and_then(as_i64),
                            conn.props.get(2).and_then(as_i64),
                        )
                        && (kind == "OO" || kind == "OP")
                    {
                        oo_links.push((child, parent));
                    }
                }
            }
            _ => {}
        }
    }

    if raw_meshes.is_empty() {
        return Err(Ruler3dError::MalformedFbx(
            "FBX binary contains no Geometry mesh triangles".to_string(),
        ));
    }

    let z_up_to_y_up = if up_axis == 2 {
        Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2)
    } else {
        Mat4::IDENTITY
    };

    let parent_of: HashMap<i64, i64> = build_parent_map(&oo_links);

    // Resolve the global material color deterministically: prefer the material
    // OO-linked to the first mesh (or one of its ancestor models — exporters
    // vary on which side of the connection the material sits); fall back to
    // the first Material node with a diffuse in document order.
    if material_color.is_none() && !material_nodes.is_empty() {
        let mut candidates: Vec<i64> = Vec::new();
        if let Some(first_geom) = raw_meshes.first().map(|m| m.geom_id) {
            candidates.push(first_geom);
            let mut cur = first_geom;
            for _ in 0..16 {
                match parent_of.get(&cur) {
                    Some(&p) if p != 0 && !candidates.contains(&p) => {
                        candidates.push(p);
                        cur = p;
                    }
                    _ => break,
                }
            }
        }
        let mut pick: Option<[f32; 4]> = None;
        let is_material = |id: i64| material_nodes.iter().any(|&(mid, _)| mid == id);
        for &(child, parent) in &oo_links {
            // Material sits on either side of the connection depending on the
            // exporting tool, so accept both orientations.
            let mat_id = if candidates.contains(&child) && is_material(parent) {
                Some(parent)
            } else if candidates.contains(&parent) && is_material(child) {
                Some(child)
            } else {
                None
            };
            if let Some((_, Some(c))) =
                mat_id.and_then(|mid| material_nodes.iter().find(|&&(id, _)| id == mid))
            {
                pick = Some(*c);
                break;
            }
        }
        if pick.is_none() {
            pick = material_nodes.iter().find_map(|&(_, c)| c);
        }
        material_color = pick;
    }

    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut parts: Vec<MeshPart3D> = Vec::new();
    let mut per_mesh_links: Vec<Vec<(usize, usize)>> = Vec::with_capacity(raw_meshes.len());
    let mut per_mesh_xform: Vec<Mat4> = Vec::with_capacity(raw_meshes.len());
    let mut geom_to_mesh_idx: HashMap<i64, usize> = HashMap::new();

    let total_raw_verts: usize = raw_meshes.iter().map(|m| m.positions.len()).sum();
    let mesh_raw_offsets: Vec<usize> = raw_meshes
        .iter()
        .scan(0, |acc, m| {
            let off = *acc;
            *acc += m.positions.len();
            Some(off)
        })
        .collect();

    for (mesh_idx, raw_mesh) in raw_meshes.iter().enumerate() {
        geom_to_mesh_idx.insert(raw_mesh.geom_id, mesh_idx);
        // Always bake the node's world transform. Rest-pose skin matrices are
        // identity, so the baked placement is the only thing positioning the
        // mesh, and pose deltas stay space-invariant. The old heuristic skipped
        // baking for single-mesh skinned files, dropping authored transforms.
        let mut model_xform =
            compute_fbx_world_matrix(raw_mesh.geom_id, &parent_of, &model_transforms);
        model_xform = z_up_to_y_up * model_xform;
        let part_start = indices.len() as u32;
        let mut links = Vec::new();
        build_fbx_submesh(
            raw_mesh,
            model_xform,
            &mut positions,
            &mut normals,
            &mut uvs,
            &mut indices,
            Some(&mut links),
        )?;
        let part_count = indices.len() as u32 - part_start;
        if part_count > 0 {
            let label = parent_of
                .get(&raw_mesh.geom_id)
                .and_then(|pid| model_names.get(pid))
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| {
                    if raw_mesh.part_name.is_empty() {
                        format!("Part {}", mesh_idx + 1)
                    } else {
                        raw_mesh.part_name.clone()
                    }
                });
            parts.push(MeshPart3D {
                name: label,
                first_index: part_start,
                index_count: part_count,
                visible: true,
            });
        }
        per_mesh_links.push(links);
        per_mesh_xform.push(model_xform);
    }

    if positions.is_empty() || indices.is_empty() {
        return Err(Ruler3dError::MalformedFbx(
            "FBX binary contains no renderable triangles".to_string(),
        ));
    }
    if normals.len() != positions.len()
        || normals
            .iter()
            .all(|n| Vec3::from_array(*n).length_squared() < 1e-6)
    {
        normals = vec![[0.0, 1.0, 0.0]; positions.len()];
        recompute_smooth_normals(&positions, &indices, &mut normals);
    }

    // Resolve which mesh each cluster deforms so cluster-local `Indexes` land on
    // the right slice of the concatenated raw-vertex weight array.
    let children_of = build_children_map(&oo_links);
    let cluster_mesh: HashMap<i64, usize> = subdeformers
        .keys()
        .filter_map(|&cid| {
            resolve_cluster_mesh(cid, &parent_of, &children_of, &geom_to_mesh_idx)
                .map(|mi| (cid, mi))
        })
        .collect();

    let (skeleton, raw_weights) = assemble_fbx_rig(
        &limb_models,
        &subdeformers,
        &oo_links,
        &cluster_mesh,
        &mesh_raw_offsets,
        total_raw_verts,
    );
    let mut skin_weights = Vec::new();
    if !raw_weights.is_empty() {
        skin_weights = vec![
            SkinWeight {
                joints: [0; 4],
                weights: [0.0; 4],
            };
            positions.len()
        ];
        // Map every mesh's final vertices back through its own raw slice.
        for (mesh_idx, links) in per_mesh_links.iter().enumerate() {
            let base = mesh_raw_offsets.get(mesh_idx).copied().unwrap_or(0);
            for &(dst_v, src_v) in links {
                if dst_v >= skin_weights.len() {
                    continue;
                }
                if let Some(&w) = raw_weights.get(base + src_v) {
                    skin_weights[dst_v] = w;
                }
            }
        }
    }

    // Resolve blendshape targets linked from Shape -> BlendShapeChannel -> BlendShape -> Geometry.
    let mut blendshapes: Vec<BlendShape3D> = Vec::new();
    for sh in raw_shapes {
        let mut target_mesh_idx = 0usize;
        let mut cur = sh.shape_id;
        for _ in 0..5 {
            let Some(&p) = parent_of.get(&cur) else {
                break;
            };
            if let Some(&mi) = geom_to_mesh_idx.get(&p) {
                target_mesh_idx = mi;
                break;
            }
            cur = p;
        }
        let Some(links) = per_mesh_links.get(target_mesh_idx) else {
            continue;
        };
        let xform = per_mesh_xform[target_mesh_idx];
        let mut by_src: HashMap<usize, Vec<u32>> = HashMap::new();
        for &(dst_v, src_v) in links {
            by_src.entry(src_v).or_default().push(dst_v as u32);
        }
        let mut deltas = Vec::new();
        for (&raw_vi, &delta) in sh.vert_indices.iter().zip(sh.deltas.iter()) {
            let Ok(src_v) = usize::try_from(raw_vi) else {
                continue;
            };
            let world_d = xform.transform_vector3(Vec3::from_array(delta)).to_array();
            if let Some(dst_list) = by_src.get(&src_v) {
                for &dst_vi in dst_list {
                    deltas.push((dst_vi, world_d));
                }
            }
        }
        if !deltas.is_empty() {
            blendshapes.push(BlendShape3D {
                name: sh.name,
                deltas,
                weight: 0.0,
            });
        }
    }

    Ok(Mesh3D {
        name,
        bind_positions: positions,
        bind_normals: normals,
        uvs,
        indices,
        skin_weights,
        material_color: material_color.unwrap_or([0.80, 0.80, 0.82, 1.0]),
        skeleton,
        parts,
        blendshapes,
        vertex_ao: Vec::new(),
    })
}

fn read_fbx_node(
    bytes: &[u8],
    pos: &mut usize,
    is_64: bool,
) -> Result<Option<FbxNode>, Ruler3dError> {
    let hdr_len = if is_64 { 25 } else { 13 };
    if *pos + hdr_len > bytes.len() {
        return Ok(None);
    }
    let end_offset = if is_64 {
        read_u64_le(bytes, pos)? as usize
    } else {
        read_u32_le(bytes, pos)? as usize
    };
    let num_props = if is_64 {
        read_u64_le(bytes, pos)? as usize
    } else {
        read_u32_le(bytes, pos)? as usize
    };
    let prop_list_len = if is_64 {
        read_u64_le(bytes, pos)? as usize
    } else {
        read_u32_le(bytes, pos)? as usize
    };
    let name_len = read_u8_at(bytes, pos)? as usize;

    if end_offset == 0 {
        return Ok(None);
    }
    if end_offset > bytes.len() || *pos + name_len > end_offset {
        return Err(Ruler3dError::MalformedFbx(
            "truncated FBX node bounds".to_string(),
        ));
    }
    let node_name = String::from_utf8_lossy(&bytes[*pos..*pos + name_len]).to_string();
    *pos += name_len;

    let props_end = pos.saturating_add(prop_list_len).min(end_offset);
    let mut props = Vec::with_capacity(num_props.min(1024));
    for _ in 0..num_props {
        if *pos >= props_end {
            break;
        }
        props.push(read_fbx_prop(bytes, pos)?);
    }
    *pos = props_end.max(*pos).min(end_offset);

    let mut children = Vec::new();
    while *pos < end_offset {
        let Some(child) = read_fbx_node(bytes, pos, is_64)? else {
            *pos = end_offset;
            break;
        };
        children.push(child);
    }
    *pos = end_offset;

    Ok(Some(FbxNode {
        name: node_name,
        props,
        children,
    }))
}

fn read_fbx_prop(bytes: &[u8], pos: &mut usize) -> Result<FbxProp, Ruler3dError> {
    let code = read_u8_at(bytes, pos)?;
    match code {
        b'Y' => Ok(FbxProp::Int(i64::from(i16::from_le_bytes(read_arr::<2>(
            bytes, pos,
        )?)))),
        b'C' => Ok(FbxProp::Int(i64::from(read_u8_at(bytes, pos)?))),
        b'I' => Ok(FbxProp::Int(i64::from(i32::from_le_bytes(read_arr::<4>(
            bytes, pos,
        )?)))),
        b'L' => Ok(FbxProp::Int(i64::from_le_bytes(read_arr::<8>(bytes, pos)?))),
        b'F' => Ok(FbxProp::Float(f64::from(f32::from_le_bytes(
            read_arr::<4>(bytes, pos)?,
        )))),
        b'D' => Ok(FbxProp::Float(f64::from_le_bytes(read_arr::<8>(
            bytes, pos,
        )?))),
        b'S' | b'R' => {
            let len = read_u32_le(bytes, pos)? as usize;
            let end = pos
                .checked_add(len)
                .ok_or_else(|| Ruler3dError::MalformedFbx("string overflow".to_string()))?;
            let slice = bytes
                .get(*pos..end)
                .ok_or_else(|| Ruler3dError::MalformedFbx("truncated string prop".to_string()))?;
            *pos = end;
            if code == b'S' {
                Ok(FbxProp::Str(String::from_utf8_lossy(slice).to_string()))
            } else {
                Ok(FbxProp::Other)
            }
        }
        b'f' | b'd' | b'i' | b'l' | b'b' | b'c' => {
            let elem_count = read_u32_le(bytes, pos)? as usize;
            let encoding = read_u32_le(bytes, pos)?;
            let comp_len = read_u32_le(bytes, pos)? as usize;
            let end = pos
                .checked_add(comp_len)
                .ok_or_else(|| Ruler3dError::MalformedFbx("array overflow".to_string()))?;
            let payload = bytes
                .get(*pos..end)
                .ok_or_else(|| Ruler3dError::MalformedFbx("truncated FBX array".to_string()))?;
            *pos = end;

            let raw: Vec<u8> = if encoding == 1 {
                decompress_fbx_array(payload)?
            } else {
                payload.to_vec()
            };

            match code {
                b'f' => {
                    let count = elem_count.min(raw.len() / 4);
                    let mut out = Vec::with_capacity(count);
                    for chunk in raw.as_chunks::<4>().0.iter().take(count) {
                        out.push(f64::from(f32::from_le_bytes(*chunk)));
                    }
                    Ok(FbxProp::FloatArray(out))
                }
                b'd' => {
                    let count = elem_count.min(raw.len() / 8);
                    let mut out = Vec::with_capacity(count);
                    for chunk in raw.as_chunks::<8>().0.iter().take(count) {
                        out.push(f64::from_le_bytes(*chunk));
                    }
                    Ok(FbxProp::FloatArray(out))
                }
                b'i' => {
                    let count = elem_count.min(raw.len() / 4);
                    let mut out = Vec::with_capacity(count);
                    for chunk in raw.as_chunks::<4>().0.iter().take(count) {
                        out.push(i64::from(i32::from_le_bytes(*chunk)));
                    }
                    Ok(FbxProp::IntArray(out))
                }
                b'l' => {
                    let count = elem_count.min(raw.len() / 8);
                    let mut out = Vec::with_capacity(count);
                    for chunk in raw.as_chunks::<8>().0.iter().take(count) {
                        out.push(i64::from_le_bytes(*chunk));
                    }
                    Ok(FbxProp::IntArray(out))
                }
                _ => Ok(FbxProp::Other),
            }
        }
        _ => Err(Ruler3dError::MalformedFbx(format!(
            "unsupported FBX property type byte 0x{code:02X}"
        ))),
    }
}

fn decompress_fbx_array(payload: &[u8]) -> Result<Vec<u8>, Ruler3dError> {
    const LIMIT: usize = 64 * 1024 * 1024;
    let mut buf = Vec::new();
    let mut dec = ZlibDecoder::new(payload).take((LIMIT + 1) as u64);
    if dec.read_to_end(&mut buf).is_err() {
        buf.clear();
        let mut raw_dec = DeflateDecoder::new(payload).take((LIMIT + 1) as u64);
        raw_dec
            .read_to_end(&mut buf)
            .map_err(|e| Ruler3dError::MalformedFbx(format!("zlib/deflate decode: {e}")))?;
    }
    if buf.len() > LIMIT {
        return Err(Ruler3dError::MalformedFbx(
            "FBX decompressed array exceeds 64 MiB limit".to_string(),
        ));
    }
    Ok(buf)
}

fn extract_fbx_up_axis(global: &FbxNode) -> i32 {
    for c in &global.children {
        if c.name == "Properties70" {
            for p in &c.children {
                if p.props.first().and_then(as_str) == Some("UpAxis")
                    && let Some(val) = p.props.get(4).and_then(as_i64)
                {
                    return val as i32;
                }
            }
        }
    }
    1
}

fn extract_fbx_material_diffuse(mat: &FbxNode) -> Option<[f32; 4]> {
    for c in &mat.children {
        if c.name == "Properties70" || c.name == "Properties60" {
            for p in &c.children {
                let pname = p.props.first().and_then(as_str).unwrap_or("");
                if (pname == "DiffuseColor" || pname == "Diffuse") && p.props.len() >= 7 {
                    let r = p.props[4].as_f64().unwrap_or(0.8) as f32;
                    let g = p.props[5].as_f64().unwrap_or(0.8) as f32;
                    let b = p.props[6].as_f64().unwrap_or(0.8) as f32;
                    if r.is_finite() && g.is_finite() && b.is_finite() {
                        return Some([
                            r.clamp(0.0, 1.0),
                            g.clamp(0.0, 1.0),
                            b.clamp(0.0, 1.0),
                            1.0,
                        ]);
                    }
                }
            }
        }
    }
    None
}

fn clean_fbx_object_name(raw: &str, fallback: &str) -> String {
    let head = raw.split('\x00').next().unwrap_or(raw).trim();
    let trimmed = head
        .strip_prefix("Geometry::")
        .or_else(|| head.strip_prefix("Model::"))
        .or_else(|| head.strip_prefix("Shape::"))
        .unwrap_or(head)
        .trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn extract_fbx_raw_shape(node: &FbxNode, shape_id: i64, name: String) -> Option<FbxRawShape> {
    let mut vert_indices: Option<Vec<i64>> = None;
    let mut raw_verts: Option<Vec<f64>> = None;
    for child in &node.children {
        match child.name.as_str() {
            "Indexes" => {
                if let Some(FbxProp::IntArray(arr)) = child.props.first() {
                    vert_indices = Some(arr.clone());
                }
            }
            "Vertices" => {
                if let Some(FbxProp::FloatArray(arr)) = child.props.first() {
                    raw_verts = Some(arr.clone());
                }
            }
            _ => {}
        }
    }
    let idx = vert_indices?;
    let verts = raw_verts?;
    if idx.is_empty() || verts.len() < 3 {
        return None;
    }
    let mut deltas = Vec::with_capacity(verts.len() / 3);
    for tri in verts.as_chunks::<3>().0 {
        deltas.push([tri[0] as f32, tri[1] as f32, tri[2] as f32]);
    }
    Some(FbxRawShape {
        shape_id,
        name,
        vert_indices: idx,
        deltas,
    })
}

fn extract_fbx_raw_mesh(
    node: &FbxNode,
    geom_id: i64,
    part_name: String,
) -> Result<Option<FbxRawMesh>, Ruler3dError> {
    let mut raw_verts: Option<&[f64]> = None;
    let mut poly_idx: Option<&[i64]> = None;
    let mut uv_layer: Option<FbxLayerUv> = None;
    let mut normal_layer: Option<FbxLayerNormals> = None;

    for child in &node.children {
        match child.name.as_str() {
            "Vertices" => {
                if let Some(FbxProp::FloatArray(arr)) = child.props.first() {
                    raw_verts = Some(arr);
                }
            }
            "PolygonVertexIndex" => {
                if let Some(FbxProp::IntArray(arr)) = child.props.first() {
                    poly_idx = Some(arr);
                }
            }
            "LayerElementUV" if uv_layer.is_none() => {
                uv_layer = extract_fbx_layer_uv(child);
            }
            "LayerElementNormal" if normal_layer.is_none() => {
                normal_layer = extract_fbx_layer_normals(child);
            }
            _ => {}
        }
    }

    let (Some(verts), Some(pidx)) = (raw_verts, poly_idx) else {
        return Ok(None);
    };
    if verts.len() < 9 || pidx.is_empty() {
        return Ok(None);
    }
    let mut positions = Vec::with_capacity(verts.len() / 3);
    for tri in verts.as_chunks::<3>().0 {
        positions.push([tri[0] as f32, tri[1] as f32, tri[2] as f32]);
    }
    Ok(Some(FbxRawMesh {
        geom_id,
        part_name,
        positions,
        poly_indices: pidx.to_vec(),
        uv_layer,
        normal_layer,
    }))
}

fn parse_mapping_mode(s: &str) -> FbxMappingMode {
    match s {
        "ByVertice" | "ByVertex" => FbxMappingMode::ByVertex,
        "ByPolygon" => FbxMappingMode::ByPolygon,
        "AllSame" => FbxMappingMode::AllSame,
        _ => FbxMappingMode::ByPolygonVertex,
    }
}

fn parse_ref_mode(s: &str) -> FbxRefMode {
    match s {
        "Direct" => FbxRefMode::Direct,
        _ => FbxRefMode::IndexToDirect,
    }
}

fn extract_fbx_layer_uv(node: &FbxNode) -> Option<FbxLayerUv> {
    let mut mapping = FbxMappingMode::ByPolygonVertex;
    let mut ref_mode = FbxRefMode::Direct;
    let mut coords: Option<Vec<f64>> = None;
    let mut indices: Vec<i64> = Vec::new();
    for c in &node.children {
        match c.name.as_str() {
            "MappingInformationType" => {
                if let Some(s) = c.props.first().and_then(as_str) {
                    mapping = parse_mapping_mode(s);
                }
            }
            "ReferenceInformationType" => {
                if let Some(s) = c.props.first().and_then(as_str) {
                    ref_mode = parse_ref_mode(s);
                }
            }
            "UV" => {
                if let Some(FbxProp::FloatArray(arr)) = c.props.first() {
                    coords = Some(arr.clone());
                }
            }
            "UVIndex" => {
                if let Some(FbxProp::IntArray(arr)) = c.props.first() {
                    indices = arr.clone();
                }
            }
            _ => {}
        }
    }
    let coords = coords?;
    if coords.len() < 2 {
        return None;
    }
    if indices.is_empty() && ref_mode == FbxRefMode::IndexToDirect {
        ref_mode = FbxRefMode::Direct;
    }
    Some(FbxLayerUv {
        mapping,
        ref_mode,
        coords,
        indices,
    })
}

fn extract_fbx_layer_normals(node: &FbxNode) -> Option<FbxLayerNormals> {
    let mut mapping = FbxMappingMode::ByPolygonVertex;
    let mut ref_mode = FbxRefMode::Direct;
    let mut vecs: Option<Vec<f64>> = None;
    let mut indices: Vec<i64> = Vec::new();
    for c in &node.children {
        match c.name.as_str() {
            "MappingInformationType" => {
                if let Some(s) = c.props.first().and_then(as_str) {
                    mapping = parse_mapping_mode(s);
                }
            }
            "ReferenceInformationType" => {
                if let Some(s) = c.props.first().and_then(as_str) {
                    ref_mode = parse_ref_mode(s);
                }
            }
            "Normals" => {
                if let Some(FbxProp::FloatArray(arr)) = c.props.first() {
                    vecs = Some(arr.clone());
                }
            }
            "NormalsIndex" => {
                if let Some(FbxProp::IntArray(arr)) = c.props.first() {
                    indices = arr.clone();
                }
            }
            _ => {}
        }
    }
    let vecs = vecs?;
    if vecs.len() < 3 {
        return None;
    }
    if indices.is_empty() && ref_mode == FbxRefMode::IndexToDirect {
        ref_mode = FbxRefMode::Direct;
    }
    Some(FbxLayerNormals {
        mapping,
        ref_mode,
        vecs,
        indices,
    })
}

fn build_parent_map(links: &[(i64, i64)]) -> HashMap<i64, i64> {
    let mut map = HashMap::new();
    for &(child, parent) in links {
        map.entry(child).or_insert(parent);
    }
    map
}

fn build_children_map(links: &[(i64, i64)]) -> HashMap<i64, Vec<i64>> {
    let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
    for &(child, parent) in links {
        map.entry(parent).or_default().push(child);
    }
    map
}

/// Resolves the mesh a cluster deforms by walking OO ancestors (cluster → optional
/// `Skin` deformer → Geometry). Also checks descendants in case an exporter
/// reverses the connection direction; cluster/geometry links are unambiguous
/// bindings, so permissive matching cannot produce false positives.
fn resolve_cluster_mesh(
    cluster_id: i64,
    parent_of: &HashMap<i64, i64>,
    children_of: &HashMap<i64, Vec<i64>>,
    geom_to_mesh_idx: &HashMap<i64, usize>,
) -> Option<usize> {
    let mut cur = cluster_id;
    let mut seen = HashSet::new();
    for _ in 0..8 {
        let Some(&p) = parent_of.get(&cur) else {
            break;
        };
        if p == 0 || !seen.insert(p) {
            break;
        }
        cur = p;
        if let Some(&mi) = geom_to_mesh_idx.get(&cur) {
            return Some(mi);
        }
    }
    if let Some(kids) = children_of.get(&cluster_id) {
        for &k in kids {
            if let Some(&mi) = geom_to_mesh_idx.get(&k) {
                return Some(mi);
            }
        }
    }
    None
}

/// Recursively collects `Cluster` subdeformers (Indexes/Weights) from a node
/// subtree. FBX 7.x exporters may nest clusters under a `Skin` deformer node
/// instead of placing them as direct children of `Objects`.
fn collect_fbx_subdeformers(
    node: &FbxNode,
    out: &mut HashMap<i64, (Vec<i64>, Vec<f64>)>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    if node.name == "Deformer" && node.props.get(2).and_then(as_str) == Some("Cluster") {
        let id = node.props.first().and_then(as_i64).unwrap_or(0);
        let mut v_idx = Vec::new();
        let mut weights = Vec::new();
        for c in &node.children {
            if c.name == "Indexes"
                && let Some(FbxProp::IntArray(arr)) = c.props.first()
            {
                v_idx = arr.clone();
            } else if c.name == "Weights"
                && let Some(FbxProp::FloatArray(arr)) = c.props.first()
            {
                weights = arr.clone();
            }
        }
        if !v_idx.is_empty() {
            out.insert(id, (v_idx, weights));
        }
    }
    for c in &node.children {
        collect_fbx_subdeformers(c, out, depth + 1);
    }
}

fn compute_fbx_world_matrix(
    geom_id: i64,
    parent_of: &HashMap<i64, i64>,
    transforms: &HashMap<i64, FbxModelTransform>,
) -> Mat4 {
    // Walk up from geom_id (which is attached to a Model, or IS a Model in FBX 6.x).
    let model_id = if transforms.contains_key(&geom_id) {
        geom_id
    } else if let Some(&p) = parent_of.get(&geom_id) {
        p
    } else {
        return Mat4::IDENTITY;
    };

    let mut chain = Vec::new();
    let mut cur = model_id;
    let mut seen = HashSet::new();
    for _ in 0..64 {
        if !seen.insert(cur) {
            break;
        }
        if let Some(&t) = transforms.get(&cur) {
            chain.push(t);
        }
        let Some(&parent) = parent_of.get(&cur) else {
            break;
        };
        if parent == 0 {
            break;
        }
        cur = parent;
    }
    if chain.is_empty() {
        return Mat4::IDENTITY;
    }

    let mut world = Mat4::IDENTITY;
    for tr in chain.iter().rev() {
        world *= tr.node_matrix();
    }
    if let Some(leaf) = chain.first() {
        world *= leaf.geometric_matrix();
    }
    world
}

fn extract_fbx_model_transform(model: &FbxNode) -> FbxModelTransform {
    let mut tr = FbxModelTransform::default();
    for c in &model.children {
        if c.name == "Properties70" || c.name == "Properties60" {
            for p in &c.children {
                let pname = p.props.first().and_then(as_str).unwrap_or("");
                if pname == "RotationOrder" {
                    // Integer property: the value is the last numeric prop
                    // (flag fields may add string/int entries before it).
                    if let Some(v) = p.props.iter().rev().find_map(|q| q.as_f64()) {
                        tr.rotation_order = FbxRotationOrder::from_code(v as i64);
                    }
                    continue;
                }
                let off = if p.props.len() >= 7 {
                    4
                } else if p.props.len() >= 6 {
                    3
                } else {
                    continue;
                };
                let v = Vec3::new(
                    p.props[off].as_f64().unwrap_or(0.0) as f32,
                    p.props[off + 1].as_f64().unwrap_or(0.0) as f32,
                    p.props[off + 2].as_f64().unwrap_or(0.0) as f32,
                );
                match pname {
                    "Lcl Translation" => tr.lcl_translation = v,
                    "Lcl Rotation" => tr.lcl_rotation_deg = v,
                    "Lcl Scaling" => tr.lcl_scaling = v,
                    "PreRotation" => tr.pre_rotation_deg = v,
                    "PostRotation" => tr.post_rotation_deg = v,
                    "GeometricTranslation" => tr.geom_translation = v,
                    "GeometricRotation" => tr.geom_rotation_deg = v,
                    "GeometricScaling" => tr.geom_scaling = v,
                    _ => {}
                }
            }
        }
    }
    tr
}

fn sample_layer_uv(
    layer: Option<&FbxLayerUv>,
    vert_idx: usize,
    poly_vert_idx: usize,
    poly_idx: usize,
) -> [f32; 2] {
    let Some(l) = layer else {
        return [0.0, 0.0];
    };
    let elem = match l.mapping {
        FbxMappingMode::ByPolygonVertex => poly_vert_idx,
        FbxMappingMode::ByVertex => vert_idx,
        FbxMappingMode::ByPolygon => poly_idx,
        FbxMappingMode::AllSame => 0,
    };
    let coord_idx = match l.ref_mode {
        FbxRefMode::Direct => elem,
        FbxRefMode::IndexToDirect => l
            .indices
            .get(elem)
            .and_then(|&v| usize::try_from(v).ok())
            .unwrap_or(0),
    };
    let base = coord_idx * 2;
    if base + 1 < l.coords.len() {
        [l.coords[base] as f32, l.coords[base + 1] as f32]
    } else {
        [0.0, 0.0]
    }
}

fn sample_layer_normal(
    layer: Option<&FbxLayerNormals>,
    vert_idx: usize,
    poly_vert_idx: usize,
    poly_idx: usize,
) -> [f32; 3] {
    let Some(l) = layer else {
        return [0.0, 0.0, 0.0];
    };
    let elem = match l.mapping {
        FbxMappingMode::ByPolygonVertex => poly_vert_idx,
        FbxMappingMode::ByVertex => vert_idx,
        FbxMappingMode::ByPolygon => poly_idx,
        FbxMappingMode::AllSame => 0,
    };
    let vec_idx = match l.ref_mode {
        FbxRefMode::Direct => elem,
        FbxRefMode::IndexToDirect => l
            .indices
            .get(elem)
            .and_then(|&v| usize::try_from(v).ok())
            .unwrap_or(0),
    };
    let base = vec_idx * 3;
    if base + 2 < l.vecs.len() {
        [
            l.vecs[base] as f32,
            l.vecs[base + 1] as f32,
            l.vecs[base + 2] as f32,
        ]
    } else {
        [0.0, 0.0, 0.0]
    }
}

fn build_fbx_submesh(
    raw: &FbxRawMesh,
    world: Mat4,
    out_positions: &mut Vec<[f32; 3]>,
    out_normals: &mut Vec<[f32; 3]>,
    out_uvs: &mut Vec<[f32; 2]>,
    out_indices: &mut Vec<u32>,
    mut orig_vert_links: Option<&mut Vec<(usize, usize)>>,
) -> Result<(), Ruler3dError> {
    let vert_count = raw.positions.len();
    let det = world.determinant();
    let flip_winding = det < 0.0;
    let normal_mat = if det.abs() > 1e-12 {
        world.inverse().transpose()
    } else {
        Mat4::IDENTITY
    };

    let mut dedup: HashMap<(usize, u32, u32, u32, u32, u32), u32> = HashMap::new();
    let mut face: Vec<u32> = Vec::new();
    let mut poly_idx = 0usize;

    for (pv_idx, &raw_idx) in raw.poly_indices.iter().enumerate() {
        let end_of_face = raw_idx < 0;
        let actual = if end_of_face { !raw_idx } else { raw_idx };
        let v_idx = usize::try_from(actual)
            .map_err(|_| Ruler3dError::MalformedFbx("negative FBX vertex index".to_string()))?;
        if v_idx >= vert_count {
            return Err(Ruler3dError::MalformedFbx(
                "FBX polygon index out of bounds".to_string(),
            ));
        }

        let uv = sample_layer_uv(raw.uv_layer.as_ref(), v_idx, pv_idx, poly_idx);
        let raw_n = sample_layer_normal(raw.normal_layer.as_ref(), v_idx, pv_idx, poly_idx);
        let n = if Vec3::from_array(raw_n).length_squared() > 1e-6 {
            normal_mat
                .transform_vector3(Vec3::from_array(raw_n))
                .normalize_or_zero()
                .to_array()
        } else {
            [0.0, 0.0, 0.0]
        };
        // Dedup on source vertex, UV, AND normal so hard edges (same vertex
        // index with per-face normals) keep separate vertices. A zero normal
        // dedups by position+UV exactly as before.
        let key = (
            v_idx,
            uv[0].to_bits(),
            uv[1].to_bits(),
            n[0].to_bits(),
            n[1].to_bits(),
            n[2].to_bits(),
        );
        let dst_idx = if let Some(&existing) = dedup.get(&key) {
            existing
        } else {
            let p = world
                .transform_point3(Vec3::from_array(raw.positions[v_idx]))
                .to_array();
            let idx = u32::try_from(out_positions.len()).map_err(|_| {
                Ruler3dError::MalformedFbx("FBX vertex count exceeded u32".to_string())
            })?;
            out_positions.push(p);
            out_normals.push(n);
            out_uvs.push(uv);
            dedup.insert(key, idx);
            if let Some(links) = orig_vert_links.as_mut() {
                links.push((idx as usize, v_idx));
            }
            idx
        };

        face.push(dst_idx);
        if end_of_face {
            if face.len() >= 3 {
                for i in 1..(face.len() - 1) {
                    if flip_winding {
                        out_indices.push(face[0]);
                        out_indices.push(face[i + 1]);
                        out_indices.push(face[i]);
                    } else {
                        out_indices.push(face[0]);
                        out_indices.push(face[i]);
                        out_indices.push(face[i + 1]);
                    }
                }
            }
            face.clear();
            poly_idx += 1;
        }
    }
    Ok(())
}

fn assemble_fbx_rig(
    limb_models: &HashMap<i64, (String, Vec3, Vec3)>,
    subdeformers: &HashMap<i64, (Vec<i64>, Vec<f64>)>,
    links: &[(i64, i64)],
    cluster_mesh: &HashMap<i64, usize>,
    mesh_raw_offsets: &[usize],
    raw_vert_count: usize,
) -> (Skeleton3D, Vec<SkinWeight>) {
    if limb_models.is_empty() {
        return (Skeleton3D::default(), Vec::new());
    }
    let mut parent_map: HashMap<i64, i64> = HashMap::new();
    for &(child, parent) in links {
        if limb_models.contains_key(&child) && limb_models.contains_key(&parent) {
            parent_map.insert(child, parent);
        }
    }
    // Order roots before children so Skeleton3D parent indices satisfy `parent < idx`.
    let mut ordered_ids: Vec<i64> = Vec::with_capacity(limb_models.len());
    let mut remaining: Vec<i64> = limb_models.keys().copied().collect();
    remaining.sort_unstable();
    let mut id_to_joint: HashMap<i64, usize> = HashMap::new();
    for _ in 0..remaining.len() + 1 {
        let mut progressed = false;
        let mut next_rem = Vec::new();
        for id in remaining {
            let ready = match parent_map.get(&id) {
                None => true,
                Some(p) => id_to_joint.contains_key(p),
            };
            if ready {
                let idx = ordered_ids.len();
                ordered_ids.push(id);
                id_to_joint.insert(id, idx);
                progressed = true;
            } else {
                next_rem.push(id);
            }
        }
        remaining = next_rem;
        if remaining.is_empty() || !progressed {
            break;
        }
    }
    for id in remaining {
        let idx = ordered_ids.len();
        ordered_ids.push(id);
        id_to_joint.insert(id, idx);
    }

    let mut joints = Vec::with_capacity(ordered_ids.len());
    for id in &ordered_ids {
        if let Some((jname, tr, rot)) = limb_models.get(id) {
            let parent = parent_map.get(id).and_then(|p| id_to_joint.get(p).copied());
            joints.push(Joint3D {
                name: jname.clone(),
                parent,
                local_bind: Transform3D {
                    translation: *tr,
                    rotation_euler_deg: *rot,
                    scale: Vec3::ONE,
                },
                pose_euler_deg: Vec3::ZERO,
                bone_length: tr.length().max(0.1),
            });
        }
    }

    // Accumulate every (joint, weight) influence per raw vertex, then keep the
    // top 4 and renormalize so the rest pose stays identity even when the file
    // assigns a vertex to more bones than we can store.
    let mut influences: HashMap<usize, Vec<(u16, f32)>> = HashMap::new();
    for &(child, parent) in links {
        // Permissive binding lookup: the joint is normally the link's child and
        // the cluster its parent, but exporter order varies. A limb is never a
        // cluster, so checking both directions cannot produce false positives.
        let binding = if let (Some(j), Some(cw)) =
            (id_to_joint.get(&child).copied(), subdeformers.get(&parent))
        {
            Some((j, parent, cw))
        } else if let (Some(c), Some(jw)) =
            (id_to_joint.get(&parent).copied(), subdeformers.get(&child))
        {
            Some((c, child, jw))
        } else {
            None
        };
        let Some((joint_idx, cluster_id, (verts, ws))) = binding else {
            continue;
        };
        let base = cluster_mesh
            .get(&cluster_id)
            .and_then(|&mi| mesh_raw_offsets.get(mi).copied())
            .or((mesh_raw_offsets.len() == 1).then_some(0));
        let Some(base) = base else {
            // Unresolvable cluster in a multi-mesh file: skip it instead of
            // writing into another mesh's weight range.
            continue;
        };
        let j16 = joint_idx as u16;
        for (&vi, &w) in verts.iter().zip(ws.iter()) {
            if !w.is_finite() || w <= 0.0 {
                continue;
            }
            let Ok(local) = usize::try_from(vi) else {
                continue;
            };
            influences
                .entry(base + local)
                .or_default()
                .push((j16, w as f32));
        }
    }

    let mut skin_weights = vec![
        SkinWeight {
            joints: [0; 4],
            weights: [0.0; 4],
        };
        raw_vert_count
    ];
    for (v, mut infl) in influences {
        if v >= skin_weights.len() {
            continue;
        }
        infl.sort_by(|a, b| b.1.total_cmp(&a.1));
        infl.truncate(4);
        let sum: f32 = infl.iter().map(|&(_, w)| w).sum();
        if !sum.is_finite() || sum <= 0.0 {
            continue;
        }
        let sw = &mut skin_weights[v];
        for (k, &(j, w)) in infl.iter().enumerate() {
            sw.joints[k] = j;
            sw.weights[k] = w / sum;
        }
    }
    (Skeleton3D { joints }, skin_weights)
}

// ── ASCII FBX Parser (6.1 & 7.x) ─────────────────────────────────────────────────────────────────

fn parse_fbx_ascii(name: String, text: &str) -> Result<Mesh3D, Ruler3dError> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    // Scan each Vertices: section that has a companion PolygonVertexIndex: within the enclosing object block.
    let mut search_pos = 0usize;
    while let Some(rel) = text[search_pos..].find("Vertices:") {
        let abs = search_pos + rel;
        search_pos = abs + "Vertices:".len();

        // Find end of enclosing block for this mesh geometry section (or whole text remainder).
        let section_tail = &text[abs..];
        let v_vals = match extract_ascii_fbx_numbers(section_tail, "Vertices:") {
            Ok(v) if v.len() >= 9 => v,
            _ => continue,
        };
        let next_vert_rel = section_tail["Vertices:".len()..]
            .find("Vertices:")
            .map(|r| "Vertices:".len() + r)
            .unwrap_or(section_tail.len());
        let local_section = &section_tail[..next_vert_rel];

        let Ok(pidx) = extract_ascii_fbx_ints(local_section, "PolygonVertexIndex:") else {
            continue;
        };
        if pidx.is_empty() {
            continue;
        }

        let uv_section = find_ascii_key(local_section, "LayerElementUV:")
            .map(|i| &local_section[i..])
            .unwrap_or(local_section);
        let uv_coords = extract_ascii_fbx_numbers(uv_section, "UV:").ok();
        let uv_indices = extract_ascii_fbx_ints(uv_section, "UVIndex:").ok();
        let uv_mapping = extract_ascii_quoted_prop(uv_section, "MappingInformationType:")
            .map(|s| parse_mapping_mode(&s))
            .unwrap_or(FbxMappingMode::ByPolygonVertex);
        let uv_ref = extract_ascii_quoted_prop(uv_section, "ReferenceInformationType:")
            .map(|s| parse_ref_mode(&s))
            .unwrap_or(if uv_indices.as_ref().is_some_and(|v| !v.is_empty()) {
                FbxRefMode::IndexToDirect
            } else {
                FbxRefMode::Direct
            });

        let uv_layer = uv_coords.and_then(|coords| {
            if coords.len() < 2 {
                None
            } else {
                let indices_vec = uv_indices.unwrap_or_default();
                let final_ref = if indices_vec.is_empty() && uv_ref == FbxRefMode::IndexToDirect {
                    FbxRefMode::Direct
                } else {
                    uv_ref
                };
                Some(FbxLayerUv {
                    mapping: uv_mapping,
                    ref_mode: final_ref,
                    coords,
                    indices: indices_vec,
                })
            }
        });

        // Mirror the UV layer extraction for LayerElementNormal so ASCII
        // files with per-face (hard) normals keep them instead of collapsing
        // to smooth-shaded vertices.
        let n_section = find_ascii_key(local_section, "LayerElementNormal:")
            .map(|i| &local_section[i..])
            .unwrap_or(local_section);
        let n_coords = extract_ascii_fbx_numbers(n_section, "Normals:").ok();
        let n_indices = extract_ascii_fbx_ints(n_section, "NormalsIndex:").ok();
        let n_mapping = extract_ascii_quoted_prop(n_section, "MappingInformationType:")
            .map(|s| parse_mapping_mode(&s))
            .unwrap_or(FbxMappingMode::ByPolygonVertex);
        let n_ref = extract_ascii_quoted_prop(n_section, "ReferenceInformationType:")
            .map(|s| parse_ref_mode(&s))
            .unwrap_or(if n_indices.as_ref().is_some_and(|v| !v.is_empty()) {
                FbxRefMode::IndexToDirect
            } else {
                FbxRefMode::Direct
            });
        let normal_layer = n_coords.and_then(|vecs| {
            if vecs.len() < 3 {
                None
            } else {
                let indices_vec = n_indices.unwrap_or_default();
                let final_ref = if indices_vec.is_empty() && n_ref == FbxRefMode::IndexToDirect {
                    FbxRefMode::Direct
                } else {
                    n_ref
                };
                Some(FbxLayerNormals {
                    mapping: n_mapping,
                    ref_mode: final_ref,
                    vecs,
                    indices: indices_vec,
                })
            }
        });

        let raw_positions: Vec<[f32; 3]> = v_vals
            .as_chunks::<3>()
            .0
            .iter()
            .map(|tri| [tri[0] as f32, tri[1] as f32, tri[2] as f32])
            .collect();
        let raw = FbxRawMesh {
            geom_id: 0,
            part_name: String::new(),
            positions: raw_positions,
            poly_indices: pidx,
            uv_layer,
            normal_layer,
        };
        build_fbx_submesh(
            &raw,
            Mat4::IDENTITY,
            &mut positions,
            &mut normals,
            &mut uvs,
            &mut indices,
            None,
        )?;
    }

    if positions.is_empty() || indices.is_empty() {
        return Err(Ruler3dError::MalformedFbx(
            "ASCII FBX contains no triangles".to_string(),
        ));
    }
    // Keep authored per-face normals when the file provided any; only fall
    // back to smooth recomputation when none exist (mirrors the binary parser).
    if normals
        .iter()
        .all(|n| Vec3::from_array(*n).length_squared() < 1e-6)
    {
        normals = vec![[0.0, 1.0, 0.0]; positions.len()];
        recompute_smooth_normals(&positions, &indices, &mut normals);
    }
    let idx_len = indices.len() as u32;

    Ok(Mesh3D {
        name: name.clone(),
        bind_positions: positions,
        bind_normals: normals,
        uvs,
        indices,
        skin_weights: Vec::new(),
        material_color: [0.80, 0.80, 0.82, 1.0],
        skeleton: Skeleton3D::default(),
        parts: vec![MeshPart3D {
            name,
            first_index: 0,
            index_count: idx_len,
            visible: true,
        }],
        blendshapes: Vec::new(),
        vertex_ao: Vec::new(),
    })
}

fn find_ascii_key(text: &str, marker: &str) -> Option<usize> {
    let mut off = 0usize;
    while let Some(rel) = text[off..].find(marker) {
        let abs = off + rel;
        let prev_ok = abs == 0
            || text[..abs]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        if prev_ok {
            return Some(abs);
        }
        off = abs + 1;
    }
    None
}

fn extract_ascii_quoted_prop(text: &str, marker: &str) -> Option<String> {
    let start = find_ascii_key(text, marker)?;
    let line_rest = text[start + marker.len()..].lines().next()?;
    let q1 = line_rest.find('"')?;
    let tail = &line_rest[q1 + 1..];
    let q2 = tail.find('"')?;
    Some(tail[..q2].to_string())
}

fn extract_ascii_fbx_block<'a>(text: &'a str, marker: &str) -> Result<&'a str, Ruler3dError> {
    let start = find_ascii_key(text, marker)
        .ok_or_else(|| Ruler3dError::MalformedFbx(format!("missing ASCII FBX {marker}")))?;
    let rest = &text[start + marker.len()..];
    let trimmed = rest.trim_start();
    // FBX 7.x uses `*count { a: v0,v1,... }`; FBX 6.1 places numbers directly after `Marker:`.
    if let Some(after_star) = trimmed.strip_prefix('*') {
        let after_brace = after_star
            .find('{')
            .map(|i| &after_star[i + 1..])
            .unwrap_or(after_star);
        let body = if let Some(a_idx) = after_brace.find("a:") {
            &after_brace[a_idx + 2..]
        } else {
            after_brace
        };
        let close = body
            .find('}')
            .ok_or_else(|| Ruler3dError::MalformedFbx(format!("unclosed block for {marker}")))?;
        Ok(&body[..close])
    } else if let Some(a_idx) = rest.find("a:") {
        let brace_pos = rest.find('}');
        let newline_pos = rest.find('\n');
        let within_block =
            brace_pos.is_some_and(|b| a_idx < b) || newline_pos.is_none_or(|n| a_idx < n + 40);
        if within_block {
            let body = &rest[a_idx + 2..];
            let close = body.find('}').ok_or_else(|| {
                Ruler3dError::MalformedFbx(format!("unclosed block for {marker}"))
            })?;
            Ok(&body[..close])
        } else {
            extract_bare_ascii_number_span(trimmed)
        }
    } else {
        extract_bare_ascii_number_span(trimmed)
    }
}

fn extract_bare_ascii_number_span(trimmed: &str) -> Result<&str, Ruler3dError> {
    // Scan forward until a line or token containing a property key (`:`) or block delimiter (`}`/`{`).
    let mut end = trimmed.len();
    for (idx, ch) in trimmed.char_indices() {
        if matches!(ch, '{' | '}' | ':' | '"') {
            // Cut back before any identifier preceding ':' if present.
            end = trimmed[..idx]
                .rfind(|c: char| c == ',' || c.is_whitespace())
                .unwrap_or(idx);
            break;
        }
    }
    Ok(&trimmed[..end])
}

fn extract_ascii_fbx_numbers(text: &str, marker: &str) -> Result<Vec<f64>, Ruler3dError> {
    let block = extract_ascii_fbx_block(text, marker)?;
    Ok(block
        .split([',', '\n', '\r', ' ', '\t'])
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f64>().ok())
        .collect())
}

fn extract_ascii_fbx_ints(text: &str, marker: &str) -> Result<Vec<i64>, Ruler3dError> {
    let block = extract_ascii_fbx_block(text, marker)?;
    Ok(block
        .split([',', '\n', '\r', ' ', '\t'])
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<i64>().ok())
        .collect())
}

// ── Shared Parsing / Normal Helpers ──────────────────────────────────────────────────────────────

impl FbxProp {
    fn as_f64(&self) -> Option<f64> {
        match *self {
            FbxProp::Float(v) => Some(v),
            FbxProp::Int(v) => Some(v as f64),
            _ => None,
        }
    }
}

fn as_i64(p: &FbxProp) -> Option<i64> {
    match *p {
        FbxProp::Int(v) => Some(v),
        _ => None,
    }
}

fn as_str(p: &FbxProp) -> Option<&str> {
    match p {
        FbxProp::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn read_u8_at(bytes: &[u8], pos: &mut usize) -> Result<u8, Ruler3dError> {
    let b = *bytes
        .get(*pos)
        .ok_or_else(|| Ruler3dError::MalformedFbx("unexpected EOF".to_string()))?;
    *pos += 1;
    Ok(b)
}

fn read_arr<const N: usize>(bytes: &[u8], pos: &mut usize) -> Result<[u8; N], Ruler3dError> {
    let end = pos
        .checked_add(N)
        .ok_or_else(|| Ruler3dError::MalformedFbx("offset overflow".to_string()))?;
    let slice = bytes
        .get(*pos..end)
        .ok_or_else(|| Ruler3dError::MalformedFbx("unexpected EOF".to_string()))?;
    *pos = end;
    let mut arr = [0u8; N];
    arr.copy_from_slice(slice);
    Ok(arr)
}

fn read_u32_le(bytes: &[u8], pos: &mut usize) -> Result<u32, Ruler3dError> {
    Ok(u32::from_le_bytes(read_arr::<4>(bytes, pos)?))
}

fn read_u64_le(bytes: &[u8], pos: &mut usize) -> Result<u64, Ruler3dError> {
    Ok(u64::from_le_bytes(read_arr::<8>(bytes, pos)?))
}

fn parse_f32_next<'a>(
    parts: &mut impl Iterator<Item = &'a str>,
    field: &str,
) -> Result<f32, Ruler3dError> {
    parts
        .next()
        .ok_or_else(|| Ruler3dError::MalformedObj(format!("missing {field}")))?
        .parse::<f32>()
        .map_err(|e| Ruler3dError::MalformedObj(format!("invalid {field}: {e}")))
}

fn parse_obj_index(tok: &str, count: usize) -> Result<usize, Ruler3dError> {
    let v = tok
        .parse::<isize>()
        .map_err(|_| Ruler3dError::MalformedObj(format!("invalid OBJ index {tok}")))?;
    let resolved = if v < 0 { (count as isize) + 1 + v } else { v };
    if resolved <= 0 || (resolved as usize) > count {
        return Err(Ruler3dError::MalformedObj(format!(
            "OBJ index {v} out of range (1..={count})"
        )));
    }
    Ok(resolved as usize)
}

fn parse_obj_triplet(
    tok: &str,
    pos_len: usize,
    uv_len: usize,
    norm_len: usize,
) -> Result<(usize, usize, usize), Ruler3dError> {
    let mut split = tok.split('/');
    let p_str = split
        .next()
        .ok_or_else(|| Ruler3dError::MalformedObj("empty face token".to_string()))?;
    let p = parse_obj_index(p_str, pos_len)?;
    let t = match split.next() {
        Some(s) if !s.is_empty() && uv_len > 0 => parse_obj_index(s, uv_len)?,
        _ => 0,
    };
    let n = match split.next() {
        Some(s) if !s.is_empty() && norm_len > 0 => parse_obj_index(s, norm_len)?,
        _ => 0,
    };
    Ok((p, t, n))
}

fn recompute_smooth_normals(positions: &[[f32; 3]], indices: &[u32], normals: &mut [[f32; 3]]) {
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
            (FbxRotationOrder::Xyz, rz * ry * rx),
            (FbxRotationOrder::Xzy, ry * rz * rx),
            (FbxRotationOrder::Yzx, rx * rz * ry),
            (FbxRotationOrder::Yxz, rz * rx * ry),
            (FbxRotationOrder::Zxy, ry * rx * rz),
            (FbxRotationOrder::Zyx, rx * ry * rz),
        ];
        for (order, expected) in cases {
            let got = fbx_euler_matrix(order, deg);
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
            fbx_euler_matrix(FbxRotationOrder::Spherical, deg),
            fbx_euler_matrix(FbxRotationOrder::Xyz, deg)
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
}
