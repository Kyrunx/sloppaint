//! Clip Studio Paint `.sut` brush preset parser using a pure-Rust SQLite 3 reader.
//!
//! `.sut` archives are standard SQLite 3 databases containing `Node`, `Variant`, and
//! `MaterialFile` tables. Implementing B-tree table traversal directly in pure Rust avoids
//! native C `libsqlite3` cross-compilation dependencies on Android, iOS, and Windows.

use std::collections::HashMap;

use paint_core::wet_paint::BrushPresetParams;

use crate::preset::{
    BrushDynamics, BrushIoError, BrushPack, BrushSourceFormat, ImportedBrush, TipBitmap,
};

use crate::SQLITE_MAGIC;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Parses a Clip Studio Paint `.sut` SQLite 3 archive from raw bytes.
pub fn import_sut_bytes(
    pack_name: impl Into<String>,
    bytes: &[u8],
) -> Result<BrushPack, BrushIoError> {
    let pack_name = pack_name.into();
    let db = SqliteDb::parse(bytes)?;

    let nodes = db.read_table("Node").unwrap_or_default();
    let variants = db.read_table("Variant").unwrap_or_default();
    let materials = db.read_table("MaterialFile").unwrap_or_default();

    // Decode embedded PNGs inside `MaterialFile` rows keyed by Material ID / row index / UUID,
    // skipping small TAR `thumbnail.png` previews when real high-res material PNGs exist.
    let mut material_entries: Vec<MaterialEntry> = Vec::new();
    for (row_idx, row) in materials.iter().enumerate() {
        let mat_id = row
            .get_int("MaterialID")
            .or_else(|| row.get_int("MaterialId"))
            .or_else(|| row.get_int("_PW_ID"))
            .or(row.rowid)
            .unwrap_or((row_idx + 1) as i64);
        let mat_uuid = row
            .get_text("MaterialUuid")
            .or_else(|| row.get_text("CatalogPath"));

        let data_blob = row
            .get_blob("FileData")
            .or_else(|| row.values.iter().find_map(SqliteValue::as_blob));
        if let Some(blob) = data_blob
            && let Some((tip, texture)) = extract_best_material_bitmaps(blob)?
        {
            material_entries.push(MaterialEntry {
                id: mat_id,
                uuid: mat_uuid,
                tip,
                texture,
            });
        }
    }

    let tip_by_id: HashMap<i64, TipBitmap> = material_entries
        .iter()
        .map(|m| (m.id, m.tip.clone()))
        .collect();
    let tex_by_id: HashMap<i64, TipBitmap> = material_entries
        .iter()
        .map(|m| (m.id, m.texture.clone()))
        .collect();
    let mut brushes = Vec::new();

    if variants.is_empty() && nodes.is_empty() && material_entries.is_empty() {
        return Err(BrushIoError::MalformedSut(
            "database contains no Node, Variant, or MaterialFile entries".to_string(),
        ));
    }

    if variants.is_empty() {
        let name = nodes
            .first()
            .and_then(|n| n.get_text("NodeName"))
            .unwrap_or_else(|| pack_name.clone());
        let tip = material_entries.first().map(|m| m.tip.clone());
        let texture = material_entries.get(1).map(|m| m.texture.clone());
        let mut params = BrushPresetParams::default();
        if let Some(ref bmp) = tip {
            params.radius_px = ((bmp.width.max(bmp.height) as f32) * 0.5).clamp(0.5, 500.0);
        }
        let mut dynamics = BrushDynamics::for_format(BrushSourceFormat::Sut);
        if texture.is_some() {
            dynamics.grain_depth = 0.5;
        }
        brushes.push(ImportedBrush {
            name,
            uuid: None,
            params,
            dynamics,
            tip,
            texture,
        });
    } else {
        let init_variant_ids: Vec<i64> = nodes
            .iter()
            .filter_map(|n| n.get_int("NodeInitVariantID"))
            .collect();
        for (idx, var) in variants.iter().enumerate() {
            let var_id = var
                .get_int("VariantID")
                .or_else(|| var.get_int("VariantId"))
                .or(var.rowid);
            let matching_node = nodes.iter().find(|n| {
                var_id.is_some()
                    && (n.get_int("NodeVariantID") == var_id || n.get_int("VariantID") == var_id)
            });
            // Skip duplicate backup reset Variant rows (`NodeInitVariantID`) when active `Node` exists.
            if matching_node.is_none()
                && !nodes.is_empty()
                && let Some(vid) = var_id
                && init_variant_ids.contains(&vid)
            {
                continue;
            }

            let name = matching_node
                .and_then(|n| n.get_text("NodeName"))
                .or_else(|| nodes.get(idx).and_then(|n| n.get_text("NodeName")))
                .unwrap_or_else(|| {
                    if idx == 0 {
                        pack_name.clone()
                    } else {
                        format!("{pack_name} Variant {}", idx + 1)
                    }
                });

            let mut params = BrushPresetParams::default();
            if let Some(size) = var.get_float("BrushSize").filter(|&s| s > 0.5) {
                params.radius_px = (size * 0.5).clamp(1.0, 500.0);
            }
            if let Some(opacity) = var.get_float("BrushOpacity").filter(|&o| o > 1.0) {
                params.opacity = (opacity / 100.0).clamp(0.05, 1.0);
            }
            if let Some(density) = var
                .get_float("BrushDensity")
                .or_else(|| var.get_float("BrushFlow"))
                .filter(|&d| d > 1.0)
            {
                params.flow = (density / 100.0).clamp(0.05, 1.0);
            }
            if let Some(hardness) = var.get_float("BrushHardness") {
                params.hardness = (hardness / 100.0).clamp(0.0, 1.0);
            }
            if let Some(interval) = var.get_float("BrushInterval") {
                params.spacing_ratio = (interval / 100.0).clamp(0.02, 4.0);
            }
            if let Some(mix) = var
                .get_float("ColorMixing")
                .or_else(|| var.get_float("InkMix"))
            {
                params.wetness = (mix / 100.0).clamp(0.0, 1.0);
                params.pickup_rate = (mix / 100.0).clamp(0.0, 1.0);
            }

            let mut dynamics = BrushDynamics::for_format(BrushSourceFormat::Sut);
            if let Some(angle) = var.get_float("BrushRotationAngle") {
                dynamics.angle_deg = angle;
            }
            if let Some(rot_type) = var.get_int("BrushRotationType")
                && rot_type == 1
            {
                dynamics.follow_direction = true;
            }
            if let Some(thickness) = var.get_float("BrushThickness") {
                dynamics.roundness = (thickness / 100.0).clamp(0.02, 1.0);
            }
            if let Some(scatter) = var.get_float("BrushScatterSize") {
                dynamics.scatter = (scatter / 100.0).clamp(0.0, 2.0);
            }
            if let Some(cnt) = var.get_int("BrushScatterCount") {
                dynamics.count = (cnt.clamp(1, 8)) as u32;
            }
            if let Some(stab) = var.get_float("BrushStabilization") {
                dynamics.stabilization = (stab / 20.0).clamp(0.0, 1.0);
            }
            if let Some(tex_den) = var
                .get_float("BrushTextureDensity")
                .or_else(|| var.get_float("TextureDensity"))
            {
                dynamics.grain_depth = (tex_den / 100.0).clamp(0.0, 1.0);
            }
            if let Some(tex_scale) = var
                .get_float("BrushTextureScale")
                .or_else(|| var.get_float("TextureScale"))
            {
                dynamics.grain_scale = (tex_scale / 100.0).clamp(0.2, 4.0);
            }
            if let Some(inv) = var
                .get_int("BrushTextureInvert")
                .or_else(|| var.get_int("TextureInvert"))
            {
                dynamics.grain_invert = inv != 0;
            }
            if let Some(method) = var
                .get_int("BrushTextureMethod")
                .or_else(|| var.get_int("BrushTextureMode"))
                && method == 1
            {
                dynamics.grain_moving = true;
            }

            let explicit_tex_id = var
                .get_int("PaperTextureMaterialID")
                .or_else(|| var.get_int("TextureMaterialID"))
                .or_else(|| var.get_int("BrushTextureMaterialID"))
                .or_else(|| var.get_int("TextureMatID"));
            let use_texture = var
                .get_int("BrushUseTexture")
                .or_else(|| var.get_int("UseTexture"))
                .map(|v| v != 0);

            let mut explicit_tip_id = var
                .get_int("MaterialID")
                .or_else(|| var.get_int("BrushTipMaterialID"));
            if explicit_tip_id.is_none()
                && let Some(arr) = var.get_blob("BrushPatternImageArray")
            {
                explicit_tip_id = material_entries.iter().find_map(|m| {
                    let u = m.uuid.as_deref()?;
                    if !u.is_empty() && bytes_contain_ascii_or_utf16le(arr, u) {
                        Some(m.id)
                    } else {
                        None
                    }
                });
            }

            let tip = explicit_tip_id
                .and_then(|id| tip_by_id.get(&id).cloned())
                .or_else(|| {
                    material_entries
                        .iter()
                        .find(|m| Some(m.id) != explicit_tex_id)
                        .map(|m| m.tip.clone())
                });

            let wants_texture = use_texture
                .unwrap_or_else(|| explicit_tex_id.is_some() || dynamics.grain_depth > 0.0);
            let texture = if wants_texture {
                explicit_tex_id
                    .and_then(|id| tex_by_id.get(&id).cloned())
                    .or_else(|| material_entries.get(1).map(|m| m.texture.clone()))
                    .or_else(|| material_entries.first().map(|m| m.texture.clone()))
            } else {
                None
            };
            if wants_texture && texture.is_some() && dynamics.grain_depth <= 0.0 {
                dynamics.grain_depth = 0.5;
            } else if !wants_texture {
                dynamics.grain_depth = 0.0;
            }

            brushes.push(ImportedBrush {
                name,
                uuid: matching_node.and_then(|n| n.get_text("NodeUuid")),
                params,
                dynamics,
                tip,
                texture,
            });
        }
    }

    Ok(BrushPack {
        name: pack_name,
        format: BrushSourceFormat::Sut,
        format_version: 3,
        brushes,
    })
}

