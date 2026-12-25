//! What a file says about itself: the EXIF fields every camera writes, the bracket hints of
//! vendors we know (OM System and Olympus so far), the JPEGs embedded in raws, and on request every
//! readable tag. Reads JPEG, TIFF-based raws (most makers), Fujifilm RAF, Canon CR3 and the EXIF
//! item of HEIF, seeking to what it needs instead of reading the file.

use super::tiff::{Entry, Tiff, Value};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Bracket hints from a maker note.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Vendor {
    pub maker: &'static str,
    /// The drive mode in words, such as "focus bracketing".
    pub drive: Option<String>,
    /// Position in a bracket or burst, from 1.
    pub shot: Option<u32>,
    /// Lens focus position in motor steps (OM System).
    pub focus_step: Option<i32>,
    /// Focus distance in meters.
    pub focus_distance_m: Option<f64>,
    /// Focus bracket step size setting.
    pub bracket_step: Option<u32>,
    /// The camera stacked this image itself.
    pub stacked: Option<bool>,
    /// The drive mode numbers as stored.
    pub drive_raw: Option<Vec<u32>>,
}

/// A JPEG embedded in a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Embedded {
    /// Absolute offset and length.
    pub at: u64,
    pub len: u64,
    /// Size as stored, before the file's orientation.
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct FileMeta {
    pub path: PathBuf,
    pub bytes: u64,
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub lens: Option<String>,
    /// `YYYY:MM:DD HH:MM:SS` with sub-seconds where the camera writes them.
    pub time: Option<String>,
    /// Seconds since 1970 (local camera time), for intervals.
    pub seconds: Option<f64>,
    pub focal_mm: Option<f64>,
    pub f_number: Option<f64>,
    pub exposure_s: Option<f64>,
    pub iso: Option<f64>,
    pub ev_bias: Option<f64>,
    pub flash_fired: Option<bool>,
    pub orientation: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub subject_distance_m: Option<f64>,
    pub vendor: Option<Vendor>,
    /// The software that wrote or last processed the file (ProcessingSoftware, else Software).
    pub software: Option<String>,
    /// JPEGs embedded in the file that a decoder reads, smallest first.
    #[serde(skip)]
    pub previews: Vec<Embedded>,
    /// Every other readable tag, by name or `ifd:0xTAG`, when asked for.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl FileMeta {
    /// The smallest embedded JPEG with at least `side` pixels on its long side, else the largest.
    pub fn preview_for(&self, side: usize) -> Option<Embedded> {
        self.previews.iter().find(|e| e.w.max(e.h) as usize >= side).or(self.previews.last()).copied()
    }
}

/// Whether first file is focused nearest, by EXIF focus distance. `None` if missing or equal.
pub fn near_first(files: &[PathBuf]) -> Option<bool> {
    let distance = |p: &Path| {
        let m = read(p, false).ok()?;
        m.vendor.and_then(|v| v.focus_distance_m).or(m.subject_distance_m)
    };
    let (first, last) = (distance(files.first()?)?, distance(files.last()?)?);
    (first != last).then_some(first < last)
}

