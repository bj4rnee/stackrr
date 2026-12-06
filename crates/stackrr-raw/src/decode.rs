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
fn guarded(path: &Path, decode: impl FnOnce() -> Result<RawFile>) -> Result<RawFile> {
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

fn decode_file(path: &Path) -> Result<RawFile> {
    let src = RawSource::new(path).with_context(|| format!("opening {}", path.display()))?;
    let context = || path.display().to_string();
    let dec = rawler::get_decoder(&src).with_context(context)?;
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
    let is_dng = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"));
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
        let err = guarded(Path::new("x.ORF"), || panic!("Can't refill bitpump, buffer exhausted")).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("x.ORF") && err.contains("bitpump"), "{err}");
    }

    #[test]
    fn areas_outside_the_raw_are_dropped() {
        let area = |x, y, w, h| Some(Rect { p: Point { x, y }, d: Dim2 { w, h } });
        assert_eq!(inside(area(8, 8, 100, 50), 108, 58), area(8, 8, 100, 50));
        assert_eq!(inside(area(8, 8, 101, 50), 108, 58), None);
        assert_eq!(inside(area(usize::MAX, 0, 2, 1), 108, 58), None);
    }
}
