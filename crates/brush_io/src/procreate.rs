//! Procreate `.brush` and `.brushset` importer (pure-Rust ZIP + Apple `bplist00`/XML plist).
//!
//! A Procreate `.brush` file is a ZIP archive containing `Brush.archive` (Apple binary
//! `NSKeyedArchiver` plist or XML plist), optional `Shape.png` tip bitmap, and optional
//! `Grain.png` paper/grain texture. `.brushset` archives bundle multiple subdirectories
//! `<uuid>/Brush.archive`, `<uuid>/Shape.png`, `<uuid>/Grain.png` in a single ZIP.

use std::collections::HashMap;
use std::io::Read;

use flate2::read::DeflateDecoder;
use paint_core::wet_paint::BrushPresetParams;

use crate::preset::{
    BrushDynamics, BrushIoError, BrushPack, BrushSourceFormat, ImportedBrush, TipBitmap,
};

const MAX_PLIST_DEPTH: usize = 32;

/// Parses a Procreate `.brush` or `.brushset` ZIP byte buffer into a [`BrushPack`].
pub fn import_procreate_bytes(
    pack_name: impl Into<String>,
    bytes: &[u8],
) -> Result<BrushPack, BrushIoError> {
    let entries = read_zip_entries(bytes)?;
    import_procreate_entries(pack_name, &entries)
}

/// Imports an extracted Procreate `.brush` or `.brushset` folder bundle from disk.
pub fn import_procreate_dir(path: &std::path::Path) -> Result<BrushPack, BrushIoError> {
    let pack_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Procreate Brush")
        .to_string();

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    collect_dir_entries(path, "", &mut entries, 0)?;
    import_procreate_entries(pack_name, &entries)
}

/// Exports a single [`ImportedBrush`] into a Procreate-compatible `.brush` ZIP byte archive.
pub fn export_procreate_brush_bytes(brush: &ImportedBrush) -> Result<Vec<u8>, BrushIoError> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::with_capacity(3);
    let shape_auto_inverts = brush
        .tip
        .as_ref()
        .is_some_and(tip_triggers_paper_auto_invert);
    files.push((
        "Brush.archive".to_string(),
        encode_brush_xml_plist(brush, shape_auto_inverts),
    ));
    if let Some(tip) = &brush.tip {
        files.push(("Shape.png".to_string(), tip.encode_grayscale_png()?));
    }
    if let Some(grain) = &brush.texture {
        files.push(("Grain.png".to_string(), grain.encode_grayscale_png()?));
    }
    encode_stored_zip(&files)
}

/// Exports multiple brushes into a Procreate-compatible `.brushset` ZIP byte archive.
pub fn export_procreate_brushset_bytes(
    pack_name: &str,
    brushes: &[ImportedBrush],
) -> Result<Vec<u8>, BrushIoError> {
    if brushes.is_empty() {
        return Err(BrushIoError::MalformedProcreate(
            "cannot export an empty .brushset archive".to_string(),
        ));
    }
    let mut folder_ids = Vec::with_capacity(brushes.len());
    let mut used_folders = std::collections::HashSet::with_capacity(brushes.len());
    let mut files: Vec<(String, Vec<u8>)> = Vec::with_capacity(1 + brushes.len() * 3);

    for (idx, brush) in brushes.iter().enumerate() {
        let base = brush
            .uuid
            .as_deref()
            .map(sanitize_zip_segment)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("brush-{:04}", idx + 1));
        let mut folder = base.clone();
        let mut suffix = 2u32;
        while !used_folders.insert(folder.clone()) {
            folder = format!("{base}-{suffix}");
            suffix += 1;
        }
        folder_ids.push(folder);
    }

    let mut set_xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    set_xml.push_str("  <key>name</key>\n  <string>");
    push_xml_escaped(&mut set_xml, pack_name);
    set_xml.push_str("</string>\n  <key>brushes</key>\n  <array>\n");
    for folder in &folder_ids {
        set_xml.push_str("    <string>");
        push_xml_escaped(&mut set_xml, folder);
        set_xml.push_str("</string>\n");
    }
    set_xml.push_str("  </array>\n</dict>\n</plist>\n");
    files.push(("brushset.plist".to_string(), set_xml.into_bytes()));

    for (brush, folder) in brushes.iter().zip(folder_ids.iter()) {
        let shape_auto_inverts = brush
            .tip
            .as_ref()
            .is_some_and(tip_triggers_paper_auto_invert);
        files.push((
            format!("{folder}/Brush.archive"),
            encode_brush_xml_plist(brush, shape_auto_inverts),
        ));
        if let Some(tip) = &brush.tip {
            files.push((format!("{folder}/Shape.png"), tip.encode_grayscale_png()?));
        }
        if let Some(grain) = &brush.texture {
            files.push((format!("{folder}/Grain.png"), grain.encode_grayscale_png()?));
        }
    }
    encode_stored_zip(&files)
}

fn tip_triggers_paper_auto_invert(bmp: &TipBitmap) -> bool {
    if bmp.alpha.is_empty() || bmp.width < 2 || bmp.height < 2 {
        return false;
    }
    let w = bmp.width as usize;
    let h = bmp.height as usize;
    let corners = [
        bmp.alpha[0],
        bmp.alpha[w - 1],
        bmp.alpha[(h - 1) * w],
        bmp.alpha[(h - 1) * w + (w - 1)],
    ];
    let corner_avg = corners.iter().sum::<f32>() * 0.25;
    let min_val = bmp.alpha.iter().copied().fold(1.0f32, f32::min);
    corner_avg > 0.85 && min_val < 0.45
}

fn sanitize_zip_segment(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(64)
        .collect()
}

fn push_xml_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
    }
}

