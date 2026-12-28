//! Wavefront `.obj` and `.mtl` mesh parsers.

use std::collections::HashMap;

use glam::Vec3;

use crate::Ruler3dError;
use crate::skeleton::{DEFAULT_NORMAL, Mesh3D, MeshPart3D};

use super::recompute_smooth_normals;

pub(super) fn first_usemtl_name(obj_src: &str) -> Option<String> {
    obj_src.lines().find_map(|line| {
        let t = line.trim();
        t.strip_prefix("usemtl ")
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
    })
}

/// Name after the first `newmtl` statement in an MTL document, if any.
pub(super) fn first_newmtl_name(mtl_src: &str) -> Option<String> {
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
                            DEFAULT_NORMAL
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

    Ok(Mesh3D::unskinned(
        name, positions, normals, uvs, indices, parts,
    ))
}

/// Parses binary (v6100–v7700+) or ASCII (6.x / 7.x) `.fbx` bytes into a [`Mesh3D`] with optional skeleton.
///
/// Binary `.fbx` preserves `UpAxis`, node hierarchy transforms, rotation order + `Pre`/`PostRotation`,
/// skin weights, blendshapes, and linked materials. ASCII `.fbx` parses multi-mesh vertices, polygons,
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