struct MaterialEntry {
    id: i64,
    uuid: Option<String>,
    tip: TipBitmap,
    texture: TipBitmap,
}

fn bytes_contain_ascii_or_utf16le(haystack: &[u8], needle: &str) -> bool {
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return false;
    }
    if haystack.windows(nb.len()).any(|w| w == nb) {
        return true;
    }
    let utf16_bytes: Vec<u8> = needle
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    !utf16_bytes.is_empty()
        && haystack
            .windows(utf16_bytes.len())
            .any(|w| w == utf16_bytes.as_slice())
}

fn header_looks_like_thumbnail(preceding: &[u8]) -> bool {
    let window = &preceding[preceding.len().saturating_sub(512)..];
    let text = String::from_utf8_lossy(window).to_ascii_lowercase();
    text.contains("thumbnail")
}

fn extract_best_material_bitmaps(
    blob: &[u8],
) -> Result<Option<(TipBitmap, TipBitmap)>, BrushIoError> {
    let mut best_full: Option<(usize, usize, TipBitmap, TipBitmap)> = None;
    let mut best_thumb: Option<(usize, TipBitmap, TipBitmap)> = None;

    let mut search_from = 0usize;
    while let Some(rel) = blob[search_from..]
        .windows(PNG_MAGIC.len())
        .position(|w| w == PNG_MAGIC)
    {
        let pos = search_from + rel;
        search_from = pos + PNG_MAGIC.len();
        let is_thumb = header_looks_like_thumbnail(&blob[..pos]);
        let Ok(raw_tex) = TipBitmap::decode_png(&blob[pos..]) else {
            continue;
        };
        let Ok(tip) = TipBitmap::decode_tip_png(&blob[pos..]) else {
            continue;
        };
        let area = (raw_tex.width as usize).saturating_mul(raw_tex.height as usize);
        if is_thumb {
            if best_thumb.as_ref().is_none_or(|(a, _, _)| area > *a) {
                best_thumb = Some((area, tip, raw_tex));
            }
        } else if best_full.as_ref().is_none_or(|(_, a, _, _)| area > *a) {
            best_full = Some((pos, area, tip, raw_tex));
        }
    }

    if let Some((_pos, _area, tip, tex)) = best_full {
        return Ok(Some((tip, tex)));
    }
    if let Some((_area, tip, tex)) = best_thumb {
        return Ok(Some((tip, tex)));
    }
    Ok(None)
}

