//! The stacking methods.
//!
//! Per frame: grey `(R+G+B)/3`, reduced to half size, alignment against the previous frame, and
//! the full-resolution frame warped with the accumulated transform. Focus measures are computed
//! on the unaligned reduced grey frame and transformed afterwards.

use crate::align::{self, AlignConfig, Aligner, Limits, Rect, Transform};
use crate::blur::blur;
use crate::depth::{self, DepthAccum};
use crate::energy;
use crate::error::{Error, Result};
use crate::focus::{GreyMode, contrast_map, detection_scale, grey, grey_reduced};
use crate::frame::{Encoding, Frame, FrameSource};
use crate::image::{Image, Image16, Plane16};
use crate::params::{Method, Params};
use crate::progress::{Progress, Stage, check};
use crate::pyramid::{self, estimate_levels, level_dims};
use crate::resample::{Kernel, resize_to_u16};
use rayon::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct StackOutput {
    pub image: Image,
    /// Depth map at the image's resolution, frame codes `0..=65535`.
    pub depth: Option<Plane16>,
    /// Full-resolution transform per frame; empty without alignment.
    pub transforms: Vec<Transform>,
    /// Area covered by all frames; the image was cropped to it if `Params::auto_crop`.
    pub crop: Option<Rect>,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Warning {
    /// Brightness changed by this fraction or more across the stack.
    BrightnessDeviation(f32),
    /// The magnification of this frame breaks the trend of its neighbours; the frames may be out
    /// of focus order.
    AbnormalMagnification(usize),
    /// Method C weights that exceeded 65535 and wrapped.
    WrappedWeights(usize),
}

pub fn stack(src: &dyn FrameSource, p: &Params, progress: &dyn Progress) -> Result<StackOutput> {
    if src.is_empty() {
        return Err(Error::EmptyStack);
    }
    let mut out = match p.method {
        Method::A | Method::C => pyramid_select(src, p, progress)?,
        Method::D => energy_select(src, p, progress)?,
        Method::B => depth_stack(src, p, true, progress)?,
        Method::BLegacy => depth_stack(src, p, false, progress)?,
    };
    if let Some(t) = &p.transforms {
        out.transforms = t.clone();
    }
    if let Some(r) = out.crop.filter(|_| p.auto_crop) {
        out.image = out.image.cropped(r);
        out.depth = out.depth.map(|d| d.cropped(r));
    }
    progress.report(Stage::Finish, 1.0);
    Ok(out)
}

struct Prepared {
    frame: Frame,
    grey: Plane16,
    /// Accumulated transform at detection scale.
    reduced: Transform,
    full: Transform,
}

struct Registration {
    aligner: Option<Aligner>,
    dims: (usize, usize),
    scale: f32,
}

impl Registration {
    fn new(p: &Params) -> Self {
        let limits = p.align.or_else(|| p.transforms.as_ref().map(|_| Limits::gui_default()));
        Self { aligner: limits.map(|l| Aligner::new(AlignConfig::new(l))), dims: (0, 0), scale: 0.5 }
    }

    fn prepare(&mut self, mut frame: Frame, p: &Params, k: usize) -> Result<Prepared> {
        let (w, h) = (frame.image.w, frame.image.h);
        let mode = if p.fixes.luma_grey { GreyMode::Luma709 } else { GreyMode::Mean };
        let (grey, scale) = match frame.detect.take() {
            Some(d) => d,
            None => (grey_reduced(&grey(&frame.image, frame.bits, mode)), detection_scale(w)),
        };
        if k == 0 {
            self.dims = (w, h);
            self.scale = scale;
        } else if (w, h) != self.dims {
            return Err(Error::SizeMismatch { frame: k, expected: self.dims, found: (w, h) });
        }
        if let Some(t) = &p.transforms {
            let full = *t.get(k).ok_or(Error::MissingTransform(k))?;
            let reduced = full.scaled(self.scale);
            if let Some(a) = &mut self.aligner {
                a.add_known(reduced, grey.w, grey.h);
            }
            return Ok(Prepared { frame, grey, reduced, full });
        }
        let reduced = match &mut self.aligner {
            Some(a) => a.add_frame(&grey),
            None => Transform::zero(),
        };
        let full = reduced.scaled(1.0f32 / self.scale);
        Ok(Prepared { frame, grey, reduced, full })
    }

    fn crop(&self) -> Option<Rect> {
        self.aligner.as_ref().and_then(|a| a.valid_rect_full(self.scale))
    }

    fn transforms(&self) -> Vec<Transform> {
        match &self.aligner {
            Some(a) => a.results.iter().map(|p| p.scaled(1.0f32 / self.scale)).collect(),
            None => Vec::new(),
        }
    }

    fn warnings(&self) -> Vec<Warning> {
        let mut w = Vec::new();
        if let Some(a) = &self.aligner {
            if a.max_brightness_deviation > 0.0 {
                w.push(Warning::BrightnessDeviation(a.max_brightness_deviation));
            }
            if let Some(k) = a.abnormal_magnification {
                w.push(Warning::AbnormalMagnification(k));
            }
        }
        w
    }
}

/// The aligned frame in the 16-bit working copy. With `exact_8bit` off, 8-bit sources are
/// expanded as `v << 8`, which makes A/C results 0.39 % darker than B's.
fn aligned_frame(pr: &Prepared, exact_8bit: bool, kernel: Kernel) -> Image {
    if pr.frame.bits == 8 && !exact_8bit {
        let mut img = pr.frame.image.clone();
        img.data.iter_mut().for_each(|v| *v = ((*v * 255.0 + 0.5).floor() * 256.0) / 65535.0);
        return Image16::from_unit(&warp_frame(&img, &pr.full, &pr.frame, kernel)).to_unit();
    }
    Image16::from_unit(&warp_frame(&pr.frame.image, &pr.full, &pr.frame, kernel)).to_unit()
}

/// A frame as the merge sees it: warped onto the canvas by `p`, brightness included.
pub fn aligned(f: &Frame, p: &Transform, kernel: Kernel) -> Image {
    warp_frame(&f.image, p, f, kernel)
}

fn warp_frame(img: &Image, p: &Transform, f: &Frame, kernel: Kernel) -> Image {
    let plain = f.encoding == Encoding::Plain;
    let mut q = *p;
    if !plain {
        q.brightness = 1.0;
    }
    let mut out = match f.phases.as_deref() {
        Some(ph) => align::warp_phased(img, &q, kernel, ph),
        None => align::warp(img, &q, kernel),
    };
    if !plain && p.brightness != 1.0 {
        let (e, b) = (f.encoding, p.brightness);
        out.data.par_iter_mut().for_each(|v| *v = e.apply_gain(*v, b));
    }
    out
}

/// Method C weights: blurred `|L|` per level (wrapping at 65536 unless clamped), zero outside the
/// frame. The coarsest level weighs every frame equally.
fn weights_c(lap: &[Image], smoothing: f64, full: &Transform, clamp: bool) -> (Vec<Plane16>, usize) {
    let n = lap.len();
    let nblur = smoothing as i32 - 1;
    let wrapped = AtomicUsize::new(0);
    let w = lap
        .par_iter()
        .enumerate()
        .map(|(i, l)| {
            let mut wp = Plane16::new(l.w, l.h);
            if i == n - 1 {
                wp.data.fill(0xffff);
            } else {
                let mut nw = 0usize;
                for (o, px) in wp.data.iter_mut().zip(l.data.chunks(l.c)) {
                    let s: f32 = px.iter().map(|v| v.abs()).sum();
                    let v = (s * 21845.0) as i32;
                    if v > 0xffff {
                        nw += 1;
                    }
                    *o = if clamp { v.min(0xffff) as u16 } else { v as u16 };
                }
                wrapped.fetch_add(nw, Ordering::Relaxed);
            }
            if nblur >= 1 {
                let r = (nblur as f32 / 5.0) as f64;
                blur(&mut wp, r, r);
            }
            let f = 0.5f32.powi(i as i32);
            align::fill_margins_black(&mut wp, &full.scaled(f), l.w, l.h, 1.0);
            wp
        })
        .collect();
    (w, wrapped.into_inner())
}

const INV65535: f32 = 1.525_902_2e-5;

fn pyramid_select(src: &dyn FrameSource, p: &Params, progress: &dyn Progress) -> Result<StackOutput> {
    let n = src.len();
    let is_a = p.method == Method::A;
    let weighted = is_a && p.fixes.a_weighted_average;
    let gamma = (11.0 - p.smoothing) as f32;
    let mut reg = Registration::new(p);
    let mut levels = 0;
    let mut acc: Vec<Image> = Vec::new();
    let mut accw: Vec<Vec<f32>> = Vec::new();
    let mut den: Vec<Vec<f32>> = Vec::new();
    let mut depth = Plane16::new(0, 0);
    let mut base_sum: Option<Image> = None;
    let mut wrapped_total = 0usize;
    let mut nc = 3;

    for k in 0..n {
        check(progress)?;
        let pr = reg.prepare(src.load(k)?, p, k)?;
        let (w, h) = reg.dims;
        if k == 0 {
            nc = pr.frame.image.c;
            levels = estimate_levels(w, h, pyramid::SCALE, 16, 0);
            let ld = level_dims(w, h, levels);
            acc = ld.iter().map(|&(w, h)| Image::new(w, h, nc)).collect();
            accw = ld.iter().map(|&(w, h)| vec![0.0; w * h]).collect();
            if weighted {
                den = ld.iter().map(|&(w, h)| vec![0.0; w * h]).collect();
            }
            let (dw, dh) = if levels > 1 { ld[1] } else { ld[0] };
            depth = Plane16::new(dw, dh);
        }

        let lap = pyramid::laplacian_nd(aligned_frame(&pr, p.fixes.exact_8bit, p.warp_kernel), levels, Kernel::Gauss666, Kernel::Gauss666);
        let wpyr = if is_a {
            let o = contrast_map(&pr.grey, p.radius, p.radius);
            let o = resize_to_u16(&o, w, h, Kernel::Triangle);
            let o = align::warp_plane(&o, &pr.full, !p.fixes.a_contrast_unscaled);
            pyramid::gaussian_u16(o, levels, Kernel::Gauss666)
        } else {
            let (wp, nw) = weights_c(&lap, p.smoothing, &pr.full, p.fixes.c_weights_clamp);
            wrapped_total += nw;
            wp
        };
        let code = ((k * 65535) / (n.max(2) - 1)) as u16;
        let first = k == 0;

        for i in 0..levels {
            let l = &lap[i];
            let wv = &wpyr[i];
            let depth_level = i == 1 || levels == 1;
            let a = &mut acc[i];
            let aw = &mut accw[i];
            let mut dl = if depth_level { Some(&mut depth.data) } else { None };
            if weighted {
                let dn = &mut den[i];
                for (j, (o, px)) in a.data.chunks_mut(nc).zip(l.data.chunks(nc)).enumerate() {
                    let wn = wv.data[j] as f32 * INV65535;
                    let wg = wn.powf(gamma) + 1e-20;
                    for (ov, &lv) in o.iter_mut().zip(px) {
                        *ov += wg * lv;
                    }
                    dn[j] += wg;
                    if first || wn > aw[j] {
                        aw[j] = wn;
                    }
                }
                if let Some(d) = dl {
                    for (j, dv) in d.iter_mut().enumerate() {
                        let wn = wv.data[j] as f32 * INV65535;
                        if first || wn >= aw[j] {
                            *dv = code;
                        }
                    }
                }
            } else {
                for (j, (o, px)) in a.data.chunks_mut(nc).zip(l.data.chunks(nc)).enumerate() {
                    let wn = wv.data[j] as f32 * INV65535;
                    if first || wn > aw[j] {
                        o.copy_from_slice(px);
                        aw[j] = wn;
                        if let Some(d) = dl.as_deref_mut() {
                            d[j] = code;
                        }
                    }
                }
            }
        }
        if !is_a && p.fixes.c_base_average {
            let last = &lap[levels - 1];
            match &mut base_sum {
                None => base_sum = Some(last.clone()),
                Some(s) => s.data.iter_mut().zip(&last.data).for_each(|(a, b)| *a += b),
            }
        }
        progress.report(Stage::Merge, (k + 1) as f32 / n as f32 * 0.95);
    }
    check(progress)?;

    if weighted {
        for (a, dn) in acc.iter_mut().zip(&den) {
            for (o, &d) in a.data.chunks_mut(nc).zip(dn) {
                o.iter_mut().for_each(|v| *v /= d);
            }
        }
    }
    if let Some(mut s) = base_sum {
        s.data.iter_mut().for_each(|v| *v /= n as f32);
        acc[levels - 1] = s;
    }

    let depth_out = p.depth_map.then(|| {
        let mut guide = Plane16 { w: acc[0].w, h: acc[0].h, data: accw[0].iter().map(|&v| (v * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16).collect() };
        if p.fixes.depth_guide_registered {
            guide = resize_to_u16(&guide, depth.w, depth.h, Kernel::Triangle);
        }
        let mut d = depth;
        depth::finish_depth(&mut d, &guide, None, p.smoothing, p.feathering, n);
        resize_to_u16(&d, reg.dims.0, reg.dims.1, Kernel::Triangle)
    });

    progress.report(Stage::Finish, 0.95);
    let image = pyramid::collapse_nd(acc, Kernel::Gauss666);
    let mut warnings = reg.warnings();
    if wrapped_total > 0 && !p.fixes.c_weights_clamp {
        warnings.push(Warning::WrappedWeights(wrapped_total));
    }
    Ok(StackOutput { image, depth: depth_out, transforms: reg.transforms(), crop: reg.crop(), warnings })
}

/// `1` where the frame transformed by `t` covers the `w × h` level (pixel centres within half a
/// pixel of the frame), `0` elsewhere.
fn coverage(t: &Transform, level: usize, w: usize, h: usize) -> Vec<f32> {
    let d = t.scaled(0.5f32.powi(level as i32)).mapping();
    let (xm, ym) = (w as f32 - 0.5, h as f32 - 0.5);
    let mut m = vec![0f32; w * h];
    m.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            let (sx, sy) = d.forward(x as f32, y as f32);
            *v = if (-0.5..=xm).contains(&sx) && (-0.5..=ym).contains(&sy) { 1.0 } else { 0.0 };
        }
    });
    m
}

