//! Keep tone, a mode of the Copy brush: the source frame painted with the output's broad tone.
//! The frame's structure up to about a third of the brush radius comes in whole, the output's
//! brightness and color above that scale stay, so a stroke leaves no light or dark patch.
//!
//! The target is `S + L(O - S)`: the frame `S` plus the low-passed difference to the output `O`,
//! with `L` a Gaussian of a third of the brush radius. Pixels outside the frame are left out of
//! the low-pass. Large brushes take it on a coarser grid (block means, the Gaussian there, bilinear
//! back), so a dab costs about the same at every brush size.

use crate::image::Image16;
use rayon::prelude::*;
use std::collections::HashMap;

/// Scale of the low-pass as a share of the brush radius.
const SCALE: f32 = 1.0 / 3.0;
/// The Gaussian is cut off at this many sigmas.
const REACH: f32 = 3.0;

/// The target of one stroke for every brush radius it uses, computed in tiles as the stroke
/// reaches them. Each tile is computed from a window around it, so the result does not depend on
/// the order of the dabs.
#[derive(Default)]
pub struct ToneTarget {
    grids: HashMap<i32, Grid>,
}

/// The target at one brush radius.
pub struct Grid {
    /// Full-resolution pixels per coarse pixel, a power of two.
    f: usize,
    /// One side of the Gaussian on the coarse grid, from the center out.
    kernel: Vec<f32>,
    /// Side of a tile in full-resolution pixels.
    tile: usize,
    c: usize,
    tiles: HashMap<(usize, usize), Vec<u16>>,
}

impl ToneTarget {
    pub fn new() -> Self {
        Self::default()
    }

    /// Compute the tiles under `(x0, y0, x1, y1)` that are missing for brush `radius`, from `out`
    /// as it was when the stroke began and the aligned source frame `src`.
    pub fn prepare(&mut self, out: &Image16, src: &Image16, radius: i32, bbox: (i32, i32, i32, i32)) {
        assert_eq!((out.w, out.h, out.c), (src.w, src.h, src.c));
        self.grids.entry(radius).or_insert_with(|| Grid::new(radius, out.c)).prepare(out, src, bbox);
    }

    /// The target at brush `radius`, prepared before.
    pub fn grid(&self, radius: i32) -> Option<&Grid> {
        self.grids.get(&radius)
    }
}

impl Grid {
    fn new(radius: i32, c: usize) -> Self {
        let sigma = (radius.max(1) as f32 * SCALE).max(0.5);
        // coarse pixels of at most a quarter sigma keep the block means and the interpolation well
        // below the Gaussian's scale
        let mut f = 1;
        while (2 * f) as f32 <= sigma / 4.0 {
            f *= 2;
        }
        let s = sigma / f as f32;
        let m = (REACH * s).ceil() as usize;
        let kernel = (0..=m).map(|i| (-((i * i) as f32) / (2.0 * s * s)).exp()).collect();
        Self { f, kernel, tile: (32 * f).max(64), c, tiles: HashMap::new() }
    }

    fn prepare(&mut self, out: &Image16, src: &Image16, (x0, y0, x1, y1): (i32, i32, i32, i32)) {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (w, h, t) = (out.w, out.h, self.tile);
        let (tx0, ty0) = (x0.max(0) as usize / t, y0.max(0) as usize / t);
        let (tx1, ty1) = ((x1.max(1) as usize - 1).min(w - 1) / t, (y1.max(1) as usize - 1).min(h - 1) / t);
        let missing: Vec<(usize, usize)> =
            (ty0..=ty1).flat_map(|ty| (tx0..=tx1).map(move |tx| (tx, ty))).filter(|k| !self.tiles.contains_key(k)).collect();
        let done: Vec<((usize, usize), Vec<u16>)> = missing.into_par_iter().map(|k| (k, self.compute(out, src, k))).collect();
        self.tiles.extend(done);
    }

