use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder, ImageReader};
use stackrr_core::{Error, Frame, FrameSource, Image};
use std::collections::HashSet;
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

/// Files of a stack: explicit files, or the stackable files of a directory sorted by name. Images
/// of a directory named like one of its raws are left out: the camera's JPEGs of raw + JPEG
/// shots, or exports of the raws. Plus watch out for hidden `._` files...
pub fn collect_inputs(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let hidden = |q: &Path| q.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"."));
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            let entries = std::fs::read_dir(p)?.filter_map(|e| e.ok().map(|e| e.path()));
            // regular files only: a folder named like an image is no frame, and reading a pipe waits for a writer
            let mut v: Vec<PathBuf> = entries.filter(|q| is_stackable(q) && !hidden(q) && q.is_file()).collect();
            let raws: HashSet<_> = v.iter().filter(|q| is_raw_path(q)).filter_map(|q| q.file_stem().map(|s| s.to_owned())).collect();
            v.retain(|q| is_raw_path(q) || q.file_stem().is_none_or(|s| !raws.contains(s)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_leave_out_images_named_like_their_raws() {
        let dir = std::env::temp_dir().join(format!("stackrr-inputs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["a.NEF", "a.JPG", "b.NEF", "b.jpg", "c.tif", "a.NEF.xmp"] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let names: Vec<_> = collect_inputs(std::slice::from_ref(&dir)).unwrap().iter().map(|p| p.file_name().unwrap().to_owned()).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["a.NEF", "b.NEF", "c.tif"]);
    }

    /// A folder or a pipe named like an image is no frame. Reading a pipe would wait for a writer.
    #[cfg(unix)]
    #[test]
    fn directories_leave_out_what_is_not_a_file() {
        let dir = std::env::temp_dir().join(format!("stackrr-special-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("b.tif")).unwrap();
        std::fs::write(dir.join("c.tif"), b"").unwrap();
        assert!(std::process::Command::new("mkfifo").arg(dir.join("a.ORF")).status().unwrap().success());
        let names: Vec<_> = collect_inputs(std::slice::from_ref(&dir)).unwrap().iter().map(|p| p.file_name().unwrap().to_owned()).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["c.tif"]);
    }

    #[test]
    fn directories_leave_out_hidden_files() {
        // A ._ file can crash the whole stack: "No decoder found".
        let dir = std::env::temp_dir().join(format!("stackrr-hidden-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["a.ORF", "._a.ORF", ".b.tif", "c.tif"] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let names: Vec<_> = collect_inputs(std::slice::from_ref(&dir)).unwrap().iter().map(|p| p.file_name().unwrap().to_owned()).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["a.ORF", "c.tif"]);
    }
}