/// Noise floor of Method D's blending in multiples of the first frame's median energy on a
/// level: `None` (smoothing 1) keeps the single frame with the largest energy.
fn blend_floor(smoothing: f64) -> Option<f32> {
    (smoothing >= 2.0).then(|| (smoothing - 2.0) as f32)
}

/// `x^8`, the sharpness of Method D's blending weights.
#[inline]
fn pow8(x: f32) -> f32 {
    let x2 = x * x;
    let x4 = x2 * x2;
    x4 * x4
}

fn median(v: &[f32]) -> f32 {
    let mut s: Vec<f32> = v.iter().step_by(7).copied().collect();
    let k = s.len() / 2;
    *s.select_nth_unstable_by(k, f32::total_cmp).1
}

/// Method D ([`energy`]): per Laplacian level the frame with the largest local energy, the
/// Gaussian top level from the frames with the largest local entropy and variance. With smoothing
/// above 1 the levels are blended instead, every frame weighted by `((E + n) / (E_max + n))^8`
/// with the noise floor `n` from [`blend_floor`]: a clearly sharpest frame still wins alone, frames
/// near the noise floor are averaged. Like Method C's weights, a frame counts only where it covers
/// the canvas.
fn energy_select(src: &dyn FrameSource, p: &Params, progress: &dyn Progress) -> Result<StackOutput> {
    let n = src.len();
    let blend = blend_floor(p.smoothing);
    let mut reg = Registration::new(p);
    let mut acc: Vec<Image> = Vec::new();
    let mut best: Vec<Vec<f32>> = Vec::new();
    let mut den: Vec<Vec<f32>> = Vec::new();
    let mut floors: Vec<f32> = Vec::new();
    let (mut top_e, mut top_d) = (Image::new(0, 0, 0), Image::new(0, 0, 0));
    let (mut best_e, mut best_d) = (Vec::new(), Vec::new());
    let mut depth = Plane16::new(0, 0);
    let mut depth_level = 0;
    let mut max = 65535.0f32;

    for k in 0..n {
        check(progress)?;
        let pr = reg.prepare(src.load(k)?, p, k)?;
        let (w, h) = reg.dims;
        // In pixel units: top-level entropy bins truncated grey values.
        max = if pr.frame.bits == 8 { 255.0 } else { 65535.0 };
        let mut img = aligned_frame(&pr, p.fixes.exact_8bit, p.warp_kernel);
        img.data.par_iter_mut().for_each(|v| *v *= max);
        let mut lap = energy::laplacian(img, energy::levels(w, h));
        let top = lap.pop().expect("Gaussian top level");
        let code = depth::frame_code(Method::D, &p.fixes, k, n);
        let covers: Vec<Vec<f32>> = lap.par_iter().enumerate().map(|(i, l)| coverage(&pr.full, i, l.w, l.h)).collect();
        let energies: Vec<Vec<f32>> =
            lap.par_iter().zip(covers.par_iter()).map(|(l, c)| energy::energy(l).into_iter().zip(c).map(|(e, m)| e * m).collect()).collect();
        let (mut ent, mut dev) = energy::entropy_deviation(&top, max);
        let cover = coverage(&pr.full, lap.len(), top.w, top.h);
        ent.iter_mut().zip(dev.iter_mut()).zip(&cover).for_each(|((e, d), m)| {
            *e *= m;
            *d *= m;
        });
        if k == 0 {
            depth_level = lap.len().min(1);
            let (dw, dh) = lap.get(depth_level).map_or((top.w, top.h), |l| (l.w, l.h));
            depth = Plane16::new(dw, dh);
            depth.data.fill(code);
            if let Some(f) = blend {
                floors = energies.iter().map(|e| f * median(e)).collect();
                den = energies.iter().map(|e| vec![1.0; e.len()]).collect();
            }
            (acc, best) = (lap, energies);
            (top_e, top_d) = (top.clone(), top);
            (best_e, best_d) = (ent, dev);
        } else {
            let nc = top.c;
            let mut slots: Vec<Option<&mut Vec<u16>>> = (0..acc.len()).map(|_| None).collect();
            if let Some(s) = slots.get_mut(depth_level) {
                *s = Some(&mut depth.data);
            }
            let mut dens: Vec<Option<&mut Vec<f32>>> = den.iter_mut().map(Some).collect();
            dens.resize_with(acc.len(), || None);
            acc.par_iter_mut()
                .zip(best.par_iter_mut())
                .zip(lap.par_iter().zip(energies.par_iter()))
                .zip(slots.par_iter_mut().zip(dens.par_iter_mut()))
                .zip(covers.par_iter().enumerate())
                .for_each(|((((a, b), (l, e)), (d, dn)), (i, cv))| {
                    let rows = a.data.chunks_mut(nc).zip(l.data.chunks(nc)).zip(b.iter_mut().zip(e));
                    match dn.as_deref_mut() {
                        None => {
                            for (j, ((o, px), (bv, &ev))) in rows.enumerate() {
                                if ev > *bv {
                                    *bv = ev;
                                    o.copy_from_slice(px);
                                    if let Some(d) = d.as_deref_mut() {
                                        d[j] = code;
                                    }
                                }
                            }
                        }
                        Some(dn) => {
                            let fl = floors[i];
                            for (j, (((o, px), (bv, &ev)), (dv, &m))) in rows.zip(dn.iter_mut().zip(cv)).enumerate() {
                                if ev > *bv {
                                    // A new best frame: rescale the sum so weights stay relative to it.
                                    let r = pow8((*bv + fl) / (ev + fl));
                                    o.iter_mut().zip(px).for_each(|(ov, &lv)| *ov = ov.mul_add(r, lv));
                                    *dv = dv.mul_add(r, 1.0);
                                    *bv = ev;
                                    if let Some(d) = d.as_deref_mut() {
                                        d[j] = code;
                                    }
                                } else if m > 0.0 {
                                    let s = *bv + fl;
                                    let q = if s > 0.0 { pow8((ev + fl) / s) } else { 1.0 };
                                    o.iter_mut().zip(px).for_each(|(ov, &lv)| *ov = q.mul_add(lv, *ov));
                                    *dv += q;
                                }
                            }
                        }
                    }
                });
            for (j, px) in top.data.chunks(nc).enumerate() {
                if ent[j] > best_e[j] {
                    best_e[j] = ent[j];
                    top_e.data[j * nc..(j + 1) * nc].copy_from_slice(px);
                }
                if dev[j] > best_d[j] {
                    best_d[j] = dev[j];
                    top_d.data[j * nc..(j + 1) * nc].copy_from_slice(px);
                }
            }
        }
        progress.report(Stage::Merge, (k + 1) as f32 / n as f32 * 0.95);
    }
    check(progress)?;

    acc.par_iter_mut().zip(den.par_iter()).for_each(|(a, dn)| {
        let nc = a.c;
        a.data.chunks_mut(nc).zip(dn).for_each(|(o, &d)| o.iter_mut().for_each(|v| *v /= d));
    });
    let depth_out = p.depth_map.then(|| {
        let guide = match best.first() {
            Some(e) => {
                let g = Plane16 { w: acc[0].w, h: acc[0].h, data: e.iter().map(|&v| (v.sqrt() / max * 65535.0).min(65535.0) as u16).collect() };
                resize_to_u16(&g, depth.w, depth.h, Kernel::Triangle)
            }
            None => Plane16 { w: depth.w, h: depth.h, data: vec![0xffff; depth.w * depth.h] },
        };
        let mut d = depth;
        depth::finish_depth(&mut d, &guide, None, p.smoothing, p.feathering, n);
        resize_to_u16(&d, reg.dims.0, reg.dims.1, Kernel::Triangle)
    });

    progress.report(Stage::Finish, 0.95);
    top_e.data.iter_mut().zip(&top_d.data).for_each(|(e, d)| *e = (*e + d) / 2.0);
    acc.push(top_e);
    let image = energy::collapse(acc, max);
    Ok(StackOutput { image, depth: depth_out, transforms: reg.transforms(), crop: reg.crop(), warnings: reg.warnings() })
}

