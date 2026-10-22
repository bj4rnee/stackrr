//! Depth maps: arg-max accumulation, confidence-guided smoothing, feathering and the merge rule.

use crate::blur::guided_blur;
use crate::image::{Image, Image16, Plane16};
use crate::params::{Fixes, Method};
use rayon::prelude::*;

/// Distance in depth codes between neighbouring frames, `65535 / (n - 1)` truncated.
pub fn depth_step(n_frames: usize) -> u32 {
    65535 / (n_frames.max(2) as u32 - 1)
}

/// Depth code of frame `k`. `full_range` rounds `k * 65535/(n - 1)` so the last frame is 65535.
pub fn depth_code(k: usize, n_frames: usize, full_range: bool) -> u32 {
    if full_range {
        let d = n_frames.max(2) as u64 - 1;
        ((k as u64 * 65535 + d / 2) / d) as u32
    } else {
        k as u32 * depth_step(n_frames)
    }
}

/// Depth code of frame `k` in the depth map a method produces.
pub fn frame_code(method: Method, fixes: &Fixes, k: usize, n_frames: usize) -> u16 {
    match method {
        Method::A | Method::C | Method::D => ((k * 65535) / (n_frames.max(2) - 1)) as u16,
        _ => depth_code(k, n_frames, fixes.depth_full_range) as u16,
    }
}

/// Transparency of exported layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LayerAlpha {
    Opaque,
    /// Where the frame contributes: `max(0, 1 - |t|)` with `t` the depth distance in frames.
    Regions,
    /// `clamp(1 + t, 0, 1)`: the first frame is opaque and the layers stacked in frame order
    /// give the Method B legacy result.
    Pyramid,
}

/// Alpha `0..=65535` of layer `k` from a depth map, `None` for opaque layers.
pub fn layer_alpha(depth: &Plane16, method: Method, fixes: &Fixes, k: usize, n_frames: usize, mode: LayerAlpha) -> Option<Plane16> {
    let code = frame_code(method, fixes, k, n_frames) as f32;
    let step = match method {
        Method::B | Method::BLegacy if !fixes.depth_full_range => depth_step(n_frames) as f32,
        _ => 65535.0 / (n_frames.max(2) - 1) as f32,
    };
    let curve: fn(f32) -> f32 = match mode {
        LayerAlpha::Opaque => return None,
        LayerAlpha::Regions => |t| (1.0 - t.abs()).max(0.0),
        LayerAlpha::Pyramid => |t| (1.0 + t).clamp(0.0, 1.0),
    };
    let data = depth.data.par_iter().map(|&d| (curve((d as f32 - code) / step) * 65535.0 + 0.5) as u16).collect();
    Some(Plane16 { w: depth.w, h: depth.h, data })
}

/// The frame whose depth code is nearest to `code`.
pub fn frame_at(method: Method, fixes: &Fixes, code: u16, n_frames: usize) -> usize {
    let last = n_frames.max(2) - 1;
    let k = match method {
        Method::BLegacy | Method::B if !fixes.depth_full_range => code as f32 / depth_step(n_frames) as f32,
        _ => code as f32 / 65535.0 * last as f32,
    };
    (k.round().max(0.0) as usize).min(n_frames.saturating_sub(1))
}

/// Per-pixel best frame, maximum and mean contrast over all frames seen so far.
pub struct DepthAccum {
    pub depth: Plane16,
    pub max: Plane16,
    pub mean: Plane16,
    n_frames: usize,
    seen: usize,
}

impl DepthAccum {
    pub fn new(w: usize, h: usize, n_frames: usize) -> Self {
        Self { depth: Plane16::new(w, h), max: Plane16::new(w, h), mean: Plane16::new(w, h), n_frames, seen: 0 }
    }

    pub fn add(&mut self, contrast: &Plane16, code: u32) {
        assert_eq!((contrast.w, contrast.h), (self.depth.w, self.depth.h));
        let n = self.n_frames as u32;
        let first = self.seen == 0;
        self.depth.data.par_iter_mut().zip(self.max.data.par_iter_mut()).zip(self.mean.data.par_iter_mut()).zip(contrast.data.par_iter()).for_each(
            |(((d, mx), mn), &c)| {
                let c = c as u32;
                if first {
                    *mn = (c / n) as u16;
                    *mx = c as u16;
                    *d = code as u16;
                } else {
                    *mn = (*mn as u32 + c / n) as u16;
                    if c > *mx as u32 {
                        *mx = c as u16;
                        *d = code as u16;
                    }
                }
            },
        );
        self.seen += 1;
    }
}