/// Minimal read-only pure-Rust SQLite 3 database reader (table B-trees + overflow pages).
struct SqliteDb<'a> {
    bytes: &'a [u8],
    page_size: usize,
    tables: HashMap<String, SqliteTableMeta>,
}

#[derive(Debug, Clone)]
struct SqliteTableMeta {
    root_page: u32,
    columns: Vec<String>,
}

#[derive(Debug, Clone)]
enum SqliteValue {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqliteValue {
    fn as_blob(&self) -> Option<&[u8]> {
        match self {
            Self::Blob(b) => Some(b),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct SqliteRow {
    rowid: Option<i64>,
    columns: HashMap<String, usize>,
    values: Vec<SqliteValue>,
}

impl SqliteRow {
    fn get_int(&self, col: &str) -> Option<i64> {
        let idx = *self.columns.get(col)?;
        match self.values.get(idx)? {
            SqliteValue::Int(i) => Some(*i),
            SqliteValue::Float(f) => Some(*f as i64),
            _ => None,
        }
    }

    fn get_float(&self, col: &str) -> Option<f32> {
        let idx = *self.columns.get(col)?;
        match self.values.get(idx)? {
            SqliteValue::Float(f) => Some(*f as f32),
            SqliteValue::Int(i) => Some(*i as f32),
            _ => None,
        }
    }

    fn get_text(&self, col: &str) -> Option<String> {
        let idx = *self.columns.get(col)?;
        match self.values.get(idx)? {
            SqliteValue::Text(s) => Some(s.clone()),
            _ => None,
        }
    }

    fn get_blob(&self, col: &str) -> Option<&[u8]> {
        let idx = *self.columns.get(col)?;
        self.values.get(idx)?.as_blob()
    }
}

impl<'a> SqliteDb<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self, BrushIoError> {
        if bytes.len() < 100 || &bytes[..16] != SQLITE_MAGIC {
            return Err(BrushIoError::InvalidSqlite(
                "missing SQLite format 3 header".to_string(),
            ));
        }

        let raw_ps = u16::from_be_bytes([bytes[16], bytes[17]]);
        let page_size = if raw_ps == 1 {
            65536
        } else {
            usize::from(raw_ps)
        };
        if page_size < 512 || !page_size.is_power_of_two() || bytes.len() < page_size {
            return Err(BrushIoError::InvalidSqlite(format!(
                "invalid SQLite page size {page_size}"
            )));
        }

        let mut db = Self {
            bytes,
            page_size,
            tables: HashMap::new(),
        };

        // `sqlite_schema` always resides on page 1 (after the 100-byte DB header).
        let schema_rows = db.collect_btree_rows(1)?;
        for (_rowid, values) in schema_rows {
            if values.len() < 5 {
                continue;
            }
            let obj_type = match &values[0] {
                SqliteValue::Text(s) => s.as_str(),
                _ => continue,
            };
            if obj_type != "table" {
                continue;
            }
            let name = match &values[1] {
                SqliteValue::Text(s) => s.clone(),
                _ => continue,
            };
            let root_page = match &values[3] {
                SqliteValue::Int(p) if *p >= 1 => *p as u32,
                _ => continue,
            };
            let sql = match &values[4] {
                SqliteValue::Text(s) => s.as_str(),
                _ => "",
            };
            let columns = parse_create_table_columns(sql);
            db.tables
                .insert(name, SqliteTableMeta { root_page, columns });
        }

        Ok(db)
    }

    fn read_table(&self, name: &str) -> Result<Vec<SqliteRow>, BrushIoError> {
        let Some(meta) = self.tables.get(name) else {
            return Ok(Vec::new());
        };
        let mut col_map = HashMap::with_capacity(meta.columns.len());
        for (i, c) in meta.columns.iter().enumerate() {
            col_map.insert(c.clone(), i);
        }

        let raw_rows = self.collect_btree_rows(meta.root_page)?;
        Ok(raw_rows
            .into_iter()
            .map(|(rowid, values)| SqliteRow {
                rowid: Some(rowid),
                columns: col_map.clone(),
                values,
            })
            .collect())
    }

    fn page_slice(&self, page_num: u32) -> Result<&'a [u8], BrushIoError> {
        if page_num == 0 {
            return Err(BrushIoError::InvalidSqlite(
                "page number 0 is invalid".to_string(),
            ));
        }
        let start = ((page_num as usize) - 1)
            .checked_mul(self.page_size)
            .ok_or(BrushIoError::Overflow("SQLite page offset"))?;
        let end = start
            .checked_add(self.page_size)
            .ok_or(BrushIoError::Overflow("SQLite page end"))?;
        self.bytes.get(start..end).ok_or_else(|| {
            BrushIoError::InvalidSqlite(format!("SQLite page {page_num} out of bounds"))
        })
    }

