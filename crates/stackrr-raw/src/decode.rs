use crate::adobe::Adobe;
use anyhow::{Context, Result, anyhow, bail, ensure};
use rawler::decoders::{RawDecodeParams, RawMetadata, WellKnownIFD};
use rawler::formats::tiff::{IFD, Value};
use rawler::rawsource::RawSource;
use rawler::tags::TiffCommonTag;
use rawler::{RawImage, RawImageData, RawlerError};
use rayon::prelude::*;
use stackrr_core::{Error, Orientation, Progress, Rect};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// A raw file rawler has no decoder for (also if Adobe DNG Converter failed on it). The file itself is
/// fine as far as rawler reads it.
#[derive(Debug)]
pub struct Unsupported {
    path: PathBuf,
    what: String,
    /// Whether `what` is about the converter.
    converter: bool,
}

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.what)?;
        if self.converter {
            return Ok(());
        }
        write!(f, ". Convert it to DNG")?;
        if cfg!(any(target_os = "macos", windows)) {
            write!(f, ", or use the optional Adobe DNG Converter support")?;
        }
        Ok(())
    }
}

impl std::error::Error for Unsupported {}

/// Decodes raw files with rawler. With Adobe DNG Converter, raws rawler has no decoder for are
/// converted to temporary DNGs and decoded from those. Clones share the DNGs.
#[derive(Clone, Default)]
pub struct Decoder {
    pub(crate) adobe: Option<Arc<Adobe>>,
}

impl Decoder {
    /// `custom` is the converter's path if it is not where its installer puts it.
    pub fn with_adobe(custom: Option<PathBuf>) -> Self {
        Self { adobe: Some(Arc::new(Adobe::new(custom))) }
    }

    pub fn decode(&self, path: &Path) -> Result<RawFile> {
        match (decode(path), &self.adobe) {
            (Err(e), Some(adobe)) if e.is::<Unsupported>() => {
                decode_converted(path, adobe).map_err(|e| Unsupported { path: path.to_path_buf(), what: format!("{e:#}"), converter: true }.into())
            }
            (r, _) => r,
        }
    }

    /// Converts the raws among `files` that need it, faster than one by one in [`Decoder::decode`].
    /// Only a cancel is an error here, files that can't be converted fail in [`Decoder::decode`].
    pub fn prepare(&self, files: &[PathBuf], progress: &dyn Progress) -> stackrr_core::Result<()> {
        let Some(adobe) = &self.adobe else { return Ok(()) };
        let needed = |f: &&PathBuf| !progress.is_canceled() && stackrr_io::is_raw_path(f) && is_unsupported(f);
        let files: Vec<PathBuf> = files.par_iter().filter(needed).cloned().collect();
        if progress.is_canceled() {
            return Err(Error::Canceled);
        }
        adobe.prepare(&files, progress)
    }

    /// Stops a running conversion and deletes the temporary DNGs, as at exit. Raws that need the
    /// converter fail from then on.
    pub fn close(&self) {
        if let Some(adobe) = &self.adobe {
            adobe.close();
        }
    }
}

/// Decodes `path` with rawler alone.
pub fn decode(path: &Path) -> Result<RawFile> {
    guarded(path, || decode_file(path, path))
}

/// Decodes the DNG `adobe` makes of `path`. Metadata comes from `path`, the DNG has the time of the
/// conversion in it and other lens names.
fn decode_converted(path: &Path, adobe: &Adobe) -> Result<RawFile> {
    let dng = adobe.dng(path)?;
    let mut file = guarded(path, || decode_file(&dng.path, path)).map_err(|e| {
        let e = e.context("the DNG from Adobe DNG Converter can't be read");
        adobe.reject(path, format!("{e:#}"));
        e
    })?;
    let original = guarded(path, || {
        let src = RawSource::new(path)?;
        let (dec, params) = (rawler::get_decoder(&src)?, RawDecodeParams::default());
        Ok((dec.raw_metadata(&src, &params)?, dec.xpacket(&src, &params).ok().flatten()))
    });
    match original {
        Ok((metadata, xpacket)) => (file.metadata, file.xpacket) = (metadata, xpacket),
        // a camera rawler doesn't know
        Err(_) => (file.metadata.exif.modify_date, file.xpacket) = (None, None),
    }
    Ok(file)
}

/// Whether rawler refuses `path` as unsupported. Decodes no pixels.
fn is_unsupported(path: &Path) -> bool {
    let probe = || {
        let src = RawSource::new(path)?;
        ensure!(crate::kind::broken(src.buf()).is_none());
        let refused = |e| refusal(path, src.buf(), e);
        rawler::get_decoder(&src).map_err(refused)?.raw_image(&src, &RawDecodeParams::default(), true).map_err(refused)?;
        Ok(())
    };
    guarded(path, probe).is_err_and(|e| e.is::<Unsupported>())
}

