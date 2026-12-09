use anyhow::{Context, Result, bail};
use rawler::decoders::{RawDecodeParams, RawMetadata, WellKnownIFD};
use rawler::formats::tiff::Value;
use rawler::rawsource::RawSource;
use rawler::{RawImage, RawImageData};
use stackrr_core::{Orientation, Rect};
use std::path::{Path, PathBuf};

/// A decoded raw file plus what the DNG writer copies from it.
pub struct RawFile {
    pub path: PathBuf,
    pub image: RawImage,
    pub metadata: RawMetadata,
    /// Root IFD tags of a DNG source.
    pub dng_root: Vec<(u16, Value)>,
    /// Raw IFD tags of a DNG source.
    pub dng_raw: Vec<(u16, Value)>,
    pub xpacket: Option<Vec<u8>>,
}

impl RawFile {
    pub fn orientation(&self) -> Orientation {
        Orientation::from_exif(self.metadata.exif.orientation.unwrap_or(1))
    }
}

pub fn decode(path: &Path) -> Result<RawFile> {
    guarded(path, || decode_file(path))
}

/// Runs `decode` with its panics turned into errors: rawler panics on some broken files (an
/// exhausted bit pump, a failed assert), which a caller's job or thread would not survive.
pub(crate) fn guarded<T>(path: &Path, decode: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode)).unwrap_or_else(|e| {
        let why = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_default();
        bail!("{}: the raw decoder failed on this file ({why})", path.display())
    })
}

/// An area of the raw only if it lies inside it. A broken header can claim one that does not, and
/// indexing by it would run past the pixels.
fn inside(area: Option<rawler::imgop::Rect>, w: usize, h: usize) -> Option<rawler::imgop::Rect> {
    area.filter(|r| r.p.x.checked_add(r.d.w).is_some_and(|x| x <= w) && r.p.y.checked_add(r.d.h).is_some_and(|y| y <= h))
}

/// Whether a JPEG stream declares a restart interval before its scan.
fn declares_restarts(jpeg: &[u8]) -> bool {
    if !jpeg.starts_with(&[0xff, 0xd8]) {
        return false;
    }
    let mut p = 2;
    while let Some(&[0xff, marker, hi, lo]) = jpeg.get(p..p + 4) {
        match marker {
            0xdd => return jpeg.get(p + 4..p + 6).is_some_and(|ri| ri != [0, 0]),
            0xda => return false,
            _ => p += 2 + u16::from_be_bytes([hi, lo]) as usize,
        }
    }
    false
}

/// Whether a DNG's lossless JPEG declares restart markers, which rawler 0.8 reads as noise.
fn lossless_jpeg_restarts(src: &RawSource, raw: &rawler::formats::tiff::IFD) -> bool {
    use rawler::tags::TiffCommonTag;
    let first = |tag| raw.get_entry(tag).and_then(|e| e.get_u64(0).ok().flatten());
    if first(TiffCommonTag::Compression) != Some(7) {
        return false;
    }
    let (Some(offset), Some(len)) = (
        first(TiffCommonTag::TileOffsets).or(first(TiffCommonTag::StripOffsets)),
        first(TiffCommonTag::TileByteCounts).or(first(TiffCommonTag::StripByteCounts)),
    ) else {
        return false;
    };
    src.subview(offset, len.min(4096)).is_ok_and(declares_restarts)
}

fn decode_file(path: &Path) -> Result<RawFile> {
    let src = RawSource::new(path).with_context(|| format!("opening {}", path.display()))?;
    let context = || path.display().to_string();
    let dec = rawler::get_decoder(&src).with_context(context)?;
    let is_dng = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"));
    if is_dng
        && let Ok(Some(raw)) = dec.ifd(WellKnownIFD::Raw)
        && lossless_jpeg_restarts(&src, &raw)
    {
        bail!("{}: lossless JPEG with restart markers (Samsung) can't be read yet", path.display());
    }
    let params = RawDecodeParams::default();
    let mut image = dec.raw_image(&src, &params, false).with_context(context)?;
    image.crop_area = inside(image.crop_area, image.width, image.height);
    image.active_area = inside(image.active_area, image.width, image.height);
    let metadata = dec.raw_metadata(&src, &params).with_context(context)?;
    let collect = |w: WellKnownIFD| -> Vec<(u16, Value)> {
        match dec.ifd(w) {
            Ok(Some(ifd)) => ifd.value_iter().map(|(t, v)| (*t, v.clone())).collect(),
            _ => Vec::new(),
        }
    };
    let (dng_root, dng_raw) = if is_dng { (collect(WellKnownIFD::Root), collect(WellKnownIFD::Raw)) } else { (Vec::new(), Vec::new()) };
    let xpacket = dec.xpacket(&src, &params).ok().flatten();
    Ok(RawFile { path: path.to_path_buf(), image, metadata, dng_root, dng_raw, xpacket })
}