    fn collect_btree_rows(
        &self,
        page_num: u32,
    ) -> Result<Vec<(i64, Vec<SqliteValue>)>, BrushIoError> {
        let mut rows = Vec::new();
        self.visit_btree_page(page_num, &mut rows, 0)?;
        Ok(rows)
    }

    fn visit_btree_page(
        &self,
        page_num: u32,
        out: &mut Vec<(i64, Vec<SqliteValue>)>,
        depth: usize,
    ) -> Result<(), BrushIoError> {
        if depth > 32 {
            return Err(BrushIoError::InvalidSqlite(
                "SQLite B-tree recursion limit exceeded".to_string(),
            ));
        }

        let page = self.page_slice(page_num)?;
        let header_off = if page_num == 1 { 100 } else { 0 };
        let page_type = page[header_off];
        let cell_count = usize::from(u16::from_be_bytes([
            page[header_off + 3],
            page[header_off + 4],
        ]));

        match page_type {
            // Interior table B-tree page.
            0x05 => {
                let ptr_start = header_off + 12;
                let rightmost = u32::from_be_bytes([
                    page[header_off + 8],
                    page[header_off + 9],
                    page[header_off + 10],
                    page[header_off + 11],
                ]);
                for i in 0..cell_count {
                    let ptr_off = ptr_start + i * 2;
                    let cell_off =
                        usize::from(u16::from_be_bytes([page[ptr_off], page[ptr_off + 1]]));
                    if cell_off + 4 > self.page_size {
                        return Err(BrushIoError::InvalidSqlite(
                            "interior B-tree cell pointer out of bounds".to_string(),
                        ));
                    }
                    let child = u32::from_be_bytes([
                        page[cell_off],
                        page[cell_off + 1],
                        page[cell_off + 2],
                        page[cell_off + 3],
                    ]);
                    self.visit_btree_page(child, out, depth + 1)?;
                }
                self.visit_btree_page(rightmost, out, depth + 1)?;
            }
            // Leaf table B-tree page.
            0x0D => {
                let ptr_start = header_off + 8;
                let max_local = self.page_size - 35;
                let min_local = ((self.page_size - 12) * 32 / 255).saturating_sub(23);
                for i in 0..cell_count {
                    let ptr_off = ptr_start + i * 2;
                    if ptr_off + 2 > self.page_size {
                        return Err(BrushIoError::InvalidSqlite(
                            "cell pointer array out of bounds".to_string(),
                        ));
                    }
                    let cell_off =
                        usize::from(u16::from_be_bytes([page[ptr_off], page[ptr_off + 1]]));
                    let mut p = cell_off;
                    let (payload_len, p_len_sz) = read_varint(page, p)?;
                    p += p_len_sz;
                    let (rowid, r_len_sz) = read_varint(page, p)?;
                    p += r_len_sz;

                    let payload_size = usize::try_from(payload_len)
                        .map_err(|_| BrushIoError::Overflow("SQLite payload length"))?;
                    if payload_size > self.bytes.len().saturating_mul(2).min(64 * 1024 * 1024) {
                        return Err(BrushIoError::Overflow(
                            "SQLite cell payload exceeds database size",
                        ));
                    }
                    let payload = if payload_size <= max_local {
                        page.get(p..p + payload_size)
                            .ok_or_else(|| {
                                BrushIoError::InvalidSqlite(
                                    "inline cell payload out of bounds".to_string(),
                                )
                            })?
                            .to_vec()
                    } else {
                        let k = min_local + ((payload_size - min_local) % (self.page_size - 4));
                        let inline_len = if k <= max_local { k } else { min_local };
                        if p + inline_len + 4 > self.page_size {
                            return Err(BrushIoError::InvalidSqlite(
                                "overflow cell pointer out of bounds".to_string(),
                            ));
                        }
                        let mut buf = Vec::with_capacity(payload_size);
                        buf.extend_from_slice(&page[p..p + inline_len]);
                        let mut next_pg = u32::from_be_bytes([
                            page[p + inline_len],
                            page[p + inline_len + 1],
                            page[p + inline_len + 2],
                            page[p + inline_len + 3],
                        ]);
                        let mut hops = 0usize;
                        while buf.len() < payload_size && next_pg != 0 {
                            hops += 1;
                            if hops > 4096 {
                                return Err(BrushIoError::InvalidSqlite(
                                    "overflow page cycle".to_string(),
                                ));
                            }
                            let ov = self.page_slice(next_pg)?;
                            next_pg = u32::from_be_bytes([ov[0], ov[1], ov[2], ov[3]]);
                            let take = (payload_size - buf.len()).min(self.page_size - 4);
                            buf.extend_from_slice(&ov[4..4 + take]);
                        }
                        buf
                    };

                    let values = decode_record(&payload)?;
                    out.push((rowid, values));
                }
            }
            other => {
                return Err(BrushIoError::InvalidSqlite(format!(
                    "unexpected B-tree page flag 0x{other:02X}"
                )));
            }
        }
        Ok(())
    }
}

fn read_varint(buf: &[u8], start: usize) -> Result<(i64, usize), BrushIoError> {
    let mut val: u64 = 0;
    for i in 0..9 {
        let b = *buf.get(start + i).ok_or_else(|| {
            BrushIoError::InvalidSqlite("unexpected EOF reading SQLite varint".to_string())
        })?;
        if i == 8 {
            val = (val << 8) | u64::from(b);
            return Ok((val as i64, 9));
        }
        val = (val << 7) | u64::from(b & 0x7F);
        if b & 0x80 == 0 {
            return Ok((val as i64, i + 1));
        }
    }
    Err(BrushIoError::InvalidSqlite(
        "SQLite varint exceeded 9-byte limit".to_string(),
    ))
}

fn decode_record(payload: &[u8]) -> Result<Vec<SqliteValue>, BrushIoError> {
    let (hdr_len_i64, hdr_var_sz) = read_varint(payload, 0)?;
    let hdr_len = usize::try_from(hdr_len_i64)
        .map_err(|_| BrushIoError::InvalidSqlite("negative record header size".to_string()))?;
    if hdr_len > payload.len() {
        return Err(BrushIoError::InvalidSqlite(
            "SQLite record header exceeds payload".to_string(),
        ));
    }

    let mut serial_types = Vec::new();
    let mut hp = hdr_var_sz;
    while hp < hdr_len {
        let (st, sz) = read_varint(payload, hp)?;
        hp += sz;
        serial_types.push(st);
    }

    let mut bp = hdr_len;
    let mut values = Vec::with_capacity(serial_types.len());
    for st in serial_types {
        match st {
            0 => values.push(SqliteValue::Null),
            1 => {
                let b = *payload.get(bp).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated i8 column".to_string())
                })?;
                bp += 1;
                values.push(SqliteValue::Int(i64::from(b as i8)));
            }
            2 => {
                let sl = payload.get(bp..bp + 2).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated i16 column".to_string())
                })?;
                bp += 2;
                values.push(SqliteValue::Int(i64::from(i16::from_be_bytes([
                    sl[0], sl[1],
                ]))));
            }
            3 => {
                let sl = payload.get(bp..bp + 3).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated i24 column".to_string())
                })?;
                bp += 3;
                let sign = if sl[0] & 0x80 != 0 { 0xFF } else { 0x00 };
                values.push(SqliteValue::Int(i64::from(i32::from_be_bytes([
                    sign, sl[0], sl[1], sl[2],
                ]))));
            }
            4 => {
                let sl = payload.get(bp..bp + 4).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated i32 column".to_string())
                })?;
                bp += 4;
                values.push(SqliteValue::Int(i64::from(i32::from_be_bytes([
                    sl[0], sl[1], sl[2], sl[3],
                ]))));
            }
            5 => {
                let sl = payload.get(bp..bp + 6).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated i48 column".to_string())
                })?;
                bp += 6;
                let sign = if sl[0] & 0x80 != 0 { 0xFF } else { 0x00 };
                values.push(SqliteValue::Int(i64::from_be_bytes([
                    sign, sign, sl[0], sl[1], sl[2], sl[3], sl[4], sl[5],
                ])));
            }
            6 => {
                let sl = payload.get(bp..bp + 8).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated i64 column".to_string())
                })?;
                bp += 8;
                values.push(SqliteValue::Int(i64::from_be_bytes([
                    sl[0], sl[1], sl[2], sl[3], sl[4], sl[5], sl[6], sl[7],
                ])));
            }
            7 => {
                let sl = payload.get(bp..bp + 8).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated f64 column".to_string())
                })?;
                bp += 8;
                values.push(SqliteValue::Float(f64::from_be_bytes([
                    sl[0], sl[1], sl[2], sl[3], sl[4], sl[5], sl[6], sl[7],
                ])));
            }
            8 => values.push(SqliteValue::Int(0)),
            9 => values.push(SqliteValue::Int(1)),
            n if n >= 12 && n % 2 == 0 => {
                let len = ((n - 12) / 2) as usize;
                let sl = payload.get(bp..bp + len).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated blob column".to_string())
                })?;
                bp += len;
                values.push(SqliteValue::Blob(sl.to_vec()));
            }
            n if n >= 13 && n % 2 == 1 => {
                let len = ((n - 13) / 2) as usize;
                let sl = payload.get(bp..bp + len).ok_or_else(|| {
                    BrushIoError::InvalidSqlite("truncated text column".to_string())
                })?;
                bp += len;
                values.push(SqliteValue::Text(String::from_utf8_lossy(sl).into_owned()));
            }
            other => {
                return Err(BrushIoError::InvalidSqlite(format!(
                    "unsupported record serial type {other}"
                )));
            }
        }
    }

    Ok(values)
}