/// rawler's error `e` on `path` with the contents `buf`, as [`Unsupported`] if rawler lacks a decoder.
fn refusal(path: &Path, buf: &[u8], e: RawlerError) -> anyhow::Error {
    let what = match &e {
        // what rawler says of a file it doesn't recognize at all
        RawlerError::Unsupported { what, .. } if what == "No decoder found" => None,
        RawlerError::Unsupported { what, make, model, .. } => Some(format!("this raw of {make} {model} isn't supported ({what})")),
        RawlerError::DecoderFailed(m) if m.starts_with("NEF compression Some(HighEff") => {
            Some("Nikon's High Efficiency compression isn't supported".to_string())
        }
        RawlerError::DecoderFailed(_) => None,
    };
    match what {
        Some(_) if crate::kind::cut_short(buf) => anyhow!("{}: a broken file, it ends before its image data", path.display()),
        Some(what) => Unsupported { path: path.to_path_buf(), what, converter: false }.into(),
        None => anyhow::Error::from(e).context(path.display().to_string()),
    }
}

/// Runs `decode` with its panics turned into errors: rawler panics on some broken files (an
/// exhausted bit pump, a failed assert), which a caller's job or thread would not survive.
pub(crate) fn guarded<T>(path: &Path, decode: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode)).unwrap_or_else(|e| {
        let why = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_default();
        bail!("{}: the raw decoder failed on this file ({why})", path.display())
    })
}

/// An area of the raw only if it holds a 2x2 quad at least and lies inside `(x, y, w, h)`. A broken
/// header can claim one that does not, and indexing by it would run past the pixels.
fn inside(area: Option<rawler::imgop::Rect>, (x, y, w, h): (usize, usize, usize, usize)) -> Option<rawler::imgop::Rect> {
    area.filter(|r| {
        r.d.w >= 2
            && r.d.h >= 2
            && r.p.x >= x
            && r.p.y >= y
            && r.p.x.checked_add(r.d.w).is_some_and(|e| e <= x + w)
            && r.p.y.checked_add(r.d.h).is_some_and(|e| e <= y + h)
    })
}

/// Refuses a raw that development and the CFA pipeline can't take, as a broken file can claim:
/// fewer than 2x2 pixels, fewer samples than pixels, no black or white level, white not above black.
fn check(image: &RawImage) -> Result<()> {
    let samples = image.width.checked_mul(image.height).and_then(|n| n.checked_mul(image.cpp));
    let have = match &image.data {
        RawImageData::Integer(v) => v.len(),
        RawImageData::Float(v) => v.len(),
    };
    ensure!(image.width >= 2 && image.height >= 2, "{}x{} pixels", image.width, image.height);
    ensure!(samples.is_some_and(|n| n <= have), "{}x{} pixels but {have} samples", image.width, image.height);
    let (black, white) = (image.blacklevel.as_vec(), image.whitelevel.as_vec());
    ensure!(!black.is_empty() && !white.is_empty(), "no black or white level");
    let darkest = white.iter().copied().fold(f32::INFINITY, f32::min);
    ensure!(black.iter().all(|&b| b < darkest), "black levels {black:?} not below white {white:?}");
    Ok(())
}

