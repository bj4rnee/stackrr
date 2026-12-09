//! HEIC and HEIF stills: the default format of iPhones and an option on Samsung phones. Decoded by
//! heifer, pure Rust without unsafe code.

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use stackrr_core::{Frame, Image};
use std::io::BufReader;
use std::path::Path;

pub const EXTENSIONS: &[&str] = &["heic", "heif"];

/// Largest picture decoded, in pixels: the 48 to 108 MP modes of phones fit. A file that declares
/// more is refused before its pixels are allocated.
const MAX_PIXELS: u64 = 1 << 27;

/// Runs `f` with its panics turned into errors, like the raw decoder: a broken file must not take
/// a job or a thread down with it.
fn guarded<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|e| {
        let why = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_default();
        bail!("the HEIF decoder failed on this file ({why})")
    })
}

/// The primary picture of a HEIF file in display orientation: the file's crop, rotation and mirror
/// are applied, its EXIF orientation only repeats them. An HDR gain map is left out.
///
/// With an ICC profile (iPhones write Display P3) the samples stay as coded and the profile goes
/// with them, as with a JPEG. Without one they are converted from the file's colour description to
/// sRGB, which untagged images are taken for.
pub fn load(path: &Path) -> Result<Frame> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    guarded(|| decode(&bytes)).with_context(|| format!("decoding {}", path.display()))
}

fn decode(bytes: &[u8]) -> Result<Frame> {
    let info = heifer::read_info(bytes)?;
    let tagged = heifer::read_metadata(bytes)?.icc_profile.is_some();
    let options = heifer::Options::new().with_max_pixels(MAX_PIXELS);
    if info.bit_depth <= 8 {
        let img = if tagged { heifer::decode_rgba8(bytes, &options)? } else { heifer::decode_srgb_rgba8(bytes, &options)? };
        Ok(Frame::new(rgb(&img.data, img.width, img.height, 255.0)?, 8))
    } else {
        let img = if tagged { heifer::decode_with_options(bytes, &options)? } else { heifer::decode_srgb_with_options(bytes, &options)? };
        let max = ((1u32 << img.bit_depth.min(16)) - 1) as f32;
        Ok(Frame::new(rgb(&img.data, img.width, img.height, max)?, 16))
    }
}

/// RGB in `[0, 1]` of RGBA samples up to `max`. Alpha is dropped, as for other images.
fn rgb<S: Copy + Into<f32> + Sync>(rgba: &[S], w: u32, h: u32, max: f32) -> Result<Image> {
    let (w, h) = (w as usize, h as usize);
    ensure!(rgba.len() == w * h * 4, "{} samples for {w}×{h} pixels", rgba.len());
    let data = rgba.par_chunks_exact(4).flat_map_iter(|p| [p[0], p[1], p[2]].map(|v| v.into() / max)).collect();
    Ok(Image { w, h, c: 3, data })
}

fn metadata(path: &Path) -> Result<heifer::Metadata> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    guarded(|| Ok(heifer::read_metadata_reader(BufReader::new(file))?)).with_context(|| format!("reading {}", path.display()))
}

/// The ICC profile of a HEIF file, read from the container without decoding the picture.
pub fn icc(path: &Path) -> Option<Vec<u8>> {
    metadata(path).ok()?.icc_profile
}

/// The EXIF data of a HEIF file as a TIFF structure (`II*\0` or `MM\0*` first), if it has any.
pub fn exif(path: &Path) -> Result<Option<Vec<u8>>> {
    Ok(metadata(path)?.exif)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A HEIC file of a `w`×`h` gradient, tagged with `icc` if given, with `exif` if given.
    fn heic(w: u32, h: u32, icc: Option<Vec<u8>>, exif: Option<Vec<u8>>) -> Vec<u8> {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.extend([x * 255 / (w - 1), y * 255 / (h - 1), 128, 255].map(|v| v as u16));
            }
        }
        let img = heifer::Image::new(w, h, 8, false, data);
        let mut meta = heifer::Metadata::new();
        if let Some(p) = icc {
            meta = meta.with_icc_profile(p);
        }
        if let Some(e) = exif {
            meta = meta.with_exif(e);
        }
        let options = heifer::EncodeOptions::new().with_quality(95);
        heifer::encode_with_metadata(&img, &meta, &options).unwrap()
    }

    fn temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("stackrr-heif-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn decodes_in_unit_range_at_its_size() {
        let p = temp("a.heic", &heic(64, 48, None, None));
        let f = load(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!((f.image.w, f.image.h, f.image.c, f.bits), (64, 48, 3, 8));
        // the gradient survives coding: dark at the top left, red at the right, green at the bottom
        let px = |x: usize, y: usize| f.image.px(x, y).to_vec();
        assert!(px(1, 1)[0] < 0.1 && px(62, 1)[0] > 0.9 && px(1, 46)[1] > 0.9, "{:?} {:?} {:?}", px(1, 1), px(62, 1), px(1, 46));
    }

    /// 10-bit HEIC (Samsung's high efficiency option, HDR photos) keeps its depth: 16-bit frames in
    /// the same `[0, 1]` scale.
    #[test]
    fn ten_bits_become_a_16_bit_frame() {
        let (w, h) = (64u32, 48u32);
        let data = (0..w * h).flat_map(|i| [(i % w) * 65535 / (w - 1), 32768, 16384, 65535].map(|v| v as u16)).collect();
        let img = heifer::Image::new(w, h, 16, false, data);
        let options = heifer::EncodeOptions::new().with_quality(95).with_bit_depth(10);
        let p = temp("d.heic", &heifer::encode_with_metadata(&img, &heifer::Metadata::new(), &options).unwrap());
        let f = load(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!((f.image.w, f.image.h, f.bits), (64, 48, 16));
        let (left, mid) = (f.image.px(1, 24).to_vec(), f.image.px(32, 24).to_vec());
        assert!(left[0] < 0.05 && (mid[1] - 0.5).abs() < 0.03 && (mid[2] - 0.25).abs() < 0.03, "{left:?} {mid:?}");
    }

    #[test]
    fn the_icc_profile_travels_with_the_samples() {
        let profile = b"not really a profile, carried as is".to_vec();
        let p = temp("b.heic", &heic(32, 32, Some(profile.clone()), None));
        assert_eq!(icc(&p), Some(profile));
        let q = temp("c.heic", &heic(32, 32, None, None));
        assert_eq!(icc(&q), None);
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&q).unwrap();
    }

    #[test]
    fn broken_files_are_errors() {
        let good = heic(64, 48, None, None);
        for (name, bytes) in [("cut.heic", good[..good.len() / 2].to_vec()), ("empty.heic", Vec::new()), ("text.heic", b"hello".to_vec())] {
            let p = temp(name, &bytes);
            let err = load(&p).err().map(|e| format!("{e:#}")).unwrap_or_default();
            assert!(err.contains(name), "{name}: {err}");
            assert_eq!(icc(&p), None);
            std::fs::remove_file(&p).unwrap();
        }
    }
}
