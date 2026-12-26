//! Recursive two-direction averaging blur on 16-bit planes, plain and guided.
//!
//! Integer arithmetic throughout so results are reproducible bit for bit. Rows are filtered
//! first, then columns (by transposing).

use crate::image::Plane16;
use rayon::prelude::*;

/// Radius semantics shared by all blurs: `r >= 0` is a percentage of `max(w, h)`,
/// `r < 0` an absolute pixel radius.
pub fn radius_px(r: f64, w: usize, h: usize) -> f32 {
    let rf = r as f32;
    if r < 0.0 { -rf } else { rf * (w.max(h) as f32) / 100.0 }
}

/// Recursive filter coefficient in Q12: `4096 * 0.046^(1.5/r)`, optionally forced even and >= 2.
pub fn coefficient_q12(r_px: f32, even: bool) -> u32 {
    let base = f32::from_bits(0x3d3c_6a50);
    let s = r_px / 3.0;
    let s = s + s;
    let p = base.powf(1.0 / s);
    let mut k = (p * 4096.0) as u32;
    if k <= 1 {
        k = 1;
    }
    if even {
        let e = k & !1;
        k = if e > 2 { e } else { 2 };
    }
    k
}

fn start_window(row: &[u16], r_px: f32) -> u32 {
    let n0 = (r_px as i32).max(1) as usize;
    let n = row.len().min(n0);
    let sum: u32 = row[..n].iter().map(|&v| v as u32).sum();
    sum.wrapping_shl(4) / n as u32
}

fn blur_row(row: &mut [u16], tmp: &mut [u16], k: u32, r_px: f32) {
    let w = row.len();
    if w == 0 {
        return;
    }
    let h = (4096 - k) >> 1;
    let h16 = h << 4;
    let kh = h + k;
    let mut p = start_window(row, r_px).wrapping_mul(kh);
    for i in 0..w {
        let t = h16 * row[i] as u32;
        let y = p.wrapping_add(t).wrapping_add(0x800) >> 12;
        tmp[i] = ((y + 4) >> 4) as u16;
        p = y.wrapping_mul(k).wrapping_add(t);
    }
    let mut p = (tmp[w - 1] as u32).wrapping_mul(kh << 4);
    for i in (0..w).rev() {
        let t = h16 * row[i] as u32;
        let y = p.wrapping_add(t).wrapping_add(0x800) >> 12;
        row[i] = ((tmp[i] as u32 + ((y + 3) >> 4) + 1) >> 1) as u16;
        p = y.wrapping_mul(k).wrapping_add(t);
    }
}

/// Like [`blur_row`], with the coefficient interpolated per pixel between `k1` (guide 65535)
/// and `k2` (guide 0).
fn guided_blur_row(row: &mut [u16], tmp: &mut [u16], guide: &[u16], k1: u32, k2: u32, r_px: f32) {
    let w = row.len();
    if w == 0 {
        return;
    }
    let h1 = (4096 - k1) >> 1;
    let h2 = (4096 - k2) >> 1;
    let coef = |g: u16| {
        let g = g as u32;
        let hw = (h1 * g + (0x1_0000 - g) * h2) >> 16;
        (0x1000 - (hw << 1), hw)
    };
    let mut y = start_window(row, r_px);
    let mut xp = y >> 4;
    for i in 0..w {
        let (kw, hw) = coef(guide[i]);
        let x = row[i] as u32;
        let acc = kw.wrapping_mul(y).wrapping_add(((xp + x) * hw) << 4).wrapping_add(0x800);
        y = acc >> 12;
        tmp[i] = ((y + 4) >> 4) as u16;
        xp = x;
    }
    let mut xp = tmp[w - 1] as u32;
    let mut y = xp << 4;
    for i in (0..w).rev() {
        let (kw, hw) = coef(guide[i]);
        let x = row[i] as u32;
        let acc = kw.wrapping_mul(y).wrapping_add(((xp + x) * hw) << 4).wrapping_add(0x800);
        y = acc >> 12;
        row[i] = ((tmp[i] as u32 + ((y + 3) >> 4) + 1) >> 1) as u16;
        xp = x;
    }
}