/// Names of the tags spilled with `all`, the rest go by number.
fn tag_name(ifd: &str, tag: u16) -> Option<&'static str> {
    Some(match (ifd, tag) {
        (_, 0x000b) => "ProcessingSoftware",
        (_, 0x010e) => "ImageDescription",
        (_, 0x010f) => "Make",
        (_, 0x0110) => "Model",
        (_, 0x0112) => "Orientation",
        (_, 0x0131) => "Software",
        (_, 0x0132) => "ModifyDate",
        (_, 0x013b) => "Artist",
        (_, 0x8298) => "Copyright",
        (_, 0x829a) => "ExposureTime",
        (_, 0x829d) => "FNumber",
        (_, 0x8822) => "ExposureProgram",
        (_, 0x8827) => "ISO",
        (_, 0x9003) => "DateTimeOriginal",
        (_, 0x9004) => "CreateDate",
        (_, 0x9011) => "OffsetTimeOriginal",
        (_, 0x9204) => "ExposureCompensation",
        (_, 0x9205) => "MaxApertureValue",
        (_, 0x9206) => "SubjectDistance",
        (_, 0x9207) => "MeteringMode",
        (_, 0x9208) => "LightSource",
        (_, 0x9209) => "Flash",
        (_, 0x920a) => "FocalLength",
        (_, 0x9291) => "SubSecTimeOriginal",
        (_, 0xa002) => "ImageWidth",
        (_, 0xa003) => "ImageHeight",
        (_, 0xa402) => "ExposureMode",
        (_, 0xa403) => "WhiteBalance",
        (_, 0xa406) => "SceneCaptureType",
        (_, 0xa431) => "SerialNumber",
        (_, 0xa433) => "LensMake",
        (_, 0xa434) => "LensModel",
        ("om", 0x0101) => "PreviewImageStart",
        ("om", 0x0102) => "PreviewImageLength",
        ("om", 0x0308) => "FocusBracketStepSize",
        ("om", 0x0600) => "DriveMode",
        ("om", 0x0804) => "StackedImage",
        ("om", 0x0301) => "FocusStepCount",
        ("om", 0x0303) => "FocusStepInfinity",
        ("om", 0x0304) => "FocusStepNear",
        ("om", 0x0305) => "FocusDistance",
        _ => return None,
    })
}

/// Seconds since 1970 of `YYYY:MM:DD HH:MM:SS`, as if it were UTC.
pub fn epoch_seconds(t: &str) -> Option<f64> {
    let n = |r: std::ops::Range<usize>| t.get(r).and_then(|s| s.parse::<i64>().ok());
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    // days from civil, Howard Hinnant's algorithm
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + hh * 3600 + mm * 60 + ss) as f64)
}

/// Where the EXIF TIFF structure of the JPEG at `start` begins: after "Exif\0\0" in its APP1
/// segment.
fn jpeg_exif_base<R: Read + Seek>(f: &mut R, start: u64) -> Result<u64> {
    let mut b = [0u8; 4];
    let mut pos = start + 2;
    for _ in 0..32 {
        f.seek(SeekFrom::Start(pos))?;
        f.read_exact(&mut b)?;
        if b[0] != 0xff {
            break;
        }
        let len = u16::from_be_bytes([b[2], b[3]]) as u64;
        if b[1] == 0xe1 {
            let mut id = [0u8; 6];
            f.read_exact(&mut id)?;
            if &id == b"Exif\0\0" {
                return Ok(pos + 10);
            }
        }
        pos += 2 + len;
    }
    bail!("no EXIF in this JPEG")
}

/// Size of the JPEG at `at` if a decoder reads it: baseline, extended or progressive. Lossless
/// JPEG, which several makers use for raw data, gives `None`.
fn jpeg_dims<R: Read + Seek>(f: &mut R, at: u64, len: u64) -> Option<(u32, u32)> {
    let mut b = [0u8; 4];
    f.seek(SeekFrom::Start(at)).ok()?;
    f.read_exact(&mut b[..2]).ok()?;
    if b[..2] != [0xff, 0xd8] {
        return None;
    }
    let mut pos = at + 2;
    for _ in 0..64 {
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut b).ok()?;
        if b[0] != 0xff {
            return None;
        }
        match b[1] {
            // fill byte
            0xff => pos += 1,
            0xc0..=0xc2 => {
                let mut s = [0u8; 5];
                f.read_exact(&mut s).ok()?;
                let (h, w) = (u16::from_be_bytes([s[1], s[2]]), u16::from_be_bytes([s[3], s[4]]));
                return (w > 0 && h > 0).then_some((w as u32, h as u32));
            }
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf | 0xd9 | 0xda => return None,
            _ => pos += 2 + u16::from_be_bytes([b[2], b[3]]) as u64,
        }
        if pos >= at + len {
            return None;
        }
    }
    None
}

/// The first number of an entry's value.
fn number<R: Read + Seek>(t: &mut Tiff<R>, entries: &[Entry], tag: u16) -> Option<u64> {
    let e = entries.iter().find(|e| e.tag == tag)?;
    t.value(e).ok().flatten()?.first_f64().map(|v| v as u64)
}