/// Percentile auto-levels (`clip` at both ends) followed by `65535 * t^gamma`.
pub fn auto_levels(img: &mut Plane16, clip: f32, gamma: f64) {
    let mut hist = vec![0u32; 65536];
    for &v in &img.data {
        hist[v as usize] += 1;
    }
    let thr = (img.data.len() as f32 * clip) as u32;
    let mut hi = 65535usize;
    let mut acc = hist[hi];
    while acc < thr && hi > 0 {
        hi -= 1;
        acc += hist[hi];
    }
    let mut lo = 0usize;
    let mut acc = hist[0];
    while acc < thr && lo < 65535 {
        lo += 1;
        acc += hist[lo];
    }
    let range = (hi as i64 - lo as i64).max(1) as f32;
    let gain = (65535.0f32 / range) as f64;
    let black = lo as f64 / 65535.0;
    let lut: Vec<f32> = (0..4096)
        .map(|i| {
            let x = i as f64 / 4095.0;
            let t = ((x - black) * gain).clamp(0.0, 1.0);
            let y = if gamma != 1.0 { t.powf(gamma) } else { t };
            (y * 65535.0) as f32
        })
        .collect();
    img.data.par_iter_mut().for_each(|v| {
        let f = *v as f32 / 65535.0 * 4095.0;
        let i = (f as usize).min(4094);
        let fr = f - i as f32;
        *v = (lut[i] * (1.0 - fr) + lut[i + 1] * fr).clamp(0.0, 65535.0) as u16;
    });
}

/// Pull fractional depths toward whole frames with exponent `(10 - feathering)/3 + 1`.
pub fn apply_feathering(depth: &mut Plane16, feathering: f64, n_frames: usize) {
    let step = depth_step(n_frames) as i32;
    let half = step >> 1;
    if half == 0 {
        return;
    }
    let p = (10.0 - feathering as f32) / 3.0 + 1.0;
    let mut tab = [0i32; 1025];
    for (i, t) in tab.iter_mut().take(1024).enumerate() {
        *t = ((i as f32 * (1.0 / 1024.0)).powf(p) * 1024.0) as u32 as i32;
    }
    tab[1024] = 1024;
    depth.data.par_iter_mut().for_each(|v| {
        let d = *v as i32;
        let base = (half + d) / step * step;
        let t = ((d - base) << 10) / half;
        let s = if t >= 0 { 1 } else { -1 };
        let r = tab[(t * s).min(1024) as usize] * half * s;
        *v = (base + r / 1024) as u16;
    });
}

/// Smooth the raw arg-max depth map guided by the confidence `|max - mean|` (or `max` alone
/// without a mean image), then feather it. Returns the confidence image.
pub fn finish_depth(depth: &mut Plane16, max: &Plane16, mean: Option<&Plane16>, smoothing: f64, feathering: f64, n_frames: usize) -> Plane16 {
    let mut conf = max.clone();
    if let Some(mean) = mean {
        conf.data.par_iter_mut().zip(mean.data.par_iter()).for_each(|(c, &m)| *c = c.abs_diff(m));
    }
    auto_levels(&mut conf, 0.01, 0.5);
    smooth_depth(depth, &conf, smoothing);
    apply_feathering(depth, feathering, n_frames);
    conf
}

/// Two passes of the guided blur: `0.0234 * S %` where confident, 64 times that elsewhere.
pub fn smooth_depth(depth: &mut Plane16, confidence: &Plane16, smoothing: f64) {
    let r = (smoothing as f32 * 0.75 * 0.03125) as f64;
    let r2 = (r as f32 * 64.0) as f64;
    for _ in 0..2 {
        guided_blur(depth, confidence, r, r, r2, r2);
    }
}

/// Blend weight (1/1024) of the frame with depth `code` at a pixel of depth `d`, frames visited
/// from last to first; `None` leaves the pixel alone.
#[inline]
pub fn merge_weight(d: u32, code: u32, step: u32, first_visited: bool) -> Option<i32> {
    let diff = code as i32 - d as i32;
    let step = step as i32;
    if diff >= 0 {
        if diff > step && !first_visited { None } else { Some(1024) }
    } else if diff <= -step {
        None
    } else {
        let w = ((diff << 10) / step) + 1024;
        if w == 0 { None } else { Some(w) }
    }
}