fn blur_rows(img: &mut Plane16, k: u32, r_px: f32) {
    let w = img.w;
    img.data.par_chunks_mut(w).for_each_init(|| vec![0u16; w], |tmp, row| blur_row(row, tmp, k, r_px));
}

fn guided_blur_rows(img: &mut Plane16, guide: &Plane16, k1: u32, k2: u32, r_px: f32) {
    let w = img.w;
    img.data
        .par_chunks_mut(w)
        .zip(guide.data.par_chunks(guide.w))
        .for_each_init(|| vec![0u16; w], |tmp, (row, g)| guided_blur_row(row, tmp, g, k1, k2, r_px));
}

/// Blur in place. `rx`, `ry` follow [`radius_px`].
pub fn blur(img: &mut Plane16, rx: f64, ry: f64) {
    let rxp = radius_px(rx, img.w, img.h);
    let ryp = radius_px(ry, img.w, img.h);
    if rxp != 0.0 {
        blur_rows(img, coefficient_q12(rxp, true), rxp);
    }
    if ryp != 0.0 {
        let mut t = img.transposed();
        blur_rows(&mut t, coefficient_q12(ryp, true), ryp);
        *img = t.transposed();
    }
}

/// Edge-aware blur: radius `rx`/`ry` where the guide is 65535, `rx2`/`ry2` where it is 0
/// (0 = same as `rx`/`ry`). The guide is read at the image's own coordinates and may be larger.
pub fn guided_blur(img: &mut Plane16, guide: &Plane16, rx: f64, ry: f64, rx2: f64, ry2: f64) {
    assert!(guide.w >= img.w && guide.h >= img.h, "guide smaller than image");
    let g = if guide.w == img.w && guide.h == img.h { guide.clone() } else { guide.crop_top_left(img.w, img.h) };
    let (w, h) = (img.w, img.h);
    let rxp = radius_px(rx, w, h);
    let ryp = radius_px(ry, w, h);
    let or = |v: f32, default: f32| if v == 0.0 { default } else { v };
    let rx2p = or(radius_px(rx2, w, h), rxp);
    let ry2p = or(radius_px(ry2, w, h), ryp);
    if rxp != 0.0 {
        guided_blur_rows(img, &g, coefficient_q12(rxp, true), coefficient_q12(rx2p, true), rxp);
    }
    if ryp != 0.0 {
        let mut t = img.transposed();
        let gt = g.transposed();
        guided_blur_rows(&mut t, &gt, coefficient_q12(ryp, true), coefficient_q12(ry2p, true), ryp);
        *img = t.transposed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coefficient_matches_formula() {
        assert_eq!(coefficient_q12(30.0, true), 3510);
        assert_eq!(coefficient_q12(0.3, true), 2);
        assert_eq!(coefficient_q12(0.3, false), 1);
    }

    #[test]
    fn flat_signal_is_preserved() {
        let mut p = Plane16 { w: 50, h: 20, data: vec![1234; 1000] };
        blur(&mut p, -7.0, -7.0);
        assert!(p.data.iter().all(|&v| v == 1234));
        let g = Plane16 { w: 50, h: 20, data: (0..1000).map(|i| (i * 65) as u16).collect() };
        let mut q = Plane16 { w: 50, h: 20, data: vec![999; 1000] };
        guided_blur(&mut q, &g, -2.0, -2.0, -40.0, -40.0);
        assert!(q.data.iter().all(|&v| v == 999));
    }

    #[test]
    fn impulse_spreads_symmetrically() {
        let mut p = Plane16::new(101, 1);
        p.data[50] = 60000;
        blur(&mut p, -10.0, 0.0);
        for d in 1..20 {
            let a = p.data[50 - d] as i32;
            let b = p.data[50 + d] as i32;
            assert!((a - b).abs() <= 1, "asymmetric at {d}: {a} vs {b}");
        }
        assert!(p.data[50] < 60000 && p.data[60] > 0);
    }
}
