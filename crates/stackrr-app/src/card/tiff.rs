//! A small lazy TIFF reader: seeks to the entries asked for instead of reading the file. Takes the
//! magic numbers of TIFF-based raws (ORF, RW2) and offsets relative to a base, as maker notes use.

use anyhow::{Result, bail};
use std::io::{Read, Seek, SeekFrom};

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub tag: u16,
    pub kind: u16,
    pub count: u32,
    /// The value itself when it fits in four bytes, else its offset.
    raw: [u8; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Ascii(String),
    Unsigned(Vec<u32>),
    Signed(Vec<i32>),
    Rational(Vec<(u32, u32)>),
    SRational(Vec<(i32, i32)>),
    Bytes(Vec<u8>),
}

impl Value {
    pub fn first_f64(&self) -> Option<f64> {
        match self {
            Value::Unsigned(v) => v.first().map(|&x| x as f64),
            Value::Signed(v) => v.first().map(|&x| x as f64),
            Value::Rational(v) => v.first().filter(|r| r.1 != 0).map(|r| r.0 as f64 / r.1 as f64),
            Value::SRational(v) => v.first().filter(|r| r.1 != 0).map(|r| r.0 as f64 / r.1 as f64),
            Value::Bytes(v) => v.first().map(|&x| x as f64),
            Value::Ascii(s) => s.trim().parse().ok(),
        }
    }

    pub fn text(&self) -> Option<String> {
        match self {
            Value::Ascii(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
            _ => None,
        }
    }

    /// A short form for JSON: numbers as numbers, text as text, long byte blobs left out.
    pub fn json(&self) -> serde_json::Value {
        use serde_json::json;
        let one = |v: Vec<serde_json::Value>| if v.len() == 1 { v.into_iter().next().unwrap() } else { json!(v) };
        match self {
            Value::Ascii(s) => json!(s.trim()),
            Value::Unsigned(v) if v.len() <= 16 => one(v.iter().map(|x| json!(x)).collect()),
            Value::Signed(v) if v.len() <= 16 => one(v.iter().map(|x| json!(x)).collect()),
            Value::Rational(v) if v.len() <= 8 => one(v.iter().map(|r| json!(if r.1 == 0 { 0.0 } else { r.0 as f64 / r.1 as f64 })).collect()),
            Value::SRational(v) if v.len() <= 8 => one(v.iter().map(|r| json!(if r.1 == 0 { 0.0 } else { r.0 as f64 / r.1 as f64 })).collect()),
            Value::Bytes(v) if v.len() <= 16 => one(v.iter().map(|x| json!(x)).collect()),
            Value::Unsigned(v) => json!(format!("{} numbers", v.len())),
            Value::Signed(v) => json!(format!("{} numbers", v.len())),
            Value::Rational(v) => json!(format!("{} numbers", v.len())),
            Value::SRational(v) => json!(format!("{} numbers", v.len())),
            Value::Bytes(v) => json!(format!("{} bytes", v.len())),
        }
    }
}

pub struct Tiff<R> {
    r: R,
    le: bool,
    /// Where offsets count from.
    pub base: u64,
}

/// Values longer than this are not read: previews, maker-note blobs.
const MAX_VALUE: usize = 1 << 16;

impl<R: Read + Seek> Tiff<R> {
    /// A TIFF structure whose header starts at `base`, with the offset of its first IFD.
    pub fn open(mut r: R, base: u64) -> Result<(Self, u64)> {
        let mut h = [0u8; 8];
        r.seek(SeekFrom::Start(base))?;
        r.read_exact(&mut h)?;
        let le = match &h[..2] {
            b"II" => true,
            b"MM" => false,
            _ => bail!("not a TIFF structure"),
        };
        let t = Self { r, le, base };
        let ifd = t.u32(&h[4..8]) as u64;
        Ok((t, ifd))
    }

    /// A structure without a header of its own (maker notes) in the byte order `le`.
    pub fn with_order(r: R, le: bool, base: u64) -> Self {
        Self { r, le, base }
    }

    pub fn little_endian(&self) -> bool {
        self.le
    }

    pub fn into_inner(self) -> R {
        self.r
    }

