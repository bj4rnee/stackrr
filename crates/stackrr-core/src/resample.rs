//! Separable resampler.
//!
//! Output pixel `i` samples source position `origin + (i + 0.5)/scale - 0.5`. Kernels are
//! stretched by `1/min(scale, 1)` when shrinking, tabulated with 64 samples over their support
//! and linearly interpolated. Taps outside the source are dropped and the remaining weights
//! renormalised; with no tap left the nearest source pixel is used.

use crate::image::{Image, Image16, Plane16};
use rayon::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Kernel {
    Triangle,
    /// Keys cubic, a = -0.6121.
    Cubic,
    /// Gaussian, σ = 0.666, support 2.
    Gauss666,
    Lanczos3,
}

impl Kernel {
    pub fn support(self) -> f32 {
        match self {
            Kernel::Triangle => f32::from_bits(0x3f7f_be77),
            Kernel::Cubic => f32::from_bits(0x3fff_df3b),
            Kernel::Gauss666 => 2.0,
            Kernel::Lanczos3 => 3.0,
        }
    }

    /// Kernel value, not normalised.
    fn eval(self, x: f32) -> f32 {
        let x = x.abs();
        match self {
            Kernel::Triangle => (1.0 - x).max(0.0),
            Kernel::Cubic => {
                let a = -0.6121f64;
                let x = x as f64;
                (if x < 1.0 {
                    ((a + 2.0) * x - (a + 3.0)) * x * x + 1.0
                } else if x < 2.0 {
                    ((a * x - 5.0 * a) * x + 8.0 * a) * x - 4.0 * a
                } else {
                    0.0
                }) as f32
            }
            Kernel::Gauss666 => {
                if x > 2.0 {
                    0.0
                } else {
                    (-(x as f64) * (x as f64) * 1.127_253_379_505_631_6).exp() as f32
                }
            }
            Kernel::Lanczos3 => {
                let x = x as f64;
                if x < 1e-6 {
                    1.0
                } else if x >= 3.0 {
                    0.0
                } else {
                    let px = std::f64::consts::PI * x;
                    (3.0 * px.sin() * (px / 3.0).sin() / (px * px)) as f32
                }
            }
        }
    }

    /// Tabulated kernel weight at distance `x`, not normalised.
    pub fn weight(self, x: f32) -> f32 {
        Kernel::lookup(&self.table(), self.support(), x)
    }

    pub(crate) fn table(self) -> [f32; 64] {
        let s = self.support();
        let mut t = [0f32; 64];
        for (i, v) in t.iter_mut().enumerate() {
            *v = self.eval(i as f32 * s / 63.0);
        }
        t
    }

    pub(crate) fn lookup(table: &[f32; 64], support: f32, x: f32) -> f32 {
        let ax = x.abs();
        if ax > support {
            return 0.0;
        }
        let f = ax / support * 63.0;
        let i = f as usize;
        if i >= 63 {
            return table[63];
        }
        let fr = f - i as f32;
        table[i] * (1.0 - fr) + table[i + 1] * fr
    }
}

/// Weights for one axis: for every output index a contiguous run of source taps.
struct Axis {
    start: Vec<usize>,
    len: Vec<usize>,
    stride: usize,
    w: Vec<f32>,
}

fn axis(n_src: usize, n_dst: usize, scale: f32, origin: f32, kernel: Kernel) -> Axis {
    let f = scale.min(1.0);
    let support = kernel.support();
    let table = kernel.table();
    let taps = (1.0 + (1.0 / f) * support * 2.0).floor() as usize;
    let offset = origin + (0.5 / scale + -0.5);
    let mut start = vec![0; n_dst];
    let mut len = vec![0; n_dst];
    let mut w = vec![0f32; n_dst * taps];
    let mut buf = Vec::with_capacity(taps);
    for i in 0..n_dst {
        let c = offset + i as f32 / scale;
        let first = (c - support * (1.0 / f)).ceil() as i64;
        let mut lo = usize::MAX;
        let mut sum = 0f32;
        buf.clear();
        for t in 0..taps as i64 {
            let j = first + t;
            if j < 0 || j >= n_src as i64 {
                continue;
            }
            let wt = Kernel::lookup(&table, support, f * (c - j as f32));
            if lo == usize::MAX {
                lo = j as usize;
            }
            buf.push(wt);
            sum += wt;
        }
        if buf.is_empty() || sum <= 0.0 {
            let j = (c.floor().max(0.0) as usize).min(n_src - 1);
            start[i] = j;
            len[i] = 1;
            w[i * taps] = 1.0;
        } else {
            start[i] = lo;
            len[i] = buf.len();
            for (t, &v) in buf.iter().enumerate() {
                w[i * taps + t] = v / sum;
            }
        }
    }
    Axis { start, len, stride: taps, w }
}