    /// Target values of tile `(tx, ty)`, row by row.
    fn compute(&self, out: &Image16, src: &Image16, (tx, ty): (usize, usize)) -> Vec<u16> {
        let (w, h, c, f) = (out.w, out.h, self.c, self.f);
        let (ax0, ay0) = (tx * self.tile, ty * self.tile);
        let (ax1, ay1) = ((ax0 + self.tile).min(w), (ay0 + self.tile).min(h));
        let (cw, ch) = (w.div_ceil(f), h.div_ceil(f));
        // coarse pixel i covers full-resolution pixels i f to (i + 1) f, its center sits at
        // (i + 0.5) f - 0.5. The tile interpolates between coarse pixels lo to hi.
        let coarse = |x: usize| ((x as f32 + 0.5) / f as f32 - 0.5).max(0.0);
        let span = |a0: usize, a1: usize, n: usize| (coarse(a0) as usize, (coarse(a1 - 1) as usize + 1).min(n - 1));
        let ((ilo, ihi), (jlo, jhi)) = (span(ax0, ax1, cw), span(ay0, ay1, ch));
        let m = self.kernel.len() - 1;
        let (wi0, wi1, wj0, wj1) = (ilo.saturating_sub(m), (ihi + m).min(cw - 1), jlo.saturating_sub(m), (jhi + m).min(ch - 1));
        let (ww, wh) = (wi1 - wi0 + 1, wj1 - wj0 + 1);

        // block sums of (O - S) per channel and of the frame's pixels, outside the frame left out
        let planes = c + 1;
        let mut sums = vec![0f32; ww * wh * planes];
        for y in wj0 * f..((wj1 + 1) * f).min(h) {
            let row = (y / f - wj0) * ww;
            for x in wi0 * f..((wi1 + 1) * f).min(w) {
                let i = (y * w + x) * c;
                let s = &src.data[i..i + c];
                if s.iter().all(|&v| v == 0) {
                    continue;
                }
                let cell = &mut sums[(row + x / f - wi0) * planes..][..planes];
                for (k, (&o, &s)) in out.data[i..i + c].iter().zip(s).enumerate() {
                    cell[k] += o as f32 - s as f32;
                }
                cell[c] += 1.0;
            }
        }

        // the Gaussian across, then down, only where the tile needs it
        let (nw, nh) = (ihi - ilo + 1, jhi - jlo + 1);
        let mut across = vec![0f32; nw * wh * planes];
        for j in 0..wh {
            for i in ilo..=ihi {
                let cell = &mut across[(j * nw + i - ilo) * planes..][..planes];
                for (d, &k) in self.kernel.iter().enumerate() {
                    for ii in [i.wrapping_sub(d), i + d].into_iter().take(if d == 0 { 1 } else { 2 }) {
                        if ii < wi0 || ii > wi1 {
                            continue;
                        }
                        let from = &sums[(j * ww + ii - wi0) * planes..][..planes];
                        cell.iter_mut().zip(from).for_each(|(a, &b)| *a += k * b);
                    }
                }
            }
        }
        let mut low = vec![0f32; nw * nh * c];
        let mut cell = vec![0f32; planes];
        for j in jlo..=jhi {
            for i in 0..nw {
                cell.fill(0.0);
                for (d, &k) in self.kernel.iter().enumerate() {
                    for jj in [j.wrapping_sub(d), j + d].into_iter().take(if d == 0 { 1 } else { 2 }) {
                        if jj < wj0 || jj > wj1 {
                            continue;
                        }
                        let from = &across[((jj - wj0) * nw + i) * planes..][..planes];
                        cell.iter_mut().zip(from).for_each(|(a, &b)| *a += k * b);
                    }
                }
                // normalized: a mean over the frame's pixels only
                if cell[c] > 1e-6 {
                    let at = ((j - jlo) * nw + i) * c;
                    (0..c).for_each(|k| low[at + k] = cell[k] / cell[c]);
                }
            }
        }

        // the frame plus the low-passed difference, interpolated back to full resolution
        let mut values = Vec::with_capacity((ax1 - ax0) * (ay1 - ay0) * c);
        for y in ay0..ay1 {
            let v = coarse(y).min((ch - 1) as f32);
            let j0 = (v as usize).max(jlo);
            let (j1, fy) = ((j0 + 1).min(jhi), v - j0 as f32);
            for x in ax0..ax1 {
                let u = coarse(x).min((cw - 1) as f32);
                let i0 = (u as usize).max(ilo);
                let (i1, fx) = ((i0 + 1).min(ihi), u - i0 as f32);
                let at = |i: usize, j: usize, k: usize| low[((j - jlo) * nw + i - ilo) * c + k];
                let p = (y * w + x) * c;
                for k in 0..c {
                    let top = at(i0, j0, k) + fx * (at(i1, j0, k) - at(i0, j0, k));
                    let bottom = at(i0, j1, k) + fx * (at(i1, j1, k) - at(i0, j1, k));
                    let d = top + fy * (bottom - top);
                    values.push((src.data[p + k] as f32 + d).round().clamp(0.0, 65535.0) as u16);
                }
            }
        }
        values
    }

