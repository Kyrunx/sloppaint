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
pub use paint_core::SmoothingMode;
pub use preset::{
    BrushDynamics, BrushIoError, BrushPack, BrushSourceFormat, ImportedBrush, TipBitmap,
};
pub use procreate::{import_procreate_bytes, import_procreate_dir};
pub use store::{
    decode_brush_library, encode_brush_library, load_brush_library, save_brush_library,
};
pub use sut::import_sut_bytes;

pub(crate) const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const ZIP_MAGIC: &[u8; 4] = b"PK\x03\x04";

/// Imports a brush pack from raw file bytes, auto-detecting `.sut`, `.brush`/`.brushset`, and `.abr`.
pub fn import_brush_bytes(
    pack_name: impl Into<String>,
    bytes: &[u8],
) -> Result<BrushPack, BrushIoError> {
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

/// Reads and imports an `.abr`, `.sut`, `.brush`, or `.brushset` brush file (or extracted bundle directory) from disk.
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
        Some("abr") => import_abr_bytes(pack_name, &bytes),
        Some("sut") => import_sut_bytes(pack_name, &bytes),
        Some("brush" | "brushset") => import_procreate_bytes(pack_name, &bytes),
        _ => import_brush_bytes(pack_name, &bytes),
    }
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
}
