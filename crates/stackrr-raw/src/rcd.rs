//! RCD demosaicing by Luis Sanz Rodríguez, ported from darktable's `demosaic_rcd.cl`
//! (Copyright (C) 2020-2026 darktable developers, GPL-3.0-or-later).

use rayon::prelude::*;

const EPS: f32 = 1e-5;
const EPSSQ: f32 = 1e-10;
/// Pixels from the edge that are interpolated bilinearly instead.
const BORDER: usize = 10;

/// Demosaic a white-balanced Bayer mosaic with colours `color[(y % 2) * 2 + x % 2]` (0 R, 1 G,
/// 2 B) into interleaved RGB.
pub fn rcd(mosaic: &[f32], w: usize, h: usize, color: [usize; 4]) -> Vec<f32> {
    let we = w & !1;
    if we < 4 * BORDER || h < 4 * BORDER {
        let mut out = bilinear(mosaic, w, h, color, |_, _| true);
        keep_native(&mut out, mosaic, w, color);
        return out;
    }
    let cfa: Vec<f32> = mosaic.par_chunks(w).flat_map_iter(|r| r[..we].iter().map(|v| v.max(0.0))).collect();
    let [r, g, b] = interior(&cfa, we, h, color);
    drop(cfa);
    // after the interior, whose working planes are the peak of the demosaic
    let mut out = bilinear(mosaic, w, h, color, |x, y| x < BORDER || x >= we - BORDER || y < BORDER || y >= h - BORDER);
    out.par_chunks_mut(w * 3).enumerate().skip(BORDER).take(h - 2 * BORDER).for_each(|(y, row)| {
        for x in BORDER..we - BORDER {
            let i = y * we + x;
            row[x * 3] = r[i];
            row[x * 3 + 1] = g[i];
            row[x * 3 + 2] = b[i];
        }
    });
    keep_native(&mut out, mosaic, w, color);
    out
}

fn keep_native(rgb: &mut [f32], m: &[f32], w: usize, color: [usize; 4]) {
    rgb.par_chunks_mut(w * 3).zip(m.par_chunks(w)).enumerate().for_each(|(y, (row, mr))| {
        for (x, &v) in mr.iter().enumerate() {
            row[x * 3 + color[(y % 2) * 2 + x % 2]] = v;
        }
    });
}

/// Mean of the same-colour samples in each 3×3 neighbourhood, where `at(x, y)`.
fn bilinear(m: &[f32], w: usize, h: usize, color: [usize; 4], at: impl Fn(usize, usize) -> bool + Sync) -> Vec<f32> {
    let mut out = vec![0f32; w * h * 3];
    out.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        for x in (0..w).filter(|&x| at(x, y)) {
            let mut sum = [0f32; 3];
            let mut n = [0u32; 3];
            for yy in y.saturating_sub(1)..(y + 2).min(h) {
                for xx in x.saturating_sub(1)..(x + 2).min(w) {
                    let c = color[(yy % 2) * 2 + xx % 2];
                    sum[c] += m[yy * w + xx];
                    n[c] += 1;
                }
            }
            for c in 0..3 {
                row[x * 3 + c] = if n[c] > 0 { sum[c] / n[c] as f32 } else { 0.0 };
            }
        }
    });
    out
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

/// The more decisive of a discrimination value and the mean of its diagonal neighbours.
fn refine(centre: f32, neighbours: f32) -> f32 {
    if (0.5 - centre).abs() < (0.5 - neighbours).abs() { neighbours } else { centre }
}

