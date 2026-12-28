//! Binary Autodesk `.fbx` parser producing an [`FbxDocument`].

use std::io::Read;

use flate2::read::{DeflateDecoder, ZlibDecoder};
use glam::Vec3;

use crate::Ruler3dError;
use crate::skeleton::RotationOrder;

use super::fbx_assemble::{collect_fbx_subdeformers, normalize_fbx_layer};
use super::{
    FbxDocument, FbxLayerData, FbxMappingMode, FbxModelTransform, FbxNode, FbxProp, FbxRawMesh,
    FbxRawShape, FbxRefMode, MAX_FBX_NODE_DEPTH,
};

pub(super) fn parse_fbx_binary_document(bytes: &[u8]) -> Result<FbxDocument, Ruler3dError> {
    let version = u32::from_le_bytes([bytes[23], bytes[24], bytes[25], bytes[26]]);
    let is_64 = version >= 7500;
    let mut pos = 27usize;
    let mut top_nodes = Vec::new();
    while pos < bytes.len() {
        let Some(node) = read_fbx_node(bytes, &mut pos, is_64, 0)? else {
            break;
        };
        top_nodes.push(node);
    }

    let mut doc = FbxDocument {
        up_axis: 1,
        ..FbxDocument::default()
    };

    for top in &top_nodes {
        match top.name.as_str() {
            "GlobalSettings" => {
                doc.up_axis = extract_fbx_up_axis(top);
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
                                    doc.raw_shapes.push(sh);
                                }
                                continue;
                            }
                            if let Some(m) = extract_fbx_raw_mesh(obj, id, clean_name)? {
                                doc.raw_meshes.push(m);
                            }
                        }
                        "Model" => {
                            let id = obj.props.first().and_then(as_i64).unwrap_or(0);
                            let mname = obj.props.get(1).and_then(as_str).unwrap_or("Bone");
                            let clean = clean_fbx_object_name(mname, "Bone");
                            let mtype = obj.props.get(2).and_then(as_str).unwrap_or("");
                            let trs = extract_fbx_model_transform(obj);
                            doc.model_names.insert(id, clean.clone());
                            doc.model_transforms.insert(id, trs);
                            if mtype == "LimbNode" {
                                doc.limb_models.insert(id, (clean.clone(), trs));
                            }
                            // FBX 6.x binary stores Vertices/PolygonVertexIndex directly on Model nodes.
                            if let Some(m) = extract_fbx_raw_mesh(obj, id, clean)? {
                                doc.raw_meshes.push(m);
                            }
                        }
                        "Material" => {
                            let mid = obj.props.first().and_then(as_i64).unwrap_or(0);
                            doc.material_nodes
                                .push((mid, extract_fbx_material_diffuse(obj)));
                        }
                        "Deformer" => {
                            // Clusters may be nested (e.g. under a `Skin` deformer
                            // node in FBX 7.x files), so scan the whole subtree.
                            collect_fbx_subdeformers(obj, &mut doc.subdeformers, 0);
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
                        doc.oo_links.push((child, parent));
                    }
                }
            }
            _ => {}
        }
    }

    if doc.raw_meshes.is_empty() {
        return Err(Ruler3dError::MalformedFbx(
            "FBX binary contains no Geometry mesh triangles".to_string(),
        ));
    }
    Ok(doc)
}

fn read_fbx_node(
    bytes: &[u8],
    pos: &mut usize,
    is_64: bool,
    depth: usize,
) -> Result<Option<FbxNode>, Ruler3dError> {
    if depth > MAX_FBX_NODE_DEPTH {
        return Err(Ruler3dError::MalformedFbx(
            "FBX node nesting exceeds maximum depth".to_string(),
        ));
    }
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
        let Some(child) = read_fbx_node(bytes, pos, is_64, depth + 1)? else {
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

pub(super) fn clean_fbx_object_name(raw: &str, fallback: &str) -> String {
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
    let mut uv_layer: Option<FbxLayerData> = None;
    let mut normal_layer: Option<FbxLayerData> = None;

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
                uv_layer = extract_fbx_layer_data(child, "UV", "UVIndex", 2);
            }
            "LayerElementNormal" if normal_layer.is_none() => {
                normal_layer = extract_fbx_layer_data(child, "Normals", "NormalsIndex", 3);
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

pub(super) fn parse_mapping_mode(s: &str) -> FbxMappingMode {
    match s {
        "ByVertice" | "ByVertex" => FbxMappingMode::ByVertex,
        "ByPolygon" => FbxMappingMode::ByPolygon,
        "AllSame" => FbxMappingMode::AllSame,
        _ => FbxMappingMode::ByPolygonVertex,
    }
}

pub(super) fn parse_ref_mode(s: &str) -> FbxRefMode {
    match s {
        "Direct" => FbxRefMode::Direct,
        _ => FbxRefMode::IndexToDirect,
    }
}

fn extract_fbx_layer_data(
    node: &FbxNode,
    data_key: &str,
    index_key: &str,
    min_len: usize,
) -> Option<FbxLayerData> {
    let mut mapping = FbxMappingMode::ByPolygonVertex;
    let mut ref_mode = FbxRefMode::Direct;
    let mut values: Option<Vec<f64>> = None;
    let mut indices: Vec<i64> = Vec::new();
    for c in &node.children {
        if c.name == "MappingInformationType" {
            if let Some(s) = c.props.first().and_then(as_str) {
                mapping = parse_mapping_mode(s);
            }
        } else if c.name == "ReferenceInformationType" {
            if let Some(s) = c.props.first().and_then(as_str) {
                ref_mode = parse_ref_mode(s);
            }
        } else if c.name == data_key {
            if let Some(FbxProp::FloatArray(arr)) = c.props.first() {
                values = Some(arr.clone());
            }
        } else if c.name == index_key
            && let Some(FbxProp::IntArray(arr)) = c.props.first()
        {
            indices = arr.clone();
        }
    }
    normalize_fbx_layer(mapping, ref_mode, values?, indices, min_len)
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
                        tr.rotation_order = RotationOrder::from_fbx_code(v as i64);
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

impl FbxProp {
    fn as_f64(&self) -> Option<f64> {
        match *self {
            FbxProp::Float(v) => Some(v),
            FbxProp::Int(v) => Some(v as f64),
            _ => None,
        }
    }
}

pub(super) fn as_i64(p: &FbxProp) -> Option<i64> {
    match *p {
        FbxProp::Int(v) => Some(v),
        _ => None,
    }
}

pub(super) fn as_str(p: &FbxProp) -> Option<&str> {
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
