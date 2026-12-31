//! What a raw file is, read from its TIFF structure without rawler: a DNG of mosaic or of linear
//! data, or a broken file rawler can't be given. Every read is bounded, because rawler's own
//! reader allocates whatever a broken count asks for, up to gigabytes.

use anyhow::{Result, bail};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const NEW_SUBFILE_TYPE: u16 = 254;
const COMPRESSION: u16 = 259;
const PHOTOMETRIC: u16 = 262;
const STRIP_OFFSETS: u16 = 273;
const STRIP_BYTE_COUNTS: u16 = 279;
const TILE_OFFSETS: u16 = 324;
const TILE_BYTE_COUNTS: u16 = 325;
const SUB_IFDS: u16 = 330;
const DNG_VERSION: u16 = 50706;

/// Compressions rawler's DNG decoder takes for raw data: none, lossless JPEG, deflate, lossy JPEG
/// and JPEG XL.
const RAW_COMPRESSIONS: [u32; 5] = [1, 7, 8, 34892, 52546];

/// An IFD entry: tag, type, count, the 4-byte value field and where that field is in the file.
type Entry = (u16, u16, u32, [u8; 4], u64);

/// A TIFF-based file read a few bytes at a time.
struct Tiff<R> {
    r: R,
    le: bool,
    /// Offset of IFD 0.
    first: u32,
}

