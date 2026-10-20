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
    let src = RawSource::new(path).with_context(|| format!("opening {}", path.display()))?;
    let context = || path.display().to_string();
    let dec = rawler::get_decoder(&src).with_context(context)?;
    let params = RawDecodeParams::default();
    let image = dec.raw_image(&src, &params, false).with_context(context)?;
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