/// Resample with explicit scale factors (pyramids use exactly 0.5 and 2.0, not the size ratio).
pub fn resize(src: &Image, dst_w: usize, dst_h: usize, sx: f32, sy: f32, kernel: Kernel) -> Image {
    draw(src, dst_w, dst_h, 0.0, 0.0, sx, sy, kernel)
}

/// Output pixel `i` samples source position `x0 + (i + 0.5)/sx - 0.5` (same for y).
#[allow(clippy::too_many_arguments)]
pub fn draw(src: &Image, dst_w: usize, dst_h: usize, x0: f32, y0: f32, sx: f32, sy: f32, kernel: Kernel) -> Image {
    let mut dst = Image::new(dst_w, dst_h, src.c);
    draw_into(src.into(), &mut dst.data, dst_w, x0, y0, sx, sy, kernel, |o, v| o.copy_from_slice(v));
    dst
}

/// Interleaved samples of a `w` by `h` image with `c` channels.
#[derive(Clone, Copy)]
pub struct Samples<'a, T> {
    pub data: &'a [T],
    pub w: usize,
    pub h: usize,
    pub c: usize,
}

impl<'a> From<&'a Image> for Samples<'a, f32> {
    fn from(i: &'a Image) -> Self {
        Self { data: &i.data, w: i.w, h: i.h, c: i.c }
    }
}

impl<'a> From<&'a Image16> for Samples<'a, u16> {
    fn from(i: &'a Image16) -> Self {
        Self { data: &i.data, w: i.w, h: i.h, c: i.c }
    }
}

impl<'a> From<&'a Plane16> for Samples<'a, u16> {
    fn from(p: &'a Plane16) -> Self {
        Self { data: &p.data, w: p.w, h: p.h, c: 1 }
    }
}

/// [`draw`] from samples of any type into `dst` (rows of `dst_w` pixels), handing every output row
/// to `put(dst_row, row)`. `put` can store, round or combine the row with what `dst` holds, so no
/// full-size `f32` copy of the source or the result is made. The values are the ones [`draw`]
/// gives on the source converted to `f32`.
#[allow(clippy::too_many_arguments)]
pub fn draw_into<T, O, F>(src: Samples<T>, dst: &mut [O], dst_w: usize, x0: f32, y0: f32, sx: f32, sy: f32, kernel: Kernel, put: F)
where
    T: Copy + Into<f32> + Sync,
    O: Send,
    F: Fn(&mut [O], &[f32]) + Sync,
{
    let c = src.c;
    let dst_h = dst.len() / (dst_w * c).max(1);
    let ax = axis(src.w, dst_w, sx, x0, kernel);
    let ay = axis(src.h, dst_h, sy, y0, kernel);
    let mut tmp = vec![0f32; dst_w * src.h * c];
    tmp.par_chunks_mut(dst_w * c).enumerate().for_each(|(y, out)| {
        let row = &src.data[y * src.w * c..(y + 1) * src.w * c];
        for x in 0..dst_w {
            let s = ax.start[x];
            let wts = &ax.w[x * ax.stride..x * ax.stride + ax.len[x]];
            for ch in 0..c {
                let mut acc = 0f32;
                for (t, &wt) in wts.iter().enumerate() {
                    acc += wt * row[(s + t) * c + ch].into();
                }
                out[x * c + ch] = acc;
            }
        }
    });
    let n = dst_w * c;
    dst.par_chunks_mut(n).enumerate().for_each_init(
        || vec![0f32; n],
        |acc, (y, out)| {
            acc.fill(0.0);
            let s = ay.start[y];
            let wts = &ay.w[y * ay.stride..y * ay.stride + ay.len[y]];
            for (t, &wt) in wts.iter().enumerate() {
                let row = &tmp[(s + t) * n..(s + t + 1) * n];
                for (o, &v) in acc.iter_mut().zip(row) {
                    *o += wt * v;
                }
            }
            put(out, acc);
        },
    );
}

