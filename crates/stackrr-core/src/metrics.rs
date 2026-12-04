//! How good a stacked result is, measured against its own aligned frames with exact geometry, on
//! luma:
//!
//! - `A(I) = sqrt(G1.5((I - G1(I))^2))` is the local fine-detail amplitude, `A*` the largest `A`
//!   over the frames (the sharpest frame there), `A_mean` the mean.
//! - Detail pixels (top 15 % of `A*`): retention `r = A(result) / A*` with its median (r50), 10th
//!   percentile (r10), the share lost (`r < 0.6`: gaps, broken hairs) and the share over
//!   (`r > 1.25`: ringing, patch edges, crunch).
//! - Flat pixels (bottom 30 % of `A*`): grain, the median `A(result) / A_mean`. 1 is an average
//!   frame, picking the sharpest frame everywhere picks noise and goes above 1.
//! - Range: share of pixels darker or brighter than every frame by more than 0.01 (glare, added
//!   contrast, dark rims).
//! - Doubling: share of dense detail pixels (top 30 % of `A*`) whose fine structure no single frame
//!   explains: the local residual against the closest frame is above half of `A*`. Blends of
//!   frames that disagree, such as doubled hairs or background drawn over the subject.
//! - Agreement of neighboring frames: the median local correlation of their fine structure where
//!   both are sharp. Near 1 for a still subject, near 0 when it moved.

use crate::image::Image;
use rayon::prelude::*;
use serde::Serialize;

/// Rec. 709 luma of the stored (encoded) values, or the only channel of a gray image.
pub fn luma(img: &Image) -> Vec<f32> {
    if img.c < 3 {
        return img.data.iter().step_by(img.c.max(1)).copied().collect();
    }
    img.data.par_chunks(img.c).map(|p| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]).collect()
}

fn reflect(i: isize, n: usize) -> usize {
    let n = n as isize;
    if n == 1 {
        return 0;
    }
    let mut i = i;
    while i < 0 || i >= n {
        if i < 0 {
            i = -i;
        }
        if i >= n {
            i = 2 * n - 2 - i;
        }
    }
    i as usize
}

/// Separable Gaussian with OpenCV's float kernel size (`round(8 sigma + 1) | 1`) and its default
/// border (reflect-101), like `cv2.GaussianBlur(y, (0, 0), sigma)`.
pub fn gaussian(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let size = ((sigma * 8.0 + 1.0).round() as usize) | 1;
    let half = (size / 2) as isize;
    let mut k: Vec<f32> = (0..size).map(|i| (-((i as isize - half) as f32).powi(2) / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = k.iter().sum();
    k.iter_mut().for_each(|v| *v /= sum);
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let s = &src[y * w..(y + 1) * w];
        for (x, out) in row.iter_mut().enumerate() {
            *out = k.iter().enumerate().map(|(j, kv)| kv * s[reflect(x as isize + j as isize - half, w)]).sum();
        }
    });
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let rows: Vec<&[f32]> = (0..size).map(|j| &tmp[reflect(y as isize + j as isize - half, h) * w..][..w]).collect();
        for (x, o) in row.iter_mut().enumerate() {
            *o = rows.iter().zip(&k).map(|(r, kv)| kv * r[x]).sum();
        }
    });
    out
}

/// The local fine-detail amplitude `A`.
pub fn amplitude(luma: &[f32], w: usize, h: usize) -> Vec<f32> {
    let low = gaussian(luma, w, h, 1.0);
    let sq: Vec<f32> = luma.par_iter().zip(&low).map(|(y, l)| (y - l) * (y - l)).collect();
    gaussian(&sq, w, h, 1.5).into_par_iter().map(f32::sqrt).collect()
}

/// The fine structure that doubling and agreement compare: luma minus its Gaussian blur at 2 px.
fn band(luma: &[f32], w: usize, h: usize) -> Vec<f32> {
    luma.par_iter().zip(gaussian(luma, w, h, 2.0)).map(|(y, l)| y - l).collect()
}