pub fn merge_into(acc: &mut Image, frame: &Image, depth: &Plane16, code: u32, step: u32, first: bool) {
    assert_eq!((acc.w, acc.h, acc.c), (frame.w, frame.h, frame.c));
    assert_eq!((acc.w, acc.h), (depth.w, depth.h));
    let c = acc.c;
    acc.data.par_chunks_mut(acc.w * c).zip(frame.data.par_chunks(frame.w * c)).zip(depth.data.par_chunks(depth.w)).for_each(|((out, src), drow)| {
        for (x, &d) in drow.iter().enumerate() {
            let Some(w) = merge_weight(d as u32, code, step, first) else { continue };
            let o = &mut out[x * c..x * c + c];
            let s = &src[x * c..x * c + c];
            if w > 1023 {
                o.copy_from_slice(s);
            } else {
                let wf = w.max(0) as f32 / 1024.0;
                for (ov, &sv) in o.iter_mut().zip(s) {
                    *ov = sv * wf + *ov * (1.0 - wf);
                }
            }
        }
    });
}

/// Integer version of [`merge_into`]: `(frame * w + acc * (1024 - w)) >> 10`.
pub fn merge_into_u16(acc: &mut Image16, frame: &Image16, depth: &Plane16, code: u32, step: u32, first: bool) {
    let c = acc.c;
    acc.data.par_chunks_mut(acc.w * c).zip(frame.data.par_chunks(frame.w * c)).zip(depth.data.par_chunks(depth.w)).for_each(|((out, src), drow)| {
        for (x, &d) in drow.iter().enumerate() {
            let Some(w) = merge_weight(d as u32, code, step, first) else { continue };
            let o = &mut out[x * c..x * c + c];
            let s = &src[x * c..x * c + c];
            if w > 1023 {
                o.copy_from_slice(s);
            } else {
                let w = w.max(0) as u32;
                for (ov, &sv) in o.iter_mut().zip(s) {
                    *ov = ((sv as u32 * w + *ov as u32 * (1024 - w)) >> 10) as u16;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feathering_10_is_identity() {
        let mut d = Plane16 { w: 5, h: 1, data: vec![0, 1000, 2849, 4000, 65527] };
        let orig = d.clone();
        apply_feathering(&mut d, 10.0, 24);
        for (a, b) in d.data.iter().zip(&orig.data) {
            assert!((*a as i32 - *b as i32).abs() <= 1, "{a} vs {b}");
        }
    }

    #[test]
    fn feathering_snaps_toward_frames() {
        let step = depth_step(24);
        let mut d = Plane16 { w: 1, h: 1, data: vec![(step + step / 4) as u16] };
        apply_feathering(&mut d, 0.0, 24);
        assert!((d.data[0] as u32) < step + step / 4 && (d.data[0] as u32) >= step);
    }

    #[test]
    fn merge_rule_brackets_depth() {
        let step = 1000;
        assert_eq!(merge_weight(2300, 3000, step, false), Some(1024));
        let w2 = merge_weight(2300, 2000, step, false).unwrap();
        assert!((w2 - 717).abs() <= 1);
        assert_eq!(merge_weight(2300, 1000, step, false), None);
        assert_eq!(merge_weight(2300, 5000, step, false), None);
        assert_eq!(merge_weight(2300, 5000, step, true), Some(1024));
    }

    #[test]
    fn frame_codes_round_trip() {
        for (m, fixes) in [(Method::A, Fixes::default()), (Method::B, Fixes::default()), (Method::B, Fixes::all()), (Method::C, Fixes::all())] {
            for n in [2, 5, 24] {
                for k in 0..n {
                    assert_eq!(frame_at(m, &fixes, frame_code(m, &fixes, k, n), n), k, "{m:?} n={n} k={k}");
                }
            }
        }
    }

    #[test]
    fn pyramid_layers_cover_their_depth_and_above() {
        let n = 5;
        let step = depth_step(n);
        let d = Plane16 { w: 3, h: 1, data: vec![0, (2 * step) as u16, (2 * step + step / 2) as u16] };
        let a = layer_alpha(&d, Method::B, &Fixes::default(), 2, n, LayerAlpha::Pyramid).unwrap();
        assert_eq!(a.data, vec![0, 65535, 65535]);
        let r = layer_alpha(&d, Method::B, &Fixes::default(), 2, n, LayerAlpha::Regions).unwrap();
        assert_eq!(r.data[1], 65535);
        assert!((r.data[2] as i32 - 32768).abs() < 50);
        assert!(layer_alpha(&d, Method::B, &Fixes::default(), 0, n, LayerAlpha::Opaque).is_none());
    }

    #[test]
    fn full_range_codes_end_at_white() {
        assert_eq!(depth_code(23, 24, true), 65535);
        assert_eq!(depth_code(23, 24, false), 23 * 2849);
    }
}
