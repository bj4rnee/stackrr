//! The detail brush: a source frame's fine structure painted onto an output that keeps its own
//! tones. Detail is taken only where the frame has clearly more of it than the output, and only
//! where the frame's structure lies where the output's does. Strokes then leave no tone seams and
//! do not add edges that moved between frames.

use crate::image::Image16;
use crate::metrics::gaussian;
use rayon::prelude::*;
use std::collections::HashMap;

/// Scale of the detail taken, in canvas pixels: structure up to about three times this size.
const DETAIL_SIGMA: f32 = 3.0;
/// Scale at which the frame's structure has to match the output's.
const MATCH_SIGMA: f32 = 4.0;
/// Difference between frame and output at that scale, in encoded values, up to which the frame's
/// detail is taken fully. None is taken from 2.5 times it.
const MATCH_TOLERANCE: f32 = 0.015;
/// The frame's fine detail against the output's: none is taken below the first ratio, all above
/// the second.
const MORE_DETAIL: (f32, f32) = (1.2, 1.8);
/// Side of the pieces the target is computed in while a stroke reaches them.
const TILE: usize = 64;

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Rec. 709 luma of RGB, the mean of other channel counts (the color planes of a raw).
fn luma(img: &[f32], c: usize) -> Vec<f32> {
    match c {
        3 => img.par_chunks(3).map(|p| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]).collect(),
        _ => img.par_chunks(c).map(|p| p.iter().sum::<f32>() / c as f32).collect(),
    }
}

fn unit(img: &Image16) -> Vec<f32> {
    img.data.par_iter().map(|&v| v as f32 / 65535.0).collect()
}

/// What painting `src`'s detail onto `out` aims for, per pixel: the target value of each channel
/// and how much of the frame's detail it holds, 0 to 1. `scale` is the image's pixels per canvas
/// pixel (0.5 for the color planes of a raw).
pub fn detail_target(out: &Image16, src: &Image16, scale: f32) -> (Image16, Vec<f32>) {
    assert_eq!((out.w, out.h, out.c), (src.w, src.h, src.c));
    let (w, h, c) = (out.w, out.h, out.c);
    let (sd, sm) = (DETAIL_SIGMA * scale, MATCH_SIGMA * scale);
    let (o, f) = (unit(out), unit(src));
    let (lo, lf) = (luma(&o, c), luma(&f, c));
    let fine = |l: &[f32]| -> Vec<f32> { l.iter().zip(gaussian(l, w, h, sd)).map(|(a, b)| a - b).collect() };
    let amp = |l: &[f32]| -> Vec<f32> {
        let sq: Vec<f32> = fine(l).iter().map(|v| v * v).collect();
        gaussian(&sq, w, h, sd).into_iter().map(f32::sqrt).collect()
    };
    let (ao, af) = (amp(&lo), amp(&lf));
    let (mo, mf) = (gaussian(&lo, w, h, sm), gaussian(&lf, w, h, sm));
    let weight: Vec<f32> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let more = smoothstep(MORE_DETAIL.0, MORE_DETAIL.1, af[i] / (ao[i] + 1e-5));
            let same_place = 1.0 - smoothstep(MATCH_TOLERANCE, 2.5 * MATCH_TOLERANCE, (mf[i] - mo[i]).abs());
            more * same_place
        })
        .collect();
    let mut target = Image16::new(w, h, c);
    for ch in 0..c {
        let oc: Vec<f32> = o.iter().skip(ch).step_by(c).copied().collect();
        let fc: Vec<f32> = f.iter().skip(ch).step_by(c).copied().collect();
        let (bo, bf) = (gaussian(&oc, w, h, sd), gaussian(&fc, w, h, sd));
        for i in 0..w * h {
            let v = oc[i] + weight[i] * ((fc[i] - bf[i]) - (oc[i] - bo[i]));
            target.data[i * c + ch] = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
        }
    }
    (target, weight)
}