/// Mean over a `(2r + 1)` square window with reflect-101 borders, by running sums.
pub fn box_mean(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let n = (2 * r + 1) as f32;
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let s = &src[y * w..(y + 1) * w];
        let at = |x: isize| s[reflect(x, w)];
        let mut acc: f32 = (-(r as isize)..=r as isize).map(at).sum();
        for (x, o) in row.iter_mut().enumerate() {
            *o = acc / n;
            acc += at(x as isize + r as isize + 1) - at(x as isize - r as isize);
        }
    });
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            *o = (-(r as isize)..=r as isize).map(|d| tmp[reflect(y as isize + d, h) * w + x]).sum::<f32>() / n;
        }
    });
    out
}

/// Fixed-point scale of stored bands: plenty for luma differences, half the memory of floats.
const BAND_SCALE: f32 = 16384.0;

/// `q` quantile with linear interpolation, like numpy's default. Reorders `v`.
pub fn quantile(v: &mut [f32], q: f64) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    let pos = q.clamp(0.0, 1.0) * (v.len() - 1) as f64;
    let i = pos.floor() as usize;
    let frac = (pos - i as f64) as f32;
    let (_, a, rest) = v.select_nth_unstable_by(i, |x, y| x.total_cmp(y));
    let a = *a;
    if frac == 0.0 || rest.is_empty() {
        return a;
    }
    let b = rest.iter().copied().fold(f32::INFINITY, f32::min);
    a + frac * (b - a)
}

/// Scores of one result, see the module documentation.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Scores {
    pub r50: f32,
    pub r10: f32,
    /// Share of detail pixels below 0.6 retention.
    pub lost: f32,
    /// Share of detail pixels above 1.25 retention.
    pub over: f32,
    pub grain: f32,
    /// Share of pixels outside the range of every frame.
    pub range: f32,
    /// Share of dense detail pixels whose structure no single frame explains.
    pub doubling: f32,
}

struct Masks {
    detail: Vec<u32>,
    /// Top 30 % of `A*`, where doubling is measured.
    dense: Vec<u32>,
    flat: Vec<u32>,
    inner: Vec<u32>,
}

/// The pixels where one frame is clearly the sharpest, from [`Reference::sole_areas`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SoleArea {
    /// Number of such pixels.
    pub pixels: usize,
    /// The middle 80 % of them in x and in y: `(x0, y0, x1, y1)`, end exclusive.
    pub rect: (usize, usize, usize, usize),
}

/// What the aligned frames of a stack offer per pixel, accumulated frame by frame.
pub struct Reference {
    pub w: usize,
    pub h: usize,
    best: Vec<f32>,
    sum: Vec<f32>,
    argmax: Vec<u16>,
    lo: Vec<f32>,
    hi: Vec<f32>,
    /// Mean luma per frame, in the order added.
    pub frame_luma: Vec<f32>,
    /// The fine structure of every frame, fixed point.
    bands: Vec<Vec<i16>>,
    /// See [`Reference::agreement`], computed on first use.
    agreement: Option<Vec<Option<Agreement>>>,
    margin: usize,
    masks: Option<Masks>,
}

impl Reference {
    /// `margin` pixels at every border are left out of the scores (32 at full resolution).
    pub fn new(w: usize, h: usize, margin: usize) -> Self {
        Self {
            w,
            h,
            best: vec![f32::NEG_INFINITY; w * h],
            sum: vec![0.0; w * h],
            argmax: vec![0; w * h],
            lo: vec![f32::INFINITY; w * h],
            hi: vec![f32::NEG_INFINITY; w * h],
            frame_luma: Vec::new(),
            bands: Vec::new(),
            agreement: None,
            margin: margin.min(w.min(h).saturating_sub(1) / 2),
            masks: None,
        }
    }

    pub fn frames(&self) -> usize {
        self.frame_luma.len()
    }

    /// Per pixel the frame with the most fine detail and that detail, row-major.
    pub fn sharpest(&self) -> (&[u16], &[f32]) {
        (&self.argmax, &self.best)
    }

