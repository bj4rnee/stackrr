//! Display rendering of developed raws: a tone curve fitted to the camera's own JPEG rendering.

use rawler::imgop::srgb::srgb_apply_gamma;
use rayon::prelude::*;
use stackrr_core::Image;
use stackrr_core::resample::{Kernel, fit_within, resize_to};
use std::path::Path;

/// Per-channel log-logistic curve `(1 + k) x^c / (x^c + k)` on linear values (sensor white stays
/// white), followed by the sRGB transfer curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub contrast: f32,
    pub k: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self { contrast: 1.7, k: 0.056 }
    }
}

const LUT_SIZE: usize = 4096;

impl Look {
    /// Display-linear value of a linear value in `[0, 1]`.
    pub fn tone(&self, x: f32) -> f32 {
        let z = x.clamp(0.0, 1.0).powf(self.contrast);
        (1.0 + self.k) * z / (z + self.k)
    }

    /// Apply to linear RGB in place; the result is sRGB-encoded.
    pub fn apply(&self, img: &mut Image) {
        let lut: Vec<f32> = (0..=LUT_SIZE).map(|i| srgb_apply_gamma(self.tone((i as f32 / LUT_SIZE as f32).powi(2)))).collect();
        img.data.par_iter_mut().for_each(|v| {
            let t = v.clamp(0.0, 1.0).sqrt() * LUT_SIZE as f32;
            let i = (t as usize).min(LUT_SIZE - 1);
            let f = t - i as f32;
            *v = lut[i] + (lut[i + 1] - lut[i]) * f;
        });
    }

    /// The curve whose luminance distribution on `linear` best matches the camera's rendering
    /// `camera` (sRGB-encoded) of the same frame; `None` if the fit is poor or ends at the edge
    /// of the search range.
    pub fn fit(linear: &Image, camera: &Image) -> Option<Look> {
        if linear.data.len() < 3 || camera.data.len() < 3 {
            return None;
        }
        let quantiles = |img: &Image, decode: bool| -> Vec<f32> {
            let mut y: Vec<f32> = img
                .data
                .chunks(3)
                .map(|p| {
                    let c = |v: f32| if decode { srgb_to_linear(v) } else { v.max(0.0) };
                    0.2126 * c(p[0]) + 0.7152 * c(p[1]) + 0.0722 * c(p[2])
                })
                .collect();
            y.sort_by(f32::total_cmp);
            (2..=98).map(|p| y[(y.len() - 1) * p / 100]).collect()
        };
        let (x, y) = (quantiles(linear, false), quantiles(camera, true));
        let pairs: Vec<(f32, f32)> = x.into_iter().zip(y).filter(|&(a, b)| a > 1e-4 && b > 1e-4).collect();
        if pairs.len() < 50 {
            return None;
        }
        let error = |l: &Look| -> f32 {
            let e: f32 = pairs.iter().map(|&(a, b)| (l.tone(a).max(1e-6).log2() - b.log2()).powi(2)).sum();
            (e / pairs.len() as f32).sqrt()
        };
        let mut best = (f32::MAX, (0, 0));
        for ci in 0..=28 {
            for ki in 0..=90 {
                let e = error(&grid(ci, ki));
                if e < best.0 {
                    best = (e, (ci, ki));
                }
            }
        }
        let (e, (ci, ki)) = best;
        (e < 0.4 && (1..28).contains(&ci) && (1..90).contains(&ki)).then(|| grid(ci, ki))
    }

    /// Fit to the JPEG embedded in a raw file; `linear` is a development of that file.
    pub fn from_camera(path: &Path, linear: &Image) -> Option<Look> {
        let camera = embedded_jpeg(path)?;
        let rgb = camera.to_rgb32f();
        let img = Image { w: rgb.width() as usize, h: rgb.height() as usize, c: 3, data: rgb.into_raw() };
        let small = |i: &Image| {
            let (w, h) = fit_within(i.w, i.h, 512);
            resize_to(i, w, h, Kernel::Triangle)
        };
        Look::fit(&small(linear), &small(&img))
    }
}

fn grid(ci: i32, ki: i32) -> Look {
    Look { contrast: 1.0 + ci as f32 * 0.05, k: (-9.0 + ki as f32 * 0.1).exp2() }
}

fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// Width, height and number of components of a baseline or progressive JPEG stream starting at `d`.
fn jpeg_size(d: &[u8]) -> Option<(u32, u32, u8)> {
    let be16 = |i: usize| d.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize);
    let mut p = 2;
    while p < d.len().min(1 << 20) {
        if d[p] != 0xff {
            return None;
        }
        let marker = *d.get(p + 1)?;
        match marker {
            0xc0..=0xc2 => return Some((be16(p + 7)? as u32, be16(p + 5)? as u32, *d.get(p + 9)?)),
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf | 0xda => return None,
            _ => p += 2 + be16(p + 2)?,
        }
    }
    None
}

/// The camera's JPEG rendering embedded in a raw file: the smallest color one with at least 400
/// pixels on the long side, else the largest. Gray ones count only in files without color ones:
/// Apple ProRAW embeds gray masks next to its preview.
pub fn embedded_jpeg(path: &Path) -> Option<image::DynamicImage> {
    let data = std::fs::read(path).ok()?;
    let mut candidates: Vec<(usize, u32, u32, u8)> = Vec::new();
    for i in 0..data.len().saturating_sub(4) {
        if data[i] == 0xff
            && data[i + 1] == 0xd8
            && data[i + 2] == 0xff
            && let Some((w, h, components)) = jpeg_size(&data[i..])
            && w > 0
            && h > 0
        {
            candidates.push((i, w, h, components));
        }
    }
    if candidates.iter().any(|c| c.3 == 3) {
        candidates.retain(|c| c.3 == 3);
    }
    let area = |c: &(usize, u32, u32, u8)| c.1 as u64 * c.2 as u64;
    let usable = candidates.iter().filter(|c| c.1.max(c.2) >= 400).min_by_key(|c| area(c));
    let (offset, ..) = *usable.or_else(|| candidates.iter().max_by_key(|c| area(c)))?;
    image::load_from_memory_with_format(&data[offset..], image::ImageFormat::Jpeg).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_stays_white_and_curve_rises() {
        let l = Look::default();
        assert!((l.tone(1.0) - 1.0).abs() < 1e-6);
        assert_eq!(l.tone(0.0), 0.0);
        assert!((1..100).all(|i| l.tone(i as f32 / 100.0) > l.tone((i - 1) as f32 / 100.0)));
    }

    #[test]
    fn fit_recovers_a_known_curve() {
        let truth = Look { contrast: 1.45, k: 0.09 };
        let n = 4096;
        let linear = Image { w: n, h: 1, c: 3, data: (0..n * 3).map(|i| ((i / 3) as f32 / n as f32).powi(3)).collect() };
        let mut camera = linear.clone();
        truth.apply(&mut camera);
        let l = Look::fit(&linear, &camera).unwrap();
        assert!((l.contrast - truth.contrast).abs() < 0.06 && (l.k.log2() - truth.k.log2()).abs() < 0.15, "{l:?}");
    }

    #[test]
    fn jpeg_size_reads_the_frame_header() {
        let jpeg = |components| {
            let mut j = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00];
            j.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08, 0x01, 0xe0, 0x02, 0x80, components]);
            j
        };
        assert_eq!(jpeg_size(&jpeg(3)), Some((640, 480, 3)));
        assert_eq!(jpeg_size(&jpeg(1)), Some((640, 480, 1)));
    }
}