/// `img` inside `(x0, y0, x1, y1)`.
fn crop(img: &Image16, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> Image16 {
    let c = img.c;
    let mut out = Image16::new(x1 - x0, y1 - y0, c);
    for y in y0..y1 {
        out.data[(y - y0) * (x1 - x0) * c..(y - y0 + 1) * (x1 - x0) * c].copy_from_slice(&img.data[(y * img.w + x0) * c..(y * img.w + x1) * c]);
    }
    out
}

/// The target of one detail stroke, computed in tiles as the stroke reaches them. Each tile is
/// computed from a window around it, so the result does not depend on the order of the dabs.
pub struct DetailTarget {
    scale: f32,
    c: usize,
    tiles: HashMap<(usize, usize), Tile>,
}

/// Target values and detail shares of one tile, row by row.
type Tile = (Vec<u16>, Vec<f32>);

impl DetailTarget {
    /// `scale`: the image's pixels per canvas pixel.
    pub fn new(scale: f32) -> Self {
        Self { scale, c: 0, tiles: HashMap::new() }
    }

    /// Compute the tiles under `(x0, y0, x1, y1)` that are missing, from `out` as it was when the
    /// stroke began and the aligned source frame `src`.
    pub fn prepare(&mut self, out: &Image16, src: &Image16, (x0, y0, x1, y1): (i32, i32, i32, i32)) {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        self.c = out.c;
        let (w, h) = (out.w, out.h);
        // the target depends on pixels this far away: a blur reaches 4 sigma, the detail weight
        // stacks two at the detail scale
        let margin = ((8.0 * DETAIL_SIGMA).max(4.0 * MATCH_SIGMA) * self.scale).ceil() as usize + 1;
        let (tx0, ty0) = (x0.max(0) as usize / TILE, y0.max(0) as usize / TILE);
        let (tx1, ty1) = ((x1.max(1) as usize - 1).min(w - 1) / TILE, (y1.max(1) as usize - 1).min(h - 1) / TILE);
        let missing: Vec<(usize, usize)> =
            (ty0..=ty1).flat_map(|ty| (tx0..=tx1).map(move |tx| (tx, ty))).filter(|t| !self.tiles.contains_key(t)).collect();
        let scale = self.scale;
        let done: Vec<((usize, usize), Tile)> = missing
            .into_par_iter()
            .map(|(tx, ty)| {
                let (ax0, ay0) = (tx * TILE, ty * TILE);
                let (ax1, ay1) = ((ax0 + TILE).min(w), (ay0 + TILE).min(h));
                let win = (ax0.saturating_sub(margin), ay0.saturating_sub(margin), (ax1 + margin).min(w), (ay1 + margin).min(h));
                let (t, wt) = detail_target(&crop(out, win), &crop(src, win), scale);
                let (ww, c) = (win.2 - win.0, out.c);
                let mut values = Vec::with_capacity((ax1 - ax0) * (ay1 - ay0) * c);
                let mut weights = Vec::with_capacity((ax1 - ax0) * (ay1 - ay0));
                for y in ay0..ay1 {
                    let row = (y - win.1) * ww;
                    values.extend_from_slice(&t.data[(row + ax0 - win.0) * c..(row + ax1 - win.0) * c]);
                    weights.extend_from_slice(&wt[row + ax0 - win.0..row + ax1 - win.0]);
                }
                ((tx, ty), (values, weights))
            })
            .collect();
        self.tiles.extend(done);
    }

    /// The target channels at `(x, y)` and the share of the frame's detail in them. The tile must
    /// have been prepared.
    pub fn at(&self, x: usize, y: usize, w: usize) -> (&[u16], f32) {
        let (tx, ty) = (x / TILE, y / TILE);
        let (values, weights) = &self.tiles[&(tx, ty)];
        let tw = (w - tx * TILE).min(TILE);
        let i = (y - ty * TILE) * tw + (x - tx * TILE);
        (&values[i * self.c..(i + 1) * self.c], weights[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize, f: impl Fn(usize, usize) -> f32) -> Image16 {
        let mut img = Image16::new(w, h, 3);
        for y in 0..h {
            for x in 0..w {
                let v = (f(x, y).clamp(0.0, 1.0) * 65535.0).round() as u16;
                img.data[(y * w + x) * 3..][..3].fill(v);
            }
        }
        img
    }

    fn get(img: &Image16, x: usize, y: usize) -> f32 {
        img.data[(y * img.w + x) * 3] as f32 / 65535.0
    }

    /// Mean of a 9 by 9 window: the tone around a pixel.
    fn tone(img: &Image16, x: usize, y: usize) -> f32 {
        let mut s = 0.0;
        for yy in y - 4..=y + 4 {
            for xx in x - 4..=x + 4 {
                s += get(img, xx, yy);
            }
        }
        s / 81.0
    }

    #[test]
    fn takes_finer_detail_and_keeps_the_tone() {
        let (w, h) = (96, 96);
        // the output is smooth, the frame is a little brighter and carries fine checkers
        let out = image(w, h, |x, _| 0.3 + 0.002 * x as f32);
        let src = image(w, h, |x, y| 0.31 + 0.002 * x as f32 + if (x / 2 + y / 2) % 2 == 0 { 0.08 } else { -0.08 });
        let (t, weight) = detail_target(&out, &src, 1.0);
        let (x, y) = (48, 48);
        assert!(weight[y * w + x] > 0.9, "{}", weight[y * w + x]);
        // fine structure arrives, the broad tone stays the output's
        let swing = (get(&t, x, y) - get(&t, x + 2, y)).abs();
        assert!(swing > 0.12, "{swing}");
        assert!((tone(&t, x, y) - tone(&out, x, y)).abs() < 0.003, "{} against {}", tone(&t, x, y), tone(&out, x, y));
    }

    #[test]
    fn leaves_structure_that_lies_elsewhere() {
        let (w, h) = (96, 96);
        // a bright line at x 40 in the output, the frame has it sharp at x 47
        let line = |at: usize| move |x: usize, _: usize| if x == at || x == at + 1 { 0.8 } else { 0.2 };
        let out = image(w, h, line(40));
        let src = image(w, h, line(47));
        let (t, _) = detail_target(&out, &src, 1.0);
        for x in 30..60 {
            assert!((get(&t, x, 48) - get(&out, x, 48)).abs() < 0.02, "x {x}: {} against {}", get(&t, x, 48), get(&out, x, 48));
        }
    }

    #[test]
    fn takes_nothing_from_a_softer_frame() {
        let (w, h) = (96, 96);
        let sharp = image(w, h, |x, y| if (x / 2 + y / 2) % 2 == 0 { 0.7 } else { 0.3 });
        let soft = image(w, h, |_, _| 0.5);
        let (t, weight) = detail_target(&sharp, &soft, 1.0);
        assert!(weight.iter().all(|&k| k < 1e-3));
        assert_eq!(t.data, sharp.data);
    }

    #[test]
    fn tiles_match_the_whole_image_away_from_its_border() {
        let (w, h) = (200, 150);
        let out = image(w, h, |x, y| 0.5 + 0.1 * ((x as f32 * 0.31).sin() * (y as f32 * 0.17).cos()));
        let src = image(w, h, |x, y| 0.5 + 0.1 * ((x as f32 * 0.31).sin() * (y as f32 * 0.17).cos()) + if (x + y) % 3 == 0 { 0.05 } else { 0.0 });
        let (whole, _) = detail_target(&out, &src, 1.0);
        let mut tiles = DetailTarget::new(1.0);
        tiles.prepare(&out, &src, (0, 0, w as i32, h as i32));
        let m = 30;
        for y in m..h - m {
            for x in m..w - m {
                let (v, _) = tiles.at(x, y, w);
                let d = (v[0] as i32 - whole.data[(y * w + x) * 3] as i32).abs();
                assert!(d <= 1, "({x}, {y}): {d}");
            }
        }
    }
}
