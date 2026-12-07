use crate::image::{Image, Image16, Plane16};
use crate::resample::{Kernel, Samples, draw_into, resize, resize_samples_u16, resize_u16, round16};
use rayon::prelude::*;

pub const SCALE: f32 = 2.0;

/// Offset of the normalised-difference levels: `L = (G - U) / (U + NORM_DIFF_MIN)`.
pub const NORM_DIFF_MIN: f32 = 0.1;

/// Number of levels until a side drops below `min_size` (or exactly `max_layers` if
/// `min_size == 0`), at most 32.
pub fn estimate_levels(w: usize, h: usize, scale: f32, min_size: i32, max_layers: i32) -> usize {
    let (mut w, mut h) = (w as i32, h as i32);
    let mut n = 1;
    loop {
        w = (w as f32 / scale).ceil() as i32;
        h = (h as f32 / scale).ceil() as i32;
        if min_size == 0 {
            if max_layers == n {
                return max_layers as usize;
            }
        } else {
            if max_layers == n {
                return n as usize;
            }
            if !(h >= min_size && w >= min_size) {
                return n as usize;
            }
        }
        n += 1;
        if n == 32 {
            return 32;
        }
    }
}

pub fn next_dim(d: usize) -> usize {
    (d as f32 / SCALE).ceil() as usize
}

pub fn level_dims(w: usize, h: usize, n: usize) -> Vec<(usize, usize)> {
    let mut v = Vec::with_capacity(n);
    let (mut w, mut h) = (w, h);
    for _ in 0..n {
        v.push((w, h));
        w = next_dim(w);
        h = next_dim(h);
    }
    v
}

pub fn gaussian(base: Image, n: usize, kernel: Kernel) -> Vec<Image> {
    let mut g = Vec::with_capacity(n);
    g.push(base);
    for i in 1..n {
        let p = &g[i - 1];
        let next = resize(p, next_dim(p.w), next_dim(p.h), 1.0 / SCALE, 1.0 / SCALE, kernel);
        g.push(next);
    }
    g
}

/// 16-bit Gaussian pyramid, every level rounded.
pub fn gaussian_u16(base: Plane16, n: usize, kernel: Kernel) -> Vec<Plane16> {
    let mut v = Vec::with_capacity(n);
    v.push(base);
    for i in 1..n {
        let p = &v[i - 1];
        let next = resize_u16(p, next_dim(p.w), next_dim(p.h), 0.5, 0.5, kernel);
        v.push(next);
    }
    v
}

/// `fine` combined row by row with `coarse` upsampled to its size: `op(fine, up)` per sample, with
/// no full-size copy of the upsampled level.
fn with_up<T, O>(fine: &mut [O], fine_w: usize, coarse: Samples<T>, kernel: Kernel, op: impl Fn(&mut O, f32) + Sync)
where
    T: Copy + Into<f32> + Sync,
    O: Send,
{
    draw_into(coarse, fine, fine_w, 0.0, 0.0, SCALE, SCALE, kernel, |f, u| f.iter_mut().zip(u).for_each(|(f, &u)| op(f, u)));
}

/// `L_i = G_i - up(G_{i+1})`. The last level stays Gaussian.
pub fn laplacian(base: Image, n: usize, down: Kernel, up: Kernel) -> Vec<Image> {
    let mut g = gaussian(base, n, down);
    for i in 0..n.saturating_sub(1) {
        let (fine, coarse) = g.split_at_mut(i + 1);
        let fine = &mut fine[i];
        with_up(&mut fine.data, fine.w, (&coarse[0]).into(), up, |f, u| *f -= u);
    }
    g
}

pub fn collapse(mut l: Vec<Image>, kernel: Kernel) -> Image {
    for i in (0..l.len().saturating_sub(1)).rev() {
        let (fine, coarse) = l.split_at_mut(i + 1);
        let fine = &mut fine[i];
        with_up(&mut fine.data, fine.w, (&coarse[0]).into(), kernel, |f, u| *f += u);
    }
    l.swap_remove(0)
}

/// Normalised differences `L_i = (G_i - U_i) / (U_i + 0.1)` with `U_i = up(G_{i+1})`.
pub fn laplacian_nd(base: Image, n: usize, down: Kernel, up: Kernel) -> Vec<Image> {
    let mut g = gaussian(base, n, down);
    for i in 0..n.saturating_sub(1) {
        let (fine, coarse) = g.split_at_mut(i + 1);
        let fine = &mut fine[i];
        with_up(&mut fine.data, fine.w, (&coarse[0]).into(), up, |f, u| *f = (*f - u) / (u + NORM_DIFF_MIN));
    }
    g
}

/// Inverse of [`laplacian_nd`], clamping every level to `[0, 1]`.
pub fn collapse_nd(mut l: Vec<Image>, kernel: Kernel) -> Image {
    for i in (0..l.len().saturating_sub(1)).rev() {
        let (fine, coarse) = l.split_at_mut(i + 1);
        let fine = &mut fine[i];
        with_up(&mut fine.data, fine.w, (&coarse[0]).into(), kernel, |f, u| *f = f.mul_add(u + NORM_DIFF_MIN, u).clamp(0.0, 1.0));
    }
    l.swap_remove(0)
}

