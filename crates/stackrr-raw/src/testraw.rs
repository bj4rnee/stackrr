//! Synthetic raws for tests: in-memory images, and DNG files written by stackrr's own writer.

use crate::decode::RawFile;
use crate::dng::{DngOut, write_cfa_dng};
use crate::look::Look;
use rawler::RawImage;
use rawler::cfa::{CFA, PlaneColor};
use rawler::decoders::{Camera, RawMetadata};
use rawler::formats::tiff::Value;
use rawler::rawimage::{BlackLevel, CFAConfig, RawPhotometricInterpretation, WhiteLevel};
use std::path::{Path, PathBuf};

/// As-shot white balance of the synthetic raws.
pub const WB: [f32; 4] = [2.0, 1.0, 1.5, f32::NAN];
pub const BLACK: u32 = 512;
pub const WHITE: u32 = 16383;

fn image(w: usize, h: usize, cpp: usize, photometric: RawPhotometricInterpretation, data: Vec<u16>) -> RawImage {
    assert_eq!(data.len(), w * h * cpp);
    let black = BlackLevel::new(&vec![BLACK; cpp], 1, 1, cpp);
    let white = WhiteLevel::new(vec![WHITE; cpp]);
    let mut img = RawImage::new_with_data(
        Camera::default(),
        rawler::RawImageData::Integer(data),
        w * cpp,
        h,
        cpp,
        WB,
        photometric,
        Some(black),
        Some(white),
        false,
    );
    img.bps = 16;
    img
}

/// A LinearRaw image of `w`x`h` pixels, three samples each.
pub fn linear(w: usize, h: usize, data: Vec<u16>) -> RawImage {
    image(w, h, 3, RawPhotometricInterpretation::LinearRaw, data)
}

/// An RGGB mosaic of `w`x`h` samples.
pub fn bayer(w: usize, h: usize, data: Vec<u16>) -> RawImage {
    mosaic(w, h, "RGGB", data)
}

/// A mosaic of `w`x`h` samples with the pattern `cfa`.
pub fn mosaic(w: usize, h: usize, cfa: &str, data: Vec<u16>) -> RawImage {
    let photometric = RawPhotometricInterpretation::Cfa(CFAConfig::new(&CFA::new(cfa), &PlaneColor::new("RGB")));
    image(w, h, 1, photometric, data)
}

/// The raw sample of linear value `v` (0 to 1 of the range) in channel `c`, white balanced: a
/// neutral subject gives the same `v` in every channel after development.
pub fn sample(v: f32, c: usize) -> u16 {
    (BLACK as f32 + v * (WHITE - BLACK) as f32 / WB[c]).round() as u16
}

/// `image` written as a DNG at `path`, as from a camera without DNG tags of its own.
pub fn write_dng(path: &Path, image: &RawImage) {
    write_dng_with(path, image, Vec::new());
}

/// `image` written as a DNG at `path` with the raw IFD tags `raw_tags`, such as opcode lists.
pub fn write_dng_with(path: &Path, image: &RawImage, raw_tags: Vec<(u16, Value)>) {
    let source = RawFile {
        path: path.to_path_buf(),
        image: image.clone(),
        metadata: RawMetadata::default(),
        dng_root: Vec::new(),
        dng_raw: raw_tags,
        xpacket: None,
    };
    let out = DngOut { source: &source, look: Look::default(), software: "test".into(), copy_raw_tags: true, description: None };
    write_cfa_dng(path, image, &out).unwrap();
}

/// Offset and entry count of IFD 0 of a DNG from [`write_dng`], which is little-endian.
pub fn ifd0(d: &[u8]) -> (usize, usize) {
    assert_eq!(&d[..2], b"II");
    let first = u32::from_le_bytes([d[4], d[5], d[6], d[7]]) as usize;
    (first, u16::from_le_bytes([d[first], d[first + 1]]) as usize)
}

/// Offset of the IFD 0 entry of `tag` in a DNG from [`write_dng`].
pub fn ifd0_entry(d: &[u8], tag: u16) -> usize {
    let (first, entries) = ifd0(d);
    (0..entries).map(|k| first + 2 + 12 * k).find(|&e| u16::from_le_bytes([d[e], d[e + 1]]) == tag).unwrap()
}

/// A folder for the files of test `name`. The test removes it.
pub fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("stackrr-raw-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