    /// Add the next aligned frame's luma.
    pub fn add(&mut self, luma: &[f32]) {
        let a = amplitude(luma, self.w, self.h);
        let k = self.frames() as u16;
        self.best.par_iter_mut().zip(&mut self.argmax).zip(&a).for_each(|((b, m), &v)| {
            if v > *b {
                *b = v;
                *m = k;
            }
        });
        self.sum.par_iter_mut().zip(&a).for_each(|(s, v)| *s += v);
        self.lo.par_iter_mut().zip(&mut self.hi).zip(luma).for_each(|((lo, hi), &y)| {
            *lo = lo.min(y);
            *hi = hi.max(y);
        });
        self.frame_luma.push(luma.iter().map(|&v| v as f64).sum::<f64>() as f32 / luma.len().max(1) as f32);
        let b = band(luma, self.w, self.h);
        self.bands.push(b.par_iter().map(|&v| (v * BAND_SCALE).round().clamp(-32768.0, 32767.0) as i16).collect());
        self.masks = None;
        self.agreement = None;
    }

    fn inner_index(&self) -> Vec<u32> {
        let m = self.margin;
        (m..self.h - m).flat_map(|y| (m..self.w - m).map(move |x| (y * self.w + x) as u32)).collect()
    }

    /// The detail, flat and inner pixels, computed once after the last frame.
    fn masks(&mut self) -> &Masks {
        if self.masks.is_none() {
            let inner = self.inner_index();
            let mut v: Vec<f32> = inner.iter().map(|&i| self.best[i as usize]).collect();
            let hi = quantile(&mut v, 0.85);
            let mid = quantile(&mut v, 0.70);
            let lo = quantile(&mut v, 0.30);
            let detail = inner.iter().copied().filter(|&i| self.best[i as usize] >= hi).collect();
            let dense = inner.iter().copied().filter(|&i| self.best[i as usize] >= mid).collect();
            let flat = inner.iter().copied().filter(|&i| self.best[i as usize] <= lo).collect();
            self.masks = Some(Masks { detail, dense, flat, inner });
        }
        self.masks.as_ref().expect("masks were just computed")
    }

    /// Scores of a result with this geometry.
    pub fn score(&mut self, result_luma: &[f32]) -> Scores {
        let n = self.frames().max(1) as f32;
        let r = amplitude(result_luma, self.w, self.h);
        self.masks();
        let Self { best, sum, lo, hi, masks, bands, .. } = &*self;
        let masks = masks.as_ref().expect("masks were just computed");
        let mut rd: Vec<f32> = masks.detail.par_iter().map(|&i| r[i as usize] / best[i as usize].max(1e-9)).collect();
        let lost = rd.iter().filter(|&&v| v < 0.6).count() as f32 / rd.len().max(1) as f32;
        let over = rd.iter().filter(|&&v| v > 1.25).count() as f32 / rd.len().max(1) as f32;
        let r50 = quantile(&mut rd, 0.5);
        let r10 = quantile(&mut rd, 0.1);
        let mut g: Vec<f32> = masks.flat.par_iter().map(|&i| r[i as usize] / (sum[i as usize] / n).max(1e-6)).collect();
        let grain = quantile(&mut g, 0.5);
        let out = masks
            .inner
            .par_iter()
            .filter(|&&i| {
                let (y, i) = (result_luma[i as usize], i as usize);
                y < lo[i] - 0.01 || y > hi[i] + 0.01
            })
            .count();
        let range = out as f32 / masks.inner.len().max(1) as f32;
        let doubling = doubling(bands, best, &masks.dense, result_luma, self.w, self.h);
        Scores { r50, r10, lost, over, grain, range, doubling }
    }

