//! Assembles parsed [`FbxDocument`] data into a [`Mesh3D`] with skinning, blendshapes, and rig.

use std::collections::{HashMap, HashSet};

use glam::{Mat4, Vec3};

use crate::Ruler3dError;
use crate::skeleton::{
    BlendShape3D, DEFAULT_MATERIAL_COLOR, DEFAULT_NORMAL, Joint3D, Mesh3D, MeshPart3D, Skeleton3D,
    SkinWeight,
};

use super::fbx_binary::{as_i64, as_str};
use super::{
    FbxDocument, FbxLayerData, FbxMappingMode, FbxModelTransform, FbxNode, FbxProp, FbxRawMesh,
    FbxRawShape, FbxRefMode, MAX_CLUSTER_ANCESTOR_HOPS, MAX_MATERIAL_ANCESTOR_HOPS,
    MAX_MODEL_WORLD_DEPTH, MAX_SHAPE_ANCESTOR_HOPS, recompute_smooth_normals,
};

fn resolve_first_mesh_material_color(
    doc: &FbxDocument,
    parent_of: &HashMap<i64, i64>,
) -> Option<[f32; 4]> {
    if doc.material_nodes.is_empty() {
        return None;
    }
    let mut candidates: Vec<i64> = Vec::new();
    if let Some(first_geom) = doc.raw_meshes.first().map(|m| m.geom_id) {
        candidates.push(first_geom);
        let mut cur = first_geom;
        for _ in 0..MAX_MATERIAL_ANCESTOR_HOPS {
            match parent_of.get(&cur) {
                Some(&p) if p != 0 && !candidates.contains(&p) => {
                    candidates.push(p);
                    cur = p;
                }
                _ => break,
            }
        }
    }
    let is_material = |id: i64| doc.material_nodes.iter().any(|&(mid, _)| mid == id);
    for &(child, parent) in &doc.oo_links {
        let mat_id = if candidates.contains(&child) && is_material(parent) {
            Some(parent)
        } else if candidates.contains(&parent) && is_material(child) {
            Some(child)
        } else {
            None
        };
        if let Some((_, Some(c))) =
            mat_id.and_then(|mid| doc.material_nodes.iter().find(|&&(id, _)| id == mid))
        {
            return Some(*c);
        }
    }
    doc.material_nodes.iter().find_map(|&(_, c)| c)
}

pub(super) fn assemble_fbx_document(
    name: String,
    doc: FbxDocument,
) -> Result<Mesh3D, Ruler3dError> {
    let z_up_to_y_up = if doc.up_axis == 2 {
        Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2)
    } else {
        Mat4::IDENTITY
    };

    let parent_of = build_parent_map(&doc.oo_links);
    let material_color = resolve_first_mesh_material_color(&doc, &parent_of);

    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut parts: Vec<MeshPart3D> = Vec::new();
    let mut per_mesh_links: Vec<Vec<(usize, usize)>> = Vec::with_capacity(doc.raw_meshes.len());
    let mut per_mesh_xform: Vec<Mat4> = Vec::with_capacity(doc.raw_meshes.len());
    let mut geom_to_mesh_idx: HashMap<i64, usize> = HashMap::new();

    let total_raw_verts: usize = doc.raw_meshes.iter().map(|m| m.positions.len()).sum();
    let mesh_raw_offsets: Vec<usize> = doc
        .raw_meshes
        .iter()
        .scan(0, |acc, m| {
            let off = *acc;
            *acc += m.positions.len();
            Some(off)
        })
        .collect();

    for (mesh_idx, raw_mesh) in doc.raw_meshes.iter().enumerate() {
        geom_to_mesh_idx.insert(raw_mesh.geom_id, mesh_idx);
        let mut model_xform =
            compute_fbx_world_matrix(raw_mesh.geom_id, &parent_of, &doc.model_transforms);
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
                .and_then(|pid| doc.model_names.get(pid))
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
            "FBX contains no renderable triangles".to_string(),
        ));
    }
    if normals.len() != positions.len()
        || normals
            .iter()
            .all(|n| Vec3::from_array(*n).length_squared() < 1e-6)
    {
        normals = vec![DEFAULT_NORMAL; positions.len()];
        recompute_smooth_normals(&positions, &indices, &mut normals);
    }

    let children_of = build_children_map(&doc.oo_links);
    let cluster_mesh: HashMap<i64, usize> = doc
        .subdeformers
        .keys()
        .filter_map(|&cid| {
            resolve_cluster_mesh(cid, &parent_of, &children_of, &geom_to_mesh_idx)
                .map(|mi| (cid, mi))
        })
        .collect();

    let (skeleton, raw_weights) = assemble_fbx_rig(
        &doc.limb_models,
        &doc.subdeformers,
        &doc.oo_links,
        &cluster_mesh,
        &mesh_raw_offsets,
        total_raw_verts,
    );
    let skin_weights = remap_skin_weights(
        positions.len(),
        &raw_weights,
        &per_mesh_links,
        &mesh_raw_offsets,
    );
    let blendshapes = resolve_fbx_blendshapes(
        doc.raw_shapes,
        &parent_of,
        &geom_to_mesh_idx,
        &per_mesh_links,
        &per_mesh_xform,
    );

    Ok(Mesh3D {
        name,
        bind_positions: positions,
        bind_normals: normals,
        uvs,
        indices,
        skin_weights,
        material_color: material_color.unwrap_or(DEFAULT_MATERIAL_COLOR),
        skeleton,
        parts,
        blendshapes,
        vertex_ao: Vec::new(),
    })
}

