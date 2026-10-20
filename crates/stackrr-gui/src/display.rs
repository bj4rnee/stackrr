use eframe::egui::{Color32, ColorImage};
use moxcms::{ColorProfile, Layout, TransformF32Executor, TransformOptions};
use rayon::prelude::*;
use stackrr_core::{Image, Image16, Plane16};
use std::sync::Arc;

/// Converts source-encoded RGB to sRGB for display.
#[derive(Clone, Default)]
pub struct DisplayTransform(Option<Arc<TransformF32Executor>>);

impl DisplayTransform {
    pub fn from_icc(icc: Option<&[u8]>) -> Self {
        let transform = icc.and_then(|bytes| {
            let src = ColorProfile::new_from_slice(bytes).ok()?;
            src.create_transform_f32(Layout::Rgb, &ColorProfile::new_srgb(), Layout::Rgb, TransformOptions::default()).ok()
        });
        Self(transform)
    }

    pub fn rgb_to_srgb(&self, data: &[f32]) -> Vec<f32> {
        match &self.0 {
            Some(t) => {
                let mut out = vec![0.0; data.len()];
                out.par_chunks_mut(3 * 4096).zip(data.par_chunks(3 * 4096)).for_each(|(o, i)| {
                    if t.transform(i, o).is_err() {
                        o.copy_from_slice(i);
                    }
                });
                out
            }
            None => data.to_vec(),
        }
    }
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

pub fn color_image(img: &Image, transform: &DisplayTransform) -> ColorImage {
    let srgb = transform.rgb_to_srgb(&img.data);
    let pixels = srgb.par_chunks(3).map(|p| Color32::from_rgb(to_u8(p[0]), to_u8(p[1]), to_u8(p[2]))).collect();
    ColorImage::new([img.w, img.h], pixels)
}

pub fn color_image16(img: &Image16, transform: &DisplayTransform) -> ColorImage {
    color_image(&img.to_unit(), transform)
}

/// Depth codes as a perceptual colour ramp from near (warm) to far (cool).
pub fn depth_image(d: &Plane16) -> ColorImage {
    let pixels = d.data.par_iter().map(|&v| ramp(v as f32 / 65535.0)).collect();
    ColorImage::new([d.w, d.h], pixels)
}

fn ramp(t: f32) -> Color32 {
    const STOPS: [(f32, [f32; 3]); 5] = [
        (0.0, [252.0, 211.0, 93.0]),
        (0.25, [245.0, 128.0, 76.0]),
        (0.5, [196.0, 62.0, 124.0]),
        (0.75, [104.0, 52.0, 158.0]),
        (1.0, [34.0, 38.0, 96.0]),
    ];
    let t = t.clamp(0.0, 1.0);
    let i = STOPS.iter().position(|s| s.0 >= t).unwrap_or(4).max(1);
    let (t0, c0) = STOPS[i - 1];
    let (t1, c1) = STOPS[i];
    let f = (t - t0) / (t1 - t0);
    let c = |k: usize| (c0[k] + (c1[k] - c0[k]) * f) as u8;
    Color32::from_rgb(c(0), c(1), c(2))
}

/// Where a frame with depth code `code` contributes: accent tint weighted `1 - |d - code|/step`.
pub fn source_map(d: &Plane16, code: u16, step: f32, tint: Color32) -> ColorImage {
    let pixels = d
        .data
        .par_iter()
        .map(|&v| {
            let w = (1.0 - (v as f32 - code as f32).abs() / step).max(0.0);
            tint.gamma_multiply(w * 0.7)
        })
        .collect();
    ColorImage::new([d.w, d.h], pixels)
}

/// The image and its 2×2 box reductions down to `min_side`.
pub fn levels(base: ColorImage, min_side: usize) -> Vec<ColorImage> {
    let mut v = vec![base];
    loop {
        let last = v.last().unwrap();
        let [w, h] = last.size;
        if w.max(h) / 2 < min_side || w < 2 || h < 2 {
            return v;
        }
        let next = halve(last);
        v.push(next);
    }
}

/// The largest of `levels` whose longer side is at most `side`, else the smallest.
pub fn level_at_most(levels: &[ColorImage], side: usize) -> &ColorImage {
    levels.iter().find(|l| l.size[0].max(l.size[1]) <= side).unwrap_or(&levels[levels.len() - 1])
}

/// Rounded mean of four premultiplied colours.
pub fn average4(q: [Color32; 4]) -> Color32 {
    let avg = |f: fn(&Color32) -> u8| ((q.iter().map(|c| f(c) as u32).sum::<u32>() + 2) / 4) as u8;
    Color32::from_rgba_premultiplied(avg(Color32::r), avg(Color32::g), avg(Color32::b), avg(Color32::a))
}

fn halve(src: &ColorImage) -> ColorImage {
    let [w, h] = src.size;
    let (w2, h2) = (w / 2, h / 2);
    let mut pixels = vec![Color32::BLACK; w2 * h2];
    pixels.par_chunks_mut(w2).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let p = |dx: usize, dy: usize| src.pixels[(2 * y + dy) * w + 2 * x + dx];
            *o = average4([p(0, 0), p(1, 0), p(0, 1), p(1, 1)]);
        }
    });
    ColorImage::new([w2, h2], pixels)
}
