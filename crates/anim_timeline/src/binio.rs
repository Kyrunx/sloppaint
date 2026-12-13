//! Shared bounds-checked little-endian binary reader/writer primitives and
//! parent-directory write helper used by `.slop` v1, `.slop` v2, `.3dslop`,
//! and Aseprite codecs.

use std::path::Path;

use paint_pigment::LinearRgba;

use crate::error::AnimError;

/// Writes `bytes` to `path`, creating any non-empty parent directories first.
pub(crate) fn write_file_ensuring_parent(path: &Path, bytes: &[u8]) -> Result<(), AnimError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

pub(crate) fn write_u8(w: &mut Vec<u8>, v: u8) {
    w.push(v);
}

#[cfg(test)]
pub(crate) fn write_u16(w: &mut Vec<u8>, v: u16) {
    w.extend_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
pub(crate) fn write_i16(w: &mut Vec<u8>, v: i16) {
    w.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_u32(w: &mut Vec<u8>, v: u32) {
    w.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_i32(w: &mut Vec<u8>, v: i32) {
    w.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_u64(w: &mut Vec<u8>, v: u64) {
    w.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_f32(w: &mut Vec<u8>, v: f32) {
    w.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_str(w: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    write_u32(w, b.len() as u32);
    w.extend_from_slice(b);
}

pub(crate) fn write_rgba(w: &mut Vec<u8>, c: LinearRgba) {
    write_f32(w, c.r);
    write_f32(w, c.g);
    write_f32(w, c.b);
    write_f32(w, c.a);
}

pub(crate) fn write_opt_range(w: &mut Vec<u8>, r: Option<(u32, u32)>) {
    match r {
        Some((s, e)) => {
            write_u8(w, 1);
            write_u32(w, s);
            write_u32(w, e);
        }
        None => write_u8(w, 0),
    }
}

/// Bounds-checked cursor over a little-endian byte buffer with parameterized error construction.
pub(crate) struct BinReader<'a, E> {
    data: &'a [u8],
    pub(crate) pos: usize,
    section: &'static str,
    on_overflow: fn(&'static str) -> E,
    on_eof: fn(&'static str) -> E,
}

impl<'a> BinReader<'a, AnimError> {
    pub(crate) const fn for_section(data: &'a [u8], section: &'static str) -> Self {
        Self::with_errors(
            data,
            section,
            |sec| AnimError::CorruptData {
                section: sec,
                reason: "offset overflow",
            },
            |sec| AnimError::CorruptData {
                section: sec,
                reason: "unexpected EOF",
            },
        )
    }

    pub(crate) const fn aseprite(data: &'a [u8]) -> Self {
        Self::with_errors(
            data,
            "Aseprite",
            |_| AnimError::AsepriteParse("offset overflow".to_string()),
            |_| AnimError::AsepriteParse("unexpected end of Aseprite binary stream".to_string()),
        )
    }

    /// Reads an item count (`u32`) and fails with [`AnimError::CorruptData`] if it exceeds `limit`.
    pub(crate) fn read_checked_count(&mut self, limit: usize) -> Result<usize, AnimError> {
        let count = self.read_u32()? as usize;
        if count > limit {
            return Err(AnimError::CorruptData {
                section: self.section,
                reason: "element count exceeds safety limit",
            });
        }
        Ok(count)
    }
}

impl<'a, E> BinReader<'a, E> {
    pub(crate) const fn with_errors(
        data: &'a [u8],
        section: &'static str,
        on_overflow: fn(&'static str) -> E,
        on_eof: fn(&'static str) -> E,
    ) -> Self {
        Self {
            data,
            pos: 0,
            section,
            on_overflow,
            on_eof,
        }
    }

    pub(crate) const fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub(crate) fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], E> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| (self.on_overflow)(self.section))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| (self.on_eof)(self.section))?;
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8, E> {
        Ok(self.read_bytes(1)?[0])
    }

    pub(crate) fn read_u16(&mut self) -> Result<u16, E> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub(crate) fn read_i16(&mut self) -> Result<i16, E> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    pub(crate) fn read_u32(&mut self) -> Result<u32, E> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn read_i32(&mut self) -> Result<i32, E> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn read_u64(&mut self) -> Result<u64, E> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub(crate) fn read_f32(&mut self) -> Result<f32, E> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn read_str(&mut self) -> Result<String, E> {
        let len = self.read_u32()? as usize;
        let b = self.read_bytes(len)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }

    pub(crate) fn read_str_u16(&mut self) -> Result<String, E> {
        let len = usize::from(self.read_u16()?);
        let b = self.read_bytes(len)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }

    pub(crate) fn read_rgba(&mut self) -> Result<LinearRgba, E> {
        Ok(LinearRgba {
            r: self.read_f32()?,
            g: self.read_f32()?,
            b: self.read_f32()?,
            a: self.read_f32()?,
        })
    }

    pub(crate) fn read_opt_range(&mut self) -> Result<Option<(u32, u32)>, E> {
        if self.read_u8()? == 0 {
            Ok(None)
        } else {
            Ok(Some((self.read_u32()?, self.read_u32()?)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binio_round_trips_all_primitives_and_rejects_truncation_or_overread() {
        let mut buf = Vec::new();
        write_u8(&mut buf, 0xAB);
        write_u16(&mut buf, 0xBEEF);
        write_i16(&mut buf, -12345);
        write_u32(&mut buf, 0x1234_5678);
        write_i32(&mut buf, -987_654_321);
        write_u64(&mut buf, 0xCAFE_BABE_DEAD_F00D);
        write_f32(&mut buf, 3.25);
        write_str(&mut buf, "hello-codec");
        let rgba = LinearRgba {
            r: 0.1,
            g: 0.2,
            b: 0.3,
            a: 0.4,
        };
        write_rgba(&mut buf, rgba);
        write_opt_range(&mut buf, None);
        write_opt_range(&mut buf, Some((2, 9)));

        let mut r = BinReader::for_section(&buf, "test");
        assert_eq!(r.remaining(), buf.len());
        assert_eq!(r.read_u8().unwrap(), 0xAB);
        assert_eq!(r.read_u16().unwrap(), 0xBEEF);
        assert_eq!(r.read_i16().unwrap(), -12345);
        assert_eq!(r.read_u32().unwrap(), 0x1234_5678);
        assert_eq!(r.read_i32().unwrap(), -987_654_321);
        assert_eq!(r.read_u64().unwrap(), 0xCAFE_BABE_DEAD_F00D);
        assert_eq!(r.read_f32().unwrap(), 3.25);
        assert_eq!(r.read_str().unwrap(), "hello-codec");
        assert_eq!(r.read_rgba().unwrap(), rgba);
        assert_eq!(r.read_opt_range().unwrap(), None);
        assert_eq!(r.read_opt_range().unwrap(), Some((2, 9)));
        assert_eq!(r.remaining(), 0);
        assert!(matches!(
            r.read_u8(),
            Err(AnimError::CorruptData {
                section: "test",
                ..
            })
        ));

        // Exhaustive truncation sweep: every prefix fails cleanly before end of stream.
        for cut in 0..buf.len() {
            let mut tr = BinReader::for_section(&buf[..cut], "trunc");
            let res = (|| -> Result<(), AnimError> {
                let _ = tr.read_u8()?;
                let _ = tr.read_u16()?;
                let _ = tr.read_i16()?;
                let _ = tr.read_u32()?;
                let _ = tr.read_i32()?;
                let _ = tr.read_u64()?;
                let _ = tr.read_f32()?;
                let _ = tr.read_str()?;
                let _ = tr.read_rgba()?;
                let _ = tr.read_opt_range()?;
                let _ = tr.read_opt_range()?;
                Ok(())
            })();
            assert!(
                matches!(
                    res,
                    Err(AnimError::CorruptData {
                        section: "trunc",
                        ..
                    })
                ),
                "prefix len {cut} unexpectedly succeeded"
            );
        }

        // Checked count rejects counts above cap instead of silently truncating.
        let big = 500u32.to_le_bytes();
        let mut r_big = BinReader::for_section(&big, "hdr");
        assert!(matches!(
            r_big.read_checked_count(100),
            Err(AnimError::CorruptData { section: "hdr", .. })
        ));

        // Overread / overflow inside string length prefix.
        let over = [0xFF, 0xFF, 0xFF, 0xFF, 0x01];
        let mut r_over = BinReader::for_section(&over, "str");
        assert!(matches!(
            r_over.read_str(),
            Err(AnimError::CorruptData { section: "str", .. })
        ));
    }
}
