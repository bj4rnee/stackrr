//! Method D: Laplacian pyramids fused level by level by local energy, ported from shinestacker's
//! `PyramidStack` (`src/shinestacker/algorithms/pyramid.py`, Luca Lista, LGPL-3.0,
//! <https://github.com/lucalista/shinestacker>). Burt–Adelson pyramids with the 5-tap generating
//! kernel `a = 0.4` and reflected borders. On every Laplacian level the frame whose grey Laplacian
//! has the largest energy, smoothed by the same kernel, wins; the coarsest (Gaussian) level is the
//! mean of the frames with the largest local entropy and the largest local variance (5×5).

use crate::image::Image;
use rayon::prelude::*;

/// Generating kernel `[1/4 - a/2, 1/4, a, 1/4, 1/4 - a/2]` with `a = 0.4`.
const KERNEL: [f32; 5] = [0.05, 0.25, 0.4, 0.25, 0.05];
/// The coarsest level keeps at least this many pixels on its shorter side (before halving stops
/// at 4).
const MIN_SIZE: f64 = 32.0;

/// Number of reductions: `int(log2(min(w, h) / 32))`.
pub fn levels(w: usize, h: usize) -> usize {
    (w.min(h) as f64 / MIN_SIZE).log2().max(0.0) as usize
}

/// OpenCV's `BORDER_REFLECT_101` for `n >= 2`.
#[inline]
fn reflect(i: isize, n: usize) -> usize {
    let n = n as isize;
    let i = i.abs();
    (if i >= n { 2 * n - 2 - i } else { i }).clamp(0, n - 1) as usize
}

/// One symmetric tap sum in OpenCV's order: centre, then the pairs, fused multiply-adds.
#[inline]
fn taps(v: [f32; 5]) -> f32 {
    (v[0] + v[4]).mul_add(KERNEL[0], (v[1] + v[3]).mul_add(KERNEL[1], v[2] * KERNEL[2]))
}

/// The kernel along rows, then along columns, times `gain`.
fn convolve(img: &Image, gain: f32) -> Image {
    let (w, h, c) = (img.w, img.h, img.c);
    let stride = w * c;
    let mut tmp = Image::new(w, h, c);
    tmp.data.par_chunks_mut(stride).zip(img.data.par_chunks(stride)).for_each(|(row, src)| {
        for x in 0..w {
            let xs: [usize; 5] = std::array::from_fn(|t| reflect(x as isize + t as isize - 2, w) * c);
            for ch in 0..c {
                row[x * c + ch] = taps(xs.map(|o| src[o + ch]));
            }
        }
    });
    let mut out = Image::new(w, h, c);
    out.data.par_chunks_mut(stride).enumerate().for_each(|(y, row)| {
        let rows: [&[f32]; 5] = std::array::from_fn(|t| {
            let r = reflect(y as isize + t as isize - 2, h);
            &tmp.data[r * stride..(r + 1) * stride]
        });
        for (i, o) in row.iter_mut().enumerate() {
            *o = gain * taps(rows.map(|r| r[i]));
        }
    });
    out
}

/// Filtered, then every second pixel and line.
pub(crate) fn reduce(img: &Image) -> Image {
    let (w, h, c) = (img.w, img.h, img.c);
    let (ow, oh) = (w.div_ceil(2), h.div_ceil(2));
    // The full filter sampled at even rows and columns: rows filtered at the even columns only.
    let mut tmp = Image::new(ow, h, c);
    tmp.data.par_chunks_mut(ow * c).zip(img.data.par_chunks(w * c)).for_each(|(row, src)| {
        for x in 0..ow {
            let xs: [usize; 5] = std::array::from_fn(|t| reflect((2 * x) as isize + t as isize - 2, w) * c);
            for ch in 0..c {
                row[x * c + ch] = taps(xs.map(|o| src[o + ch]));
            }
        }
    });
    let mut out = Image::new(ow, oh, c);
    out.data.par_chunks_mut(ow * c).enumerate().for_each(|(y, row)| {
        let rows: [&[f32]; 5] = std::array::from_fn(|t| {
            let r = reflect((2 * y) as isize + t as isize - 2, h);
            &tmp.data[r * ow * c..(r + 1) * ow * c]
        });
        for (i, o) in row.iter_mut().enumerate() {
            *o = 1.0 * taps(rows.map(|r| r[i]));
        }
    });
    out
}

