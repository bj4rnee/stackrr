//! Where an output may show halos: places near edges whose broad tone departs from a reference
//! render with halo reduction (method C), which the blind labels of 2026-12-02/03 found cleanest.
//! A ranking for a person or an agent to look at, not a verdict: on the labeled tiles it ranks a
//! halo above a clean place about 88 % of the time, while one threshold for every scene does not
//! hold.

use crate::output::Output;
use rayon::prelude::*;
use stackrr_core::energy::gaussian;
use stackrr_core::metrics::luma;
use stackrr_core::{Image, Rect};

/// Size of a candidate place in canvas pixels, as compare's tiles.
pub const TILE: (i32, i32) = (160, 120);

/// Luma of `img` reduced by 2 in each direction.
fn half_luma(img: &Image) -> (Vec<f32>, usize, usize) {
    let y = luma(img);
    let (w, h) = (img.w / 2, img.h / 2);
    let out = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, yy) = (2 * (i % w), 2 * (i / w));
            (y[yy * img.w + x] + y[yy * img.w + x + 1] + y[(yy + 1) * img.w + x] + y[(yy + 1) * img.w + x + 1]) / 4.0
        })
        .collect();
    (out, w, h)
}

/// Strong edges of `v`: gradient magnitude above the 90th percentile and a visible step.
fn edges(v: &[f32], w: usize, h: usize) -> Vec<bool> {
    let b = gaussian(v, w, h, 0.5);
    let g: Vec<f32> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (i % w, i / w);
            if x == 0 || y == 0 || x + 1 >= w || y + 1 >= h {
                return 0.0;
            }
            let dx = b[i + 1] - b[i - 1];
            let dy = b[i + w] - b[i - w];
            // half resolution: a step per two pixels
            (dx * dx + dy * dy).sqrt() / 2.0
        })
        .collect();
    let mut s = g.clone();
    let k = ((s.len() as f32 * 0.9) as usize).min(s.len().saturating_sub(1));
    let q90 = *s.select_nth_unstable_by(k, f32::total_cmp).1;
    let t = q90.max(0.02);
    g.iter().map(|&v| v >= t).collect()
}

/// Pixels within `r` (in x and in y) of a set pixel: the mask grown by a separable max filter.
pub(crate) fn grow(m: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    let mut rows = vec![false; w * h];
    rows.par_chunks_mut(w).zip(m.par_chunks(w)).for_each(|(o, src)| {
        let mut last: Option<usize> = None;
        let mut next = vec![usize::MAX; w];
        let mut n = usize::MAX;
        for x in (0..w).rev() {
            if src[x] {
                n = x;
            }
            next[x] = n;
        }
        for x in 0..w {
            if src[x] {
                last = Some(x);
            }
            o[x] = last.is_some_and(|l| x - l <= r) || (next[x] != usize::MAX && next[x] - x <= r);
        }
    });
    let mut out = vec![false; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, o)| {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        for (x, v) in o.iter_mut().enumerate() {
            *v = (y0..y1).any(|yy| rows[yy * w + x]);
        }
    });
    out
}

/// Up to `count` canvas places where `out` departs most from `reference` in broad tone near edges,
/// with their score (99th percentile of the brightness-relative difference), best first.
pub fn candidates(out: &Output, reference: &Output, count: usize) -> Vec<(Rect, f32)> {
    let (a, b) = (out.canvas_rect(), reference.canvas_rect());
    let common = Rect { x1: a.x1.max(b.x1), y1: a.y1.max(b.y1), x2: a.x2.min(b.x2), y2: a.y2.min(b.y2) };
    if common.width() < TILE.0 || common.height() < TILE.1 {
        return Vec::new();
    }
    let (Some((o, _)), Some((r, _))) = (out.display_crop(common), reference.display_crop(common)) else { return Vec::new() };
    let (ol, w, h) = half_luma(&o);
    let (rl, _, _) = half_luma(&r);
    // about 2 canvas pixels of smoothing: tone, not fine detail
    let (og, rg) = (gaussian(&ol, w, h, 1.0), gaussian(&rl, w, h, 1.0));
    let near = grow(&edges(&rl, w, h), w, h, 12);
    let diff: Vec<f32> = og.iter().zip(&rg).zip(&near).map(|((o, r), &n)| if n { (o - r).abs() / (r + 0.05) } else { -1.0 }).collect();
    // tiles of half the place size, stepped by half a tile
    let (tw, th) = (TILE.0 as usize / 2, TILE.1 as usize / 2);
    let mut scored: Vec<(f32, usize, usize)> = (0..h.saturating_sub(th))
        .step_by(th / 2)
        .flat_map(|y| (0..w.saturating_sub(tw)).step_by(tw / 2).map(move |x| (x, y)))
        .par_bridge()
        .filter_map(|(x, y)| {
            let mut v: Vec<f32> = (y..y + th).flat_map(|yy| diff[yy * w + x..yy * w + x + tw].iter().copied()).filter(|&d| d >= 0.0).collect();
            if v.len() < tw * th / 20 {
                return None;
            }
            let k = ((v.len() - 1) as f32 * 0.99) as usize;
            Some((*v.select_nth_unstable_by(k, f32::total_cmp).1, x, y))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut picked: Vec<(Rect, f32)> = Vec::new();
    for (s, x, y) in scored {
        if picked.len() >= count {
            break;
        }
        let rect = Rect {
            x1: common.x1 + 2 * x as i32,
            y1: common.y1 + 2 * y as i32,
            x2: common.x1 + 2 * x as i32 + TILE.0,
            y2: common.y1 + 2 * y as i32 + TILE.1,
        };
        // places a tile apart, so one halo does not fill the list
        if picked.iter().all(|(p, _)| (p.x1 - rect.x1).abs() >= TILE.0 || (p.y1 - rect.y1).abs() >= TILE.1) {
            picked.push((rect, s));
        }
    }
    picked
}