/// Places of JPEGs in a TIFF structure: every IFD of the chain from `first` and their SubIFDs, as
/// JPEGInterchangeFormat, a JPEG-compressed single strip, or Panasonic's JpgFromRaw.
fn tiff_previews<R: Read + Seek>(t: &mut Tiff<R>, first: u64, out: &mut Vec<(u64, u64)>) {
    let mut queue: Vec<(u64, usize)> = vec![(first, 0)];
    let mut seen = 0;
    while let Some((off, depth)) = queue.pop() {
        seen += 1;
        if off == 0 || seen > 16 {
            continue;
        }
        let Ok((entries, next)) = t.ifd(off) else { continue };
        if let (Some(a), Some(l)) = (number(t, &entries, 0x0201), number(t, &entries, 0x0202)) {
            out.push((t.base + a, l));
        }
        let single_strip = entries.iter().any(|e| e.tag == 0x0111 && e.count == 1);
        if single_strip
            && matches!(number(t, &entries, 0x0103), Some(6 | 7))
            && let (Some(a), Some(l)) = (number(t, &entries, 0x0111), number(t, &entries, 0x0117))
        {
            out.push((t.base + a, l));
        }
        if let Some(e) = entries.iter().find(|e| e.tag == 0x002e && e.count > 1024) {
            out.push((t.base + t.offset(e), e.count as u64));
        }
        if depth < 2 {
            if let Some(e) = entries.iter().find(|e| e.tag == 0x014a)
                && let Ok(Some(Value::Unsigned(subs))) = t.value(e)
            {
                queue.extend(subs.into_iter().map(|s| (s as u64, depth + 1)));
            }
            queue.push((next, depth));
        }
    }
}

/// The candidates a decoder reads, with their sizes, smallest first.
fn checked_previews<R: Read + Seek>(f: &mut R, mut candidates: Vec<(u64, u64)>, file_len: u64) -> Vec<Embedded> {
    candidates.sort_unstable();
    candidates.dedup_by_key(|c| c.0);
    let mut out: Vec<Embedded> = candidates
        .into_iter()
        .filter(|&(at, len)| len >= 1024 && at.saturating_add(len) <= file_len)
        .filter_map(|(at, len)| jpeg_dims(f, at, len).map(|(w, h)| Embedded { at, len, w, h }))
        .collect();
    out.sort_by_key(|e| e.w as u64 * e.h as u64);
    out
}

/// IFD0 entries into `m`; the EXIF IFD's offset.
fn ifd0_fields<R: Read + Seek>(t: &mut Tiff<R>, entries: &[Entry], all: bool, m: &mut FileMeta) -> Result<Option<u64>> {
    let mut exif_ifd = None;
    let (mut processing, mut software, mut panasonic_iso) = (None, None, None);
    for e in entries {
        match e.tag {
            0x8769 => exif_ifd = Some(t.offset(e)),
            0x010f => m.make = t.value(e)?.and_then(|v| v.text()),
            0x0110 => m.model = t.value(e)?.and_then(|v| v.text()),
            0x0112 => m.orientation = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u16),
            0x0100 => m.width = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u32),
            0x0101 => m.height = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u32),
            0x000b => processing = t.value(e)?.and_then(|v| v.text()),
            0x0131 => software = t.value(e)?.and_then(|v| v.text()),
            // Panasonic raws keep the ISO here instead of in EXIF
            0x0017 => panasonic_iso = t.value(e)?.and_then(|v| v.first_f64()),
            _ => {}
        }
        if all {
            spill(t, &mut m.extra, "ifd0", e)?;
        }
    }
    m.software = processing.or(software);
    if m.make.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains("panasonic")) {
        m.iso = m.iso.or(panasonic_iso);
    }
    Ok(exif_ifd)
}