    fn u16(&self, b: &[u8]) -> u16 {
        if self.le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) }
    }

    fn u32(&self, b: &[u8]) -> u32 {
        if self.le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) }
    }

    pub fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut v = vec![0u8; len];
        self.r.seek(SeekFrom::Start(self.base + offset))?;
        self.r.read_exact(&mut v)?;
        Ok(v)
    }

    /// The entries of the IFD at `offset` and the offset of the next IFD (0 at the end).
    pub fn ifd(&mut self, offset: u64) -> Result<(Vec<Entry>, u64)> {
        let n = self.read_at(offset, 2)?;
        let n = self.u16(&n) as usize;
        if n == 0 || n > 4096 {
            bail!("implausible IFD with {n} entries");
        }
        let b = self.read_at(offset + 2, n * 12 + 4)?;
        let entries = b[..n * 12]
            .chunks(12)
            .map(|e| Entry { tag: self.u16(&e[0..2]), kind: self.u16(&e[2..4]), count: self.u32(&e[4..8]), raw: [e[8], e[9], e[10], e[11]] })
            .collect();
        Ok((entries, self.u32(&b[n * 12..]) as u64))
    }

    /// The offset an entry points to, for sub-IFDs and blobs.
    pub fn offset(&self, e: &Entry) -> u64 {
        self.u32(&e.raw) as u64
    }

    fn size(kind: u16) -> usize {
        match kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 => 8,
            _ => 1,
        }
    }

    /// The bytes of an entry's value, `None` for values too long to bother.
    pub fn bytes(&mut self, e: &Entry) -> Result<Option<Vec<u8>>> {
        let len = Self::size(e.kind) * e.count as usize;
        if len > MAX_VALUE {
            return Ok(None);
        }
        if len <= 4 {
            return Ok(Some(e.raw[..len].to_vec()));
        }
        let at = self.offset(e);
        self.read_at(at, len).map(Some)
    }

    pub fn value(&mut self, e: &Entry) -> Result<Option<Value>> {
        let Some(b) = self.bytes(e)? else { return Ok(None) };
        let le = self.le;
        let u16s = |b: &[u8]| -> Vec<u32> {
            b.chunks(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) } as u32).collect()
        };
        let u32s = |b: &[u8]| -> Vec<u32> {
            b.chunks(4)
                .map(|c| if le { u32::from_le_bytes([c[0], c[1], c[2], c[3]]) } else { u32::from_be_bytes([c[0], c[1], c[2], c[3]]) })
                .collect()
        };
        Ok(Some(match e.kind {
            2 => Value::Ascii(String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or(&[])).into_owned()),
            1 | 7 => Value::Bytes(b),
            6 => Value::Signed(b.iter().map(|&x| x as i8 as i32).collect()),
            3 => Value::Unsigned(u16s(&b)),
            8 => Value::Signed(u16s(&b).into_iter().map(|x| x as u16 as i16 as i32).collect()),
            4 | 13 => Value::Unsigned(u32s(&b)),
            9 => Value::Signed(u32s(&b).into_iter().map(|x| x as i32).collect()),
            5 => Value::Rational(u32s(&b).chunks(2).map(|c| (c[0], c[1])).collect()),
            10 => Value::SRational(u32s(&b).chunks(2).map(|c| (c[0] as i32, c[1] as i32)).collect()),
            _ => Value::Bytes(b),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A little TIFF: IFD0 with Make and a SHORT, plus an ORF-style magic.
    fn sample(magic: &[u8; 2]) -> Vec<u8> {
        let mut v = b"II".to_vec();
        v.extend_from_slice(magic);
        v.extend_from_slice(&8u32.to_le_bytes());
        v.extend_from_slice(&2u16.to_le_bytes());
        // Make, ASCII, 8 bytes at offset 38
        v.extend_from_slice(&0x010fu16.to_le_bytes());
        v.extend_from_slice(&2u16.to_le_bytes());
        v.extend_from_slice(&8u32.to_le_bytes());
        v.extend_from_slice(&38u32.to_le_bytes());
        // Orientation, SHORT 6, inline
        v.extend_from_slice(&0x0112u16.to_le_bytes());
        v.extend_from_slice(&3u16.to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&[6, 0, 0, 0]);
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(b"OLYMPUS\0");
        v
    }

    #[test]
    fn reads_tiff_and_orf_headers() {
        for magic in [&[0x2a, 0], b"RO"] {
            let (mut t, ifd) = Tiff::open(Cursor::new(sample(magic)), 0).unwrap();
            let (entries, next) = t.ifd(ifd).unwrap();
            assert_eq!(next, 0);
            assert_eq!(t.value(&entries[0]).unwrap().unwrap().text().as_deref(), Some("OLYMPUS"));
            assert_eq!(t.value(&entries[1]).unwrap(), Some(Value::Unsigned(vec![6])));
        }
    }
}
