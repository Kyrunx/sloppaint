//! Cross-platform pure-Rust importer for Photoshop (`.abr`), Clip Studio Paint (`.sut`),
//! and Procreate (`.brush` / `.brushset`) brush files, mapping tips, textures, and stroke
//! metadata into [`paint_core::wet_paint::BrushPresetParams`].

pub mod abr;
pub mod preset;
pub mod procreate;
pub mod store;
pub mod sut;

use std::path::Path;

pub use abr::import_abr_bytes;
pub use paint_core::{BrushPressureCurves, BrushTiltSettings, PressureCurve, SmoothingMode};
pub use preset::{
    BrushDynamics, BrushIoError, BrushPack, BrushSourceFormat, ImportedBrush, TipBitmap,
};
pub use procreate::{
    export_procreate_brush_bytes, export_procreate_brushset_bytes, import_procreate_bytes,
    import_procreate_dir,
};
pub use store::{
    decode_brush_library, encode_brush_library, load_brush_library, save_brush_library,
};
pub use sut::import_sut_bytes;

pub(crate) const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const ZIP_MAGIC: &[u8; 4] = b"PK\x03\x04";
const SLOPB_V1_MAGIC: &[u8; 6] = b"SLOPB\x01";
const SLOPB_V2_MAGIC: &[u8; 6] = b"SLOPB\x02";
const SLOPB_V3_MAGIC: &[u8; 6] = b"SLOPB\x03";
const SLOPB_V4_MAGIC: &[u8; 6] = b"SLOPB\x04";

/// Imports a brush pack from raw file bytes, auto-detecting `.slopbrush`/`.slopb`, `.sut`, `.brush`/`.brushset`, and `.abr`.
pub fn import_brush_bytes(
    pack_name: impl Into<String>,
    bytes: &[u8],
) -> Result<BrushPack, BrushIoError> {
    if bytes.starts_with(SLOPB_V4_MAGIC)
        || bytes.starts_with(SLOPB_V3_MAGIC)
        || bytes.starts_with(SLOPB_V2_MAGIC)
        || bytes.starts_with(SLOPB_V1_MAGIC)
    {
        let pack_name = pack_name.into();
        let version = if bytes.starts_with(SLOPB_V4_MAGIC) {
            4
        } else if bytes.starts_with(SLOPB_V3_MAGIC) {
            3
        } else if bytes.starts_with(SLOPB_V2_MAGIC) {
            2
        } else {
            1
        };
        let items = decode_brush_library(bytes)?;
        let format = items
            .first()
            .map(|(b, _)| b.dynamics.source_format)
            .unwrap_or(BrushSourceFormat::Procreate);
        return Ok(BrushPack {
            name: pack_name,
            format,
            format_version: version,
            brushes: items.into_iter().map(|(b, _)| b).collect(),
        });
    }
    if bytes.starts_with(SQLITE_MAGIC) {
        return import_sut_bytes(pack_name, bytes);
    }
    if bytes.starts_with(ZIP_MAGIC) {
        return import_procreate_bytes(pack_name, bytes);
    }
    if bytes.len() >= 4 {
        let ver = u16::from_be_bytes([bytes[0], bytes[1]]);
        if matches!(ver, 1 | 2 | 6..=10) {
            return import_abr_bytes(pack_name, bytes);
        }
        return Err(BrushIoError::UnsupportedVersion {
            format: "brush archive",
            version: ver,
        });
    }
    Err(BrushIoError::InvalidHeader)
}

/// Reads and imports a `.slopbrush`, `.slopb`, `.abr`, `.sut`, `.brush`, or `.brushset` brush file (or extracted bundle directory) from disk.
pub fn import_brush_file(path: impl AsRef<Path>) -> Result<BrushPack, BrushIoError> {
    let path = path.as_ref();
    if path.is_dir() {
        return import_procreate_dir(path);
    }
    let bytes = std::fs::read(path)?;
    let pack_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Imported Brush")
        .to_string();

    match path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("slopbrush" | "slopb") => import_brush_bytes(pack_name, &bytes),
        Some("abr") => import_abr_bytes(pack_name, &bytes),
        Some("sut") => import_sut_bytes(pack_name, &bytes),
        Some("brush" | "brushset") => import_procreate_bytes(pack_name, &bytes),
        _ => import_brush_bytes(pack_name, &bytes),
    }
}

/// Encodes a single [`ImportedBrush`] into `.slopbrush`/`.slopb` (lossless native) or `.brush`/`.brushset` (Procreate) bytes based on `extension`.
pub fn export_brush_bytes(brush: &ImportedBrush, extension: &str) -> Result<Vec<u8>, BrushIoError> {
    match extension
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "brush" => export_procreate_brush_bytes(brush),
        "brushset" => export_procreate_brushset_bytes(&brush.name, std::slice::from_ref(brush)),
        _ => encode_brush_library(&[(brush.clone(), None)]),
    }
}