/// EXIF IFD entries into `m`, with the sub-seconds of the capture time; the maker note's place.
fn exif_fields<R: Read + Seek>(t: &mut Tiff<R>, entries: &[Entry], all: bool, m: &mut FileMeta) -> Result<Option<(u64, u64)>> {
    let (mut maker_note, mut sub_sec, mut subject_distance) = (None, None, None);
    for e in entries {
        match e.tag {
            0x829a => m.exposure_s = t.value(e)?.and_then(|v| v.first_f64()),
            0x829d => m.f_number = t.value(e)?.and_then(|v| v.first_f64()),
            0x8827 => m.iso = t.value(e)?.and_then(|v| v.first_f64()).or(m.iso),
            0x9003 => m.time = t.value(e)?.and_then(|v| v.text()),
            0x9204 => m.ev_bias = t.value(e)?.and_then(|v| v.first_f64()),
            0x9206 => subject_distance = t.value(e)?.and_then(|v| v.first_f64()),
            0x9209 => m.flash_fired = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u32 & 1 == 1),
            0x920a => m.focal_mm = t.value(e)?.and_then(|v| v.first_f64()),
            0x9291 => sub_sec = t.value(e)?.and_then(|v| v.text()),
            0xa002 => m.width = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u32).or(m.width),
            0xa003 => m.height = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u32).or(m.height),
            0xa431 => m.serial = t.value(e)?.and_then(|v| v.text()),
            0xa434 => m.lens = t.value(e)?.and_then(|v| v.text()),
            0x927c => maker_note = Some((t.offset(e), e.count as u64)),
            _ => {}
        }
        if all && e.tag != 0x927c {
            spill(t, &mut m.extra, "exif", e)?;
        }
    }
    m.subject_distance_m = subject_distance.filter(|d| *d > 0.0 && *d < 1e6);
    if let Some(t0) = &m.time {
        let frac = sub_sec.as_deref().map(|s| s.chars().filter(char::is_ascii_digit).collect::<String>()).filter(|s| !s.is_empty());
        m.seconds = epoch_seconds(t0).map(|s| s + frac.as_deref().map_or(0.0, |f| format!("0.{f}").parse::<f64>().unwrap_or(0.0)));
        if let Some(f) = frac {
            m.time = Some(format!("{t0}.{f}"));
        }
    }
    Ok(maker_note)
}

/// Canon's metadata box in a CR3's moov, and the box holding its medium preview.
const CR3_META: [u8; 16] = [0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48];
const CR3_PREVIEW: [u8; 16] = [0xea, 0xf4, 0x2b, 0x5e, 0x1c, 0x98, 0x4b, 0x88, 0xb9, 0xfb, 0xb7, 0xdc, 0x40, 0x6e, 0x4d, 0x16];

/// File offsets of a CR3's parts: the TIFF structures of IFD0 (CMT1) and EXIF (CMT2), the preview
/// JPEG (PRVW) and the full-size JPEG of the first track.
#[derive(Default)]
struct Cr3 {
    cmt1: Option<u64>,
    cmt2: Option<u64>,
    previews: Vec<(u64, u64)>,
    tracks: usize,
    track_jpeg: (Option<u64>, Option<u64>),
}