/// `v` rounded to 16 bits, like `Plane16::from_f32_round`.
#[inline]
pub fn round16(v: f32) -> u16 {
    (v + 0.5).clamp(0.0, 65535.0) as u16
}

/// Rows rounded to 16 bits.
fn put_round16(o: &mut [u16], v: &[f32]) {
    o.iter_mut().zip(v).for_each(|(o, &v)| *o = round16(v));
}

/// [`resize`] of 16-bit samples, rounded: the same values as converting to `f32`, resizing and
/// rounding.
pub fn resize_samples_u16(src: Samples<u16>, dst_w: usize, dst_h: usize, sx: f32, sy: f32, kernel: Kernel) -> Vec<u16> {
    let mut dst = vec![0u16; dst_w * dst_h * src.c];
    draw_into(src, &mut dst, dst_w, 0.0, 0.0, sx, sy, kernel, put_round16);
    dst
}

/// Size of a `w` by `h` image scaled down to fit `side` on its longer side, rounded.
pub fn fit_within(w: usize, h: usize, side: usize) -> (usize, usize) {
    if w.max(h) <= side {
        return (w, h);
    }
    let s = side as f32 / w.max(h) as f32;
    (((w as f32 * s).round() as usize).max(1), ((h as f32 * s).round() as usize).max(1))
}

/// Resample to a size; the scale per axis is the size ratio.
pub fn resize_to(src: &Image, dst_w: usize, dst_h: usize, kernel: Kernel) -> Image {
    let sx = dst_w as f32 / src.w as f32;
    let sy = dst_h as f32 / src.h as f32;
    resize(src, dst_w, dst_h, sx, sy, kernel)
}

pub fn resize_u16(src: &Plane16, dst_w: usize, dst_h: usize, sx: f32, sy: f32, kernel: Kernel) -> Plane16 {
    Plane16 { w: dst_w, h: dst_h, data: resize_samples_u16(src.into(), dst_w, dst_h, sx, sy, kernel) }
}

pub fn resize_to_u16(src: &Plane16, dst_w: usize, dst_h: usize, kernel: Kernel) -> Plane16 {
    resize_u16(src, dst_w, dst_h, dst_w as f32 / src.w as f32, dst_h as f32 / src.h as f32, kernel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_image_stays_constant() {
        let src = Image { w: 37, h: 23, c: 3, data: vec![0.25; 37 * 23 * 3] };
        for k in [Kernel::Triangle, Kernel::Cubic, Kernel::Gauss666, Kernel::Lanczos3] {
            let d = resize(&src, 19, 12, 0.5, 0.5, k);
            assert!(d.data.iter().all(|v| (v - 0.25).abs() < 1e-5), "{k:?} down");
            let u = resize(&d, 38, 24, 2.0, 2.0, k);
            assert!(u.data.iter().all(|v| (v - 0.25).abs() < 1e-5), "{k:?} up");
        }
    }

    #[test]
    fn downsample_centres_between_pixel_pairs() {
        let w = 64;
        let src = Image { w, h: 1, c: 1, data: (0..w).map(|x| x as f32).collect() };
        let d = resize(&src, 32, 1, 0.5, 1.0, Kernel::Gauss666);
        for (i, &v) in d.data.iter().enumerate().take(28).skip(4) {
            assert!((v - (2.0 * i as f32 + 0.5)).abs() < 1e-3, "i={i}: {v}");
        }
    }
}