/// Writes a single [`ImportedBrush`] to `path` (`.slopbrush`, `.slopb`, `.brush`, or `.brushset`).
pub fn export_brush_file(
    brush: &ImportedBrush,
    path: impl AsRef<Path>,
) -> Result<(), BrushIoError> {
    let path = path.as_ref();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("slopbrush");
    let bytes = export_brush_bytes(brush, ext)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Encodes a slice of brushes into `.slopbrush`/`.slopb` (lossless native pack) or `.brushset`/`.brush` (Procreate) bytes based on `extension`.
pub fn export_brush_pack_bytes(
    pack_name: &str,
    brushes: &[ImportedBrush],
    extension: &str,
) -> Result<Vec<u8>, BrushIoError> {
    match extension
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "brushset" => export_procreate_brushset_bytes(pack_name, brushes),
        "brush" => {
            let first = brushes.first().ok_or_else(|| {
                BrushIoError::MalformedProcreate("no brush presets available to export".to_string())
            })?;
            export_procreate_brush_bytes(first)
        }
        _ => {
            let items: Vec<(ImportedBrush, Option<String>)> =
                brushes.iter().cloned().map(|b| (b, None)).collect();
            encode_brush_library(&items)
        }
    }
}

/// Writes a pack of brushes to `path` (`.slopbrush`, `.slopb`, `.brushset`, or `.brush`).
pub fn export_brush_pack_file(
    pack_name: &str,
    brushes: &[ImportedBrush],
    path: impl AsRef<Path>,
) -> Result<(), BrushIoError> {
    let path = path.as_ref();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("slopbrush");
    let bytes = export_brush_pack_bytes(pack_name, brushes, ext)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_detects_abr_vs_invalid_header() {
        // Minimal valid ABR v1 header with 0 brushes.
        let abr = [0u8, 1u8, 0u8, 0u8];
        let pack = import_brush_bytes("EmptyV1", &abr).expect("auto-detect abr");
        assert_eq!(pack.format, BrushSourceFormat::Abr);
        assert!(pack.brushes.is_empty());

        let err = import_brush_bytes("TooShort", &[1, 2]).expect_err("too short");
        assert!(matches!(err, BrushIoError::InvalidHeader));
    }

    #[test]
    fn slopbrush_and_procreate_export_round_trip_with_tips_and_grain() {
        let mut brush_a = ImportedBrush {
            name: "Impasto Knife".to_string(),
            uuid: Some("knife-01".to_string()),
            params: paint_core::wet_paint::BrushPresetParams {
                radius_px: 36.0,
                spacing_ratio: 0.14,
                opacity: 0.92,
                flow: 0.85,
                wetness: 0.72,
                pickup_rate: 0.55,
                depletion_rate: 0.009,
                hardness: 0.65,
                pressure_size_curve: 1.3,
                pressure_flow_curve: 1.1,
            },
            dynamics: BrushDynamics::for_format(BrushSourceFormat::Sut),
            tip: Some(TipBitmap::new(2, 2, vec![0.0, 0.75, 0.5, 1.0]).expect("valid 2x2 tip")),
            texture: Some(
                TipBitmap::new(2, 2, vec![0.25, 0.5, 0.75, 1.0]).expect("valid 2x2 grain"),
            ),
        };
        brush_a.dynamics.scatter = 0.35;
        brush_a.dynamics.size_jitter = 0.2;
        brush_a.dynamics.grain_depth = 0.7;

        // 1) Lossless `.slopbrush` round-trip through `export_brush_bytes` -> `import_brush_bytes`.
        let slop_bytes = export_brush_bytes(&brush_a, "slopbrush").expect("export .slopbrush");
        let slop_pack = import_brush_bytes("ExportedSlop", &slop_bytes).expect("import .slopbrush");
        assert_eq!(slop_pack.brushes.len(), 1);
        assert_eq!(slop_pack.brushes[0], brush_a);

        // 2) Portable Procreate `.brush` round-trip through `export_brush_bytes` -> `import_brush_bytes`.
        let pro_bytes = export_brush_bytes(&brush_a, "brush").expect("export .brush");
        let pro_pack = import_brush_bytes("ExportedPro", &pro_bytes).expect("import .brush");
        assert_eq!(pro_pack.format, BrushSourceFormat::Procreate);
        assert_eq!(pro_pack.brushes.len(), 1);
        let got = &pro_pack.brushes[0];
        assert_eq!(got.name, "Impasto Knife");
        assert!((got.params.radius_px - 36.0).abs() < 0.25);
        assert!((got.params.wetness - 0.72).abs() < 1e-3);
        assert!((got.params.pickup_rate - 0.55).abs() < 1e-3);
        assert!(got.tip.is_some());
        assert!(got.texture.is_some());

        // 3) Multi-brush `.brushset` round-trip.
        let mut brush_b = brush_a.clone();
        brush_b.name = "Dry Charcoal".to_string();
        brush_b.uuid = Some("charcoal-02".to_string());
        let set_bytes =
            export_brush_pack_bytes("Studio Pack", &[brush_a.clone(), brush_b], "brushset")
                .expect("export .brushset");
        let set_pack = import_brush_bytes("Studio Pack", &set_bytes).expect("import .brushset");
        assert_eq!(set_pack.brushes.len(), 2);
        assert_eq!(set_pack.brushes[0].name, "Impasto Knife");
        assert_eq!(set_pack.brushes[1].name, "Dry Charcoal");
    }
}
