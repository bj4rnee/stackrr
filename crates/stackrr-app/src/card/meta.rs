//! What a file says about itself: the EXIF fields every camera writes, the bracket hints of
//! vendors we know (OM System and Olympus so far), and on request every readable tag.

use super::tiff::{Entry, Tiff, Value};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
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
    /// Absolute offset and length of an embedded preview JPEG.
    #[serde(skip)]
    pub preview: Option<(u64, u64)>,
    /// Every other readable tag, by name or `ifd:0xTAG`, when asked for.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Names of the tags spilled with `all`, the rest go by number.
fn tag_name(ifd: &str, tag: u16) -> Option<&'static str> {
    Some(match (ifd, tag) {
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

/// Where the EXIF TIFF structure of a JPEG starts: after "Exif\0\0" in its APP1 segment.
fn jpeg_exif_base(f: &mut BufReader<File>) -> Result<u64> {
    let mut b = [0u8; 4];
    f.seek(SeekFrom::Start(2))?;
    let mut pos = 2u64;
    for _ in 0..32 {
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
        f.seek(SeekFrom::Start(pos))?;
    }
    bail!("no EXIF in this JPEG")
}

/// Read a file's metadata. With `all`, every readable tag also goes into `extra`.
pub fn read(path: &Path, all: bool) -> Result<FileMeta> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let bytes = file.metadata()?.len();
    let mut f = BufReader::with_capacity(1 << 15, file);
    let mut head = [0u8; 4];
    f.read_exact(&mut head)?;
    let base = if head[..2] == [0xff, 0xd8] { jpeg_exif_base(&mut f)? } else { 0 };
    let mut m = FileMeta { path: path.to_path_buf(), bytes, ..Default::default() };
    let (mut t, ifd0) = Tiff::open(f, base).context("reading the TIFF structure")?;
    let (entries, _) = t.ifd(ifd0)?;
    let mut exif_ifd = None;
    let mut sub_subject_distance = None;
    for e in &entries {
        match e.tag {
            0x8769 => exif_ifd = Some(t.offset(e)),
            0x010f => m.make = t.value(e)?.and_then(|v| v.text()),
            0x0110 => m.model = t.value(e)?.and_then(|v| v.text()),
            0x0112 => m.orientation = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u16),
            0x0100 => m.width = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u32),
            0x0101 => m.height = t.value(e)?.and_then(|v| v.first_f64()).map(|v| v as u32),
            _ => {}
        }
        if all {
            spill(&mut t, &mut m.extra, "ifd0", e)?;
        }
    }
    let mut maker_note = None;
    let mut sub_sec = None;
    if let Some(off) = exif_ifd {
        let (entries, _) = t.ifd(off)?;
        for e in &entries {
            match e.tag {
                0x829a => m.exposure_s = t.value(e)?.and_then(|v| v.first_f64()),
                0x829d => m.f_number = t.value(e)?.and_then(|v| v.first_f64()),
                0x8827 => m.iso = t.value(e)?.and_then(|v| v.first_f64()),
                0x9003 => m.time = t.value(e)?.and_then(|v| v.text()),
                0x9204 => m.ev_bias = t.value(e)?.and_then(|v| v.first_f64()),
                0x9206 => sub_subject_distance = t.value(e)?.and_then(|v| v.first_f64()),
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
                spill(&mut t, &mut m.extra, "exif", e)?;
            }
        }
    }
    m.subject_distance_m = sub_subject_distance.filter(|d| *d > 0.0 && *d < 1e6);
    if let Some(t0) = &m.time {
        let frac = sub_sec.as_deref().map(|s| s.chars().filter(char::is_ascii_digit).collect::<String>()).filter(|s| !s.is_empty());
        m.seconds = epoch_seconds(t0).map(|s| s + frac.as_deref().map_or(0.0, |f| format!("0.{f}").parse::<f64>().unwrap_or(0.0)));
        if let Some(f) = frac {
            m.time = Some(format!("{t0}.{f}"));
        }
    }
    if let Some((off, len)) = maker_note {
        let le = t.little_endian();
        let base = t.base;
        let mut f = t.into_inner();
        if let Err(e) = olympus(&mut f, base + off, len, le, all, &mut m) {
            m.extra.insert("maker_note_error".into(), json!(format!("{e:#}")));
        }
    }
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
fn olympus(f: &mut BufReader<File>, start: u64, len: u64, le: bool, all: bool, m: &mut FileMeta) -> Result<()> {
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
    for e in root.iter().filter(|e| matches!(e.tag, 0x2020 | 0x2050)) {
        let (entries, _) = t.ifd(t.offset(e))?;
        for s in &entries {
            let value = t.value(s)?;
            match (e.tag, s.tag) {
                (0x2020, 0x0101) => {
                    if let Some(p) = value.as_ref().and_then(|v| v.first_f64()) {
                        m.preview = Some((start + p as u64, m.preview.map_or(0, |p| p.1)));
                    }
                }
                (0x2020, 0x0102) => {
                    if let Some(l) = value.as_ref().and_then(|v| v.first_f64()) {
                        m.preview = Some((m.preview.map_or(0, |p| p.0), l as u64));
                    }
                }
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
    m.preview = m.preview.filter(|p| p.0 > 0 && p.1 > 0);
    m.vendor = Some(v);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_times_become_seconds() {
        assert_eq!(epoch_seconds("1970:01:01 00:00:00"), Some(0.0));
        assert_eq!(epoch_seconds("2026:10:27 06:49:40").map(|s| s as i64 % 86_400), Some(6 * 3600 + 49 * 60 + 40));
        let a = epoch_seconds("2026:02:28 23:59:59").unwrap();
        let b = epoch_seconds("2026:03:01 00:00:00").unwrap();
        assert_eq!(b - a, 1.0);
    }
}
