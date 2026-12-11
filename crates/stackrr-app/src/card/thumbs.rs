//! Small previews and what they show: a thumbnail for contact sheets, a blurred miniature for
//! "same scene?" and a grid of tile sharpness for "where is the focus?".

use super::meta::FileMeta;
use anyhow::{Context, Result};
use image::DynamicImage;
use stackrr_core::resample::{Kernel, fit_within, resize_to};
use stackrr_core::{Image, Orientation};
use std::io::{Read, Seek, SeekFrom};

/// Longer side of thumbnails.
pub const THUMB: usize = 320;
/// Size of the miniature compared for scene similarity.
pub const MINI: (usize, usize) = (64, 48);
/// Tiles of the sharpness grid.
pub const TILES: (usize, usize) = (12, 9);

pub struct Visual {
    /// JPEG of the thumbnail in display orientation.
    pub jpeg: Vec<u8>,
    pub size: (usize, usize),
    /// Gray miniature, blurred, mean 0 and unit variance, `MINI` sized (landscape layout).
    pub mini: Vec<f32>,
    /// Sharpness per tile (Laplacian energy of the thumbnail), row-major `TILES`.
    pub tiles: Vec<f32>,
}

fn decode_preview(m: &FileMeta) -> Result<Option<DynamicImage>> {
    let Some(e) = m.preview_for(THUMB) else { return Ok(None) };
    let mut f = std::fs::File::open(&m.path)?;
    f.seek(SeekFrom::Start(e.at))?;
    let mut buf = vec![0u8; e.len as usize];
    f.read_exact(&mut buf)?;
    Ok(Some(image::load_from_memory_with_format(&buf, image::ImageFormat::Jpeg)?))
}

/// A file without an embedded JPEG decoded in display orientation, straight to thumbnail size where
/// the format allows.
fn picture(path: &std::path::Path) -> Result<Image> {
    if stackrr_io::load::has_extension(path, stackrr_io::heif::EXTENSIONS)
        && let Some(f) = stackrr_io::heif::thumbnail(path, THUMB)?
    {
        return Ok(f.image);
    }
    Ok(stackrr_io::load_frame(path)?.image)
}

/// The thumbnail and features of a file: from its embedded preview when one is known, else from
/// a raw's largest embedded JPEG, else from the image itself.
pub fn visual(m: &FileMeta) -> Result<Visual> {
    let raw = stackrr_io::is_raw_path(&m.path);
    let decoded = match decode_preview(m) {
        Ok(Some(img)) => Some(img),
        _ if raw => stackrr_raw::look::embedded_jpeg(&m.path),
        _ => None,
    };
    let (img, oriented) = match decoded {
        Some(d) => {
            // shrink while still 8-bit: a full 3200 px preview as floats is 90 MB per thread
            let rgb = d.thumbnail(THUMB as u32, THUMB as u32).into_rgb32f();
            let (w, h) = rgb.dimensions();
            (Image { w: w as usize, h: h as usize, c: 3, data: rgb.into_raw() }, false)
        }
        None => (picture(&m.path).with_context(|| format!("decoding {}", m.path.display()))?, true),
    };
    let (w, h) = fit_within(img.w, img.h, THUMB);
    let mut small = if (w, h) == (img.w, img.h) { img } else { resize_to(&img, w, h, Kernel::Triangle) };
    if !oriented && let Some(o) = m.orientation {
        small = small.oriented(Orientation::from_exif(o));
    }
    let rgb: Vec<u8> = small.data.iter().map(|&v| stackrr_io::save::to_u8(v, true)).collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85).encode(&rgb, small.w as u32, small.h as u32, image::ExtendedColorType::Rgb8)?;
    let gray: Vec<f32> = small.data.chunks(3).map(|p| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]).collect();
    Ok(Visual { jpeg, size: (small.w, small.h), mini: mini(&gray, small.w, small.h), tiles: tiles(&gray, small.w, small.h) })
}

/// The gray image squeezed to `MINI` (landscape layout, portraits are turned), blurred and normalized.
fn mini(gray: &[f32], w: usize, h: usize) -> Vec<f32> {
    // portraits turned to landscape, so neighbors in different orientations still compare
    let (g, w, h): (Vec<f32>, usize, usize) =
        if h > w { ((0..w).flat_map(|x| (0..h).rev().map(move |y| gray[y * w + x])).collect(), h, w) } else { (gray.to_vec(), w, h) };
    let img = Image { w, h, c: 1, data: g };
    let m = resize_to(&img, MINI.0, MINI.1, Kernel::Triangle);
    let blurred = stackrr_core::metrics::gaussian(&m.data, MINI.0, MINI.1, 1.0);
    let n = blurred.len() as f32;
    let mean = blurred.iter().sum::<f32>() / n;
    let sd = (blurred.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n).sqrt().max(1e-6);
    blurred.iter().map(|v| (v - mean) / sd).collect()
}

/// Laplacian energy per tile, in display orientation.
fn tiles(gray: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut t = vec![0f32; TILES.0 * TILES.1];
    let mut n = vec![0u32; TILES.0 * TILES.1];
    for y in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            let c = gray[y * w + x];
            let lap = 4.0 * c - gray[y * w + x - 1] - gray[y * w + x + 1] - gray[(y - 1) * w + x] - gray[(y + 1) * w + x];
            let i = (y * TILES.1 / h) * TILES.0 + x * TILES.0 / w;
            t[i] += lap * lap;
            n[i] += 1;
        }
    }
    t.iter().zip(&n).map(|(e, &k)| (e / k.max(1) as f32).sqrt()).collect()
}

/// Similarity of two miniatures: the best normalized correlation over shifts of up to 3 pixels
/// (5 % of the width), so handheld drift between neighbors still counts as the same scene.
pub fn similarity(a: &[f32], b: &[f32]) -> f32 {
    let (w, h) = (MINI.0 as i32, MINI.1 as i32);
    let mut best = -1f32;
    for dy in -3i32..=3 {
        for dx in -3i32..=3 {
            let (mut sa, mut sb, mut saa, mut sbb, mut sab, mut n) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
            for y in 3..h - 3 {
                for x in 3..w - 3 {
                    let p = a[(y * w + x) as usize] as f64;
                    let q = b[((y + dy) * w + x + dx) as usize] as f64;
                    sa += p;
                    sb += q;
                    saa += p * p;
                    sbb += q * q;
                    sab += p * q;
                    n += 1.0;
                }
            }
            let cov = sab / n - (sa / n) * (sb / n);
            let var = (saa / n - (sa / n).powi(2)) * (sbb / n - (sb / n).powi(2));
            if var > 0.0 {
                best = best.max((cov / var.sqrt()) as f32);
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similar_scenes_correlate_and_others_do_not() {
        let scene = |phase: f32| -> Vec<f32> {
            let g: Vec<f32> = (0..96 * 72).map(|i| ((i % 96) as f32 * 0.21 + phase).sin() * ((i / 96) as f32 * 0.13).cos()).collect();
            mini(&g, 96, 72)
        };
        let a = scene(0.0);
        assert!(similarity(&a, &scene(0.05)) > 0.9);
        let other: Vec<f32> = mini(&(0..96 * 72).map(|i| ((i * 7919) % 97) as f32).collect::<Vec<_>>(), 96, 72);
        assert!(similarity(&a, &other) < 0.5);
    }
}