fn resize16(src: &Image16, w: usize, h: usize, s: f32, kernel: Kernel) -> Image16 {
    Image16 { w, h, c: src.c, data: resize_samples_u16(src.into(), w, h, s, s, kernel) }
}

/// 16-bit Laplacian: rounded Gaussian levels, `L_i = trunc((G_i - U_i)/2) + 0x8000`.
pub fn laplacian_u16(base: Image16, n: usize, kernel: Kernel) -> Vec<Image16> {
    let mut g = vec![base];
    for i in 1..n {
        let p = &g[i - 1];
        let next = resize16(p, next_dim(p.w), next_dim(p.h), 1.0 / SCALE, kernel);
        g.push(next);
    }
    for i in 0..n.saturating_sub(1) {
        let (fine, coarse) = g.split_at_mut(i + 1);
        let fine = &mut fine[i];
        with_up(&mut fine.data, fine.w, (&coarse[0]).into(), kernel, |f, u| {
            let d = *f as i32 - round16(u) as i32;
            *f = ((d / 2) + 0x8000) as u16;
        });
    }
    g
}

/// Inverse of [`laplacian_u16`]: `G_i = clamp(U_i + 2 * (L_i - 0x8000), 0, 65535)`.
pub fn collapse_u16(mut l: Vec<Image16>, kernel: Kernel) -> Image16 {
    for i in (0..l.len().saturating_sub(1)).rev() {
        let (fine, coarse) = l.split_at_mut(i + 1);
        let fine = &mut fine[i];
        with_up(&mut fine.data, fine.w, (&coarse[0]).into(), kernel, |f, u| {
            let v = round16(u) as i32 + 2 * (*f as i32) - 0x10000;
            *f = v.clamp(0, 65535) as u16;
        });
    }
    l.swap_remove(0)
}

/// 2×2 mean, truncated, edges clamped for odd sizes.
pub fn fast_down_by2(src: &Plane16) -> Plane16 {
    let (w2, h2) = (next_dim(src.w), next_dim(src.h));
    let mut dst = Plane16::new(w2, h2);
    dst.data.par_chunks_mut(w2).enumerate().for_each(|(y, out)| {
        let y0 = (2 * y).min(src.h - 1);
        let y1 = (2 * y + 1).min(src.h - 1);
        for (x, o) in out.iter_mut().enumerate() {
            let x0 = (2 * x).min(src.w - 1);
            let x1 = (2 * x + 1).min(src.w - 1);
            let s = src.get(x0, y0) as u32 + src.get(x1, y0) as u32 + src.get(x0, y1) as u32 + src.get(x1, y1) as u32;
            *o = (s >> 2) as u16;
        }
    });
    dst
}

pub fn box_pyramid_u16(base: Plane16, n: usize) -> Vec<Plane16> {
    let mut v = Vec::with_capacity(n);
    v.push(base);
    for i in 1..n {
        let next = fast_down_by2(&v[i - 1]);
        v.push(next);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image() -> Image {
        let (w, h) = (53, 41);
        let data: Vec<f32> = (0..w * h * 3).map(|i| ((i * 37 % 101) as f32) / 100.0).collect();
        Image { w, h, c: 3, data }
    }

    #[test]
    fn level_estimation() {
        assert_eq!(estimate_levels(6000, 4000, 2.0, 16, 0), 9);
        assert_eq!(estimate_levels(6000, 4000, 2.0, 128, 0), 5);
        assert_eq!(estimate_levels(100, 100, 2.0, 0, 5), 5);
    }

    #[test]
    fn nd_and_u16_pyramids_round_trip() {
        let img = test_image();
        let n = estimate_levels(img.w, img.h, 2.0, 4, 0);
        let r = collapse_nd(laplacian_nd(img.clone(), n, Kernel::Gauss666, Kernel::Gauss666), Kernel::Gauss666);
        let err = r.data.iter().zip(&img.data).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(err < 1e-4, "nd: max reconstruction error {err}");
        let i16 = Image16::from_unit(&img);
        let r16 = collapse_u16(laplacian_u16(i16.clone(), n, Kernel::Gauss666), Kernel::Gauss666);
        let err16 = r16.data.iter().zip(&i16.data).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
        assert!(err16 as usize <= n, "u16: max reconstruction error {err16} for {n} levels");
    }

    #[test]
    fn laplacian_round_trip() {
        let img = test_image();
        let n = estimate_levels(img.w, img.h, 2.0, 4, 0);
        let r = collapse(laplacian(img.clone(), n, Kernel::Gauss666, Kernel::Gauss666), Kernel::Gauss666);
        let err = r.data.iter().zip(&img.data).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(err < 1e-4, "max reconstruction error {err}");
    }
}