fn cr3_boxes<R: Read + Seek>(f: &mut R, start: u64, end: u64, depth: usize, out: &mut Cr3) -> Result<()> {
    let mut off = start;
    let mut b = [0u8; 16];
    while off + 8 <= end && depth < 6 {
        f.seek(SeekFrom::Start(off))?;
        f.read_exact(&mut b[..8])?;
        let size32 = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64;
        let kind = [b[4], b[5], b[6], b[7]];
        let (size, header) = match size32 {
            1 => {
                f.read_exact(&mut b[..8])?;
                (u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]), 16)
            }
            0 => (end - off, 8),
            s => (s, 8),
        };
        // `off + size` may wrap around for a broken 64-bit size
        if size < header || size > end - off {
            break;
        }
        let (body, stop) = (off + header, off + size);
        match &kind {
            b"moov" | b"mdia" | b"minf" | b"stbl" => cr3_boxes(f, body, stop, depth + 1, out)?,
            b"trak" => {
                out.tracks += 1;
                if out.tracks == 1 {
                    cr3_boxes(f, body, stop, depth + 1, out)?;
                }
            }
            b"uuid" => {
                f.read_exact(&mut b)?;
                if b == CR3_META {
                    cr3_boxes(f, body + 16, stop, depth + 1, out)?;
                } else if b == CR3_PREVIEW {
                    cr3_boxes(f, body + 24, stop, depth + 1, out)?;
                }
            }
            b"CMT1" => out.cmt1 = Some(body),
            b"CMT2" => out.cmt2 = Some(body),
            // a 16-byte header with the JPEG's size, then the JPEG
            b"PRVW" if size > header + 16 => out.previews.push((body + 16, size - header - 16)),
            b"stsz" => {
                f.read_exact(&mut b)?;
                let fixed = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
                let first = u32::from_be_bytes([b[12], b[13], b[14], b[15]]);
                out.track_jpeg.1 = Some(if fixed != 0 { fixed } else { first } as u64);
            }
            b"co64" => {
                f.read_exact(&mut b)?;
                out.track_jpeg.0 = Some(u64::from_be_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]));
            }
            _ => {}
        }
        off = stop;
    }
    Ok(())
}

/// Read a file's metadata. With `all`, every readable tag also goes into `extra`.
pub fn read(path: &Path, all: bool) -> Result<FileMeta> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let bytes = file.metadata()?.len();
    let mut f = BufReader::with_capacity(1 << 15, file);
    let mut head = [0u8; 96];
    let mut got = 0;
    while got < head.len() {
        match f.read(&mut head[got..])? {
            0 => break,
            k => got += k,
        }
    }
    let head = &head[..got];
    let mut m = FileMeta { path: path.to_path_buf(), bytes, ..Default::default() };
    let mut candidates = Vec::new();
    if stackrr_io::load::has_extension(path, stackrr_io::heif::EXTENSIONS) {
        // EXIF is an item of the container. There is no JPEG preview: thumbnails decode the picture
        if let Some(exif) = stackrr_io::heif::exif(path)? {
            let (mut t, ifd0) = Tiff::open(Cursor::new(exif), 0).context("reading the EXIF data")?;
            let (entries, _) = t.ifd(ifd0)?;
            if let Some(off) = ifd0_fields(&mut t, &entries, all, &mut m)? {
                let (entries, _) = t.ifd(off)?;
                exif_fields(&mut t, &entries, all, &mut m)?;
            }
        }
        return Ok(m);
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" && &head[8..12] == b"crx " {
        let mut boxes = Cr3::default();
        cr3_boxes(&mut f, 0, bytes, 0, &mut boxes)?;
        let (Some(cmt1), Some(cmt2)) = (boxes.cmt1, boxes.cmt2) else { bail!("a CR3 without its metadata boxes") };
        let (mut t, ifd0) = Tiff::open(f, cmt1).context("reading CMT1")?;
        let (entries, _) = t.ifd(ifd0)?;
        ifd0_fields(&mut t, &entries, all, &mut m)?;
        let (mut t, exif) = Tiff::open(t.into_inner(), cmt2).context("reading CMT2")?;
        let (entries, _) = t.ifd(exif)?;
        exif_fields(&mut t, &entries, all, &mut m)?;
        candidates = boxes.previews;
        if let (Some(at), Some(len)) = boxes.track_jpeg {
            candidates.push((at, len));
        }
        m.previews = checked_previews(&mut t.into_inner(), candidates, bytes);
        return Ok(m);
    }
    let base = if head.starts_with(&[0xff, 0xd8]) {
        jpeg_exif_base(&mut f, 0)?
    } else if head.starts_with(b"FUJIFILMCCD-RAW") {
        // the header points to the camera's JPEG, which carries the EXIF data
        ensure!(head.len() >= 92, "a RAF header cut short");
        let at = u32::from_be_bytes([head[84], head[85], head[86], head[87]]) as u64;
        let len = u32::from_be_bytes([head[88], head[89], head[90], head[91]]) as u64;
        candidates.push((at, len));
        jpeg_exif_base(&mut f, at)?
    } else {
        0
    };
    let (mut t, ifd0) = Tiff::open(f, base).context("reading the TIFF structure")?;
    let (entries, _) = t.ifd(ifd0)?;
    let maker_note = match ifd0_fields(&mut t, &entries, all, &mut m)? {
        Some(off) => {
            let (entries, _) = t.ifd(off)?;
            exif_fields(&mut t, &entries, all, &mut m)?
        }
        None => None,
    };
    // a raw's own structure holds its previews, a JPEG's EXIF only a thumbnail
    if base == 0 {
        tiff_previews(&mut t, ifd0, &mut candidates);
    }
    let le = t.little_endian();
    let base = t.base;
    let mut f = t.into_inner();
    if let Some((off, len)) = maker_note
        && let Err(e) = olympus(&mut f, base + off, len, le, all, &mut m, &mut candidates)
    {
        m.extra.insert("maker_note_error".into(), json!(format!("{e:#}")));
    }
    m.previews = checked_previews(&mut f, candidates, bytes);
    Ok(m)
}