    /// The target channels at `(x, y)` of an image `w` pixels wide. The tile must have been
    /// prepared.
    pub fn at(&self, x: usize, y: usize, w: usize) -> &[u16] {
        let (tx, ty) = (x / self.tile, y / self.tile);
        let tw = (w - tx * self.tile).min(self.tile);
        let i = (y - ty * self.tile) * tw + (x - tx * self.tile);
        &self.tiles[&(tx, ty)][i * self.c..(i + 1) * self.c]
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

    fn whole(out: &Image16, src: &Image16, radius: i32) -> Grid {
        let mut g = Grid::new(radius, out.c);
        g.prepare(out, src, (0, 0, out.w as i32, out.h as i32));
        g
    }

    /// `S + G(m (O - S)) / G(m)` with a full-resolution Gaussian of a third of the radius.
    fn reference(out: &Image16, src: &Image16, radius: i32) -> Vec<f32> {
        let (w, h) = (out.w, out.h);
        let sigma = radius as f32 * SCALE;
        let m = (REACH * sigma).ceil() as isize;
        let k: Vec<f32> = (-m..=m).map(|i| (-((i * i) as f32) / (2.0 * sigma * sigma)).exp()).collect();
        let valid: Vec<f32> = (0..w * h).map(|i| if src.data[i * 3] > 0 { 1.0 } else { 0.0 }).collect();
        let diff: Vec<f32> = (0..w * h).map(|i| valid[i] * (out.data[i * 3] as f32 - src.data[i * 3] as f32)).collect();
        // zero outside the image, as in the tiles
        let blur = |p: &[f32]| -> Vec<f32> {
            let mut a = vec![0f32; w * h];
            let mut across = vec![0f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    across[y * w + x] = (-m..=m)
                        .filter(|d| (0..w as isize).contains(&(x as isize + d)))
                        .map(|d| k[(d + m) as usize] * p[y * w + (x as isize + d) as usize])
                        .sum();
                }
            }
            for y in 0..h {
                for x in 0..w {
                    a[y * w + x] = (-m..=m)
                        .filter(|d| (0..h as isize).contains(&(y as isize + d)))
                        .map(|d| k[(d + m) as usize] * across[(y as isize + d) as usize * w + x])
                        .sum();
                }
            }
            a
        };
        let (bd, bv) = (blur(&diff), blur(&valid));
        (0..w * h).map(|i| src.data[i * 3] as f32 + if bv[i] > 1e-6 { bd[i] / bv[i] } else { 0.0 }).collect()
    }

