//! ASCII Autodesk `.fbx` parser producing an [`FbxDocument`].

use crate::Ruler3dError;

use super::fbx_assemble::normalize_fbx_layer;
use super::fbx_binary::{parse_mapping_mode, parse_ref_mode};
use super::{FbxDocument, FbxLayerData, FbxMappingMode, FbxRawMesh, FbxRefMode};

fn extract_ascii_layer_data(
    local_section: &str,
    section_key: &str,
    data_key: &str,
    index_key: &str,
    min_len: usize,
) -> Option<FbxLayerData> {
    let section = find_ascii_key(local_section, section_key)
        .map(|i| &local_section[i..])
        .unwrap_or(local_section);
    let values = extract_ascii_fbx_numbers(section, data_key).ok()?;
    let indices = extract_ascii_fbx_ints(section, index_key)
        .ok()
        .unwrap_or_default();
    let mapping = extract_ascii_quoted_prop(section, "MappingInformationType:")
        .map(|s| parse_mapping_mode(&s))
        .unwrap_or(FbxMappingMode::ByPolygonVertex);
    let ref_mode = extract_ascii_quoted_prop(section, "ReferenceInformationType:")
        .map(|s| parse_ref_mode(&s))
        .unwrap_or(if indices.is_empty() {
            FbxRefMode::Direct
        } else {
            FbxRefMode::IndexToDirect
        });
    normalize_fbx_layer(mapping, ref_mode, values, indices, min_len)
}

pub(super) fn parse_fbx_ascii_document(text: &str) -> Result<FbxDocument, Ruler3dError> {
    let mut doc = FbxDocument {
        up_axis: 1,
        ..FbxDocument::default()
    };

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

        let pidx = match extract_ascii_fbx_ints(local_section, "PolygonVertexIndex:") {
            Ok(p) if !p.is_empty() => p,
            Err(err) => {
                // Propagate explicit syntax errors (e.g. unclosed block) while allowing
                // isolated non-mesh Vertices arrays to skip cleanly.
                if matches!(err, Ruler3dError::MalformedFbx(ref msg) if msg.starts_with("unclosed block"))
                {
                    return Err(err);
                }
                continue;
            }
            _ => continue,
        };

        let uv_layer =
            extract_ascii_layer_data(local_section, "LayerElementUV:", "UV:", "UVIndex:", 2);
        let normal_layer = extract_ascii_layer_data(
            local_section,
            "LayerElementNormal:",
            "Normals:",
            "NormalsIndex:",
            3,
        );

        let raw_positions: Vec<[f32; 3]> = v_vals
            .as_chunks::<3>()
            .0
            .iter()
            .map(|tri| [tri[0] as f32, tri[1] as f32, tri[2] as f32])
            .collect();
        let mesh_id = doc.raw_meshes.len() as i64 + 1;
        doc.raw_meshes.push(FbxRawMesh {
            geom_id: mesh_id,
            part_name: format!("Part {mesh_id}"),
            positions: raw_positions,
            poly_indices: pidx,
            uv_layer,
            normal_layer,
        });
    }

    if doc.raw_meshes.is_empty() {
        return Err(Ruler3dError::MalformedFbx(
            "ASCII FBX contains no triangles".to_string(),
        ));
    }
    Ok(doc)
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