fn encode_brush_xml_plist(brush: &ImportedBrush, shape_inverted: bool) -> Vec<u8> {
    let p = &brush.params;
    let d = &brush.dynamics;
    // Normalize radius onto Procreate's 0..=2.5 paintSize scale (`radius = sz * 48.0`) when <= 120px,
    // or pixel diameter (`radius = sz * 0.5`) above 120px so `import_procreate_bytes` recovers it.
    let paint_size = if p.radius_px <= 120.0 {
        (p.radius_px / 48.0).clamp(0.01, 2.5)
    } else {
        (p.radius_px * 2.0).clamp(240.1, 500.0)
    };
    let charge = if p.wetness > 0.05 {
        (1.0 - (p.depletion_rate / 0.015)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let shape_rot_rad = d.angle_deg.clamp(-360.0, 360.0).to_radians();
    let taper_amt = d.taper_start.max(d.taper_end).clamp(0.0, 1.0);
    let angle_jitter_norm = (d.angle_jitter_deg / 360.0).clamp(0.0, 1.0);

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    xml.push_str("  <key>name</key>\n  <string>");
    push_xml_escaped(&mut xml, &brush.name);
    xml.push_str("</string>\n");

    let real_fields: [(&str, f32); 16] = [
        ("paintSize", paint_size),
        ("paintOpacity", p.opacity.clamp(0.05, 1.0)),
        ("plotSpacing", p.spacing_ratio.clamp(0.02, 4.0)),
        ("plotJitter", d.scatter.clamp(0.0, 2.0)),
        ("plotSmoothing", d.stabilization.clamp(0.0, 1.0)),
        ("taperAmount", taper_amt),
        ("shapeRotation", shape_rot_rad),
        ("shapeRoundness", d.roundness.clamp(0.02, 1.0)),
        ("paintWetness", p.wetness.clamp(0.0, 1.0)),
        ("paintMix", p.pickup_rate.clamp(0.0, 1.0)),
        ("paintCharge", charge),
        ("dynamicsJitterSize", d.size_jitter.clamp(0.0, 1.0)),
        ("dynamicsJitterOpacity", d.opacity_jitter.clamp(0.0, 1.0)),
        ("shapeRandomise", angle_jitter_norm),
        ("dynamicsJitterHue", d.hue_jitter.clamp(0.0, 1.0)),
        (
            "dynamicsJitterSaturation",
            d.saturation_jitter.clamp(0.0, 1.0),
        ),
    ];
    for (k, v) in real_fields {
        let clean = if v.is_finite() { v } else { 0.0 };
        xml.push_str(&format!("  <key>{k}</key>\n  <real>{clean:.6}</real>\n"));
    }
    let extra_reals: [(&str, f32); 3] = [
        (
            "dynamicsJitterBrightness",
            d.brightness_jitter.clamp(0.0, 1.0),
        ),
        ("textureScale", d.grain_scale.clamp(0.2, 4.0)),
        ("grainDepth", d.grain_depth.clamp(0.0, 1.0)),
    ];
    for (k, v) in extra_reals {
        let clean = if v.is_finite() { v } else { 0.0 };
        xml.push_str(&format!("  <key>{k}</key>\n  <real>{clean:.6}</real>\n"));
    }
    let bool_fields: [(&str, bool); 3] = [
        ("shapeAzimuth", d.follow_direction),
        ("grainMoving", d.grain_moving),
        ("shapeInverted", shape_inverted),
    ];
    for (k, b) in bool_fields {
        let tag = if b { "true" } else { "false" };
        xml.push_str(&format!("  <key>{k}</key>\n  <{tag}/>\n"));
    }
    xml.push_str("</dict>\n</plist>\n");
    xml.into_bytes()
}

fn zip_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

fn encode_stored_zip(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>, BrushIoError> {
    let entry_count =
        u16::try_from(files.len()).map_err(|_| BrushIoError::Overflow("ZIP entry count"))?;
    let mut zip = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in files {
        let local_off =
            u32::try_from(zip.len()).map_err(|_| BrushIoError::Overflow("ZIP local offset"))?;
        let crc = zip_crc32(data);
        let len =
            u32::try_from(data.len()).map_err(|_| BrushIoError::Overflow("ZIP entry bytes"))?;
        let nlen =
            u16::try_from(name.len()).map_err(|_| BrushIoError::Overflow("ZIP filename bytes"))?;
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // Store
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&nlen.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(data);

        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&nlen.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&local_off.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = u32::try_from(zip.len()).map_err(|_| BrushIoError::Overflow("ZIP CD offset"))?;
    let cd_size = u32::try_from(cd.len()).map_err(|_| BrushIoError::Overflow("ZIP CD size"))?;
    zip.extend_from_slice(&cd);

    zip.extend_from_slice(b"PK\x05\x06");
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&entry_count.to_le_bytes());
    zip.extend_from_slice(&entry_count.to_le_bytes());
    zip.extend_from_slice(&cd_size.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    Ok(zip)
}

fn collect_dir_entries(
    dir: &std::path::Path,
    prefix: &str,
    out: &mut Vec<(String, Vec<u8>)>,
    depth: usize,
) -> Result<(), BrushIoError> {
    if depth > 4 {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        let fname = entry.file_name();
        let name_str = fname.to_string_lossy();
        let rel = if prefix.is_empty() {
            name_str.into_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        if p.is_dir() {
            collect_dir_entries(&p, &rel, out, depth + 1)?;
        } else {
            let lower = rel.rsplit('/').next().unwrap_or(&rel).to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "brush.archive" | "reset.archive" | "brushset.plist" | "shape.png" | "grain.png"
            ) {
                out.push((rel, std::fs::read(&p)?));
            }
        }
    }
    Ok(())
}

fn import_procreate_entries(
    pack_name: impl Into<String>,
    entries: &[(String, Vec<u8>)],
) -> Result<BrushPack, BrushIoError> {
    let pack_name = pack_name.into();
    if entries.is_empty() {
        return Err(BrushIoError::MalformedProcreate(
            "archive contains no entries".to_string(),
        ));
    }

    // Group archive files by folder prefix ("" for `.brush`, "<uuid>" for `.brushset`).
    #[derive(Default)]
    struct FolderFiles<'a> {
        archive: Option<&'a [u8]>,
        reset_archive: Option<&'a [u8]>,
        shape: Option<&'a [u8]>,
        grain: Option<&'a [u8]>,
    }

    let mut groups: HashMap<String, FolderFiles<'_>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut brushset_plist: Option<&[u8]> = None;

    for (raw_name, data) in entries {
        let norm_owned = raw_name.replace('\\', "/");
        let norm = norm_owned.trim_start_matches("./");
        let (folder, file_name) = match norm.rsplit_once('/') {
            Some((dir, file)) => (dir.to_string(), file),
            None => (String::new(), norm),
        };
        if file_name.is_empty() || folder.starts_with("__MACOSX") {
            continue;
        }
        let lower = file_name.to_ascii_lowercase();
        if lower == "brushset.plist" && folder.is_empty() {
            brushset_plist = Some(data.as_slice());
            continue;
        }
        let is_target = matches!(
            lower.as_str(),
            "brush.archive" | "reset.archive" | "shape.png" | "grain.png"
        );
        if !is_target {
            continue;
        }
        if !groups.contains_key(&folder) {
            order.push(folder.clone());
        }
        let entry = groups.entry(folder).or_default();
        match lower.as_str() {
            "brush.archive" => entry.archive = Some(data.as_slice()),
            "reset.archive" => entry.reset_archive = Some(data.as_slice()),
            "shape.png" => entry.shape = Some(data.as_slice()),
            "grain.png" => entry.grain = Some(data.as_slice()),
            _ => {}
        }
    }

    // Honor `brushset.plist` brush order if available (without dropping unlisted folders).
    if let Some(plist_bytes) = brushset_plist {
        let mut preferred = extract_brushset_order(plist_bytes);
        preferred.retain(|f| groups.contains_key(f));
        for f in &order {
            if !preferred.contains(f) {
                preferred.push(f.clone());
            }
        }
        if !preferred.is_empty() {
            order = preferred;
        }
    }

    let mut brushes = Vec::new();
    for (idx, folder) in order.into_iter().enumerate() {
        let Some(files) = groups.get(&folder) else {
            continue;
        };
        let archive_opt = files.archive.or(files.reset_archive);
        if archive_opt.is_none() && files.shape.is_none() {
            continue;
        }

        let props = archive_opt
            .and_then(|bytes| parse_brush_archive(bytes).ok())
            .unwrap_or_default();

        let tip = if let Some(shape_png) = files.shape {
            let mut t = TipBitmap::decode_tip_png(shape_png)?;
            if props.shape_inverted.unwrap_or(false) {
                t = t.inverted();
            }
            Some(t)
        } else {
            None
        };
        let texture = if let Some(grain_png) = files.grain {
            let mut g = TipBitmap::decode_png(grain_png)?;
            if props.grain_inverted.unwrap_or(false) {
                g = g.inverted();
            }
            Some(g)
        } else {
            None
        };

        let fallback_name = if folder.is_empty() {
            if idx == 0 {
                pack_name.clone()
            } else {
                format!("{pack_name} {}", idx + 1)
            }
        } else {
            format!("{pack_name} {}", idx + 1)
        };
        let name = props
            .name
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_name);

        let mut params = BrushPresetParams::default();
        if let Some(sz) = props.paint_size.filter(|&v| v > 0.005) {
            // Procreate normalized paintSize (0.0..=2.5) or pixel scale: keep usable radius.
            let px_radius = if sz <= 2.5 {
                (sz * 48.0).clamp(4.0, 250.0)
            } else {
                (sz * 0.5).clamp(4.0, 250.0)
            };
            params.radius_px = px_radius;
        }
        if let Some(op) = props.paint_opacity.filter(|&v| v > 0.02) {
            params.opacity = op.clamp(0.05, 1.0);
        }
        if let Some(sp) = props.plot_spacing.filter(|&v| v > 0.005) {
            params.spacing_ratio = sp.clamp(0.02, 4.0);
        }
        if let Some(wet) = props.wetness {
            params.wetness = wet.clamp(0.0, 1.0);
        }
        if let Some(mix) = props.mix {
            params.pickup_rate = mix.clamp(0.0, 1.0);
        }
        if let Some(charge) = props.charge {
            // Standard dry Procreate brushes leave paintCharge=0.0; only deplete when paint is wet.
            params.depletion_rate = if params.wetness > 0.05 {
                ((1.0 - charge.clamp(0.0, 1.0)) * 0.015).clamp(0.0, 0.03)
            } else {
                0.0
            };
        }

        let mut dynamics = BrushDynamics::for_format(BrushSourceFormat::Procreate);
        if let Some(rot) = props.shape_rotation {
            // Procreate may store radians (-pi..=pi) or normalized turns (-1..=1); handle small angles vs deg.
            dynamics.angle_deg = if rot.abs() <= std::f32::consts::TAU + 0.01 {
                rot.to_degrees()
            } else {
                rot
            };
        }
        if let Some(rnd) = props.shape_roundness {
            dynamics.roundness = rnd.clamp(0.02, 1.0);
        }
        if let Some(az) = props.shape_azimuth {
            dynamics.follow_direction = az;
        }
        if let Some(jit) = props.plot_jitter {
            dynamics.scatter = jit.clamp(0.0, 2.0);
        }
        if let Some(stab) = props.stabilization {
            dynamics.stabilization = stab.clamp(0.0, 1.0);
        }
        if let Some(ts) = props.taper_size {
            dynamics.taper_start = ts.clamp(0.0, 1.0);
            dynamics.taper_end = ts.clamp(0.0, 1.0);
        }
        if let Some(ang_j) = props.angle_jitter {
            dynamics.angle_jitter_deg = (ang_j * 360.0).clamp(0.0, 360.0);
        }
        if let Some(sz_jit) = props.size_jitter {
            dynamics.size_jitter = sz_jit.clamp(0.0, 1.0);
        }
        if let Some(op_jit) = props.opacity_jitter {
            dynamics.opacity_jitter = op_jit.clamp(0.0, 1.0);
        }
        if let Some(h_jit) = props.hue_jitter {
            dynamics.hue_jitter = h_jit.clamp(0.0, 1.0);
        }
        if let Some(s_jit) = props.saturation_jitter {
            dynamics.saturation_jitter = s_jit.clamp(0.0, 1.0);
        }
        if let Some(b_jit) = props.brightness_jitter {
            dynamics.brightness_jitter = b_jit.clamp(0.0, 1.0);
        }
        if let Some(gs) = props.grain_scale {
            dynamics.grain_scale = gs.clamp(0.2, 4.0);
        }
        if let Some(gd) = props.grain_depth {
            dynamics.grain_depth = gd.clamp(0.0, 1.0);
        } else if texture.is_some() {
            dynamics.grain_depth = 0.55;
        }
        if let Some(gm) = props.grain_moving {
            dynamics.grain_moving = gm;
        }

        let uuid = (!folder.is_empty()).then_some(folder);
        brushes.push(ImportedBrush {
            name,
            uuid,
            params,
            dynamics,
            tip,
            texture,
        });
    }

    if brushes.is_empty() {
        return Err(BrushIoError::MalformedProcreate(
            "no Brush.archive or Shape.png found inside archive".to_string(),
        ));
    }

    Ok(BrushPack {
        name: pack_name,
        format: BrushSourceFormat::Procreate,
        format_version: 1,
        brushes,
    })
}

fn read_zip_entries(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, BrushIoError> {
    if bytes.len() < 4 || &bytes[0..4] != b"PK\x03\x04" {
        return Err(BrushIoError::MalformedProcreate(
            "missing ZIP local file header".to_string(),
        ));
    }

    // Prefer Central Directory via End-Of-Central-Directory (`PK\x05\x06`) so data descriptors work too.
    if let Some(eocd_off) = bytes.windows(4).rposition(|w| w == b"PK\x05\x06")
        && eocd_off + 22 <= bytes.len()
    {
        let cd_size = u32::from_le_bytes([
            bytes[eocd_off + 12],
            bytes[eocd_off + 13],
            bytes[eocd_off + 14],
            bytes[eocd_off + 15],
        ]) as usize;
        let cd_offset = u32::from_le_bytes([
            bytes[eocd_off + 16],
            bytes[eocd_off + 17],
            bytes[eocd_off + 18],
            bytes[eocd_off + 19],
        ]) as usize;

        if cd_offset.saturating_add(cd_size) <= eocd_off {
            let mut out = Vec::new();
            let mut pos = cd_offset;
            let cd_end = cd_offset + cd_size;
            while pos + 46 <= cd_end {
                if &bytes[pos..pos + 4] != b"PK\x01\x02" {
                    break;
                }
                let method = u16::from_le_bytes([bytes[pos + 10], bytes[pos + 11]]);
                let comp_size = u32::from_le_bytes([
                    bytes[pos + 20],
                    bytes[pos + 21],
                    bytes[pos + 22],
                    bytes[pos + 23],
                ]) as usize;
                let fname_len = usize::from(u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]));
                let extra_len = usize::from(u16::from_le_bytes([bytes[pos + 30], bytes[pos + 31]]));
                let cmt_len = usize::from(u16::from_le_bytes([bytes[pos + 32], bytes[pos + 33]]));
                let local_off = u32::from_le_bytes([
                    bytes[pos + 42],
                    bytes[pos + 43],
                    bytes[pos + 44],
                    bytes[pos + 45],
                ]) as usize;

                let fname_start = pos + 46;
                let fname_end = fname_start + fname_len;
                if fname_end > cd_end {
                    return Err(BrushIoError::MalformedProcreate(
                        "truncated ZIP central directory entry".to_string(),
                    ));
                }
                let name = String::from_utf8_lossy(&bytes[fname_start..fname_end]).into_owned();
                pos = fname_end + extra_len + cmt_len;

                if name.ends_with('/') {
                    continue;
                }
                if local_off + 30 > bytes.len() || &bytes[local_off..local_off + 4] != b"PK\x03\x04"
                {
                    return Err(BrushIoError::MalformedProcreate(format!(
                        "invalid local header for ZIP entry {name}"
                    )));
                }
                let l_fname_len = usize::from(u16::from_le_bytes([
                    bytes[local_off + 26],
                    bytes[local_off + 27],
                ]));
                let l_extra_len = usize::from(u16::from_le_bytes([
                    bytes[local_off + 28],
                    bytes[local_off + 29],
                ]));
                let data_start = local_off + 30 + l_fname_len + l_extra_len;
                let data_end = data_start
                    .checked_add(comp_size)
                    .ok_or(BrushIoError::Overflow("ZIP entry size"))?;
                if data_end > bytes.len() {
                    return Err(BrushIoError::MalformedProcreate(format!(
                        "ZIP entry {name} extends past EOF"
                    )));
                }
                let payload = decompress_zip_entry(method, &bytes[data_start..data_end])?;
                out.push((name, payload));
            }
            if !out.is_empty() {
                return Ok(out);
            }
        }
    }

    // Fallback sequential scan if EOCD missing.
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 30 <= bytes.len() && &bytes[pos..pos + 4] == b"PK\x03\x04" {
        let method = u16::from_le_bytes([bytes[pos + 8], bytes[pos + 9]]);
        let comp_size = u32::from_le_bytes([
            bytes[pos + 18],
            bytes[pos + 19],
            bytes[pos + 20],
            bytes[pos + 21],
        ]) as usize;
        let fname_len = usize::from(u16::from_le_bytes([bytes[pos + 26], bytes[pos + 27]]));
        let extra_len = usize::from(u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]));
        let fname_start = pos + 30;
        let data_start = fname_start + fname_len + extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or(BrushIoError::Overflow("ZIP entry offset"))?;
        if data_end > bytes.len() {
            return Err(BrushIoError::MalformedProcreate(
                "truncated ZIP local entry".to_string(),
            ));
        }
        let name =
            String::from_utf8_lossy(&bytes[fname_start..fname_start + fname_len]).into_owned();
        if !name.ends_with('/') {
            let payload = decompress_zip_entry(method, &bytes[data_start..data_end])?;
            out.push((name, payload));
        }
        pos = data_end;
    }
    Ok(out)
}