impl<R: Read + Seek> Tiff<R> {
    fn open(r: R) -> Option<Self> {
        let mut t = Tiff { r, le: false, first: 0 };
        let head = t.bytes(0, 8)?;
        t.le = match &head[..2] {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        t.first = t.int(&head[4..8]);
        Some(t)
    }

    fn bytes(&mut self, at: u64, n: usize) -> Option<Vec<u8>> {
        let mut b = vec![0; n];
        self.r.seek(SeekFrom::Start(at)).ok()?;
        self.r.read_exact(&mut b).ok()?;
        Some(b)
    }

    /// Up to `n` bytes at `at`, fewer where the file ends.
    fn some_bytes(&mut self, at: u64, n: usize) -> Option<Vec<u8>> {
        self.r.seek(SeekFrom::Start(at)).ok()?;
        let mut b = Vec::new();
        (&mut self.r).take(n as u64).read_to_end(&mut b).ok()?;
        Some(b)
    }

    fn int(&self, b: &[u8]) -> u32 {
        let f = |v: u32, &x: &u8| v << 8 | x as u32;
        if self.le { b.iter().rev().fold(0, f) } else { b.iter().fold(0, f) }
    }

    /// The entries of the IFD at `at` as rawler reads them, 4096 at most and as many as the file
    /// holds, and the offset of the next IFD, 0 where the file ends first.
    fn ifd(&mut self, at: u32) -> Option<(Vec<Entry>, u32)> {
        let count = self.bytes(at as u64, 2)?;
        let n = (self.int(&count) as usize).min(4096);
        let b = self.some_bytes(at as u64 + 2, n * 12 + 4)?;
        let k = (b.len() / 12).min(n);
        let entries = b[..k * 12]
            .as_chunks::<12>()
            .0
            .iter()
            .enumerate()
            .map(|(k, e)| {
                let field = at as u64 + 2 + 12 * k as u64 + 8;
                (self.int(&e[0..2]) as u16, self.int(&e[2..4]) as u16, self.int(&e[4..8]), [e[8], e[9], e[10], e[11]], field)
            })
            .collect();
        let next = b.get(n * 12..n * 12 + 4).map_or(0, |v| self.int(v));
        Some((entries, next))
    }

    /// The first number of a BYTE, SHORT, LONG or IFD entry.
    fn number(&self, (_, typ, count, value, _): &Entry) -> Option<u32> {
        match (*typ, *count) {
            (_, 0) => None,
            (1, _) => Some(value[0] as u32),
            (3, _) => Some(self.int(&value[..2])),
            (4 | 13, _) => Some(self.int(value)),
            _ => None,
        }
    }

    /// All numbers of a SHORT or LONG entry, none where the file ends first.
    fn numbers(&mut self, e: &Entry) -> Vec<u32> {
        let size = match e.1 {
            3 => 2,
            4 => 4,
            _ => return Vec::new(),
        };
        let at = if data_size(e) <= 4 { e.4 } else { self.int(&e.3) as u64 };
        self.some_bytes(at, e.2 as usize * size).map(|b| b.chunks_exact(size).map(|v| self.int(v)).collect()).unwrap_or_default()
    }

    /// The SubIFD offsets of an entry, at most 16.
    fn offsets(&mut self, e: &Entry) -> Vec<u32> {
        match (e.1, e.2) {
            (4 | 13, 1) => vec![self.int(&e.3)],
            (4 | 13, n) => {
                let at = self.int(&e.3) as u64;
                self.bytes(at, n.min(16) as usize * 4).map(|b| b.as_chunks::<4>().0.iter().map(|o| self.int(o)).collect()).unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }
}

/// Bytes of an entry's data as rawler counts them: types it doesn't know as bytes.
fn data_size((_, typ, count, ..): &Entry) -> u64 {
    let size = match typ {
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 => 8,
        _ => 1,
    };
    *count as u64 * size
}

/// The IFDs rawler reads below a chain IFD's entry `e`, one level down: all offsets of a LONG
/// list, one IFD at the data of an UNDEFINED entry, one at the first byte of an unknown type's data.
/// `None` for a list of more than 64, nothing for data the file doesn't hold.
fn pointed<R: Read + Seek>(t: &mut Tiff<R>, e: &Entry) -> Option<Vec<u32>> {
    let (_, typ, count, value, field) = *e;
    let data = if data_size(e) <= 4 { field } else { t.int(&value) as u64 };
    Some(match typ {
        4 if count > 64 => return None,
        4 if count == 1 => vec![t.int(&value)],
        4 => t.bytes(data, count as usize * 4).map(|b| b.as_chunks::<4>().0.iter().map(|o| t.int(o)).collect()).unwrap_or_default(),
        7 => vec![data as u32],
        0 | 13.. if count > 0 => t.bytes(data, 1).map(|b| vec![b[0] as u32]).unwrap_or_default(),
        _ => Vec::new(),
    })
}

/// Why rawler can't be given a TIFF-based file (most raws), `None` when it can. rawler follows
/// a looping IFD chain forever, and allocates each entry's data in full before reading it, so a
/// single broken count costs gigabytes: an entry larger than the file, entries adding up to more
/// than twice the file, or an IFD pointer listing more than 64 IFDs. Checks the IFDs rawler reads
/// before decoding: the chain, and one level below SubIFDs, Exif, GPS and ICC entries.
pub(crate) fn broken(buf: &[u8]) -> Option<&'static str> {
    const POINTERS: [u16; 4] = [SUB_IFDS, 34665, 34853, 34675];
    let len = buf.len() as u64;
    let mut t = Tiff::open(std::io::Cursor::new(buf))?;
    let mut seen = HashSet::new();
    let mut total = 0u64;
    let mut too_much = |entries: &[Entry]| {
        entries.iter().any(|e| {
            let size = data_size(e);
            total += size;
            size > len || total > 2 * len + (1 << 20)
        })
    };
    let mut next = t.first;
    while next != 0 {
        if !seen.insert(next) {
            return Some("its image directory loops");
        }
        let (entries, after) = t.ifd(next)?;
        if too_much(&entries) {
            return Some("a tag asks for more data than the file holds");
        }
        for e in entries.iter().filter(|e| POINTERS.contains(&e.0)) {
            let Some(offsets) = pointed(&mut t, e) else { return Some("it lists too many sub images") };
            for o in offsets {
                if let Some((sub, _)) = t.ifd(o)
                    && too_much(&sub)
                {
                    return Some("a tag asks for more data than the file holds");
                }
            }
        }
        next = after;
    }
    None
}

/// Whether a TIFF-based file ends before the image data it lists, as an incomplete copy does. For
/// files [`broken`] accepts.
pub(crate) fn cut_short(buf: &[u8]) -> bool {
    let Some(mut t) = Tiff::open(std::io::Cursor::new(buf)) else { return false };
    let mut next = t.first;
    let mut seen = HashSet::new();
    while next != 0 && seen.insert(next) {
        let Some((entries, after)) = t.ifd(next) else { return true };
        let subs: Vec<u32> = entries.iter().filter(|e| e.0 == SUB_IFDS).flat_map(|e| t.offsets(e)).collect();
        let mut ifds = vec![entries];
        for o in subs {
            let Some((sub, _)) = t.ifd(o) else { return true };
            ifds.push(sub);
        }
        for entries in ifds {
            for (offsets, counts) in [(STRIP_OFFSETS, STRIP_BYTE_COUNTS), (TILE_OFFSETS, TILE_BYTE_COUNTS)] {
                let mut list = |tag: u16| entries.iter().find(|e| e.0 == tag).map(|e| t.numbers(e)).unwrap_or_default();
                let (offsets, counts) = (list(offsets), list(counts));
                // Special case: Panasonic and Leica have u32::MAX here, their offset is in a tag of their own
                if offsets.iter().zip(&counts).any(|(&o, &n)| o != u32::MAX && o as u64 + n as u64 > buf.len() as u64) {
                    return true;
                }
            }
        }
        next = after;
    }
    false
}

/// PhotometricInterpretation of the raw data of a DNG, `None` for other files. The IFD is the one
/// rawler's DNG decoder takes (`DngDecoder::get_raw_ifd` in rawler 0.8): the first full-resolution
/// one with a raw compression, each IFD of the chain before its SubIFDs.
fn raw_photometric<R: Read + Seek>(r: R) -> Option<u32> {
    let mut t = Tiff::open(r)?;
    let mut next = t.first;
    let mut seen = HashSet::new();
    let mut dng = false;
    while next != 0 && seen.insert(next) && seen.len() <= 32 {
        let (entries, after) = t.ifd(next)?;
        dng |= entries.iter().any(|e| e.0 == DNG_VERSION);
        let subs: Vec<u32> = entries.iter().filter(|e| e.0 == SUB_IFDS).flat_map(|e| t.offsets(e)).collect();
        let mut ifds = vec![entries];
        ifds.extend(subs.into_iter().filter_map(|o| t.ifd(o).map(|i| i.0)));
        for entries in ifds {
            let tag = |tag: u16| entries.iter().find(|e| e.0 == tag).and_then(|e| t.number(e));
            let reduced = tag(NEW_SUBFILE_TYPE).is_some_and(|v| v & 1 != 0);
            if !reduced && tag(COMPRESSION).is_some_and(|c| RAW_COMPRESSIONS.contains(&c)) {
                return dng.then(|| tag(PHOTOMETRIC)).flatten();
            }
        }
        next = after;
    }
    None
}

pub(crate) fn has_dng_extension(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))
}

