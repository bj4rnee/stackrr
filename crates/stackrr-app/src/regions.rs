//! Hard regions: tiles of the subject where candidate results disagree or lose detail. Sheets show
//! these, because whole-image numbers hide what the eye sees in hairs and edges.

use crate::output::Output;
use crate::sources::aligned_regions;
use crate::stack::Stack;
use anyhow::{Result, bail};
use rayon::prelude::*;
use stackrr_core::metrics::{Reference, amplitude, gaussian, luma};
use stackrr_core::{Image, Progress, Rect, Stage, Transform};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Canvas size of a region: the crop size of visual comparisons.
pub const TILE: (usize, usize) = (160, 120);

/// Up to `count` tiles of `tile` pixels that do not overlap, where `results` (images with the
/// reference's geometry) differ most or lose detail inside detailed areas. Best first, with
/// their scores, in the reference's pixels.
pub fn hard_regions(reference: &Reference, results: &[&Image], tile: (usize, usize), count: usize) -> Vec<(Rect, f32)> {
    let (w, h) = (reference.w, reference.h);
    let (tw, th) = (tile.0.clamp(8, w), tile.1.clamp(8, h));
    if results.is_empty() || w < tw || h < th {
        return Vec::new();
    }
    let lumas: Vec<Vec<f32>> = results.iter().map(|r| luma(r)).collect();
    let bands: Vec<Vec<f32>> = lumas.iter().map(|l| l.iter().zip(gaussian(l, w, h, 2.0)).map(|(a, b)| a - b).collect()).collect();
    let amps: Vec<Vec<f32>> = lumas.iter().map(|l| amplitude(l, w, h)).collect();
    let best = reference.best();
    // per pixel: detail times (spread between results + detail they lost)
    let score: Vec<f64> = (0..w * h)
        .map(|i| {
            let (lo, hi) = bands.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), b| (lo.min(b[i]), hi.max(b[i])));
            let spread = if bands.len() > 1 { hi - lo } else { 0.0 };
            let lost: f32 = amps.iter().map(|a| (best[i] - a[i]).max(0.0)).sum();
            (best[i].max(0.0) * (spread + lost)) as f64
        })
        .collect();
    // summed-area table for tile sums
    let mut sat = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0.0;
        for x in 0..w {
            row += score[y * w + x];
            sat[(y + 1) * (w + 1) + x + 1] = sat[y * (w + 1) + x + 1] + row;
        }
    }
    let sum = |x: usize, y: usize| sat[(y + th) * (w + 1) + x + tw] - sat[y * (w + 1) + x + tw] - sat[(y + th) * (w + 1) + x] + sat[y * (w + 1) + x];
    let (sx, sy) = ((tw / 2).max(1), (th / 2).max(1));
    let mut tiles: Vec<(usize, usize, f64)> = Vec::new();
    let mut y = 0;
    while y + th <= h {
        let mut x = 0;
        while x + tw <= w {
            tiles.push((x, y, sum(x, y)));
            x += sx;
        }
        y += sy;
    }
    tiles.sort_by(|a, b| b.2.total_cmp(&a.2));
    let mut chosen: Vec<(Rect, f32)> = Vec::new();
    for (x, y, s) in tiles {
        if chosen.len() == count || s <= 0.0 {
            break;
        }
        let r = Rect { x1: x as i32, y1: y as i32, x2: (x + tw) as i32, y2: (y + th) as i32 };
        let overlaps = chosen.iter().any(|(c, _)| r.x1 < c.x2 && c.x1 < r.x2 && r.y1 < c.y2 && c.y1 < r.y2);
        if !overlaps {
            chosen.push((r, s as f32));
        }
    }
    chosen
}

/// Crops of every frame of an output inside canvas rectangles, and per rectangle a reference of
/// the frames' detail at full resolution.
pub struct Measured {
    /// `[frame][rectangle]`, as shown, with the canvas rectangle covered.
    pub crops: Vec<Vec<Option<(Image, Rect)>>>,
    /// Per rectangle, `None` where the frames do not all cover it.
    pub refs: Vec<Option<Reference>>,
}

/// Align every frame of `out` onto it inside `rects` and measure them at full resolution. Each
/// frame is decoded once, at most four at a time, and only the rectangles are developed.
pub fn measure(stack: &Stack, out: &Output, rects: &[Rect], progress: &dyn Progress) -> Result<Measured> {
    let n = out.frames.len();
    let done = AtomicUsize::new(0);
    let raw = out.raw.as_ref().zip(out.result.raw.as_ref()).map(|(e, r)| (&**e, &r.defects));
    let origin = out.origin();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build()?;
    let crops: Vec<Vec<Option<(Image, Rect)>>> = pool.install(|| {
        out.frames
            .par_iter()
            .enumerate()
            .map(|(i, &k)| {
                if progress.is_canceled() {
                    bail!("canceled");
                }
                let t = out.result.transforms.get(i).copied().unwrap_or_else(Transform::zero);
                let c = aligned_regions(&stack.files[k], &t, out.result.crop, raw, &out.result.look, &stack.decoder, origin, rects)?;
                progress.report(Stage::Analyze, (done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / n as f32);
                Ok(c)
            })
            .collect::<Result<_>>()
    })?;
    let refs = (0..rects.len())
        .map(|j| {
            let (w, h) = crops.first()?.get(j)?.as_ref().map(|(img, _)| (img.w, img.h))?;
            let mut r = Reference::new(w, h, 4);
            for f in &crops {
                let (img, _) = f[j].as_ref().filter(|(img, _)| (img.w, img.h) == (w, h))?;
                r.add(&luma(img));
            }
            Some(r)
        })
        .collect();
    Ok(Measured { crops, refs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_go_where_results_disagree() {
        let (w, h) = (200, 150);
        let pattern = |x: usize, y: usize| if (x / 2 + y / 2).is_multiple_of(2) { 0.8 } else { 0.3 };
        let sharp: Vec<f32> = (0..h).flat_map(|y| (0..w).map(move |x| pattern(x, y))).collect();
        let mut r = Reference::new(w, h, 4);
        r.add(&sharp);
        let mut a = Image::new(w, h, 3);
        for (i, v) in sharp.iter().enumerate() {
            a.data[i * 3..i * 3 + 3].fill(*v);
        }
        // the second result lost the detail in the lower right corner
        let mut b = a.clone();
        for y in 100..150 {
            for x in 140..200 {
                b.data[(y * w + x) * 3..][..3].fill(0.55);
            }
        }
        let found = hard_regions(&r, &[&a, &b], (40, 30), 2);
        let (best, _) = found[0];
        assert!(best.x1 >= 120 && best.y1 >= 80, "{best:?}");
        assert_eq!(found.len(), 2);
    }
}