fn decompress_zip_entry(method: u16, data: &[u8]) -> Result<Vec<u8>, BrushIoError> {
    match method {
        0 => Ok(data.to_vec()),
        8 => {
            let mut dec = DeflateDecoder::new(data);
            let mut out = Vec::new();
            dec.read_to_end(&mut out)
                .map_err(|e| BrushIoError::MalformedProcreate(format!("deflate error: {e}")))?;
            Ok(out)
        }
        other => Err(BrushIoError::MalformedProcreate(format!(
            "unsupported ZIP compression method {other}"
        ))),
    }
}

#[derive(Debug, Default)]
struct ProcreateProps {
    name: Option<String>,
    paint_size: Option<f32>,
    paint_opacity: Option<f32>,
    plot_spacing: Option<f32>,
    plot_jitter: Option<f32>,
    stabilization: Option<f32>,
    taper_size: Option<f32>,
    shape_rotation: Option<f32>,
    shape_azimuth: Option<bool>,
    shape_roundness: Option<f32>,
    wetness: Option<f32>,
    mix: Option<f32>,
    charge: Option<f32>,
    size_jitter: Option<f32>,
    opacity_jitter: Option<f32>,
    angle_jitter: Option<f32>,
    hue_jitter: Option<f32>,
    saturation_jitter: Option<f32>,
    brightness_jitter: Option<f32>,
    grain_scale: Option<f32>,
    grain_depth: Option<f32>,
    grain_moving: Option<bool>,
    shape_inverted: Option<bool>,
    grain_inverted: Option<bool>,
}

