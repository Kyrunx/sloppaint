//! Pure-Rust `.obj`/`.mtl` text parser and `.fbx` (binary v7100–v7700 + ASCII)
//! mesh, material, skin-weight, and `LimbNode` skeleton importer.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use flate2::read::ZlibDecoder;
use glam::Vec3;

use crate::Ruler3dError;
use crate::skeleton::{Joint3D, Mesh3D, Skeleton3D, SkinWeight, Transform3D};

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
    let mut dedup: HashMap<(usize, usize, usize), u32> = HashMap::new();
    let mut had_normals = false;

    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        match parts.next() {
            Some("v") => {
                let x = parse_f32_next(&mut parts, "vertex x")?;
                let y = parse_f32_next(&mut parts, "vertex y")?;
                let z = parse_f32_next(&mut parts, "vertex z")?;
                raw_pos.push([x, y, z]);
            }
            Some("vt") => {
                let u = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                let v = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                raw_uv.push([u, v]);
            }
            Some("vn") => {
                let x = parse_f32_next(&mut parts, "normal x")?;
                let y = parse_f32_next(&mut parts, "normal y")?;
                let z = parse_f32_next(&mut parts, "normal z")?;
                raw_norm.push(Vec3::new(x, y, z).normalize_or_zero().to_array());
            }
            Some("f") => {
                let face_tokens: Vec<&str> = parts.collect();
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

    Ok(Mesh3D {
        name: name.into(),
        bind_positions: positions,
        bind_normals: normals,
        uvs,
        indices,
        skin_weights: Vec::new(),
        material_color: [0.80, 0.80, 0.82, 1.0],
        skeleton: Skeleton3D::default(),
    })
}

/// Parses binary (v7100–v7700) or ASCII `.fbx` bytes into a [`Mesh3D`] with optional skeleton.
pub fn parse_fbx_bytes(name: impl Into<String>, bytes: &[u8]) -> Result<Mesh3D, Ruler3dError> {
    if bytes.len() >= 27 && &bytes[..21] == FBX_BINARY_MAGIC {
        parse_fbx_binary(name.into(), bytes)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        if text.contains("Vertices:") {
            parse_fbx_ascii(name.into(), text)
        } else {
            Err(Ruler3dError::MalformedFbx(
                "unrecognized FBX header or missing geometry".to_string(),
            ))
        }
    } else {
        Err(Ruler3dError::MalformedFbx("invalid FBX binary header".to_string()))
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

    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut limb_models: HashMap<i64, (String, Vec3, Vec3)> = HashMap::new();
    let mut subdeformers: HashMap<i64, (Vec<i64>, Vec<f64>)> = HashMap::new();
    let mut bone_links: Vec<(i64, i64)> = Vec::new();

    for top in &top_nodes {
        if top.name == "Objects" {
            for obj in &top.children {
                match obj.name.as_str() {
                    "Geometry" if positions.is_empty() => {
                        extract_fbx_geometry(obj, &mut positions, &mut indices, &mut normals)?;
                    }
                    "Model" => {
                        let id = obj.props.first().and_then(as_i64).unwrap_or(0);
                        let mname = obj.props.get(1).and_then(as_str).unwrap_or("Bone");
                        let mtype = obj.props.get(2).and_then(as_str).unwrap_or("");
                        if mtype == "LimbNode" {
                            let (t, r) = extract_fbx_trs(obj);
                            let clean = mname.split('\x00').next().unwrap_or(mname).to_string();
                            limb_models.insert(id, (clean, t, r));
                        }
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
        } else if top.name == "Connections" {
            for conn in &top.children {
                if conn.name == "C"
                    && let (Some(FbxProp::Str(kind)), Some(child), Some(parent)) = (
                        conn.props.first(),
                        conn.props.get(1).and_then(as_i64),
                        conn.props.get(2).and_then(as_i64),
                    )
                    && kind == "OO"
                {
                    bone_links.push((child, parent));
                }
            }
        }
    }

    if positions.is_empty() || indices.is_empty() {
        return Err(Ruler3dError::MalformedFbx(
            "FBX binary contains no Geometry mesh triangles".to_string(),
        ));
    }
    if normals.len() != positions.len() {
        normals = vec![[0.0, 1.0, 0.0]; positions.len()];
        recompute_smooth_normals(&positions, &indices, &mut normals);
    }

    let (skeleton, skin_weights) =
        assemble_fbx_rig(&limb_models, &subdeformers, &bone_links, positions.len());
    let uvs = vec![[0.0, 0.0]; positions.len()];

    Ok(Mesh3D {
        name,
        bind_positions: positions,
        bind_normals: normals,
        uvs,
        indices,
        skin_weights,
        material_color: [0.80, 0.80, 0.82, 1.0],
        skeleton,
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
    let _prop_list_len = if is_64 {
        read_u64_le(bytes, pos)?
    } else {
        u64::from(read_u32_le(bytes, pos)?)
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

    let mut props = Vec::with_capacity(num_props.min(1024));
    for _ in 0..num_props {
        props.push(read_fbx_prop(bytes, pos)?);
    }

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
                let mut dec = ZlibDecoder::new(payload).take(64 * 1024 * 1024 + 1);
                let mut buf = Vec::new();
                dec.read_to_end(&mut buf)
                    .map_err(|e| Ruler3dError::MalformedFbx(format!("zlib decode: {e}")))?;
                if buf.len() > 64 * 1024 * 1024 {
                    return Err(Ruler3dError::MalformedFbx(
                        "FBX decompressed array exceeds 64 MiB limit".to_string(),
                    ));
                }
                buf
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

fn extract_fbx_geometry(
    geom: &FbxNode,
    positions: &mut Vec<[f32; 3]>,
    indices: &mut Vec<u32>,
    _normals: &mut Vec<[f32; 3]>,
) -> Result<(), Ruler3dError> {
    let mut raw_verts: Option<&[f64]> = None;
    let mut poly_idx: Option<&[i64]> = None;
    for child in &geom.children {
        if child.name == "Vertices"
            && let Some(FbxProp::FloatArray(arr)) = child.props.first()
        {
            raw_verts = Some(arr);
        } else if child.name == "PolygonVertexIndex"
            && let Some(FbxProp::IntArray(arr)) = child.props.first()
        {
            poly_idx = Some(arr);
        }
    }
    let Some(verts) = raw_verts else {
        return Ok(());
    };
    let Some(pidx) = poly_idx else {
        return Ok(());
    };
    for tri in verts.as_chunks::<3>().0 {
        positions.push([tri[0] as f32, tri[1] as f32, tri[2] as f32]);
    }
    triangulate_fbx_polygons(pidx, positions.len(), indices)
}

fn extract_fbx_trs(model: &FbxNode) -> (Vec3, Vec3) {
    let mut t = Vec3::ZERO;
    let mut r = Vec3::ZERO;
    for c in &model.children {
        if c.name == "Properties70" {
            for p in &c.children {
                let pname = p.props.first().and_then(as_str).unwrap_or("");
                if pname == "Lcl Translation" && p.props.len() >= 7 {
                    t = Vec3::new(
                        p.props[4..7][0].as_f64().unwrap_or(0.0) as f32,
                        p.props[4..7][1].as_f64().unwrap_or(0.0) as f32,
                        p.props[4..7][2].as_f64().unwrap_or(0.0) as f32,
                    );
                } else if pname == "Lcl Rotation" && p.props.len() >= 7 {
                    r = Vec3::new(
                        p.props[4..7][0].as_f64().unwrap_or(0.0) as f32,
                        p.props[4..7][1].as_f64().unwrap_or(0.0) as f32,
                        p.props[4..7][2].as_f64().unwrap_or(0.0) as f32,
                    );
                }
            }
        }
    }
    (t, r)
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

// ── Minimal ASCII FBX Parser ─────────────────────────────────────────────────────────────────────

fn parse_fbx_ascii(name: String, text: &str) -> Result<Mesh3D, Ruler3dError> {
    let v_vals = extract_ascii_fbx_numbers(text, "Vertices:")?;
    let i_vals = extract_ascii_fbx_ints(text, "PolygonVertexIndex:")?;
    let mut positions = Vec::with_capacity(v_vals.len() / 3);
    for tri in v_vals.as_chunks::<3>().0 {
        positions.push([tri[0] as f32, tri[1] as f32, tri[2] as f32]);
    }
    let mut indices = Vec::new();
    triangulate_fbx_polygons(&i_vals, positions.len(), &mut indices)?;
    if positions.is_empty() || indices.is_empty() {
        return Err(Ruler3dError::MalformedFbx(
            "ASCII FBX contains no triangles".to_string(),
        ));
    }
    let mut normals = vec![[0.0, 1.0, 0.0]; positions.len()];
    recompute_smooth_normals(&positions, &indices, &mut normals);
    let uvs = vec![[0.0, 0.0]; positions.len()];
    Ok(Mesh3D {
        name,
        bind_positions: positions,
        bind_normals: normals,
        uvs,
        indices,
        skin_weights: Vec::new(),
        material_color: [0.80, 0.80, 0.82, 1.0],
        skeleton: Skeleton3D::default(),
    })
}

fn extract_ascii_fbx_block<'a>(text: &'a str, marker: &str) -> Result<&'a str, Ruler3dError> {
    let start = text
        .find(marker)
        .ok_or_else(|| Ruler3dError::MalformedFbx(format!("missing ASCII FBX {marker}")))?;
    let rest = &text[start..];
    let open = rest
        .find("a:")
        .ok_or_else(|| Ruler3dError::MalformedFbx(format!("missing array body for {marker}")))?;
    let body = &rest[open + 2..];
    let close = body
        .find('}')
        .ok_or_else(|| Ruler3dError::MalformedFbx(format!("unclosed block for {marker}")))?;
    Ok(&body[..close])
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

fn triangulate_fbx_polygons(
    poly_idx: &[i64],
    vert_count: usize,
    out: &mut Vec<u32>,
) -> Result<(), Ruler3dError> {
    let mut face: Vec<u32> = Vec::new();
    for &raw in poly_idx {
        let end_of_face = raw < 0;
        let actual = if end_of_face { !raw } else { raw };
        let idx = usize::try_from(actual)
            .map_err(|_| Ruler3dError::MalformedFbx("negative FBX vertex index".to_string()))?;
        if idx >= vert_count {
            return Err(Ruler3dError::MalformedFbx(
                "FBX polygon index out of bounds".to_string(),
            ));
        }
        face.push(idx as u32);
        if end_of_face {
            if face.len() >= 3 {
                for i in 1..(face.len() - 1) {
                    out.push(face[0]);
                    out.push(face[i]);
                    out.push(face[i + 1]);
                }
            }
            face.clear();
        }
    }
    Ok(())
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
    fn parses_ascii_and_binary_fbx_safely() {
        let ascii = "\
; FBX 7.4.0 project file
Objects:  {
    Geometry: 1, \"Geometry::\", \"Mesh\" {
        Vertices: *9 { a: 0,0,0, 1,0,0, 0,1,0 }
        PolygonVertexIndex: *3 { a: 0,1,-3 }
    }
}
";
        let m = parse_fbx_bytes("Tri", ascii.as_bytes()).unwrap();
        assert_eq!(m.bind_positions.len(), 3);
        assert_eq!(m.indices, vec![0, 1, 2]);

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