    /// Per frame (in the order added): its share of the detail inside `(x0, y0, x1, y1)`, the
    /// pixels where it is the sharpest weighted by `A*`. Empty when the rectangle holds no detail.
    pub fn shares(&self, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> Vec<f32> {
        let mut weight = vec![0f64; self.frames()];
        for y in y0.min(self.h)..y1.min(self.h) {
            for x in x0.min(self.w)..x1.min(self.w) {
                let i = y * self.w + x;
                weight[self.argmax[i] as usize] += self.best[i].max(0.0) as f64;
            }
        }
        let total: f64 = weight.iter().sum();
        if total <= 0.0 {
            return Vec::new();
        }
        weight.iter().map(|w| (w / total) as f32).collect()
    }

    /// The frame with the most detail inside `(x0, y0, x1, y1)` and its share, see [`Self::shares`].
    pub fn sharpest_frame(&self, rect: (usize, usize, usize, usize)) -> Option<(usize, f32)> {
        self.shares(rect).into_iter().enumerate().max_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// Per frame: the share of detail pixels where it is the sharpest.
    pub fn wins(&mut self) -> Vec<f32> {
        let mut count = vec![0usize; self.frames()];
        self.masks();
        let Self { argmax, masks, .. } = &*self;
        let masks = masks.as_ref().expect("masks were just computed");
        for &i in &masks.detail {
            count[argmax[i as usize] as usize] += 1;
        }
        count.iter().map(|&c| c as f32 / masks.detail.len().max(1) as f32).collect()
    }

    /// Per frame: where it is clearly the sharpest, faint and thin structure included. A pixel
    /// counts for the sharpest frame there when that frame's detail is above 1.5 times the
    /// frames' mean and 3 times the stack's noise (the median of the mean). [`Reference::wins`]
    /// only counts the strongest detail, so it gives nothing to a frame that alone comes close to
    /// a soft antenna tip at the end of a bracket. This does.
    pub fn sole_areas(&self) -> Vec<SoleArea> {
        let n = self.frames().max(1) as f32;
        let inner = self.inner_index();
        let mut mean: Vec<f32> = inner.par_iter().map(|&i| self.sum[i as usize] / n).collect();
        let noise = quantile(&mut mean, 0.5);
        let mut at: Vec<(Vec<u32>, Vec<u32>)> = vec![(Vec::new(), Vec::new()); self.frames()];
        for &i in &inner {
            let i = i as usize;
            let b = self.best[i];
            // strict, so pixels where every frame is flat (clipped to black or white) count for none
            if b > 3.0 * noise && b > 1.5 * self.sum[i] / n {
                let (xs, ys) = &mut at[self.argmax[i] as usize];
                xs.push((i % self.w) as u32);
                ys.push((i / self.w) as u32);
            }
        }
        at.into_iter()
            .map(|(mut xs, mut ys)| {
                if xs.is_empty() {
                    return SoleArea::default();
                }
                let span = |v: &mut Vec<u32>| {
                    v.sort_unstable();
                    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize] as usize;
                    (at(0.1), at(0.9) + 1)
                };
                let ((x0, x1), (y0, y1)) = (span(&mut xs), span(&mut ys));
                SoleArea { pixels: xs.len(), rect: (x0, y0, x1, y1) }
            })
            .collect()
    }

    /// Per pair of neighbors (frames `k` and `k + 1`): how their fine structure agrees where both
    /// have at least 60 % of the stack's largest local amplitude, among the 10 % most detailed
    /// pixels. `None` where two neighbors share too little sharp area.
    pub fn agreement(&mut self) -> &[Option<Agreement>] {
        if self.agreement.is_none() {
            self.agreement = Some(self.neighbors_agreement());
        }
        self.agreement.as_deref().expect("agreement was just computed")
    }

    fn neighbors_agreement(&self) -> Vec<Option<Agreement>> {
        let (w, h) = (self.w, self.h);
        let unpack = |b: &[i16]| -> Vec<f32> { b.par_iter().map(|&q| q as f32 / BAND_SCALE).collect() };
        let amp = |b: &[f32]| -> Vec<f32> {
            let sq: Vec<f32> = b.par_iter().map(|v| v * v).collect();
            box_mean(&sq, w, h, 2).into_par_iter().map(f32::sqrt).collect()
        };
        let mut top = vec![0f32; w * h];
        for b in &self.bands {
            let a = amp(&unpack(b));
            top.par_iter_mut().zip(&a).for_each(|(t, &v)| *t = t.max(v));
        }
        let inner = self.inner_index();
        let mut v: Vec<f32> = inner.iter().map(|&i| top[i as usize]).collect();
        // the 10 % most detailed pixels of the stack: elsewhere neighbors share mostly noise
        let q = quantile(&mut v, 0.9);
        let candidates: Vec<usize> = inner.into_iter().map(|i| i as usize).filter(|&i| top[i] >= q).collect();
        let mut out = Vec::new();
        let mut prev: Option<(Vec<f32>, Vec<f32>)> = None;
        for b in &self.bands {
            let b = unpack(b);
            let a = amp(&b);
            if let Some((pa, pb)) = &prev {
                let zone: Vec<usize> = candidates.iter().copied().filter(|&i| pa[i].min(a[i]) >= 0.6 * top[i]).collect();
                out.push((zone.len() >= 100.max(w * h / 1000)).then(|| correlation(pb, &b, &zone, w, h)));
            }
            prev = Some((a, b));
        }
        out
    }

    /// The fine structure of frame `k` (luma minus its blur at 2 px), as added.
    pub fn band(&self, k: usize) -> Vec<f32> {
        self.bands[k].iter().map(|&q| q as f32 / BAND_SCALE).collect()
    }

    /// `A*` per pixel.
    pub fn best(&self) -> &[f32] {
        &self.best
    }

    /// The sharpest frame per pixel.
    pub fn argmax(&self) -> &[u16] {
        &self.argmax
    }
}

/// Share of `dense` pixels whose fine structure no frame explains: the residual to the closest
/// frame over a 5x5 window is above half of `A*`.
fn doubling(bands: &[Vec<i16>], best: &[f32], dense: &[u32], result_luma: &[f32], w: usize, h: usize) -> f32 {
    if dense.is_empty() || bands.is_empty() {
        return 0.0;
    }
    let rb = band(result_luma, w, h);
    let mut min = vec![f32::INFINITY; w * h];
    for b in bands {
        let d2: Vec<f32> = rb
            .par_iter()
            .zip(b)
            .map(|(r, &q)| {
                let d = r - q as f32 / BAND_SCALE;
                d * d
            })
            .collect();
        let m = box_mean(&d2, w, h, 2);
        min.par_iter_mut().zip(&m).for_each(|(a, &v)| *a = a.min(v));
    }
    let unexplained = dense
        .iter()
        .filter(|&&i| {
            let i = i as usize;
            min[i].sqrt() > 0.5 * (best[i] + 0.004)
        })
        .count();
    unexplained as f32 / dense.len() as f32
}

/// How two neighboring frames agree where both are sharp.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Agreement {
    /// Median local correlation (7x7) of their fine structure: near 1 when the subject held still,
    /// near 0 when it moved everywhere.
    pub median: f32,
    /// Share of the compared pixels that disagree (correlation below 0.4): local motion such as a
    /// leg, an antenna or a petal in the wind.
    pub unsteady: f32,
    /// Pixels compared.
    pub pixels: usize,
}