/// Zeros inserted between pixels and lines, filtered with gain 4 and cut to `w × h`. The zeros
/// are not stored: only even rows and columns of the stuffed image hold samples.
fn expand(img: &Image, w: usize, h: usize) -> Image {
    let (c, zw, zh) = (img.c, 2 * img.w, 2 * img.h);
    let mut tmp = Image::new(w, img.h, c);
    tmp.data.par_chunks_mut(w * c).zip(img.data.par_chunks(img.w * c)).for_each(|(row, src)| {
        for x in 0..w {
            let xs: [usize; 5] = std::array::from_fn(|t| reflect(x as isize + t as isize - 2, zw));
            for ch in 0..c {
                row[x * c + ch] = taps(xs.map(|o| if o.is_multiple_of(2) { src[o / 2 * c + ch] } else { 0.0 }));
            }
        }
    });
    let mut out = Image::new(w, h, c);
    out.data.par_chunks_mut(w * c).enumerate().for_each(|(y, row)| {
        let rows: [Option<&[f32]>; 5] = std::array::from_fn(|t| {
            let r = reflect(y as isize + t as isize - 2, zh);
            r.is_multiple_of(2).then(|| &tmp.data[r / 2 * w * c..(r / 2 + 1) * w * c])
        });
        for (i, o) in row.iter_mut().enumerate() {
            *o = 4.0 * taps(rows.map(|r| r.map_or(0.0, |r| r[i])));
        }
    });
    out
}

/// Laplacian levels from fine to coarse, the last one Gaussian. Halving stops after `n` steps or
/// before a side drops below 4.
pub fn laplacian(img: Image, n: usize) -> Vec<Image> {
    let mut g = vec![img];
    for _ in 0..n {
        let next = reduce(g.last().expect("base level"));
        if next.w.min(next.h) < 4 {
            break;
        }
        g.push(next);
    }
    for i in 0..g.len() - 1 {
        let (fine, coarse) = g.split_at_mut(i + 1);
        let fine = &mut fine[i];
        let up = expand(&coarse[0], fine.w, fine.h);
        fine.data.par_iter_mut().zip(up.data.par_iter()).for_each(|(f, u)| *f -= u);
    }
    g
}

/// Inverse of [`laplacian`] for levels in pixel units up to `max`; like shinestacker, the result
/// is `|v|` clamped to `max`, returned divided by `max`.
pub fn collapse(mut levels: Vec<Image>, max: f32) -> Image {
    let mut img = levels.pop().expect("coarsest level");
    while let Some(mut fine) = levels.pop() {
        let up = expand(&img, fine.w, fine.h);
        fine.data.par_iter_mut().zip(up.data.par_iter()).for_each(|(f, u)| *f += u);
        img = fine;
    }
    img.data.par_iter_mut().for_each(|v| *v = v.abs().min(max) / max);
    img
}

/// Rec. 601 luma for RGB (OpenCV's `BGR2GRAY`), the channel mean otherwise.
pub fn grey(img: &Image) -> Vec<f32> {
    img.data
        .par_chunks(img.c)
        .map(|p| if p.len() == 3 { 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2] } else { p.iter().sum::<f32>() / p.len() as f32 })
        .collect()
}

/// Squared grey Laplacian smoothed by the generating kernel.
pub fn energy(level: &Image) -> Vec<f32> {
    let sq = Image { w: level.w, h: level.h, c: 1, data: grey(level).into_iter().map(|v| v * v).collect() };
    convolve(&sq, 1.0).data
}

/// Local entropy `-Σ v ln p(v)` and variance over 5×5 windows of the grey image (pixel units)
/// truncated to integers `0..=max`, `p` the histogram of the whole level.
pub fn entropy_deviation(img: &Image, max: f32) -> (Vec<f32>, Vec<f32>) {
    let (w, h) = (img.w, img.h);
    let q: Vec<u32> = grey(img).iter().map(|&v| v.clamp(0.0, max) as u32).collect();
    let mut counts = vec![0u32; max as usize + 1];
    q.iter().for_each(|&v| counts[v as usize] += 1);
    let total = q.len() as f32;
    let info: Vec<f32> = counts.iter().map(|&n| if n == 0 { 0.0 } else { -(n as f32 / total).ln() }).collect();
    let q = &q;
    let mut ent = vec![0f32; w * h];
    let mut dev = vec![0f32; w * h];
    ent.par_chunks_mut(w).zip(dev.par_chunks_mut(w)).enumerate().for_each(|(y, (er, dr))| {
        let rows: [usize; 5] = std::array::from_fn(|t| reflect(y as isize + t as isize - 2, h));
        for x in 0..w {
            let cols: [usize; 5] = std::array::from_fn(|t| reflect(x as isize + t as isize - 2, w));
            let window = rows.iter().flat_map(|&r| cols.iter().map(move |&c| q[r * w + c]));
            let (mut e, mut s) = (0f32, 0f64);
            for v in window.clone() {
                e += v as f32 * info[v as usize];
                s += v as f64;
            }
            let mean = (s / 25.0) as f32;
            er[x] = e;
            dr[x] = window.map(|v| (v as f32 - mean).powi(2)).sum::<f32>() / 25.0;
        }
    });
    (ent, dev)
}