fn remap_skin_weights(
    vert_count: usize,
    raw_weights: &[SkinWeight],
    per_mesh_links: &[Vec<(usize, usize)>],
    mesh_raw_offsets: &[usize],
) -> Vec<SkinWeight> {
    if raw_weights.is_empty() {
        return Vec::new();
    }
    let mut skin_weights = vec![
        SkinWeight {
            joints: [0; 4],
            weights: [0.0; 4],
        };
        vert_count
    ];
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
    skin_weights
}

fn resolve_fbx_blendshapes(
    raw_shapes: Vec<FbxRawShape>,
    parent_of: &HashMap<i64, i64>,
    geom_to_mesh_idx: &HashMap<i64, usize>,
    per_mesh_links: &[Vec<(usize, usize)>],
    per_mesh_xform: &[Mat4],
) -> Vec<BlendShape3D> {
    let mut blendshapes = Vec::new();
    for sh in raw_shapes {
        let mut target_mesh_idx = 0usize;
        let mut cur = sh.shape_id;
        for _ in 0..MAX_SHAPE_ANCESTOR_HOPS {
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
    blendshapes
}

pub(super) fn normalize_fbx_layer(
    mapping: FbxMappingMode,
    mut ref_mode: FbxRefMode,
    values: Vec<f64>,
    indices: Vec<i64>,
    min_len: usize,
) -> Option<FbxLayerData> {
    if values.len() < min_len {
        return None;
    }
    if indices.is_empty() && ref_mode == FbxRefMode::IndexToDirect {
        ref_mode = FbxRefMode::Direct;
    }
    Some(FbxLayerData {
        mapping,
        ref_mode,
        values,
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
    for _ in 0..MAX_CLUSTER_ANCESTOR_HOPS {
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
pub(super) fn collect_fbx_subdeformers(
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
    for _ in 0..MAX_MODEL_WORLD_DEPTH {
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

fn sample_fbx_layer<const N: usize>(
    layer: Option<&FbxLayerData>,
    vert_idx: usize,
    poly_vert_idx: usize,
    poly_idx: usize,
) -> [f32; N] {
    let Some(l) = layer else {
        return [0.0; N];
    };
    let elem = match l.mapping {
        FbxMappingMode::ByPolygonVertex => poly_vert_idx,
        FbxMappingMode::ByVertex => vert_idx,
        FbxMappingMode::ByPolygon => poly_idx,
        FbxMappingMode::AllSame => 0,
    };
    let idx = match l.ref_mode {
        FbxRefMode::Direct => elem,
        FbxRefMode::IndexToDirect => l
            .indices
            .get(elem)
            .and_then(|&v| usize::try_from(v).ok())
            .unwrap_or(0),
    };
    let base = idx * N;
    if base + N <= l.values.len() {
        let mut out = [0.0; N];
        for (dst, src) in out.iter_mut().zip(&l.values[base..base + N]) {
            *dst = *src as f32;
        }
        out
    } else {
        [0.0; N]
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

        let uv = sample_fbx_layer::<2>(raw.uv_layer.as_ref(), v_idx, pv_idx, poly_idx);
        let raw_n = sample_fbx_layer::<3>(raw.normal_layer.as_ref(), v_idx, pv_idx, poly_idx);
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
    limb_models: &HashMap<i64, (String, FbxModelTransform)>,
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
        if let Some((jname, trs)) = limb_models.get(id) {
            let parent = parent_map.get(id).and_then(|p| id_to_joint.get(p).copied());
            joints.push(Joint3D {
                name: jname.clone(),
                parent,
                local_bind: trs.to_joint_transform(),
                pose_euler_deg: Vec3::ZERO,
                bone_length: trs.lcl_translation.length().max(0.1),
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