fn spill<R: Read + Seek>(t: &mut Tiff<R>, extra: &mut BTreeMap<String, serde_json::Value>, ifd: &str, e: &Entry) -> Result<()> {
    if matches!(e.tag, 0x8769 | 0x8825 | 0x014a | 0x0111 | 0x0117 | 0x0201 | 0x0202 | 0x927c | 0x02bc | 0x83bb) {
        return Ok(());
    }
    if let Some(v) = t.value(e)? {
        let key = tag_name(ifd, e.tag).map(str::to_string).unwrap_or_else(|| format!("{ifd}:0x{:04x}", e.tag));
        extra.insert(key, v.json());
    }
    Ok(())
}

/// The OM System and Olympus maker note: offsets count from the note's start.
#[allow(clippy::too_many_arguments)]
fn olympus(f: &mut BufReader<File>, start: u64, len: u64, le: bool, all: bool, m: &mut FileMeta, previews: &mut Vec<(u64, u64)>) -> Result<()> {
    if len < 16 {
        return Ok(());
    }
    let mut head = [0u8; 16];
    f.seek(SeekFrom::Start(start))?;
    f.read_exact(&mut head)?;
    let (maker, ifd) = if head.starts_with(b"OM SYSTEM\0") {
        ("OM System", 16)
    } else if head.starts_with(b"OLYMPUS\0") {
        ("Olympus", 12)
    } else {
        return Ok(());
    };
    let order = match &head[if maker == "OM System" { 12..14 } else { 8..10 }] {
        b"II" => true,
        b"MM" => false,
        _ => le,
    };
    let mut t = Tiff::with_order(f.by_ref(), order, start);
    let (root, _) = t.ifd(ifd)?;
    let mut v = Vendor { maker, ..Default::default() };
    let (mut preview_at, mut preview_len) = (None, None);
    for e in root.iter().filter(|e| matches!(e.tag, 0x2020 | 0x2050)) {
        let (entries, _) = t.ifd(t.offset(e))?;
        for s in &entries {
            let value = t.value(s)?;
            match (e.tag, s.tag) {
                (0x2020, 0x0101) => preview_at = value.as_ref().and_then(|v| v.first_f64()).map(|p| start + p as u64),
                (0x2020, 0x0102) => preview_len = value.as_ref().and_then(|v| v.first_f64()).map(|l| l as u64),
                (0x2020, 0x0308) => v.bracket_step = value.as_ref().and_then(|v| v.first_f64()).map(|x| x as u32),
                (0x2020, 0x0600) => {
                    if let Some(Value::Unsigned(d)) = &value {
                        v.drive = d.first().map(|&mode| {
                            match mode {
                                0 => "single",
                                1 => "continuous",
                                2 => "exposure bracketing",
                                3 => "white balance bracketing",
                                4 => "exposure and white balance bracketing",
                                5 => "focus bracketing",
                                _ => "other",
                            }
                            .to_string()
                        });
                        v.shot = d.get(1).copied().filter(|_| d.first().is_some_and(|&mode| mode != 0));
                        v.drive_raw = Some(d.clone());
                    }
                }
                (0x2020, 0x0804) => v.stacked = value.as_ref().and_then(|v| v.first_f64()).map(|x| x != 0.0),
                (0x2050, 0x0301) => v.focus_step = value.as_ref().and_then(|v| v.first_f64()).map(|x| x as i32),
                (0x2050, 0x0305) => v.focus_distance_m = value.as_ref().and_then(|v| v.first_f64()).map(|cm| cm / 100.0).filter(|d| *d > 0.0),
                _ => {}
            }
            if all && let Some(value) = value {
                let key = tag_name("om", s.tag).map(str::to_string).unwrap_or_else(|| format!("om:0x{:04x}:0x{:04x}", e.tag, s.tag));
                m.extra.insert(key, value.json());
            }
        }
    }
    if let (Some(at), Some(len)) = (preview_at, preview_len) {
        previews.push((at, len));
    }
    m.vendor = Some(v);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One raw per maker and container (from raw.pixls.us) in the folder `STACKRR_PIXLS` names: each
    /// gives its camera, time and exposure, and an embedded JPEG a decoder reads.
    #[test]
    fn every_container_gives_metadata_and_previews() {
        let Some(dir) = std::env::var_os("STACKRR_PIXLS") else { return };
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| stackrr_io::is_raw_path(p)).collect();
        files.sort();
        assert!(!files.is_empty());
        for p in files {
            let t0 = std::time::Instant::now();
            let m = read(&p, false).unwrap_or_else(|e| panic!("{}: {e:#}", p.display()));
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let sizes: Vec<String> = m.previews.iter().map(|e| format!("{}x{}", e.w, e.h)).collect();
            eprintln!(
                "{:<70} {:>5.1} ms  {:?} {:?} {:?} f/{:?} {:?} s ISO {:?}  previews {}",
                p.file_name().unwrap().to_string_lossy(),
                ms,
                m.make,
                m.model,
                m.time,
                m.f_number,
                m.exposure_s,
                m.iso,
                sizes.join(" ")
            );
            assert!(m.make.is_some() && m.model.is_some() && m.seconds.is_some(), "{}", p.display());
            assert!(m.exposure_s.is_some() && m.iso.is_some(), "{}", p.display());
            let big = m.preview_for(1000).unwrap_or_else(|| panic!("{}: no preview", p.display()));
            assert!(big.w.max(big.h) >= 1000, "{}: largest preview {}x{}", p.display(), big.w, big.h);
            // the chosen JPEG decodes
            let mut f = File::open(&p).unwrap();
            f.seek(SeekFrom::Start(big.at)).unwrap();
            let mut buf = vec![0u8; big.len as usize];
            f.read_exact(&mut buf).unwrap();
            let img = image::load_from_memory_with_format(&buf, image::ImageFormat::Jpeg).unwrap();
            assert_eq!((img.width(), img.height()), (big.w, big.h), "{}", p.display());
        }
    }

    /// Little-endian EXIF of a camera: IFD0 with make and model, the EXIF IFD with the time.
    fn exif(make: &str, model: &str, time: &str) -> Vec<u8> {
        let ascii = |s: &str| [s.as_bytes(), &[0]].concat();
        let (make, model, time) = (ascii(make), ascii(model), ascii(time));
        // header, IFD0 at 8 with 3 entries (2 + 3 * 12 + 4 bytes), the EXIF IFD with 1 entry
        let exif_ifd = 8 + 2 + 3 * 12 + 4;
        let data = exif_ifd + 2 + 12 + 4;
        let mut out = b"II*\0".to_vec();
        out.extend(8u32.to_le_bytes());
        let entry = |out: &mut Vec<u8>, tag: u16, kind: u16, count: usize, value: u32| {
            out.extend(tag.to_le_bytes());
            out.extend(kind.to_le_bytes());
            out.extend((count as u32).to_le_bytes());
            out.extend(value.to_le_bytes());
        };
        out.extend(3u16.to_le_bytes());
        entry(&mut out, 0x010f, 2, make.len(), data as u32);
        entry(&mut out, 0x0110, 2, model.len(), (data + make.len()) as u32);
        entry(&mut out, 0x8769, 4, 1, exif_ifd as u32);
        out.extend(0u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        entry(&mut out, 0x9003, 2, time.len(), (data + make.len() + model.len()) as u32);
        out.extend(0u32.to_le_bytes());
        [out, make, model, time].concat()
    }

    #[test]
    fn heif_gives_its_exif() {
        let img = heifer::Image::new(640, 480, 8, false, vec![128u16; 640 * 480 * 4]);
        let meta = heifer::Metadata::new().with_exif(exif("Apple", "iPhone 12 Pro", "2026:12:09 18:20:00"));
        let bytes = heifer::encode_with_metadata(&img, &meta, &heifer::EncodeOptions::new()).unwrap();
        let p = std::env::temp_dir().join(format!("stackrr-card-heif-{}.heic", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        let m = read(&p, false).unwrap();
        let v = crate::card::thumbs::visual(&m);
        std::fs::remove_file(&p).unwrap();
        assert_eq!((m.make.as_deref(), m.model.as_deref()), (Some("Apple"), Some("iPhone 12 Pro")));
        assert_eq!(m.time.as_deref(), Some("2026:12:09 18:20:00"));
        assert!(m.previews.is_empty());
        assert_eq!(v.unwrap().size, (320, 240));
    }

    #[test]
    fn focus_distance_tells_the_near_end() {
        let dir = std::env::temp_dir().join(format!("stackrr-near-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // TIFF with only a subject distance in EXIF
        let file = |cm: u32| {
            let entry = |tag: u16, kind: u16, value: u32| {
                [&1u16.to_le_bytes()[..], &tag.to_le_bytes(), &kind.to_le_bytes(), &1u32.to_le_bytes(), &value.to_le_bytes(), &[0; 4]].concat()
            };
            let (exif, value) = (8 + 18, 8 + 2 * 18);
            let bytes = [
                b"II*\0\x08\0\0\0".to_vec(),
                entry(0x8769, 4, exif),
                entry(0x9206, 5, value),
                cm.to_le_bytes().to_vec(),
                100u32.to_le_bytes().to_vec(),
            ];
            let p = dir.join(format!("{cm}.tif"));
            std::fs::write(&p, bytes.concat()).unwrap();
            p
        };
        let (near, far, none) = (file(20), file(25), dir.join("missing.tif"));
        let end = |files: &[&PathBuf]| near_first(&files.iter().map(|p| (*p).clone()).collect::<Vec<_>>());
        assert_eq!(end(&[&near, &none, &far]), Some(true));
        assert_eq!(end(&[&far, &near]), Some(false));
        assert_eq!(end(&[&near, &near]), None);
        assert_eq!(end(&[&near, &none]), None);
        assert_eq!(end(&[]), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A box whose 64-bit size runs past the end of everything ends the walk.
    #[test]
    fn cr3_boxes_with_huge_sizes_end() {
        let mut file = vec![0, 0, 0, 24];
        file.extend(b"ftypcrx \0\0\0\x01crx isom");
        file.extend([0, 0, 0, 1]);
        file.extend(b"free");
        file.extend((u64::MAX - 23).to_be_bytes());
        file.extend([0; 64]);
        let mut boxes = Cr3::default();
        cr3_boxes(&mut std::io::Cursor::new(&file), 0, file.len() as u64, 0, &mut boxes).unwrap();
        assert!(boxes.cmt1.is_none() && boxes.previews.is_empty());
    }

    #[test]
    fn camera_times_become_seconds() {
        assert_eq!(epoch_seconds("1970:01:01 00:00:00"), Some(0.0));
        assert_eq!(epoch_seconds("2026:10:27 06:49:40").map(|s| s as i64 % 86_400), Some(6 * 3600 + 49 * 60 + 40));
        let a = epoch_seconds("2026:02:28 23:59:59").unwrap();
        let b = epoch_seconds("2026:03:01 00:00:00").unwrap();
        assert_eq!(b - a, 1.0);
    }
}
