use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder, ImageReader};
use stackrr_core::{Error, Frame, FrameSource, Image};
use std::path::{Path, PathBuf};

pub const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "tif", "tiff"];

pub const RAW_EXTENSIONS: &[&str] = &[
    "orf", "ori", "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "raf", "rw2", "rwl", "pef", "srw", "3fr", "fff", "iiq", "erf",
    "mef", "mos", "mrw", "kdc", "dcr", "x3f", "raw",
];

pub fn has_extension(p: &Path, list: &[&str]) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| list.contains(&e.to_ascii_lowercase().as_str()))
}

pub fn is_raw_path(p: &Path) -> bool {
    has_extension(p, RAW_EXTENSIONS)
}

pub fn is_stackable(p: &Path) -> bool {
    has_extension(p, IMAGE_EXTENSIONS) || is_raw_path(p)
}

fn decoder(path: &Path) -> Result<impl ImageDecoder> {
    ImageReader::open(path)
        .with_context(|| format!("reading {}", path.display()))?
        .with_guessed_format()?
        .into_decoder()
        .with_context(|| format!("decoding {}", path.display()))
}

/// Decode an image file in display orientation.
pub fn load_frame(path: &Path) -> Result<Frame> {
    let mut decoder = decoder(path)?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).with_context(|| format!("decoding {}", path.display()))?;
    img.apply_orientation(orientation);
    let bits = match &img {
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageLumaA8(_) | DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgba8(_) => 8,
        DynamicImage::ImageLuma16(_) | DynamicImage::ImageLumaA16(_) | DynamicImage::ImageRgb16(_) | DynamicImage::ImageRgba16(_) => 16,
        _ => 32,
    };
    let rgb = img.into_rgb32f();
    let (w, h) = rgb.dimensions();
    Ok(Frame::new(Image { w: w as usize, h: h as usize, c: 3, data: rgb.into_raw() }, bits))
}

/// The embedded ICC profile of a TIFF, JPEG or PNG file.
pub fn read_icc(path: &Path) -> Option<Vec<u8>> {
    decoder(path).ok()?.icc_profile().ok().flatten()
}

/// Files of a stack: explicit files, or the stackable files of a directory sorted by name.
pub fn collect_inputs(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            let mut v: Vec<PathBuf> = std::fs::read_dir(p)?.filter_map(|e| e.ok().map(|e| e.path())).filter(|q| is_stackable(q)).collect();
            v.sort();
            out.extend(v);
        } else {
            out.push(p.clone());
        }
    }
    if out.is_empty() {
        bail!("no input images");
    }
    Ok(out)
}

pub struct PathSource(pub Vec<PathBuf>);

impl FrameSource for PathSource {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn load(&self, index: usize) -> stackrr_core::Result<Frame> {
        load_frame(&self.0[index]).map_err(Error::source)
    }
}