impl ProcreateProps {
    fn ingest_key_val(&mut self, key: &str, val: &PlistVal) {
        match key {
            "name" | "brushName" => {
                if self.name.is_none() {
                    let s = val
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != "$null");
                    self.name = s.map(str::to_string);
                }
            }
            "paintSize" | "brushSize" | "size" => {
                self.paint_size = self.paint_size.or_else(|| val.as_f32());
            }
            "paintOpacity" | "opacity" => {
                self.paint_opacity = self.paint_opacity.or_else(|| val.as_f32());
            }
            "plotSpacing" | "spacing" => {
                self.plot_spacing = self.plot_spacing.or_else(|| val.as_f32());
            }
            "plotJitter" | "scatter" => {
                self.plot_jitter = self.plot_jitter.or_else(|| val.as_f32());
            }
            "plotSmoothing" | "streamline" => {
                self.stabilization = self.stabilization.or_else(|| val.as_f32());
            }
            "taperAmount" | "taperSize" => {
                self.taper_size = self.taper_size.or_else(|| val.as_f32());
            }
            "shapeRotation" | "shapeOrientation" | "rotation" => {
                self.shape_rotation = self.shape_rotation.or_else(|| val.as_f32());
            }
            "shapeAzimuth" => {
                if self.shape_azimuth.is_none()
                    && let PlistVal::Bool(b) = val
                {
                    self.shape_azimuth = Some(*b);
                }
            }
            "shapeRoundness" | "roundness" | "shapeSquash" => {
                self.shape_roundness = self.shape_roundness.or_else(|| val.as_f32());
            }
            "paintWetness" | "dynamicsWet" | "wetness" | "wet" => {
                self.wetness = self.wetness.or_else(|| val.as_f32());
            }
            "paintMix" | "dynamicsMix" | "mix" | "dilution" => {
                self.mix = self.mix.or_else(|| val.as_f32());
            }
            "paintCharge" | "charge" => {
                self.charge = self.charge.or_else(|| val.as_f32());
            }
            "dynamicsJitterSize" | "sizeJitter" => {
                self.size_jitter = self.size_jitter.or_else(|| val.as_f32());
            }
            "dynamicsJitterOpacity" | "opacityJitter" => {
                self.opacity_jitter = self.opacity_jitter.or_else(|| val.as_f32());
            }
            "shapeRandomise" | "angleJitter" => {
                self.angle_jitter = self.angle_jitter.or_else(|| val.as_f32());
            }
            "dynamicsJitterHue" | "hueJitter" => {
                self.hue_jitter = self.hue_jitter.or_else(|| val.as_f32());
            }
            "dynamicsJitterSaturation" | "saturationJitter" => {
                self.saturation_jitter = self.saturation_jitter.or_else(|| val.as_f32());
            }
            "dynamicsJitterBrightness" | "brightnessJitter" => {
                self.brightness_jitter = self.brightness_jitter.or_else(|| val.as_f32());
            }
            "textureScale" | "grainScale" | "grainZoom" => {
                self.grain_scale = self.grain_scale.or_else(|| val.as_f32());
            }
            "grainDepth" | "textureDepth" => {
                self.grain_depth = self.grain_depth.or_else(|| val.as_f32());
            }
            "grainMoving" => {
                if self.grain_moving.is_none()
                    && let PlistVal::Bool(b) = val
                {
                    self.grain_moving = Some(*b);
                }
            }
            "shapeInverted" => {
                if self.shape_inverted.is_none()
                    && let PlistVal::Bool(b) = val
                {
                    self.shape_inverted = Some(*b);
                }
            }
            "textureInverted" | "grainInverted" => {
                if self.grain_inverted.is_none()
                    && let PlistVal::Bool(b) = val
                {
                    self.grain_inverted = Some(*b);
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
enum PlistVal {
    Null,
    Bool(#[allow(dead_code)] bool),
    Int(i64),
    Real(f64),
    String(String),
    Uid(usize),
    Array(Vec<PlistVal>),
    Dict(Vec<(String, PlistVal)>),
}

impl PlistVal {
    fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Real(v) => Some(*v as f32),
            Self::Int(i) => Some(*i as f32),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

fn parse_brush_archive(bytes: &[u8]) -> Result<ProcreateProps, BrushIoError> {
    if bytes.starts_with(b"bplist00") {
        let root = parse_bplist(bytes)?;
        let mut props = ProcreateProps::default();
        extract_props_from_plist(&root, &[], &mut props, 0);
        return Ok(props);
    }
    if let Ok(text) = std::str::from_utf8(bytes)
        && text.contains("<plist")
    {
        return parse_xml_plist_props(text);
    }
    Err(BrushIoError::MalformedProcreate(
        "Brush.archive is neither binary bplist00 nor XML plist".to_string(),
    ))
}

fn extract_props_from_plist(
    val: &PlistVal,
    objects: &[PlistVal],
    props: &mut ProcreateProps,
    depth: usize,
) {
    if depth > MAX_PLIST_DEPTH {
        return;
    }
    match val {
        PlistVal::Uid(idx) => {
            if let Some(target) = objects.get(*idx) {
                extract_props_from_plist(target, objects, props, depth + 1);
            }
        }
        PlistVal::Array(items) => {
            for item in items {
                extract_props_from_plist(item, objects, props, depth + 1);
            }
        }
        PlistVal::Dict(pairs) => {
            // Check NSKeyedArchiver `$objects` array first, visiting `$top -> root` UID
            // before sweeping residual `$objects` so root brush name/settings take precedence.
            if let Some((_, PlistVal::Array(objs))) = pairs.iter().find(|(k, _)| k == "$objects") {
                if let Some((_, PlistVal::Dict(top_pairs))) =
                    pairs.iter().find(|(k, _)| k == "$top")
                {
                    for (_, top_val) in top_pairs {
                        if let PlistVal::Uid(root_idx) = top_val
                            && let Some(root_obj) = objs.get(*root_idx)
                        {
                            extract_props_from_plist(root_obj, objs, props, depth + 1);
                        }
                    }
                }
                for obj in objs {
                    extract_props_from_plist(obj, objs, props, depth + 1);
                }
                return;
            }
            for (k, v) in pairs {
                let resolved = match v {
                    PlistVal::Uid(idx) => objects.get(*idx).unwrap_or(v),
                    _ => v,
                };
                props.ingest_key_val(k, resolved);
                if matches!(
                    resolved,
                    PlistVal::Dict(_) | PlistVal::Array(_) | PlistVal::Uid(_)
                ) {
                    extract_props_from_plist(resolved, objects, props, depth + 1);
                }
            }
        }
        _ => {}
    }
}

fn parse_bplist(bytes: &[u8]) -> Result<PlistVal, BrushIoError> {
    if bytes.len() < 40 || !bytes.starts_with(b"bplist00") {
        return Err(BrushIoError::MalformedProcreate(
            "invalid bplist00 header/trailer".to_string(),
        ));
    }
    let trailer = &bytes[bytes.len() - 32..];
    let offset_int_size = usize::from(trailer[6]);
    let object_ref_size = usize::from(trailer[7]);
    let num_objects = u64::from_be_bytes(trailer[8..16].try_into().unwrap_or([0; 8])) as usize;
    let top_object = u64::from_be_bytes(trailer[16..24].try_into().unwrap_or([0; 8])) as usize;
    let offset_table_off =
        u64::from_be_bytes(trailer[24..32].try_into().unwrap_or([0; 8])) as usize;

    let max_table_end = bytes.len().saturating_sub(32);
    let table_bytes = num_objects.checked_mul(offset_int_size).ok_or_else(|| {
        BrushIoError::MalformedProcreate("bplist object table overflow".to_string())
    })?;

    if !(1..=8).contains(&offset_int_size)
        || !(1..=8).contains(&object_ref_size)
        || num_objects == 0
        || num_objects > 1_000_000
        || top_object >= num_objects
        || offset_table_off
            .checked_add(table_bytes)
            .is_none_or(|end| end > max_table_end)
    {
        return Err(BrushIoError::MalformedProcreate(
            "corrupt bplist00 trailer offsets".to_string(),
        ));
    }

    let mut offsets = Vec::with_capacity(num_objects);
    for i in 0..num_objects {
        let start = offset_table_off + i * offset_int_size;
        let off = read_be_uint(&bytes[start..start + offset_int_size]) as usize;
        offsets.push(off);
    }

    parse_bplist_object(bytes, &offsets, object_ref_size, top_object, 0)
}

fn parse_bplist_object(
    bytes: &[u8],
    offsets: &[usize],
    ref_size: usize,
    obj_idx: usize,
    depth: usize,
) -> Result<PlistVal, BrushIoError> {
    if depth > MAX_PLIST_DEPTH {
        return Err(BrushIoError::MalformedProcreate(
            "bplist nesting depth exceeded".to_string(),
        ));
    }
    let off = *offsets.get(obj_idx).ok_or_else(|| {
        BrushIoError::MalformedProcreate("bplist object index out of range".to_string())
    })?;
    let marker = *bytes
        .get(off)
        .ok_or_else(|| BrushIoError::MalformedProcreate("bplist offset EOF".to_string()))?;
    let kind = marker >> 4;
    let info = marker & 0x0F;

    match kind {
        0x0 => match info {
            0x0 | 0xF => Ok(PlistVal::Null),
            0x8 => Ok(PlistVal::Bool(false)),
            0x9 => Ok(PlistVal::Bool(true)),
            _ => Ok(PlistVal::Null),
        },
        0x1 => {
            let nbytes = 1usize << usize::from(info);
            let slice = bytes
                .get(off + 1..off + 1 + nbytes)
                .ok_or_else(|| BrushIoError::MalformedProcreate("truncated bplist int".into()))?;
            let val = if nbytes <= 8 {
                let mut padded = [0u8; 8];
                padded[8 - nbytes..].copy_from_slice(slice);
                i64::from_be_bytes(padded)
            } else {
                0
            };
            Ok(PlistVal::Int(val))
        }
        0x2 => {
            let nbytes = 1usize << usize::from(info);
            let slice = bytes
                .get(off + 1..off + 1 + nbytes)
                .ok_or_else(|| BrushIoError::MalformedProcreate("truncated bplist float".into()))?;
            let v = match nbytes {
                4 => f64::from(f32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])),
                8 => f64::from_be_bytes([
                    slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
                ]),
                _ => 0.0,
            };
            Ok(PlistVal::Real(v))
        }
        0x3 => {
            let slice = bytes
                .get(off + 1..off + 9)
                .ok_or_else(|| BrushIoError::MalformedProcreate("truncated bplist date".into()))?;
            Ok(PlistVal::Real(f64::from_be_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ])))
        }
        0x4 => {
            let (len, hdr) = read_bplist_len(bytes, off, info)?;
            let start = off + hdr;
            if start + len > bytes.len() {
                return Err(BrushIoError::MalformedProcreate(
                    "truncated bplist data".into(),
                ));
            }
            Ok(PlistVal::Null)
        }
        0x5 => {
            let (len, hdr) = read_bplist_len(bytes, off, info)?;
            let slice = bytes
                .get(off + hdr..off + hdr + len)
                .ok_or_else(|| BrushIoError::MalformedProcreate("truncated bplist ASCII".into()))?;
            Ok(PlistVal::String(
                String::from_utf8_lossy(slice).into_owned(),
            ))
        }
        0x6 | 0x7 => {
            let (char_len, hdr) = read_bplist_len(bytes, off, info)?;
            if kind == 0x7 {
                let slice = bytes.get(off + hdr..off + hdr + char_len).ok_or_else(|| {
                    BrushIoError::MalformedProcreate("truncated bplist UTF-8".into())
                })?;
                return Ok(PlistVal::String(
                    String::from_utf8_lossy(slice).into_owned(),
                ));
            }
            let byte_len = char_len * 2;
            let slice = bytes.get(off + hdr..off + hdr + byte_len).ok_or_else(|| {
                BrushIoError::MalformedProcreate("truncated bplist UTF-16".into())
            })?;
            let units: Vec<u16> = slice
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            Ok(PlistVal::String(String::from_utf16_lossy(&units)))
        }
        0x8 => {
            let nbytes = usize::from(info) + 1;
            let slice = bytes
                .get(off + 1..off + 1 + nbytes)
                .ok_or_else(|| BrushIoError::MalformedProcreate("truncated bplist UID".into()))?;
            Ok(PlistVal::Uid(read_be_uint(slice) as usize))
        }
        0xA..=0xC => {
            let (count, hdr) = read_bplist_len(bytes, off, info)?;
            let mut items = Vec::with_capacity(count.min(4096));
            let base = off + hdr;
            for i in 0..count {
                let rs = base + i * ref_size;
                let r_slice = bytes.get(rs..rs + ref_size).ok_or_else(|| {
                    BrushIoError::MalformedProcreate("truncated bplist array ref".into())
                })?;
                let target_idx = read_be_uint(r_slice) as usize;
                items.push(parse_bplist_object(
                    bytes,
                    offsets,
                    ref_size,
                    target_idx,
                    depth + 1,
                )?);
            }
            Ok(PlistVal::Array(items))
        }
        0xD => {
            let (count, hdr) = read_bplist_len(bytes, off, info)?;
            let mut pairs = Vec::with_capacity(count.min(4096));
            let base = off + hdr;
            for i in 0..count {
                let ks = base + i * ref_size;
                let vs = base + (count + i) * ref_size;
                let k_slice = bytes.get(ks..ks + ref_size).ok_or_else(|| {
                    BrushIoError::MalformedProcreate("truncated bplist dict key ref".into())
                })?;
                let v_slice = bytes.get(vs..vs + ref_size).ok_or_else(|| {
                    BrushIoError::MalformedProcreate("truncated bplist dict val ref".into())
                })?;
                let key_obj = parse_bplist_object(
                    bytes,
                    offsets,
                    ref_size,
                    read_be_uint(k_slice) as usize,
                    depth + 1,
                )?;
                let val_obj = parse_bplist_object(
                    bytes,
                    offsets,
                    ref_size,
                    read_be_uint(v_slice) as usize,
                    depth + 1,
                )?;
                let key_str = key_obj.as_str().unwrap_or("").to_string();
                pairs.push((key_str, val_obj));
            }
            Ok(PlistVal::Dict(pairs))
        }
        other => Err(BrushIoError::MalformedProcreate(format!(
            "unsupported bplist object kind 0x{other:X}"
        ))),
    }
}

fn extract_brushset_order(bytes: &[u8]) -> Vec<String> {
    if bytes.starts_with(b"bplist00")
        && let Ok(root) = parse_bplist(bytes)
    {
        let mut out = Vec::new();
        collect_brushset_strings(&root, &mut out);
        return out;
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(s) = rest.find("<string>") {
            rest = &rest[s + 8..];
            if let Some(e) = rest.find("</string>") {
                let candidate = rest[..e].trim();
                if !candidate.is_empty() && !candidate.starts_with('$') {
                    out.push(candidate.to_string());
                }
                rest = &rest[e + 9..];
            } else {
                break;
            }
        }
        return out;
    }
    Vec::new()
}

fn collect_brushset_strings(val: &PlistVal, out: &mut Vec<String>) {
    match val {
        PlistVal::String(s) if !s.is_empty() && !s.starts_with('$') && s != "NSKeyedArchiver" => {
            out.push(s.clone());
        }
        PlistVal::Array(items) => {
            for item in items {
                collect_brushset_strings(item, out);
            }
        }
        PlistVal::Dict(pairs) => {
            if let Some((_, PlistVal::Array(objs))) = pairs.iter().find(|(k, _)| k == "$objects") {
                for obj in objs {
                    if let PlistVal::String(s) = obj
                        && !s.is_empty()
                        && !s.starts_with('$')
                        && s != "NSKeyedArchiver"
                    {
                        out.push(s.clone());
                    }
                }
                return;
            }
            for (k, v) in pairs {
                if k == "brushes" {
                    collect_brushset_strings(v, out);
                }
            }
        }
        _ => {}
    }
}

fn read_bplist_len(bytes: &[u8], off: usize, info: u8) -> Result<(usize, usize), BrushIoError> {
    if info != 0x0F {
        return Ok((usize::from(info), 1));
    }
    let ext = *bytes
        .get(off + 1)
        .ok_or_else(|| BrushIoError::MalformedProcreate("truncated bplist length".into()))?;
    let nbytes = 1usize << usize::from(ext & 0x0F);
    let slice = bytes
        .get(off + 2..off + 2 + nbytes)
        .ok_or_else(|| BrushIoError::MalformedProcreate("truncated bplist int len".into()))?;
    Ok((read_be_uint(slice) as usize, 2 + nbytes))
}

fn read_be_uint(slice: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in slice {
        val = (val << 8) | u64::from(b);
    }
    val
}

fn parse_xml_plist_props(xml: &str) -> Result<ProcreateProps, BrushIoError> {
    let mut props = ProcreateProps::default();
    let mut last_key: Option<String> = None;
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else {
            break;
        };
        let tag = rest[..close].trim();
        rest = &rest[close + 1..];
        if tag == "key" {
            if let Some(end) = rest.find("</key>") {
                last_key = Some(rest[..end].trim().to_string());
                rest = &rest[end + 6..];
            }
        } else if let Some(ref k) = last_key {
            if tag == "string"
                && let Some(end) = rest.find("</string>")
            {
                let v = PlistVal::String(rest[..end].trim().to_string());
                props.ingest_key_val(k, &v);
                rest = &rest[end + 9..];
            } else if tag == "real"
                && let Some(end) = rest.find("</real>")
            {
                if let Ok(num) = rest[..end].trim().parse::<f64>() {
                    props.ingest_key_val(k, &PlistVal::Real(num));
                }
                rest = &rest[end + 7..];
            } else if tag == "integer"
                && let Some(end) = rest.find("</integer>")
            {
                if let Ok(num) = rest[..end].trim().parse::<i64>() {
                    props.ingest_key_val(k, &PlistVal::Int(num));
                }
                rest = &rest[end + 10..];
            } else if tag == "true/" || tag == "true" {
                props.ingest_key_val(k, &PlistVal::Bool(true));
            } else if tag == "false/" || tag == "false" {
                props.ingest_key_val(k, &PlistVal::Bool(false));
            }
        }
    }
    Ok(props)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
                crc = (crc >> 1) ^ mask;
            }
        }
        !crc
    }

    fn build_stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = Vec::new();
        let mut cd = Vec::new();
        for &(name, data) in files {
            let local_off = zip.len() as u32;
            let c = crc32(data);
            let len = data.len() as u32;
            let nlen = name.len() as u16;
            zip.extend_from_slice(b"PK\x03\x04");
            zip.extend_from_slice(&20u16.to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes()); // Store
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(&c.to_le_bytes());
            zip.extend_from_slice(&len.to_le_bytes());
            zip.extend_from_slice(&len.to_le_bytes());
            zip.extend_from_slice(&nlen.to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(name.as_bytes());
            zip.extend_from_slice(data);

            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&c.to_le_bytes());
            cd.extend_from_slice(&len.to_le_bytes());
            cd.extend_from_slice(&len.to_le_bytes());
            cd.extend_from_slice(&nlen.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_off = zip.len() as u32;
        let cd_size = cd.len() as u32;
        zip.extend_from_slice(&cd);

        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
        zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_off.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip
    }

    fn make_grayscale_png(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            writer.write_image_data(pixels).expect("png data");
        }
        out
    }

    #[test]
    fn parses_procreate_brush_zip_with_bplist_shape_and_grain() {
        // Minimal valid bplist00 dictionary at object 0 mapping name, paintSize, plotSpacing, paintWetness.
        let mut bp = b"bplist00".to_vec();
        let mut offsets = Vec::new();

        // Dict with 4 keys: objects[0] = Dict([(1,5), (2,6), (3,7), (4,8)])
        offsets.push(bp.len() as u8);
        bp.push(0xD4); // Dict len 4
        bp.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

        let push_ascii = |buf: &mut Vec<u8>, offs: &mut Vec<u8>, s: &str| {
            offs.push(buf.len() as u8);
            buf.push(0x50 | (s.len() as u8));
            buf.extend_from_slice(s.as_bytes());
        };
        let push_f32 = |buf: &mut Vec<u8>, offs: &mut Vec<u8>, v: f32| {
            offs.push(buf.len() as u8);
            buf.push(0x22); // 4-byte real
            buf.extend_from_slice(&v.to_be_bytes());
        };

        push_ascii(&mut bp, &mut offsets, "name");
        push_ascii(&mut bp, &mut offsets, "paintSize");
        push_ascii(&mut bp, &mut offsets, "plotSpacing");
        push_ascii(&mut bp, &mut offsets, "paintWetness");
        push_ascii(&mut bp, &mut offsets, "Pro Ink");
        push_f32(&mut bp, &mut offsets, 0.5); // 24px radius
        push_f32(&mut bp, &mut offsets, 0.14);
        push_f32(&mut bp, &mut offsets, 0.72);

        let off_table = bp.len() as u64;
        bp.extend_from_slice(&offsets);
        // 32-byte trailer
        bp.extend_from_slice(&[0u8; 6]);
        bp.push(1); // offset_int_size = 1
        bp.push(1); // object_ref_size = 1
        bp.extend_from_slice(&(offsets.len() as u64).to_be_bytes());
        bp.extend_from_slice(&0u64.to_be_bytes()); // top = 0
        bp.extend_from_slice(&off_table.to_be_bytes());

        let shape_png = make_grayscale_png(2, 2, &[255, 128, 64, 0]);
        let grain_png = make_grayscale_png(2, 2, &[200, 150, 100, 50]);

        let zip = build_stored_zip(&[
            ("Brush.archive", &bp),
            ("Shape.png", &shape_png),
            ("Grain.png", &grain_png),
        ]);

        let pack = import_procreate_bytes("MyProcreate", &zip).expect("valid .brush");
        assert_eq!(pack.format, BrushSourceFormat::Procreate);
        assert_eq!(pack.brushes.len(), 1);
        let b = &pack.brushes[0];
        assert_eq!(b.name, "Pro Ink");
        assert!((b.params.radius_px - 24.0).abs() < 1e-4);
        assert!((b.params.spacing_ratio - 0.14).abs() < 1e-4);
        assert!((b.params.wetness - 0.72).abs() < 1e-4);
        assert!(b.tip.is_some());
        assert!(b.texture.is_some());
    }

    #[test]
    fn parses_extracted_procreate_bundle_directory() {
        let dir = std::env::temp_dir().join("procreate_bundle_test.brush");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shape_png = make_grayscale_png(2, 2, &[255, 200, 100, 0]);
        let xml_archive = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>name</key><string>Dir Ink</string>
<key>paintSize</key><real>0.5</real>
</dict></plist>"#;
        std::fs::write(dir.join("Brush.archive"), xml_archive).unwrap();
        std::fs::write(dir.join("Shape.png"), &shape_png).unwrap();

        let pack = crate::import_brush_file(&dir).expect("directory bundle import");
        assert_eq!(pack.brushes.len(), 1);
        assert_eq!(pack.brushes[0].name, "Dir Ink");
        assert!(pack.brushes[0].tip.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_procreate_zip() {
        let err = import_procreate_bytes("bad", b"not a zip").expect_err("must fail");
        assert!(matches!(err, BrushIoError::MalformedProcreate(_)));
    }

    #[test]
    fn procreate_reset_archive_inverted_shape_and_dry_charge_work() {
        let shape_png = make_grayscale_png(2, 2, &[255, 0, 255, 0]);
        let plist_b = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>name</key><string>Charcoal B</string>
<key>paintSize</key><real>0.4</real>
<key>paintCharge</key><real>0.0</real>
<key>paintWetness</key><real>0.0</real>
<key>shapeInverted</key><true/>
</dict></plist>"#;
        let plist_a = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>name</key><string>Dry Pen A</string>
<key>paintSize</key><real>0.5</real>
</dict></plist>"#;
        let brushset_plist = br#"<plist><dict><key>brushes</key><array><string>b2</string><string>b1</string></array></dict></plist>"#;

        let zip = build_stored_zip(&[
            ("brushset.plist", brushset_plist),
            ("b1/Brush.archive", plist_a),
            ("b2/Reset.archive", plist_b),
            ("b2/Shape.png", &shape_png),
        ]);

        let pack = import_procreate_bytes("Set", &zip).expect("valid brushset");
        assert_eq!(pack.brushes.len(), 2);
        assert_eq!(pack.brushes[0].name, "Charcoal B");
        assert_eq!(pack.brushes[1].name, "Dry Pen A");
        // Dry brush with paintCharge=0.0 must not deplete paint remaining.
        assert_eq!(pack.brushes[0].params.depletion_rate, 0.0);
        let tip = pack.brushes[0].tip.as_ref().expect("shapeInverted bitmap");
        assert!(tip.alpha[0] < 0.01 && tip.alpha[1] > 0.99);
    }

    #[test]
    fn procreate_zip_and_plist_corruption_sweep_never_panics() {
        let shape_png = make_grayscale_png(2, 2, &[255, 0, 128, 64]);
        let plist = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>name</key><string>Corrupt Test</string>
<key>paintSize</key><real>0.5</real>
</dict></plist>"#;
        let zip = build_stored_zip(&[("Brush.archive", plist), ("Shape.png", &shape_png)]);

        for cut in (0..zip.len()).step_by(7) {
            let res = import_procreate_bytes("trunc", &zip[..cut]);
            if cut < 48 {
                assert!(res.is_err());
            }
        }
        for pos in (0..zip.len()).step_by(5) {
            let mut m = zip.clone();
            m[pos] ^= 0x7F;
            let _ = import_procreate_bytes("corrupt", &m);
        }
    }

    #[test]
    fn export_procreate_brushset_deduplicates_identical_uuids() {
        let a = ImportedBrush {
            name: "Brush Alpha".to_string(),
            uuid: Some("same-uuid".to_string()),
            params: BrushPresetParams::default(),
            dynamics: BrushDynamics::for_format(BrushSourceFormat::Procreate),
            tip: None,
            texture: None,
        };
        let b = ImportedBrush {
            name: "Brush Beta".to_string(),
            uuid: Some("same-uuid".to_string()),
            params: BrushPresetParams::default(),
            dynamics: BrushDynamics::for_format(BrushSourceFormat::Procreate),
            tip: None,
            texture: None,
        };

        let zip = export_procreate_brushset_bytes("Dupes", &[a, b]).expect("export brushset");
        let pack = import_procreate_bytes("Dupes", &zip).expect("reimport brushset");
        assert_eq!(pack.brushes.len(), 2);
        let mut names: Vec<&str> = pack.brushes.iter().map(|br| br.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, vec!["Brush Alpha", "Brush Beta"]);
    }
}