fn depth_stack(src: &dyn FrameSource, p: &Params, pyramid_merge: bool, progress: &dyn Progress) -> Result<StackOutput> {
    let n = src.len();
    let step = depth::depth_step(n);
    let mut reg = Registration::new(p);
    let pass1 = if pyramid_merge { 0.35 } else { 0.4 };

    let mut accum: Option<DepthAccum> = None;
    let mut fulls = Vec::with_capacity(n);
    let mut nc = 3;
    for k in 0..n {
        check(progress)?;
        let pr = reg.prepare(src.load(k)?, p, k)?;
        nc = pr.frame.image.c;
        let o = contrast_map(&pr.grey, p.radius, p.radius);
        let o = align::resample_contrast(&o, &pr.reduced);
        let a = accum.get_or_insert_with(|| DepthAccum::new(o.w, o.h, n));
        a.add(&o, k as u32 * step);
        fulls.push(pr.full);
        progress.report(Stage::Analyse, (k + 1) as f32 / n as f32 * pass1);
    }
    let dims = reg.dims;
    let a = accum.expect("non-empty stack");
    let mut d = a.depth.clone();
    depth::finish_depth(&mut d, &a.max, Some(&a.mean), p.smoothing, p.feathering, n);
    let depth_full = resize_to_u16(&d, dims.0, dims.1, Kernel::Triangle);

    let (w, h) = dims;
    let merge_progress = |j: usize| progress.report(Stage::Merge, pass1 + (j + 1) as f32 / n as f32 * (0.95 - pass1));
    let image = if pyramid_merge {
        let levels = estimate_levels(w, h, pyramid::SCALE, 128, 0);
        let dpyr = pyramid::box_pyramid_u16(depth_full.clone(), levels);
        let mut acc: Vec<Image16> = level_dims(w, h, levels).iter().map(|&(w, h)| Image16::new(w, h, nc)).collect();
        for (j, k) in (0..n).rev().enumerate() {
            check(progress)?;
            let f = src.load(k)?;
            let aligned = Image16::from_unit(&warp_frame(&f.image, &fulls[k], &f, p.warp_kernel));
            let lap = pyramid::laplacian_u16(aligned, levels, Kernel::Gauss666);
            for i in 0..levels {
                depth::merge_into_u16(&mut acc[i], &lap[i], &dpyr[i], k as u32 * step, step, j == 0);
            }
            merge_progress(j);
        }
        check(progress)?;
        progress.report(Stage::Finish, 0.95);
        pyramid::collapse_u16(acc, Kernel::Gauss666).to_unit()
    } else {
        let mut acc = Image16::new(w, h, nc);
        let mut max = 65535.0f32;
        for (j, k) in (0..n).rev().enumerate() {
            check(progress)?;
            let f = src.load(k)?;
            max = if f.bits == 8 { 255.0 } else { 65535.0 };
            let fr = Image16::from_unit_max(&warp_frame(&f.image, &fulls[k], &f, p.warp_kernel), max);
            depth::merge_into_u16(&mut acc, &fr, &depth_full, k as u32 * step, step, j == 0);
            merge_progress(j);
        }
        acc.to_unit_max(max)
    };

    let depth_out = if p.fixes.depth_full_range {
        let top = (n.max(2) as u32 - 1) * step;
        let mut d = depth_full;
        d.data.iter_mut().for_each(|v| *v = ((*v as u64 * 65535 + top as u64 / 2) / top as u64).min(65535) as u16);
        d
    } else {
        depth_full
    };
    Ok(StackOutput { image, depth: Some(depth_out), transforms: reg.transforms(), crop: reg.crop(), warnings: reg.warnings() })
}