/// A one-channel `w` by `h` plane blurred by a Gaussian of `sigma` pixels, borders reflected as
/// OpenCV's `BORDER_REFLECT_101`.
pub fn gaussian(v: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if sigma <= 0.0 || w < 2 || h < 2 {
        return v.to_vec();
    }
    let r = (3.0 * sigma).ceil() as isize;
    let k: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = k.iter().sum();
    let k: Vec<f32> = k.iter().map(|x| x / sum).collect();
    let mut tmp = vec![0.0f32; w * h];
    tmp.par_chunks_mut(w).zip(v.par_chunks(w)).for_each(|(o, row)| {
        for (x, o) in o.iter_mut().enumerate() {
            *o = k.iter().enumerate().map(|(t, &c)| c * row[reflect(x as isize + t as isize - r, w)]).sum();
        }
    });
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, o)| {
        for (t, &c) in k.iter().enumerate() {
            let src = &tmp[reflect(y as isize + t as isize - r, h) * w..][..w];
            o.iter_mut().zip(src).for_each(|(o, &s)| *o = c.mul_add(s, *o));
        }
    });
    out
}

/// Smoothing of the focus support in pixels of each level, as shinestacker's `halo_smoothing`.
pub const HALO_SMOOTHING: f32 = 8.0;

/// A frame's focus support for halo reduction (shinestacker): its fine-detail amplitude, the square
/// root of the finest level's `energy`, reduced level by level to the `dims` of the coarser levels
/// and smoothed there. Index 0 is the finest level and stays unsmoothed.
pub fn focus_support(fine_energy: &[f32], dims: &[(usize, usize)]) -> Vec<Vec<f32>> {
    let (w0, h0) = dims[0];
    let mut s = Image { w: w0, h: h0, c: 1, data: fine_energy.iter().map(|e| e.max(0.0).sqrt()).collect() };
    let mut out = vec![s.data.clone()];
    for &(w, h) in &dims[1..] {
        let r = reduce(&s);
        // other pyramids round their level sizes differently
        s = if (r.w, r.h) == (w, h) { r } else { crate::resample::resize_to(&r, w, h, crate::resample::Kernel::Triangle) };
        out.push(gaussian(&s.data, w, h, HALO_SMOOTHING));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image(w: usize, h: usize) -> Image {
        let data = (0..w * h * 3).map(|i| ((i * 37 % 101) as f32) / 100.0).collect();
        Image { w, h, c: 3, data }
    }

    #[test]
    fn level_count_follows_min_size() {
        assert_eq!(levels(5208, 3912), 6);
        assert_eq!(levels(64, 64), 1);
        assert_eq!(levels(20, 20), 0);
    }

    #[test]
    fn pyramid_round_trips() {
        for (w, h) in [(53, 41), (64, 48), (130, 97)] {
            let img = test_image(w, h);
            let r = collapse(laplacian(img.clone(), levels(w, h).max(2)), 1.0);
            let err = r.data.iter().zip(&img.data).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            assert!(err < 1e-4, "{w}×{h}: max reconstruction error {err}");
        }
    }

    #[test]
    fn reflect_matches_opencv() {
        let idx: Vec<usize> = (-2..7).map(|i| reflect(i, 5)).collect();
        assert_eq!(idx, [2, 1, 0, 1, 2, 3, 4, 3, 2]);
    }

    #[test]
    fn energy_prefers_detail() {
        let mut flat = Image::new(16, 16, 3);
        flat.data.fill(0.5);
        let busy = test_image(16, 16);
        let (ef, eb) = (energy(&laplacian(flat, 1)[0]), energy(&laplacian(busy, 1)[0]));
        assert!(eb.iter().sum::<f32>() > 10.0 * ef.iter().sum::<f32>().max(1e-9));
    }
}