/// White balance coefficients, or none (NaN, developed as 1) when one of R, G and B is not a
/// positive number. rawler divides by AsShotNeutral, and a broken one gives infinities that turn
/// a whole stack black.
fn white_balance(wb: [f32; 4]) -> [f32; 4] {
    if wb[..3].iter().all(|v| v.is_finite() && *v > 0.0) { wb } else { [f32::NAN; 4] }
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

/// Whether the lossless JPEG of a DNG's raw IFD declares restart markers. rawler 0.8 has no
/// restart support and decodes such data to garbage (Galaxy S21 to S23).
fn lossless_jpeg_restarts(src: &RawSource, raw: &IFD) -> bool {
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

/// Decodes `file` as the raw `path`: itself, or a DNG made of it.
fn decode_file(file: &Path, path: &Path) -> Result<RawFile> {
    let src = RawSource::new(file).with_context(|| format!("opening {}", path.display()))?;
    let context = || path.display().to_string();
    if let Some(why) = crate::kind::broken(src.buf()) {
        bail!("{}: a broken file, {why}", path.display());
    }
    let refused = |e| refusal(path, src.buf(), e);
    let dec = rawler::get_decoder(&src).map_err(refused)?;
    let is_dng = crate::kind::has_dng_extension(file);
    if is_dng
        && let Ok(Some(raw)) = dec.ifd(WellKnownIFD::Raw)
        && lossless_jpeg_restarts(&src, &raw)
    {
        bail!("{}: the raw decoder can't read this DNG's compression yet (lossless JPEG with restart markers)", path.display());
    }
    let params = RawDecodeParams::default();
    let mut image = dec.raw_image(&src, &params, false).map_err(refused)?;
    check(&image).with_context(|| format!("{}: a broken raw file", path.display()))?;
    image.active_area = inside(image.active_area, (0, 0, image.width, image.height));
    let active = image.active_area.map_or((0, 0, image.width, image.height), |r| (r.p.x, r.p.y, r.d.w, r.d.h));
    image.crop_area = inside(image.crop_area, active);
    image.wb_coeffs = white_balance(image.wb_coeffs);
    let metadata = dec.raw_metadata(&src, &params).with_context(context)?;
    let collect = |w: WellKnownIFD| -> Vec<(u16, Value)> {
        match dec.ifd(w) {
            Ok(Some(ifd)) => ifd.value_iter().map(|(t, v)| (*t, v.clone())).collect(),
            _ => Vec::new(),
        }
    };
    let (dng_root, mut dng_raw) = if is_dng { (collect(WellKnownIFD::Root), collect(WellKnownIFD::Raw)) } else { (Vec::new(), Vec::new()) };
    crate::opcodes::apply_shading(&mut image, &mut dng_raw);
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

    /// A broken AsShotNeutral (here a BYTE where RATIONALs belong) leaves the frame without white
    /// balance instead of infinite coefficients.
    #[test]
    fn broken_white_balance_is_none() {
        assert_eq!(white_balance([2.0, 1.0, 1.5, f32::NAN])[..3], [2.0, 1.0, 1.5]);
        for wb in [[2.0, f32::INFINITY, 1.5, 1.0], [0.0, 1.0, 1.5, 1.0], [2.0, 1.0, -1.0, 1.0]] {
            assert!(white_balance(wb).iter().all(|v| v.is_nan()));
        }
        let dir = crate::testraw::temp_dir("neutral");
        let p = dir.join("neutral.dng");
        crate::testraw::write_dng(&p, &crate::testraw::bayer(32, 24, vec![4000; 32 * 24]));
        let mut d = std::fs::read(&p).unwrap();
        let at = crate::testraw::ifd0_entry(&d, 50728);
        d[at + 2..at + 4].copy_from_slice(&1u16.to_le_bytes());
        std::fs::write(&p, &d).unwrap();
        let f = decode(&p).unwrap();
        let img = crate::develop_linear(&f.image, None).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(img.data.iter().all(|v| v.is_finite()) && img.data.iter().any(|&v| v > 0.0));
    }

    #[test]
    fn areas_outside_the_raw_are_dropped() {
        let area = |x, y, w, h| Some(Rect { p: Point { x, y }, d: Dim2 { w, h } });
        let whole = (0, 0, 108, 58);
        assert_eq!(inside(area(8, 8, 100, 50), whole), area(8, 8, 100, 50));
        assert_eq!(inside(area(8, 8, 101, 50), whole), None);
        assert_eq!(inside(area(usize::MAX, 0, 2, 1), whole), None);
        assert_eq!(inside(area(8, 8, 1, 50), whole), None);
        // a crop must lie in the active area
        assert_eq!(inside(area(8, 8, 50, 40), (10, 0, 98, 58)), None);
    }

    /// Raws that development would index past or divide by zero with are refused at decoding.
    #[test]
    fn broken_raws_are_refused() {
        use crate::testraw;
        assert!(check(&testraw::bayer(8, 6, vec![1000; 48])).is_ok());
        let mut short = testraw::bayer(8, 6, vec![1000; 48]);
        short.data = RawImageData::Integer(vec![1000; 40]);
        let mut no_white = testraw::bayer(8, 6, vec![1000; 48]);
        no_white.whitelevel = rawler::rawimage::WhiteLevel::new(Vec::<u32>::new());
        let mut dark = testraw::bayer(8, 6, vec![1000; 48]);
        dark.blacklevel = rawler::rawimage::BlackLevel::new(&[20000u32], 1, 1, 1);
        let mut empty = testraw::bayer(8, 6, vec![1000; 48]);
        empty.width = 1;
        for broken in [short, no_white, dark, empty] {
            assert!(check(&broken).is_err());
        }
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
}
