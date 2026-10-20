//! Grey conversion and the contrast map used as focus measure.

use crate::blur::blur;
use crate::image::{Image, Plane16};
use crate::resample::{Kernel, resize_u16};
use rayon::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GreyMode {
    /// `(R + G + B) / 3` in the integer form of the source bit depth.
    Mean,
    /// Rec. 709 luma.
    Luma709,
}

/// 16-bit grey image. `bits` is the source bit depth: 8-bit sources use `Σ * 85`, 16-bit
/// sources `(Σ * 85) >> 8` (which is `Σ/3 * 255/256`).
pub fn grey(frame: &Image, bits: u8, mode: GreyMode) -> Plane16 {
    assert!(frame.c >= 3);
    let c = frame.c;
    let mut out = Plane16::new(frame.w, frame.h);
    out.data.par_iter_mut().enumerate().for_each(|(i, o)| {
        let p = &frame.data[i * c..i * c + 3];
        *o = match mode {
            GreyMode::Mean => match bits {
                8 => {
                    let s: u32 = p.iter().map(|&v| (v * 255.0).round() as u32).sum();
                    (s * 85) as u16
                }
                16 => {
                    let s: u32 = p.iter().map(|&v| (v * 65535.0).round() as u32).sum();
                    ((s * 85) >> 8) as u16
                }
                _ => ((p[0] + p[1] + p[2]) * 21845.0).clamp(0.0, 65535.0) as u16,
            },
            GreyMode::Luma709 => ((0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]) * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16,
        };
    });
    out
}

/// Scale of the grey image used for alignment and the focus measure: 0.5, at most 6000 px wide.
pub fn detection_scale(w: usize) -> f32 {
    let s = 0.5f32;
    if w as f32 * s > 6000.0 { 6000.0 / w as f32 } else { s }
}

pub fn grey_reduced(grey: &Plane16) -> Plane16 {
    let s = detection_scale(grey.w);
    let w2 = (grey.w as f32 * s + 0.01) as usize;
    let h2 = (grey.h as f32 * s + 0.01) as usize;
    resize_u16(grey, w2, h2, s, s, Kernel::Cubic)
}

/// `min(65535, 110 * |s - b| / (100 * max(s, b)/65535 + 10))` in integer arithmetic.
pub fn texture(src: &Plane16, blurred: &Plane16) -> Plane16 {
    assert_eq!((src.w, src.h), (blurred.w, blurred.h));
    let mut out = Plane16::new(src.w, src.h);
    out.data.par_iter_mut().zip(src.data.par_iter().zip(blurred.data.par_iter())).for_each(|(o, (&s, &b))| {
        let (s, b) = (s as u32, b as u32);
        let d = s.abs_diff(b);
        let m = s.max(b);
        let den = (((m * 100) as u64 * 0x8000_8001) >> 47) as u32 + 10;
        *o = ((d * 110) / den).min(0xffff) as u16;
    });
    out
}

/// Contrast map of a reduced grey frame: texture against a blur of `0.0375 * radius %`, then blurred
/// by `0.15 * radius %` of the larger side.
pub fn contrast_map(grey_reduced: &Plane16, radius: f64, radius2: f64) -> Plane16 {
    let c = f32::from_bits(0x3d99_999a) as f64;
    let r1 = radius * c;
    let r2 = radius2 * c;
    let mut blurred = grey_reduced.clone();
    blur(&mut blurred, (r1 * 0.5) as f32 as f64, (r2 * 0.5) as f32 as f64);
    let mut t = texture(grey_reduced, &blurred);
    blur(&mut t, (r1 + r1) as f32 as f64, (r2 + r2) as f32 as f64);
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_formula() {
        let s = Plane16 { w: 3, h: 1, data: vec![65535, 1000, 0] };
        let b = Plane16 { w: 3, h: 1, data: vec![0, 0, 0] };
        assert_eq!(texture(&s, &b).data, vec![65535, 10000, 0]);
    }

    #[test]
    fn flat_image_has_no_contrast() {
        let g = Plane16 { w: 64, h: 48, data: vec![30000; 64 * 48] };
        assert!(contrast_map(&g, 8.0, 8.0).data.iter().all(|&v| v == 0));
    }
}
