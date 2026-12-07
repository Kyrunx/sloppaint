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
            let text = String::from_utf8(bytes)
                .map_err(|_| Ruler3dError::MalformedObj("OBJ file is not valid UTF-8".to_string()))?;
            let mut mtl_color = None;
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(mtl_rel) = trimmed.strip_prefix("mtllib ") {
                    if let Some(parent) = path.parent() {
                        let mtl_path = parent.join(mtl_rel.trim());
                        if let Ok(mtl_str) = std::fs::read_to_string(mtl_path)
                            && let Some(c) = parse_mtl_str(&mtl_str).values().next()
                        {
                            mtl_color = Some(*c);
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
                    let r = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.8);
                    let g = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.8);
                    let b = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.8);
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
                let u = p_split.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                let v = p_split.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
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
                    let v_idx = parse_obj_triplet(tok, raw_pos.len(), raw_uv.len(), raw_norm.len())?;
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
            geom_translation: Vec3::ZERO,
            geom_rotation_deg: Vec3::ZERO,
            geom_scaling: Vec3::ONE,
        }
    }
}

impl FbxModelTransform {
    fn node_matrix(self) -> Mat4 {
        let r_pre = fbx_euler_xyz_matrix(self.pre_rotation_deg);
        let r_lcl = fbx_euler_xyz_matrix(self.lcl_rotation_deg);
        let t = Mat4::from_translation(self.lcl_translation);
        let s = Mat4::from_scale(safe_non_zero_scale(self.lcl_scaling));
        t * r_pre * r_lcl * s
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
                                limb_models.insert(id, (clean.clone(), trs.lcl_translation, trs.lcl_rotation_deg));
                            }
                            // FBX 6.x binary stores Vertices/PolygonVertexIndex directly on Model nodes.
                            if let Some(m) = extract_fbx_raw_mesh(obj, id, clean)? {
                                raw_meshes.push(m);
                            }
                        }
                        "Material" if material_color.is_none() => {
                            material_color = extract_fbx_material_diffuse(obj);
                        }
                        "Deformer" => {
                            let id = obj.props.first().and_then(as_i64).unwrap_or(0);
                            let dtype = obj.props.get(2).and_then(as_str).unwrap_or("");
                            if dtype == "Cluster" {
                                let mut v_idx = Vec::new();
                                let mut weights = Vec::new();
                                for c in &obj.children {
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
                                    subdeformers.insert(id, (v_idx, weights));
                                }
                            }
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
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut parts: Vec<MeshPart3D> = Vec::new();
    let mut per_mesh_links: Vec<Vec<(usize, usize)>> = Vec::with_capacity(raw_meshes.len());
    let mut per_mesh_xform: Vec<Mat4> = Vec::with_capacity(raw_meshes.len());
    let mut geom_to_mesh_idx: HashMap<i64, usize> = HashMap::new();

    let apply_node_xform = limb_models.is_empty() || raw_meshes.len() > 1;
    let total_raw_verts: usize = raw_meshes.iter().map(|m| m.positions.len()).sum();

    for (mesh_idx, raw_mesh) in raw_meshes.iter().enumerate() {
        geom_to_mesh_idx.insert(raw_mesh.geom_id, mesh_idx);
        let model_xform = if apply_node_xform {
            let mut world = compute_fbx_world_matrix(
                raw_mesh.geom_id,
                &parent_of,
                &model_transforms,
            );
            world = z_up_to_y_up * world;
            world
        } else {
            z_up_to_y_up
        };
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
    if normals.len() != positions.len() || normals.iter().all(|n| Vec3::from_array(*n).length_squared() < 1e-6) {
        normals = vec![[0.0, 1.0, 0.0]; positions.len()];
        recompute_smooth_normals(&positions, &indices, &mut normals);
    }

    let (skeleton, raw_weights) =
        assemble_fbx_rig(&limb_models, &subdeformers, &oo_links, total_raw_verts);
    let mut skin_weights = Vec::new();
    if !raw_weights.is_empty() && !per_mesh_links.is_empty() && !per_mesh_links[0].is_empty() {
        skin_weights = vec![
            SkinWeight {
                joints: [0; 4],
                weights: [0.0; 4],
            };
            positions.len()
        ];
        for &(dst_v, src_v) in &per_mesh_links[0] {
            if let Some(&w) = raw_weights.get(src_v)
                && dst_v < skin_weights.len()
            {
                skin_weights[dst_v] = w;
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
        b'Y' => Ok(FbxProp::Int(i64::from(i16::from_le_bytes(
            read_arr::<2>(bytes, pos)?,
        )))),
        b'C' => Ok(FbxProp::Int(i64::from(read_u8_at(bytes, pos)?))),
        b'I' => Ok(FbxProp::Int(i64::from(i32::from_le_bytes(
            read_arr::<4>(bytes, pos)?,
        )))),
        b'L' => Ok(FbxProp::Int(i64::from_le_bytes(read_arr::<8>(bytes, pos)?))),
        b'F' => Ok(FbxProp::Float(f64::from(f32::from_le_bytes(
            read_arr::<4>(bytes, pos)?,
        )))),
        b'D' => Ok(FbxProp::Float(f64::from_le_bytes(
            read_arr::<8>(bytes, pos)?,
        ))),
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
                        return Some([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), 1.0]);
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
                let off = if p.props.len() >= 7 { 4 } else if p.props.len() >= 6 { 3 } else { continue };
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

    let mut dedup: HashMap<(usize, u32, u32), u32> = HashMap::new();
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
        let key = (v_idx, uv[0].to_bits(), uv[1].to_bits());
        let dst_idx = if let Some(&existing) = dedup.get(&key) {
            existing
        } else {
            let p = world
                .transform_point3(Vec3::from_array(raw.positions[v_idx]))
                .to_array();
            let raw_n = sample_layer_normal(raw.normal_layer.as_ref(), v_idx, pv_idx, poly_idx);
            let n = if Vec3::from_array(raw_n).length_squared() > 1e-6 {
                normal_mat
                    .transform_vector3(Vec3::from_array(raw_n))
                    .normalize_or_zero()
                    .to_array()
            } else {
                [0.0, 0.0, 0.0]
            };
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
    vert_count: usize,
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

    let mut skin_weights = vec![
        SkinWeight {
            joints: [0; 4],
            weights: [0.0; 4],
        };
        vert_count
    ];
    for &(child, parent) in links {
        if let (Some(joint_idx), Some((verts, ws))) =
            (id_to_joint.get(&child).copied(), subdeformers.get(&parent))
        {
            let j16 = joint_idx as u16;
            for (&vi, &w) in verts.iter().zip(ws.iter()) {
                let Ok(v_idx) = usize::try_from(vi) else {
                    continue;
                };
                if v_idx < skin_weights.len() && w > 0.0 {
                    add_skin_weight(&mut skin_weights[v_idx], j16, w as f32);
                }
            }
        }
    }
    (Skeleton3D { joints }, skin_weights)
}

fn add_skin_weight(sw: &mut SkinWeight, joint: u16, weight: f32) {
    for k in 0..4 {
        if sw.weights[k] <= 0.0 {
            sw.joints[k] = joint;
            sw.weights[k] = weight;
            return;
        }
    }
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
            normal_layer: None,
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
    normals = vec![[0.0, 1.0, 0.0]; positions.len()];
    recompute_smooth_normals(&positions, &indices, &mut normals);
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
        let after_brace = after_star.find('{').map(|i| &after_star[i + 1..]).unwrap_or(after_star);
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
        let within_block = brace_pos.is_some_and(|b| a_idx < b) || newline_pos.is_none_or(|n| a_idx < n + 40);
        if within_block {
            let body = &rest[a_idx + 2..];
            let close = body
                .find('}')
                .ok_or_else(|| Ruler3dError::MalformedFbx(format!("unclosed block for {marker}")))?;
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
    let resolved = if v < 0 {
        (count as isize) + 1 + v
    } else {
        v
    };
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

fn recompute_smooth_normals(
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
        fn finish_node(start_off: usize, name: &str, props: &[u8], num_props: u32, build_children: impl FnOnce(usize) -> Vec<u8>) -> Vec<u8> {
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
                    let r = finish_node(uc, "ReferenceInformationType", &uv_ref_p, 1, |_| Vec::new());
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
        std::fs::write(&obj_path, "mtllib nonexistent.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n")
            .unwrap();
        let obj_mesh = load_mesh_file(&obj_path).unwrap();
        assert_eq!(obj_mesh.indices, vec![0, 1, 2]);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