/// RCD on an even-width mosaic; valid at least 9 pixels from the edge.
fn interior(cfa: &[f32], w: usize, h: usize, color: [usize; 4]) -> [Vec<f32>; 3] {
    let fc = |r: usize, c: usize| color[(r % 2) * 2 + c % 2];
    // The samples of colour `c`, 0 elsewhere.
    let native = |c: usize| -> Vec<f32> {
        let mut out = vec![0f32; w * h];
        out.par_chunks_mut(w).zip(cfa.par_chunks(w)).enumerate().for_each(|(row, (o, m))| {
            for (col, (o, &v)) in o.iter_mut().zip(m).enumerate() {
                if fc(row, col) == c {
                    *o = v;
                }
            }
        });
        out
    };
    let copy = |v: &Vec<f32>| -> Vec<f32> { v.par_iter().copied().collect() };
    let (w2, w3, w4) = (2 * w, 3 * w, 4 * w);
    let hw = w / 2;

    let mut vh = vec![0f32; w * h];
    vh.par_chunks_mut(w).enumerate().skip(4).take(h - 8).for_each(|(row, out)| {
        let v = |r: usize, c: usize| {
            let x = cfa[(r - 3) * w + c] - cfa[(r - 1) * w + c] - cfa[(r + 1) * w + c] + cfa[(r + 3) * w + c]
                - 3.0 * (cfa[(r - 2) * w + c] + cfa[(r + 2) * w + c])
                + 6.0 * cfa[r * w + c];
            x * x
        };
        let hd = |r: usize, c: usize| {
            let i = r * w + c;
            let x = cfa[i - 3] - cfa[i - 1] - cfa[i + 1] + cfa[i + 3] - 3.0 * (cfa[i - 2] + cfa[i + 2]) + 6.0 * cfa[i];
            x * x
        };
        for (col, o) in out.iter_mut().enumerate().take(w - 4).skip(4) {
            let vs = (v(row - 1, col) + v(row, col) + v(row + 1, col)).max(EPSSQ);
            let hs = (hd(row, col - 1) + hd(row, col) + hd(row, col + 1)).max(EPSSQ);
            *o = vs / (vs + hs);
        }
    });

    let mut lpf = vec![0f32; hw * h];
    lpf.par_chunks_mut(hw).enumerate().skip(2).take(h - 3).for_each(|(row, out)| {
        for col in (2 + (fc(row, 0) & 1)..w - 1).step_by(2) {
            let i = row * w + col;
            out[col / 2] = cfa[i]
                + 0.5 * (cfa[i - w] + cfa[i + w] + cfa[i - 1] + cfa[i + 1])
                + 0.25 * (cfa[i - w - 1] + cfa[i - w + 1] + cfa[i + w - 1] + cfa[i + w + 1]);
        }
    });

    let mut g = native(1);
    g.par_chunks_mut(w).enumerate().skip(4).take(h - 8).for_each(|(row, out)| {
        for col in (4 + (fc(row, 0) & 1)..w - 4).step_by(2) {
            let i = row * w + col;
            let li = i / 2;
            let disc = refine(vh[i], 0.25 * (vh[i - w - 1] + vh[i - w + 1] + vh[i + w - 1] + vh[i + w + 1]));
            let ci = cfa[i];
            let n_grad = EPS
                + (cfa[i - w] - cfa[i + w]).abs()
                + (ci - cfa[i - w2]).abs()
                + (cfa[i - w] - cfa[i - w3]).abs()
                + (cfa[i - w2] - cfa[i - w4]).abs();
            let s_grad = EPS
                + (cfa[i + w] - cfa[i - w]).abs()
                + (ci - cfa[i + w2]).abs()
                + (cfa[i + w] - cfa[i + w3]).abs()
                + (cfa[i + w2] - cfa[i + w4]).abs();
            let w_grad =
                EPS + (cfa[i - 1] - cfa[i + 1]).abs() + (ci - cfa[i - 2]).abs() + (cfa[i - 1] - cfa[i - 3]).abs() + (cfa[i - 2] - cfa[i - 4]).abs();
            let e_grad =
                EPS + (cfa[i + 1] - cfa[i - 1]).abs() + (ci - cfa[i + 2]).abs() + (cfa[i + 1] - cfa[i + 3]).abs() + (cfa[i + 2] - cfa[i + 4]).abs();
            let l = lpf[li];
            let n_est = cfa[i - w] * (l + l) / (EPS + l + lpf[li - w]);
            let s_est = cfa[i + w] * (l + l) / (EPS + l + lpf[li + w]);
            let w_est = cfa[i - 1] * (l + l) / (EPS + l + lpf[li - 1]);
            let e_est = cfa[i + 1] * (l + l) / (EPS + l + lpf[li + 1]);
            let v_est = (s_grad * n_est + n_grad * s_est) / (n_grad + s_grad);
            let h_est = (w_grad * e_est + e_grad * w_est) / (e_grad + w_grad);
            out[col] = mix(v_est, h_est, disc);
        }
    });
    drop(lpf);

    let mut pd = vec![0f32; hw * h];
    let mut qd = vec![0f32; hw * h];
    pd.par_chunks_mut(hw).zip(qd.par_chunks_mut(hw)).enumerate().skip(3).take(h - 6).for_each(|(row, (po, qo))| {
        for col in (3..w - 3).step_by(2) {
            let i = row * w + col;
            let p = cfa[i - w3 - 3] - cfa[i - w - 1] - cfa[i + w + 1] + cfa[i + w3 + 3] - 3.0 * (cfa[i - w2 - 2] + cfa[i + w2 + 2]) + 6.0 * cfa[i];
            let q = cfa[i - w3 + 3] - cfa[i - w + 1] - cfa[i + w - 1] + cfa[i + w3 - 3] - 3.0 * (cfa[i - w2 + 2] + cfa[i + w2 - 2]) + 6.0 * cfa[i];
            po[col / 2] = p * p;
            qo[col / 2] = q * q;
        }
    });

    let mut pq = vec![0f32; hw * h];
    pq.par_chunks_mut(hw).enumerate().skip(4).take(h - 8).for_each(|(row, out)| {
        for col in (4 + (fc(row, 0) & 1)..w - 4).step_by(2) {
            let i = row * w + col;
            let (i2, i3, i4) = (i / 2, (i - w - 1) / 2, (i + w - 1) / 2);
            let p = (pd[i3] + pd[i2] + pd[i4 + 1]).max(EPSSQ);
            let q = (qd[i3 + 1] + qd[i2] + qd[i4]).max(EPSSQ);
            out[col / 2] = p / (p + q);
        }
    });
    drop((pd, qd));

    let (r0, b0) = (native(0), native(2));
    let mut r = copy(&r0);
    let mut b = copy(&b0);
    r.par_chunks_mut(w).zip(b.par_chunks_mut(w)).enumerate().skip(6).take(h - 12).for_each(|(row, (ro, bo))| {
        for col in (6 + (fc(row, 0) & 1)..w - 6).step_by(2) {
            let i = row * w + col;
            let (p1, p2, p3) = (i / 2, (i - w - 1) / 2, (i + w - 1) / 2);
            let disc = refine(pq[p1], 0.25 * (pq[p2] + pq[p2 + 1] + pq[p3] + pq[p3 + 1]));
            let (src, dst) = if fc(row, col) == 0 { (&b0, &mut bo[col]) } else { (&r0, &mut ro[col]) };
            let nw_grad = EPS + (src[i - w - 1] - src[i + w + 1]).abs() + (src[i - w - 1] - src[i - w3 - 3]).abs() + (g[i] - g[i - w2 - 2]).abs();
            let ne_grad = EPS + (src[i - w + 1] - src[i + w - 1]).abs() + (src[i - w + 1] - src[i - w3 + 3]).abs() + (g[i] - g[i - w2 + 2]).abs();
            let sw_grad = EPS + (src[i - w + 1] - src[i + w - 1]).abs() + (src[i + w - 1] - src[i + w3 - 3]).abs() + (g[i] - g[i + w2 - 2]).abs();
            let se_grad = EPS + (src[i - w - 1] - src[i + w + 1]).abs() + (src[i + w + 1] - src[i + w3 + 3]).abs() + (g[i] - g[i + w2 + 2]).abs();
            let nw = src[i - w - 1] - g[i - w - 1];
            let ne = src[i - w + 1] - g[i - w + 1];
            let sw = src[i + w - 1] - g[i + w - 1];
            let se = src[i + w + 1] - g[i + w + 1];
            let p_est = (nw_grad * se + se_grad * nw) / (nw_grad + se_grad);
            let q_est = (ne_grad * sw + sw_grad * ne) / (ne_grad + sw_grad);
            *dst = g[i] + mix(p_est, q_est, disc);
        }
    });
    drop((r0, b0, pq));

    let (r1, b1) = (copy(&r), copy(&b));
    r.par_chunks_mut(w).zip(b.par_chunks_mut(w)).enumerate().skip(8).take(h - 16).for_each(|(row, (ro, bo))| {
        for col in (8 + (fc(row, 1) & 1)..w - 8).step_by(2) {
            let i = row * w + col;
            let disc = refine(vh[i], 0.25 * (vh[i - w - 1] + vh[i - w + 1] + vh[i + w - 1] + vh[i + w + 1]));
            let gi = g[i];
            let n1 = EPS + (gi - g[i - w2]).abs();
            let s1 = EPS + (gi - g[i + w2]).abs();
            let w1 = EPS + (gi - g[i - 2]).abs();
            let e1 = EPS + (gi - g[i + 2]).abs();
            for (src, dst) in [(&r1, &mut ro[col]), (&b1, &mut bo[col])] {
                let sn = (src[i - w] - src[i + w]).abs();
                let ew = (src[i - 1] - src[i + 1]).abs();
                let n_grad = n1 + sn + (src[i - w] - src[i - w3]).abs();
                let s_grad = s1 + sn + (src[i + w] - src[i + w3]).abs();
                let w_grad = w1 + ew + (src[i - 1] - src[i - 3]).abs();
                let e_grad = e1 + ew + (src[i + 1] - src[i + 3]).abs();
                let n_est = src[i - w] - g[i - w];
                let s_est = src[i + w] - g[i + w];
                let w_est = src[i - 1] - g[i - 1];
                let e_est = src[i + 1] - g[i + 1];
                let v_est = (n_grad * s_est + s_grad * n_est) / (n_grad + s_grad);
                let h_est = (e_grad * w_est + w_grad * e_est) / (e_grad + w_grad);
                *dst = gi + mix(v_est, h_est, disc);
            }
        }
    });
    [r, g, b]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::develop::DEVELOP_MARGIN;

    #[test]
    fn flat_grey_stays_flat() {
        let (w, h) = (64, 48);
        let m = vec![0.25f32; w * h];
        let rgb = rcd(&m, w, h, [0, 1, 1, 2]);
        assert!(rgb.iter().all(|&v| (v - 0.25).abs() < 1e-5));
    }

    #[test]
    fn native_samples_are_kept() {
        let (w, h) = (64, 48);
        let m: Vec<f32> = (0..w * h).map(|i| 0.2 + 0.1 * (((i % w) as f32 * 0.37).sin() * ((i / w) as f32 * 0.21).cos())).collect();
        let color = [0, 1, 1, 2];
        let rgb = rcd(&m, w, h, color);
        for y in 0..h {
            for x in 0..w {
                let c = color[(y % 2) * 2 + x % 2];
                assert!((rgb[(y * w + x) * 3 + c] - m[y * w + x]).abs() < 1e-6, "{x},{y}");
            }
        }
    }

    /// A sub-mosaic with `DEVELOP_MARGIN` pixels around a region demosaics that region exactly
    /// like the whole mosaic (the GUI develops retouched patches that way).
    #[test]
    fn sub_mosaic_matches_full() {
        let (w, h) = (160, 128);
        let mut s = 12345u32;
        let m: Vec<f32> = (0..w * h)
            .map(|_| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (s >> 8) as f32 / (1u32 << 24) as f32
            })
            .collect();
        let color = [0, 1, 1, 2];
        let full = rcd(&m, w, h, color);
        let (x0, y0, x1, y1) = (60usize, 50usize, 100usize, 80usize);
        let (mx0, my0, mx1, my1) = (x0 - DEVELOP_MARGIN, y0 - DEVELOP_MARGIN, x1 + DEVELOP_MARGIN, y1 + DEVELOP_MARGIN);
        let sw = mx1 - mx0;
        let sub: Vec<f32> = (my0..my1).flat_map(|y| m[y * w + mx0..y * w + mx1].iter().copied()).collect();
        let part = rcd(&sub, sw, my1 - my0, color);
        for y in y0..y1 {
            for x in x0..x1 {
                for c in 0..3 {
                    assert_eq!(full[(y * w + x) * 3 + c], part[((y - my0) * sw + x - mx0) * 3 + c], "{x},{y},{c}");
                }
            }
        }
    }
}
