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

/// A NEF of a Nikon Z 8 (rawler refuses for HE compression), with `data` as its raw data.
pub fn nikon_he(data: &[u8]) -> Vec<u8> {
    fn ifd(entries: &[(u16, u16, u32, u32)]) -> Vec<u8> {
        let mut v = (entries.len() as u16).to_le_bytes().to_vec();
        for &(tag, typ, count, value) in entries {
            v.extend([tag.to_le_bytes(), typ.to_le_bytes()].concat());
            v.extend([count.to_le_bytes(), value.to_le_bytes()].concat());
        }
        v.extend([0; 4]);
        v
    }
    const HEADER: &[u8] = b"II*\0\x08\0\0\0";
    let (make, model) = (b"NIKON CORPORATION\0", b"NIKON Z 8\0");
    // compression mode 13 at byte 10 of tag 0x51
    let note = [b"Nikon\0\x02\x11\0\0", HEADER, &ifd(&[(0x51, 7, 12, 8 + 18)]), &[0; 10], &[13, 0]].concat();
    let make_at = 8 + 2 + 10 * 12 + 4;
    let model_at = make_at + make.len() as u32;
    let exif_at = model_at + model.len() as u32;
    let note_at = exif_at + 18;
    let data_at = note_at + note.len() as u32;
    let root = ifd(&[
        (256, 4, 1, 32),
        (257, 4, 1, 24),
        (258, 3, 1, 14),
        (259, 3, 1, 34713),
        (271, 2, make.len() as u32, make_at),
        (272, 2, model.len() as u32, model_at),
        (273, 4, 1, data_at),
        (279, 4, 1, data.len() as u32),
        (0x828e, 1, 4, u32::from_le_bytes([0, 1, 1, 2])),
        (34665, 4, 1, exif_at),
    ]);
    [HEADER, &root, make, model, &ifd(&[(37500, 7, note.len() as u32, note_at)]), &note, data].concat()
}

/// A raw at `path` that only the fake converter can read. It does `mode` with it, see
/// `examples/fake_converter.rs` and gets `image` as the DNG.
pub fn high_efficiency(path: &Path, mode: &str, image: &RawImage) {
    let dng = path.with_extension("tmp.dng");
    write_dng(&dng, image);
    std::fs::write(path, nikon_he(&[format!("#fake {mode}\n").as_bytes(), &std::fs::read(&dng).unwrap()].concat())).unwrap();
    std::fs::remove_file(&dng).unwrap();
}

/// The fake converter in `dir`, where it lists its runs in `runs.txt`. `cargo test --workspace`
/// builds it as an example of this crate.
pub fn fake_converter(dir: &Path) -> PathBuf {
    let name = format!("fake_converter{}", std::env::consts::EXE_SUFFIX);
    let test = std::env::current_exe().unwrap();
    let built = test.ancestors().map(|a| a.join("examples").join(&name)).find(|p| p.is_file());
    let path = dir.join(&name);
    std::fs::copy(built.expect("the fake converter, build it with cargo test --workspace"), &path).unwrap();
    path
}

/// The runs of the fake converter in `dir`, the names of their files.
pub fn converter_runs(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("runs.txt")).unwrap_or_default().lines().map(String::from).collect()
}