    #[test]
    fn takes_the_frames_structure_on_the_outputs_tone() {
        let (w, h) = (128, 96);
        // the output is a smooth ramp, the frame is darker and carries checkers of 4 px
        let out = image(w, h, |x, _| 0.3 + 0.002 * x as f32);
        let src = image(w, h, |x, y| 0.2 + 0.002 * x as f32 + if (x / 4 + y / 4) % 2 == 0 { 0.06 } else { -0.06 });
        let g = whole(&out, &src, 30);
        let px = |x: usize, y: usize| g.at(x, y, w)[0] as f32 / 65535.0;
        let swing = (px(64, 48) - px(68, 48)).abs();
        assert!(swing > 0.1, "{swing}");
        let mean = (56..72).flat_map(|x| (40..56).map(move |y| (x, y))).map(|(x, y)| px(x, y)).sum::<f32>() / 256.0;
        let expect = 0.3 + 0.002 * 63.5;
        assert!((mean - expect).abs() < 0.003, "{mean} against {expect}");
    }

    #[test]
    fn matches_a_full_resolution_gaussian() {
        let (w, h) = (160, 120);
        let out = image(w, h, |x, y| 0.5 + 0.2 * ((x as f32 * 0.05).sin() * (y as f32 * 0.07).cos()));
        let src = image(w, h, |x, y| {
            let inside = x >= 12 && y >= 6;
            let v = 0.4 + 0.25 * ((x as f32 * 0.04).cos() * (y as f32 * 0.06).sin()) + if (x * 7 + y * 13) % 5 == 0 { 0.05 } else { 0.0 };
            if inside { v } else { 0.0 }
        });
        // f 1 and f 2: within a few levels of 65535 inside, more at the image's corners where the
        // coarse grid ends half a coarse pixel early
        for (radius, inside, all) in [(6, 2.0, 2.0), (36, 100.0, 400.0)] {
            let g = whole(&out, &src, radius);
            let exact = reference(&out, &src, radius);
            let (mut worst_inside, mut worst) = (0f32, 0f32);
            for y in 6..h {
                for x in 12..w {
                    let e = (g.at(x, y, w)[0] as f32 - exact[y * w + x].clamp(0.0, 65535.0)).abs();
                    worst = worst.max(e);
                    if (20..w - 8).contains(&x) && (14..h - 8).contains(&y) {
                        worst_inside = worst_inside.max(e);
                    }
                }
            }
            assert!(worst_inside <= inside && worst <= all, "radius {radius}: {worst_inside} inside, {worst} in all");
        }
    }

    #[test]
    fn tiles_do_not_depend_on_the_order_they_are_made_in() {
        let (w, h) = (300, 200);
        let out = image(w, h, |x, y| 0.5 + 0.2 * ((x as f32 * 0.031).sin() * (y as f32 * 0.017).cos()));
        let src = image(w, h, |x, y| 0.45 + 0.2 * ((x as f32 * 0.031).sin() * (y as f32 * 0.017).cos()) + if (x + y) % 3 == 0 { 0.05 } else { 0.0 });
        for radius in [4, 30, 120] {
            let all = whole(&out, &src, radius);
            let mut parts = Grid::new(radius, 3);
            for bbox in [(250, 150, 300, 200), (0, 0, 40, 40), (100, 60, 180, 140), (0, 0, 300, 200)] {
                parts.prepare(&out, &src, bbox);
            }
            for y in 0..h {
                for x in 0..w {
                    assert_eq!(parts.at(x, y, w), all.at(x, y, w), "radius {radius} at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn the_area_outside_the_frame_does_not_darken_the_tone() {
        let (w, h) = (96, 64);
        let out = image(w, h, |_, _| 0.5);
        // the frame ends at x 48 and is a little darker than the output
        let src = image(w, h, |x, _| if x < 48 { 0.45 } else { 0.0 });
        let g = whole(&out, &src, 30);
        for x in [0, 30, 47] {
            let v = g.at(x, 32, w)[0] as f32 / 65535.0;
            assert!((v - 0.5).abs() < 0.002, "x {x}: {v}");
        }
    }
}