/// Whether `path` is a DNG of LinearRaw data (Apple ProRAW, Samsung): demosaiced RGB, which
/// stacks as images.
pub fn is_linear_dng(path: &Path) -> bool {
    const LINEAR_RAW: u32 = 34892;
    std::fs::File::open(path).ok().and_then(|f| raw_photometric(std::io::BufReader::new(f))) == Some(LINEAR_RAW)
}

/// Whether `path` stacks as a raw in the CFA domain: a raw file other than a linear DNG.
pub fn is_mosaic_raw(path: &Path) -> bool {
    stackrr_io::is_raw_path(path) && !(has_dng_extension(path) && is_linear_dng(path))
}

/// Whether the raws `files` are linear DNGs, which stack as images. An error if only some are.
pub fn linear_dngs(files: &[PathBuf]) -> Result<bool> {
    let linear = files.iter().filter(|f| has_dng_extension(f) && is_linear_dng(f)).count();
    if linear > 0 && linear < files.len() {
        bail!("linear DNGs and other raws can't be mixed in one stack");
    }
    Ok(linear > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testraw;

    const SUB: u32 = 0xfff0_0000;

    /// A little-endian DNG of `ifds` as (tag, LONG) entries, where `SUB + i` stands for the offset
    /// of IFD `i`. Only IFD 0 is in the chain.
    fn tiff(ifds: &[&[(u16, u32)]]) -> Vec<u8> {
        let mut offsets = Vec::new();
        let mut at = 8;
        for ifd in ifds {
            offsets.push(at);
            at += 2 + 12 * ifd.len() as u32 + 4;
        }
        let mut v = b"II*\0".to_vec();
        v.extend(8u32.to_le_bytes());
        for ifd in ifds {
            v.extend((ifd.len() as u16).to_le_bytes());
            for &(tag, value) in *ifd {
                let value = if value >= SUB { offsets[(value - SUB) as usize] } else { value };
                v.extend(tag.to_le_bytes());
                v.extend(4u16.to_le_bytes());
                v.extend(1u32.to_le_bytes());
                v.extend(value.to_le_bytes());
            }
            v.extend(0u32.to_le_bytes());
        }
        v
    }

    #[test]
    fn the_raw_ifd_is_found_like_rawler_finds_it() {
        let photometric = |ifds: &[&[(u16, u32)]]| raw_photometric(std::io::Cursor::new(tiff(ifds)));
        let preview: &[(u16, u32)] = &[(50706, 1), (254, 1), (259, 7), (262, 6), (330, SUB + 1)];
        // Apple: a preview in IFD 0, the raw in a SubIFD
        assert_eq!(photometric(&[preview, &[(254, 0), (259, 7), (262, 34892)]]), Some(34892));
        assert_eq!(photometric(&[preview, &[(254, 0), (259, 7), (262, 32803)]]), Some(32803));
        // Samsung: the raw in IFD 0
        let samsung: &[(u16, u32)] = &[(50706, 1), (254, 0), (259, 7), (262, 34892), (330, SUB + 1)];
        assert_eq!(photometric(&[samsung, &[(254, 1), (259, 7), (262, 6)]]), Some(34892));
        // no DNG, reduced resolution only, an IFD that is its own SubIFD, not a TIFF
        assert_eq!(photometric(&[&[(254, 0), (259, 7), (262, 34892)]]), None);
        assert_eq!(photometric(&[&[(50706, 1), (254, 1), (259, 7), (262, 34892)]]), None);
        assert_eq!(photometric(&[&[(50706, 1), (330, SUB)]]), None);
        assert_eq!(raw_photometric(std::io::Cursor::new(b"not a TIFF".to_vec())), None);
    }

    /// DNGs written by stackrr's own writer, told apart by their IFDs alone.
    #[test]
    fn linear_dngs_are_told_from_mosaics() {
        let dir = testraw::temp_dir("kinds");
        let (linear, mosaic, text) = (dir.join("linear.dng"), dir.join("mosaic.DNG"), dir.join("text.dng"));
        testraw::write_dng(&linear, &testraw::linear(32, 24, vec![4000; 32 * 24 * 3]));
        testraw::write_dng(&mosaic, &testraw::bayer(32, 24, vec![4000; 32 * 24]));
        std::fs::write(&text, "not a DNG").unwrap();
        assert!(is_linear_dng(&linear) && !is_mosaic_raw(&linear));
        assert!(!is_linear_dng(&mosaic) && is_mosaic_raw(&mosaic));
        assert!(!is_linear_dng(&text) && is_mosaic_raw(&text));
        assert!(linear_dngs(&[linear.clone(), linear.clone()]).unwrap());
        assert!(!linear_dngs(&[mosaic.clone(), text.clone()]).unwrap());
        assert!(linear_dngs(&[mosaic.clone(), linear.clone()]).is_err());
        let f = crate::decode(&linear).unwrap();
        assert_eq!((f.image.cpp, f.image.width, f.image.height), (3, 32, 24));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Counts rawler would allocate gigabytes for are refused before rawler.
    #[test]
    fn counts_beyond_the_file_are_refused() {
        let dir = testraw::temp_dir("counts");
        let p = dir.join("ok.dng");
        testraw::write_dng(&p, &testraw::bayer(32, 24, vec![4000; 32 * 24]));
        let good = std::fs::read(&p).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(broken(&good), None);
        let count = |tag: u16, n: u32| {
            let mut d = good.clone();
            let e = testraw::ifd0_entry(&d, tag);
            d[e + 4..e + 8].copy_from_slice(&n.to_le_bytes());
            d
        };
        // Make as 2 GB of text, 9.5 million SubIFDs as in a broken ProRAW file, 1000 that fit the file
        assert_eq!(broken(&count(271, 1 << 31)), Some("a tag asks for more data than the file holds"));
        assert_eq!(broken(&count(330, 9_500_000)), Some("a tag asks for more data than the file holds"));
        assert_eq!(broken(&count(330, 1000)), Some("it lists too many sub images"));
    }

    /// Entries rawler reads past the first thousand of an IFD, and in an IFD the file cuts short.
    #[test]
    fn every_entry_rawler_reads_is_checked() {
        // an IFD of `n` UNDEFINED entries of one byte each, entry `bad` claiming 2 GB, cut to `keep`
        let ifd = |n: u16, bad: usize, keep: usize| {
            let mut d = b"II*\0".to_vec();
            d.extend(8u32.to_le_bytes());
            d.extend(n.to_le_bytes());
            for k in 0..n as usize {
                let count: u32 = if k == bad { 1 << 31 } else { 1 };
                for (v, w) in [(1000 + k as u32, 2), (7, 2), (count, 4), (0, 4)] {
                    d.extend(&v.to_le_bytes()[..w]);
                }
            }
            d.extend(0u32.to_le_bytes());
            d.truncate(keep);
            d
        };
        assert_eq!(broken(&ifd(2000, 9999, usize::MAX)), None);
        assert!(broken(&ifd(2000, 1500, usize::MAX)).is_some());
        assert!(broken(&ifd(60000, 1200, 10 + 12 * 1300)).is_some());
    }

    #[test]
    fn incomplete_copies_are_cut_short() {
        let dir = testraw::temp_dir("cut");
        let p = dir.join("whole.dng");
        testraw::write_dng(&p, &testraw::bayer(32, 24, vec![4000; 32 * 24]));
        let d = std::fs::read(&p).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!cut_short(&d));
        // the raw's strip in a SubIFD, 100 bytes at 1000
        let raw: &[(u16, u32)] = &[(STRIP_OFFSETS, 1000), (STRIP_BYTE_COUNTS, 100)];
        let mut f = tiff(&[&[(SUB_IFDS, SUB + 1)], raw]);
        f.resize(1100, 0);
        assert!(!cut_short(&f));
        assert!(cut_short(&f[..1099]) && cut_short(&f[..27]));
        // Panasonic RW2 and Leica RWL have no offset in the first entry
        let mut f = tiff(&[&[(STRIP_OFFSETS, 1000), (STRIP_BYTE_COUNTS, 23_543_808)]]);
        assert!(cut_short(&f));
        f[18..22].fill(0xff);
        assert!(!cut_short(&f));
        assert!(!cut_short(b"not a TIFF"));
    }

    /// A chain of IFDs that comes back to its start is refused before rawler.
    #[test]
    fn looping_ifd_chains_are_refused() {
        let dir = testraw::temp_dir("loop");
        let p = dir.join("loop.dng");
        testraw::write_dng(&p, &testraw::bayer(32, 24, vec![4000; 32 * 24]));
        let mut d = std::fs::read(&p).unwrap();
        assert_eq!(broken(&d), None);
        let (first, entries) = testraw::ifd0(&d);
        let next = first + 2 + 12 * entries;
        d[next..next + 4].copy_from_slice(&(first as u32).to_le_bytes());
        std::fs::write(&p, &d).unwrap();
        assert_eq!(broken(&d), Some("its image directory loops"));
        let err = crate::decode(&p).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("loops"), "{err}");
        assert!(!is_linear_dng(&p));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