/// Local correlation (7x7) of `b1` and `b2` over the pixels `zone`.
fn correlation(b1: &[f32], b2: &[f32], zone: &[usize], w: usize, h: usize) -> Agreement {
    let p12: Vec<f32> = b1.par_iter().zip(b2).map(|(x, y)| x * y).collect();
    let p11: Vec<f32> = b1.par_iter().map(|x| x * x).collect();
    let p22: Vec<f32> = b2.par_iter().map(|x| x * x).collect();
    let (s12, s11, s22) = (box_mean(&p12, w, h, 3), box_mean(&p11, w, h, 3), box_mean(&p22, w, h, 3));
    let mut ncc: Vec<f32> = zone.iter().map(|&i| s12[i] / (s11[i] * s22[i] + 1e-12).sqrt()).collect();
    let unsteady = ncc.iter().filter(|&&c| c < 0.4).count() as f32 / ncc.len().max(1) as f32;
    Agreement { median: quantile(&mut ncc, 0.5), unsteady, pixels: zone.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(w: usize, h: usize, x0: usize, x1: usize) -> Vec<f32> {
        (0..h).flat_map(|y| (0..w).map(move |x| if x >= x0 && x < x1 && (x / 2 + y / 2).is_multiple_of(2) { 0.8 } else { 0.4 })).collect()
    }

    #[test]
    fn gaussian_keeps_flat_images_and_sums() {
        let (w, h) = (23, 17);
        let flat = vec![0.37; w * h];
        assert!(gaussian(&flat, w, h, 1.5).iter().all(|v| (v - 0.37).abs() < 1e-5));
        let mut dot = vec![0.0; w * h];
        dot[8 * w + 11] = 1.0;
        let s: f32 = gaussian(&dot, w, h, 1.0).iter().sum();
        assert!((s - 1.0).abs() < 1e-4);
    }

    #[test]
    fn quantiles_interpolate_like_numpy() {
        let mut v = vec![4.0, 1.0, 3.0, 2.0];
        assert_eq!(quantile(&mut v, 0.5), 2.5);
        assert_eq!(quantile(&mut v, 0.0), 1.0);
        assert_eq!(quantile(&mut v, 1.0), 4.0);
    }

    #[test]
    fn the_sharpest_composite_keeps_all_detail() {
        // two frames, each sharp in one half, and their perfect composite
        let (w, h) = (96, 64);
        let (a, b) = (pattern(w, h, 0, 48), pattern(w, h, 48, 96));
        let both = pattern(w, h, 0, 96);
        let mut r = Reference::new(w, h, 4);
        r.add(&a);
        r.add(&b);
        let s = r.score(&both);
        assert!((s.r50 - 1.0).abs() < 0.05 && s.lost < 0.05 && s.range == 0.0 && s.doubling < 0.05, "{s:?}");
        // the left frame alone loses the right half's detail
        let only = r.score(&a);
        assert!(only.lost > 0.3, "{only:?}");
        let wins = r.wins();
        assert!(wins[0] > 0.3 && wins[1] > 0.3, "{wins:?}");
        assert_eq!(r.sharpest_frame((60, 10, 90, 50)).map(|(k, _)| k), Some(1));
    }

    #[test]
    fn a_frame_alone_on_a_faint_spot_gets_a_sole_area_but_no_wins() {
        let (w, h) = (128, 96);
        // a little noise in every frame, so the stack has a noise floor
        let noise = |k: usize| move |x: usize, y: usize| 0.004 * (((x * 7 + y * 13 + k * 29) % 11) as f32 / 10.0 - 0.5);
        let frame = |k: usize, strong: (usize, usize), faint: Option<(usize, usize)>| -> Vec<f32> {
            let n = noise(k);
            (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y): (usize, usize)| {
                    let checker = if (x / 2 + y / 2).is_multiple_of(2) { 1.0 } else { -1.0 };
                    let mut v = 0.4 + n(x, y);
                    if x >= strong.0 && x < strong.1 && y < 40 {
                        v += 0.3 * checker;
                    }
                    if let Some((x0, y0)) = faint
                        && x >= x0
                        && x < x0 + 10
                        && y >= y0
                        && y < y0 + 10
                    {
                        v += 0.06 * checker;
                    }
                    v
                })
                .collect()
        };
        let mut r = Reference::new(w, h, 4);
        // frame 0 holds only a faint 10 by 10 spot, frames 1 and 2 the strong detail in the top
        // third, the rest is background with noise
        r.add(&frame(0, (0, 0), Some((100, 76))));
        r.add(&frame(1, (8, 40), None));
        r.add(&frame(2, (40, 72), None));
        let wins = r.wins();
        assert!(wins[0] < 0.001, "{wins:?}");
        let areas = r.sole_areas();
        let a = areas[0];
        let (x0, y0, x1, y1) = a.rect;
        assert!(a.pixels >= 50, "{a:?}");
        assert!(x0 >= 95 && x1 <= 115 && y0 >= 71 && y1 <= 91, "{a:?}");
        assert!(areas[1].pixels > 500 && areas[2].pixels > 500, "{areas:?}");
    }

    #[test]
    fn flat_frames_have_no_sole_area() {
        let (w, h) = (64, 48);
        let mut r = Reference::new(w, h, 4);
        for _ in 0..3 {
            r.add(&vec![0.0; w * h]);
        }
        assert!(r.sole_areas().iter().all(|a| a.pixels == 0));
    }
}