fn parse_create_table_columns(sql: &str) -> Vec<String> {
    let Some(open) = sql.find('(') else {
        return Vec::new();
    };
    let Some(close) = sql.rfind(')') else {
        return Vec::new();
    };
    if close <= open {
        return Vec::new();
    }

    let inner = &sql[open + 1..close];
    let mut cols = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                push_col_name(&inner[start..i], &mut cols);
                start = i + 1;
            }
            _ => {}
        }
    }
    push_col_name(&inner[start..], &mut cols);
    cols
}

fn push_col_name(clause: &str, out: &mut Vec<String>) {
    let trimmed = clause.trim();
    if trimmed.is_empty() {
        return;
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper.starts_with("PRIMARY KEY")
        || upper.starts_with("FOREIGN KEY")
        || upper.starts_with("UNIQUE")
        || upper.starts_with("CHECK")
        || upper.starts_with("CONSTRAINT")
    {
        return;
    }
    if let Some(first_tok) = trimmed.split_whitespace().next() {
        let clean = first_tok.trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'));
        if !clean.is_empty() {
            out.push(clean.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        if v == 0 {
            out.push(0);
            return;
        }
        let mut parts = Vec::new();
        while v > 0 {
            parts.push((v & 0x7F) as u8);
            v >>= 7;
        }
        parts.reverse();
        for i in 0..parts.len() {
            let b = if i + 1 < parts.len() {
                parts[i] | 0x80
            } else {
                parts[i]
            };
            out.push(b);
        }
    }

    fn encode_record(vals: &[SqliteValue]) -> Vec<u8> {
        let mut hdr = Vec::new();
        let mut body = Vec::new();
        for v in vals {
            match v {
                SqliteValue::Null => encode_varint(0, &mut hdr),
                SqliteValue::Int(i) => {
                    if *i == 0 {
                        encode_varint(8, &mut hdr);
                    } else if *i == 1 {
                        encode_varint(9, &mut hdr);
                    } else if let Ok(v8) = i8::try_from(*i) {
                        encode_varint(1, &mut hdr);
                        body.push(v8 as u8);
                    } else {
                        encode_varint(6, &mut hdr);
                        body.extend_from_slice(&i.to_be_bytes());
                    }
                }
                SqliteValue::Float(f) => {
                    encode_varint(7, &mut hdr);
                    body.extend_from_slice(&f.to_be_bytes());
                }
                SqliteValue::Text(s) => {
                    let b = s.as_bytes();
                    encode_varint((b.len() * 2 + 13) as u64, &mut hdr);
                    body.extend_from_slice(b);
                }
                SqliteValue::Blob(b) => {
                    encode_varint((b.len() * 2 + 12) as u64, &mut hdr);
                    body.extend_from_slice(b);
                }
            }
        }
        // Header length varint covers itself + `hdr`.
        let mut hdr_len_bytes = Vec::new();
        encode_varint((hdr.len() + 1) as u64, &mut hdr_len_bytes);
        if hdr_len_bytes.len() > 1 {
            hdr_len_bytes.clear();
            encode_varint((hdr.len() + 2) as u64, &mut hdr_len_bytes);
        }
        let mut rec = Vec::with_capacity(hdr_len_bytes.len() + hdr.len() + body.len());
        rec.extend_from_slice(&hdr_len_bytes);
        rec.extend_from_slice(&hdr);
        rec.extend_from_slice(&body);
        rec
    }

    fn build_leaf_page(
        page_size: usize,
        header_offset: usize,
        rows: &[(i64, Vec<SqliteValue>)],
    ) -> Vec<u8> {
        let mut page = vec![0u8; page_size];
        page[header_offset] = 0x0D; // leaf table B-tree
        page[header_offset + 3..header_offset + 5]
            .copy_from_slice(&(rows.len() as u16).to_be_bytes());

        let mut cursor = page_size;
        for (i, (rowid, vals)) in rows.iter().enumerate() {
            let rec = encode_record(vals);
            let mut cell = Vec::new();
            encode_varint(rec.len() as u64, &mut cell);
            encode_varint(*rowid as u64, &mut cell);
            cell.extend_from_slice(&rec);

            cursor -= cell.len();
            page[cursor..cursor + cell.len()].copy_from_slice(&cell);

            let ptr_off = header_offset + 8 + i * 2;
            page[ptr_off..ptr_off + 2].copy_from_slice(&(cursor as u16).to_be_bytes());
        }
        page[header_offset + 5..header_offset + 7].copy_from_slice(&(cursor as u16).to_be_bytes());
        page
    }

    fn make_grayscale_png(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, w, h);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            writer.write_image_data(pixels).expect("png pixels");
        }
        png_bytes
    }

    #[test]
    fn parses_synthetic_sqlite_sut_with_node_variant_and_png_material() {
        let page_size = 4096usize;
        let png_tip = make_grayscale_png(2, 2, &[255, 180, 90, 0]);
        let mut wrapped_material = b"CELSYS_HDR_001".to_vec();
        wrapped_material.extend_from_slice(&png_tip);

        // Page 1: sqlite_schema
        let schema_rows = vec![
            (
                1,
                vec![
                    SqliteValue::Text("table".into()),
                    SqliteValue::Text("Node".into()),
                    SqliteValue::Text("Node".into()),
                    SqliteValue::Int(2),
                    SqliteValue::Text(
                        "CREATE TABLE Node (_PW_ID INTEGER PRIMARY KEY, NodeName TEXT, NodeVariantID INTEGER, NodeUuid TEXT)".into(),
                    ),
                ],
            ),
            (
                2,
                vec![
                    SqliteValue::Text("table".into()),
                    SqliteValue::Text("Variant".into()),
                    SqliteValue::Text("Variant".into()),
                    SqliteValue::Int(3),
                    SqliteValue::Text(
                        "CREATE TABLE Variant (VariantID INTEGER, BrushSize REAL, BrushOpacity REAL, BrushHardness REAL, BrushInterval REAL, BrushDensity REAL, ColorMixing REAL, MaterialID INTEGER)".into(),
                    ),
                ],
            ),
            (
                3,
                vec![
                    SqliteValue::Text("table".into()),
                    SqliteValue::Text("MaterialFile".into()),
                    SqliteValue::Text("MaterialFile".into()),
                    SqliteValue::Int(4),
                    SqliteValue::Text(
                        "CREATE TABLE MaterialFile (MaterialID INTEGER, FileData BLOB)".into(),
                    ),
                ],
            ),
        ];

        let mut p1 = build_leaf_page(page_size, 100, &schema_rows);
        p1[0..16].copy_from_slice(SQLITE_MAGIC);
        p1[16..18].copy_from_slice(&(page_size as u16).to_be_bytes());

        // Page 2: Node
        let p2 = build_leaf_page(
            page_size,
            0,
            &[(
                1,
                vec![
                    SqliteValue::Int(1),
                    SqliteValue::Text("CSP G-Pen".into()),
                    SqliteValue::Int(10),
                    SqliteValue::Text("csp-node-uuid".into()),
                ],
            )],
        );

        // Page 3: Variant
        let p3 = build_leaf_page(
            page_size,
            0,
            &[(
                1,
                vec![
                    SqliteValue::Int(10),
                    SqliteValue::Float(24.0),
                    SqliteValue::Float(95.0),
                    SqliteValue::Float(70.0),
                    SqliteValue::Float(10.0),
                    SqliteValue::Float(80.0),
                    SqliteValue::Float(35.0),
                    SqliteValue::Int(77),
                ],
            )],
        );

        // Page 4: MaterialFile
        let p4 = build_leaf_page(
            page_size,
            0,
            &[(
                1,
                vec![SqliteValue::Int(77), SqliteValue::Blob(wrapped_material)],
            )],
        );

        let mut db = Vec::with_capacity(page_size * 4);
        db.extend_from_slice(&p1);
        db.extend_from_slice(&p2);
        db.extend_from_slice(&p3);
        db.extend_from_slice(&p4);

        let pack = import_sut_bytes("G-Pen Pack", &db).expect("valid synthetic .sut");
        assert_eq!(pack.format, BrushSourceFormat::Sut);
        assert_eq!(pack.brushes.len(), 1);
        let brush = &pack.brushes[0];
        assert_eq!(brush.name, "CSP G-Pen");
        assert_eq!(brush.uuid.as_deref(), Some("csp-node-uuid"));
        assert!((brush.params.radius_px - 12.0).abs() < 1e-5);
        assert!((brush.params.opacity - 0.95).abs() < 1e-5);
        assert!((brush.params.hardness - 0.70).abs() < 1e-5);
        assert!((brush.params.spacing_ratio - 0.10).abs() < 1e-5);
        assert!((brush.params.flow - 0.80).abs() < 1e-5);
        assert!((brush.params.wetness - 0.35).abs() < 1e-5);

        let tip = brush.tip.as_ref().expect("decoded PNG tip bitmap");
        assert_eq!((tip.width, tip.height), (2, 2));
        assert!((tip.alpha[0] - 1.0).abs() < 1e-5);
        assert!((tip.alpha[3] - 0.0).abs() < 1e-5);
    }

    #[test]
    fn rejects_invalid_sqlite_header() {
        let err = import_sut_bytes("broken", b"not a sqlite file").expect_err("must reject");
        assert!(matches!(err, BrushIoError::InvalidSqlite(_)));
    }

    #[test]
    fn tip_png_white_paper_black_ink_inverts_cleanly() {
        // White (255) background corners with black (0) brush interior -> inverted alpha mask.
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 4, 4);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            let pixels = [
                255, 255, 255, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255,
            ];
            writer.write_image_data(&pixels).expect("png data");
        }
        let tip = TipBitmap::decode_tip_png(&png_bytes).expect("decode white-bg tip");
        assert!(
            tip.alpha[0] < 0.01,
            "white corner must become transparent: {}",
            tip.alpha[0]
        );
        assert!(
            tip.alpha[5] > 0.99,
            "black ink center must become opaque: {}",
            tip.alpha[5]
        );
    }

    #[test]
    fn skips_tar_thumbnail_png_when_full_material_png_follows() {
        let mut thumb_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut thumb_png, 2, 2);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[10, 10, 10, 10]).unwrap();
        }
        let mut full_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut full_png, 4, 4);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[250; 16]).unwrap();
        }

        let mut blob = Vec::new();
        blob.extend_from_slice(b"thumbnail/thumbnail.png\0");
        blob.resize(64, 0);
        blob.extend_from_slice(&thumb_png);
        blob.extend_from_slice(b"data/material_0.layer\0");
        blob.resize(blob.len() + 32, 0);
        blob.extend_from_slice(&full_png);

        let (_tip, tex) = extract_best_material_bitmaps(&blob)
            .expect("ok")
            .expect("must extract PNG");
        assert_eq!((tex.width, tex.height), (4, 4));
        assert!((tex.alpha[0] - (250.0 / 255.0)).abs() < 1e-3);
    }

    #[test]
    fn sut_btree_corruption_sweep_never_panics() {
        let page_size = 512usize;
        let p1 = build_leaf_page(
            page_size,
            100,
            &[
                (
                    1,
                    vec![
                        SqliteValue::Text("table".into()),
                        SqliteValue::Text("Node".into()),
                        SqliteValue::Text("Node".into()),
                        SqliteValue::Int(2),
                    ],
                ),
                (
                    2,
                    vec![
                        SqliteValue::Text("table".into()),
                        SqliteValue::Text("Variant".into()),
                        SqliteValue::Text("Variant".into()),
                        SqliteValue::Int(3),
                    ],
                ),
            ],
        );
        let p2 = build_leaf_page(
            page_size,
            0,
            &[(
                1,
                vec![SqliteValue::Text("Pen".into()), SqliteValue::Int(1)],
            )],
        );
        let p3 = build_leaf_page(
            page_size,
            0,
            &[(1, vec![SqliteValue::Int(1), SqliteValue::Float(10.0)])],
        );
        let mut db = Vec::with_capacity(page_size * 3);
        db.extend_from_slice(&p1);
        db.extend_from_slice(&p2);
        db.extend_from_slice(&p3);
        db[16..18].copy_from_slice(&(page_size as u16).to_be_bytes());
        db[100..108].fill(0); // clear root btree header offset to page 1 area
        db[..16].copy_from_slice(b"SQLite format 3\0");

        // Prefix truncations < full header or partial SQLite pages never panic.
        for cut in (0..db.len()).step_by(31) {
            let _ = import_sut_bytes("trunc", &db[..cut]);
        }

        // Byte flips across headers, cell pointers, varints, and page-link fields.
        for idx in (0..db.len()).step_by(7) {
            let mut m = db.clone();
            m[idx] ^= 0xA5;
            if idx + 1 < m.len() {
                m[idx + 1] = 0xFF;
            }
            let _ = import_sut_bytes("corrupt", &m);
        }
    }
}