pub(crate) fn pixels_u16(raw: &RawImage) -> Result<&[u16]> {
    match &raw.data {
        RawImageData::Integer(v) => Ok(v),
        RawImageData::Float(_) => bail!("float raw data is not supported"),
    }
}

/// The default crop of a raw in mosaic pixels.
pub fn crop_rect(raw: &RawImage) -> Rect {
    match raw.crop_area {
        Some(r) => Rect { x1: r.p.x as i32, y1: r.p.y as i32, x2: (r.p.x + r.d.w) as i32, y2: (r.p.y + r.d.h) as i32 },
        None => Rect::full(raw.width, raw.height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawler::imgop::{Dim2, Point, Rect};

    #[test]
    fn decoder_panics_become_errors() {
        let err =
            guarded::<()>(Path::new("x.ORF"), || panic!("Can't refill bitpump, buffer exhausted")).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("x.ORF") && err.contains("bitpump"), "{err}");
    }

    #[test]
    fn areas_outside_the_raw_are_dropped() {
        let area = |x, y, w, h| Some(Rect { p: Point { x, y }, d: Dim2 { w, h } });
        assert_eq!(inside(area(8, 8, 100, 50), 108, 58), area(8, 8, 100, 50));
        assert_eq!(inside(area(8, 8, 101, 50), 108, 58), None);
        assert_eq!(inside(area(usize::MAX, 0, 2, 1), 108, 58), None);
    }

    #[test]
    fn restart_intervals_are_found_before_the_scan() {
        let dri = |ri: u16| {
            let [a, b] = ri.to_be_bytes();
            vec![0xff, 0xdd, 0x00, 0x04, a, b]
        };
        // SOI, a lossless SOF3 segment, `mid`, then the scan, in which bytes like a DRI are data
        let jpeg = |mid: &[u8]| [&[0xff, 0xd8, 0xff, 0xc3, 0x00, 0x05, 16, 0, 1][..], mid, &[0xff, 0xda, 0x00, 0x02], &dri(16)].concat();
        assert!(declares_restarts(&jpeg(&dri(16))));
        assert!(!declares_restarts(&jpeg(&dri(0))));
        assert!(!declares_restarts(&jpeg(&[])));
        assert!(!declares_restarts(&jpeg(&dri(16))[..13]));
        assert!(!declares_restarts(&dri(16)));
    }

    /// Phone DNGs in the folder `STACKRR_PHONES` names: each decodes to a picture that is neither
    /// black nor white, or is refused for what rawler misreads.
    #[test]
    fn phone_dngs_decode_or_are_refused() {
        let Some(dir) = std::env::var_os("STACKRR_PHONES") else { return };
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng")))
            .collect();
        files.sort();
        for p in files {
            match decode(&p) {
                Err(e) => {
                    eprintln!("{:<40} refused: {e:#}", p.file_name().unwrap().to_string_lossy());
                    assert!(format!("{e:#}").contains("restart markers"), "{}: {e:#}", p.display());
                }
                Ok(f) => {
                    let img = crate::develop_binned_linear(&f.image, Some(256)).unwrap();
                    let mut y: Vec<f32> = img.data.chunks(3).map(|c| (c[0] + c[1] + c[2]) / 3.0).collect();
                    y.sort_by(f32::total_cmp);
                    let median = y[y.len() / 2];
                    eprintln!("{:<40} {:?} median {median:.4}", p.file_name().unwrap().to_string_lossy(), f.image.photometric);
                    assert!((0.002..0.9).contains(&median), "{}: median {median}", p.display());
                }
            }
        }
    }
}
