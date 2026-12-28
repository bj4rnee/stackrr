//! The stacking methods.
//!
//! Per frame: gray `(R+G+B)/3`, reduced to half size, alignment against the previous frame, and
//! the full-resolution frame warped with the accumulated transform. Focus measures are computed
//! on the unaligned reduced gray frame and transformed afterward.

use crate::align::{self, AlignConfig, Aligner, Bounds, Limits, Rect, Transform};
use crate::blur::blur;
use crate::chroma::ColorRange;
use crate::depth::{self, DepthAccum};
use crate::energy;
use crate::error::{Error, Result};
use crate::focus::contrast_map;
use crate::frame::{Encoding, Frame, FrameSource, Request, detection};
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
    /// The magnification of this frame breaks the trend of its neighbors; the frames may be out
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

/// The geometry of a stack without its merge.
pub struct Alignment {
    /// Full-resolution transform per frame, empty without alignment.
    pub transforms: Vec<Transform>,
    /// Area covered by all frames.
    pub crop: Option<Rect>,
    pub warnings: Vec<Warning>,
}

/// Align the frames without merging them. Reads only their analysis data, and gives the same
/// transforms as a stack of the same frames.
pub fn align_frames(src: &dyn FrameSource, p: &Params, progress: &dyn Progress) -> Result<Alignment> {
    if src.is_empty() {
        return Err(Error::EmptyStack);
    }
    let n = src.len();
    let mut reg = Registration::new(p, src.area());
    src.plan(&(0..n).map(Request::Analysis).collect::<Vec<_>>());
    for k in 0..n {
        check(progress)?;
        let an = src.load_analysis(k)?;
        reg.register(&an.gray, an.scale, (an.w, an.h), p, k)?;
        progress.report(Stage::Analyze, (k + 1) as f32 / n as f32);
    }
    Ok(Alignment { transforms: reg.transforms(), crop: reg.crop(), warnings: reg.warnings() })
}

struct Prepared {
    frame: Frame,
    gray: Plane16,
    full: Transform,
}

struct Registration {
    aligner: Option<Aligner>,
    dims: (usize, usize),
    scale: f32,
    /// The source's picture area, see [`FrameSource::area`].
    area: Option<Rect>,
}

impl Registration {
    fn new(p: &Params, area: Option<Rect>) -> Self {
        let limits = p.align.or_else(|| p.transforms.as_ref().map(|_| Limits::gui_default()));
        let aligner = limits.map(|l| Aligner::new(AlignConfig { refine: p.fixes.align_refine, ..AlignConfig::new(l) }));
        Self { aligner, dims: (0, 0), scale: 0.5, area }
    }

    fn prepare(&mut self, mut frame: Frame, p: &Params, k: usize) -> Result<Prepared> {
        let (gray, scale) = detection(&mut frame);
        let (_, full) = self.register(&gray, scale, (frame.image.w, frame.image.h), p, k)?;
        Ok(Prepared { frame, gray, full })
    }

    /// Frame `k`'s transform at detection scale and at full resolution.
    fn register(&mut self, gray: &Plane16, scale: f32, (w, h): (usize, usize), p: &Params, k: usize) -> Result<(Transform, Transform)> {
        if k == 0 {
            self.dims = (w, h);
            self.scale = scale;
            if let Some(a) = &mut self.aligner {
                a.area = self.area.map(|r| Bounds::of(Some(r), scale, gray.w, gray.h));
            }
        } else if (w, h) != self.dims {
            return Err(Error::SizeMismatch { frame: k, expected: self.dims, found: (w, h) });
        }
        if let Some(t) = &p.transforms {
            let full = *t.get(k).ok_or(Error::MissingTransform(k))?;
            let reduced = full.scaled(self.scale);
            if let Some(a) = &mut self.aligner {
                a.add_known(reduced, gray.w, gray.h);
            }
            return Ok((reduced, full));
        }
        let reduced = match &mut self.aligner {
            Some(a) => a.add_frame(gray),
            None => Transform::zero(),
        };
        Ok((reduced, reduced.scaled(1.0f32 / self.scale)))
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
    let mut out = if pr.frame.bits == 8 && !exact_8bit {
        let mut img = pr.frame.image.clone();
        img.data.iter_mut().for_each(|v| *v = ((*v * 255.0 + 0.5).floor() * 256.0) / 65535.0);
        warp_frame(&img, &pr.full, &pr.frame, kernel)
    } else {
        warp_frame(&pr.frame.image, &pr.full, &pr.frame, kernel)
    };
    // in place, same values as `Image16::from_unit(..).to_unit()`
    out.data.par_iter_mut().for_each(|v| *v = ((*v * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16) as f32 / 65535.0);
    out
}

/// A frame as the merge sees it: warped onto the canvas by `p`, brightness included.
pub fn aligned(f: &Frame, p: &Transform, kernel: Kernel) -> Image {
    warp_frame(&f.image, p, f, kernel)
}

/// [`aligned`] onto a canvas of `w` by `h` pixels: a part of the canvas when `p` is moved to it.
pub fn aligned_to(f: &Frame, p: &Transform, kernel: Kernel, w: usize, h: usize) -> Image {
    warp_frame_to(&f.image, p, f, kernel, w, h)
}

fn warp_frame(img: &Image, p: &Transform, f: &Frame, kernel: Kernel) -> Image {
    warp_frame_to(img, p, f, kernel, img.w, img.h)
}

fn warp_frame_to(img: &Image, p: &Transform, f: &Frame, kernel: Kernel, w: usize, h: usize) -> Image {
    let plain = f.encoding == Encoding::Plain;
    let mut q = *p;
    if !plain {
        q.brightness = 1.0;
    }
    let mut out = match f.phases.as_deref() {
        Some(ph) => align::warp_phased_to(img, &q, kernel, ph, w, h),
        None => align::warp_to(img, &q, kernel, w, h),
    };
    if !plain && p.brightness != 1.0 {
        f.encoding.apply_gain_all(&mut out.data, p.brightness);
    }
    out
}

/// Method C weights: blurred `|L|` per level (wrapping at 65536 unless clamped), zero outside the
/// frame's picture area. The coarsest level weighs every frame equally.
fn weights_c(lap: &[Image], smoothing: f64, full: &Transform, area: Option<Rect>, clamp: bool) -> (Vec<Plane16>, usize) {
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
                let nw: usize = wp
                    .data
                    .par_chunks_mut(l.w)
                    .zip(l.data.par_chunks(l.w * l.c))
                    .map(|(orow, lrow)| {
                        let mut nw = 0usize;
                        for (o, px) in orow.iter_mut().zip(lrow.chunks(l.c)) {
                            let s: f32 = px.iter().map(|v| v.abs()).sum();
                            let v = (s * 21845.0) as i32;
                            if v > 0xffff {
                                nw += 1;
                            }
                            *o = if clamp { v.min(0xffff) as u16 } else { v as u16 };
                        }
                        nw
                    })
                    .sum();
                wrapped.fetch_add(nw, Ordering::Relaxed);
            }
            if nblur >= 1 {
                let r = (nblur as f32 / 5.0) as f64;
                blur(&mut wp, r, r);
            }
            let f = 0.5f32.powi(i as i32);
            align::fill_margins_black(&mut wp, &full.scaled(f), Bounds::of(area, f, l.w, l.h), 1.0);
            wp
        })
        .collect();
    (w, wrapped.into_inner())
}

const INV65535: f32 = 1.525_902_2e-5;

fn pyramid_select(src: &dyn FrameSource, p: &Params, progress: &dyn Progress) -> Result<StackOutput> {
    let n = src.len();
    src.plan(&(0..n).map(Request::Full).collect::<Vec<_>>());
    let is_a = p.method == Method::A;
    let mut reg = Registration::new(p, src.area());
    let mut levels = 0;
    let mut acc: Vec<Image> = Vec::new();
    let mut accw: Vec<Vec<f32>> = Vec::new();
    let mut depth = Plane16::new(0, 0);
    let mut base_sum: Option<Image> = None;
    let mut wrapped_total = 0usize;
    let mut colors: Option<ColorRange> = None;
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
            let (dw, dh) = if levels > 1 { ld[1] } else { ld[0] };
            depth = Plane16::new(dw, dh);
            colors = (!is_a && p.fixes.c_color_limit && nc == 3).then(|| ColorRange::new(w, h, pr.frame.encoding != Encoding::Plain));
        }

        let img = aligned_frame(&pr, p.fixes.exact_8bit, p.warp_kernel);
        if let Some(c) = &mut colors {
            let (cw, ch) = ColorRange::dims(w, h);
            c.add(&img, &coverage(&pr.full, 1, cw, ch, reg.area));
        }
        let lap = pyramid::laplacian_nd(img, levels, Kernel::Gauss666, Kernel::Gauss666);
        let wpyr = if is_a {
            let o = contrast_map(&pr.gray, p.radius, p.radius);
            let o = resize_to_u16(&o, w, h, Kernel::Triangle);
            let o = align::warp_plane(&o, &pr.full, true, Bounds::of(reg.area, 1.0, w, h));
            pyramid::gaussian_u16(o, levels, Kernel::Gauss666)
        } else {
            let (wp, nw) = weights_c(&lap, p.smoothing, &pr.full, reg.area, p.fixes.c_weights_clamp);
            wrapped_total += nw;
            wp
        };
        let code = ((k * 65535) / (n.max(2) - 1)) as u16;
        let first = k == 0;
        // halo reduction: coarse levels and the base from the frame with the most fine detail nearby
        let support: Option<Vec<Vec<f32>>> = (p.halo_reduction && !is_a && levels > 1).then(|| {
            let dims: Vec<(usize, usize)> = lap.iter().map(|l| (l.w, l.h)).collect();
            let mut s = energy::focus_support(&energy::energy(&lap[0]), &dims);
            for (i, sv) in s.iter_mut().enumerate().skip(1) {
                let c = coverage(&pr.full, i, dims[i].0, dims[i].1, reg.area);
                sv.iter_mut().zip(&c).for_each(|(v, m)| *v *= m);
            }
            s
        });

        for i in 0..levels {
            let (l, wv, w) = (&lap[i], &wpyr[i], lap[i].w);
            if let Some(s) = support.as_ref().filter(|_| i >= 1) {
                if first {
                    acc[i].data.copy_from_slice(&l.data);
                    accw[i].copy_from_slice(&s[i]);
                    if i == 1 {
                        depth.data.fill(code);
                    }
                } else {
                    let d = (i == 1).then_some(depth.data.as_mut_slice());
                    select_by_support(&mut acc[i].data, &l.data, &mut accw[i], &s[i], d, w, nc, code);
                }
                continue;
            }
            // Keep the sample of the frame with the largest weight so far.
            let merge = |o: &mut [f32], px: &[f32], wr: &[u16], awr: &mut [f32], mut dr: Option<&mut [u16]>| {
                for (j, (o, px)) in o.chunks_mut(nc).zip(px.chunks(nc)).enumerate() {
                    let wn = wr[j] as f32 * INV65535;
                    if first || wn > awr[j] {
                        o.copy_from_slice(px);
                        awr[j] = wn;
                        if let Some(d) = dr.as_deref_mut() {
                            d[j] = code;
                        }
                    }
                }
            };
            let rows = acc[i].data.par_chunks_mut(w * nc).zip(l.data.par_chunks(w * nc)).zip(wv.data.par_chunks(w)).zip(accw[i].par_chunks_mut(w));
            if i == 1 || levels == 1 {
                rows.zip(depth.data.par_chunks_mut(w)).for_each(|((((o, px), wr), awr), dr)| merge(o, px, wr, awr, Some(dr)));
            } else {
                rows.for_each(|(((o, px), wr), awr)| merge(o, px, wr, awr, None));
            }
        }
        if !is_a && p.fixes.c_base_average && support.is_none() {
            let last = &lap[levels - 1];
            match &mut base_sum {
                None => base_sum = Some(last.clone()),
                Some(s) => s.data.iter_mut().zip(&last.data).for_each(|(a, b)| *a += b),
            }
        }
        progress.report(Stage::Merge, (k + 1) as f32 / n as f32 * 0.95);
    }
    check(progress)?;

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
    let mut image = pyramid::collapse_nd(acc, Kernel::Gauss666);
    if let Some(c) = &colors {
        c.limit(&mut image);
    }
    let mut warnings = reg.warnings();
    if wrapped_total > 0 && !p.fixes.c_weights_clamp {
        warnings.push(Warning::WrappedWeights(wrapped_total));
    }
    Ok(StackOutput { image, depth: depth_out, transforms: reg.transforms(), crop: reg.crop(), warnings })
}

/// `1` where frame transformed by `t` covers the `w x h` level (pixel centers within half a pixel
/// of its picture area), else `0`.
fn coverage(t: &Transform, level: usize, w: usize, h: usize, area: Option<Rect>) -> Vec<f32> {
    let f = 0.5f32.powi(level as i32);
    let d = t.scaled(f).mapping();
    let b = Bounds::of(area, f, w, h);
    let (x0, y0, xm, ym) = (b.x1 - 0.5, b.y1 - 0.5, b.x2 - 0.5, b.y2 - 0.5);
    let mut m = vec![0f32; w * h];
    m.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            let (sx, sy) = d.forward(x as f32, y as f32);
            *v = if (x0..=xm).contains(&sx) && (y0..=ym).contains(&sy) { 1.0 } else { 0.0 };
        }
    });
    m
}

/// Noise floor of Method D's blending in multiples of the first frame's median energy on a
/// level: `None` (smoothing 1) keeps the single frame with the largest energy.
fn blend_floor(smoothing: f64) -> Option<f32> {
    (smoothing >= 2.0).then_some((smoothing - 2.0) as f32)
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
    src.plan(&(0..n).map(Request::Full).collect::<Vec<_>>());
    let blend = blend_floor(p.smoothing);
    let mut reg = Registration::new(p, src.area());
    let mut acc: Vec<Image> = Vec::new();
    let mut best: Vec<Vec<f32>> = Vec::new();
    let mut den: Vec<Vec<f32>> = Vec::new();
    let mut floors: Vec<f32> = Vec::new();
    let (mut top_e, mut top_d) = (Image::new(0, 0, 0), Image::new(0, 0, 0));
    let (mut best_e, mut best_d) = (Vec::new(), Vec::new());
    let mut depth = Plane16::new(0, 0);
    let mut depth_level = 0;
    let mut max = 65535.0f32;
    // halo reduction: per guided level the best focus support so far, and the top level it picked
    let mut best_s: Vec<Vec<f32>> = Vec::new();
    let mut top_s = Image::new(0, 0, 0);

    for k in 0..n {
        check(progress)?;
        let pr = reg.prepare(src.load(k)?, p, k)?;
        let (w, h) = reg.dims;
        // In pixel units: top-level entropy bins truncated gray values.
        max = if pr.frame.bits == 8 { 255.0 } else { 65535.0 };
        let mut img = aligned_frame(&pr, p.fixes.exact_8bit, p.warp_kernel);
        img.data.par_iter_mut().for_each(|v| *v *= max);
        let mut lap = energy::laplacian(img, energy::levels(w, h));
        let top = lap.pop().expect("Gaussian top level");
        let code = depth::frame_code(Method::D, k, n);
        let covers: Vec<Vec<f32>> = lap.par_iter().enumerate().map(|(i, l)| coverage(&pr.full, i, l.w, l.h, reg.area)).collect();
        let energies: Vec<Vec<f32>> =
            lap.par_iter().zip(covers.par_iter()).map(|(l, c)| energy::energy(l).into_iter().zip(c).map(|(e, m)| e * m).collect()).collect();
        let (mut ent, mut dev) = energy::entropy_deviation(&top, max);
        let cover = coverage(&pr.full, lap.len(), top.w, top.h, reg.area);
        ent.iter_mut().zip(dev.iter_mut()).zip(&cover).for_each(|((e, d), m)| {
            *e *= m;
            *d *= m;
        });
        let support: Option<Vec<Vec<f32>>> = (p.halo_reduction && !lap.is_empty()).then(|| {
            let mut dims: Vec<(usize, usize)> = lap.iter().map(|l| (l.w, l.h)).collect();
            dims.push((top.w, top.h));
            let mut s = energy::focus_support(&energies[0], &dims);
            for (i, sv) in s.iter_mut().enumerate().skip(1) {
                let c = covers.get(i).unwrap_or(&cover);
                sv.iter_mut().zip(c).for_each(|(v, m)| *v *= m);
            }
            s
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
            if let Some(s) = support {
                best_s = s;
                top_s = top.clone();
            }
            (top_e, top_d) = (top.clone(), top);
            (best_e, best_d) = (ent, dev);
        } else {
            let nc = top.c;
            for (i, ((a, b), (l, e))) in acc.iter_mut().zip(best.iter_mut()).zip(lap.iter().zip(&energies)).enumerate() {
                let w = l.w;
                if let Some(s) = support.as_ref().filter(|_| i >= 1) {
                    let d = (i == depth_level).then_some(depth.data.as_mut_slice());
                    select_by_support(&mut a.data, &l.data, &mut best_s[i], &s[i], d, w, nc, code);
                    continue;
                }
                let blend = den.get_mut(i).map(|dn| (dn, &covers[i], floors[i]));
                let d = (i == depth_level).then_some(&mut depth.data);
                let rows = a.data.par_chunks_mut(w * nc).zip(l.data.par_chunks(w * nc)).zip(b.par_chunks_mut(w)).zip(e.par_chunks(w));
                let merge = |((o, px), bv), ev, d, bl| merge_energy_row(o, px, bv, ev, d, bl, nc, code);
                match (blend, d) {
                    (None, None) => rows.for_each(|(r, ev)| merge(r, ev, None, None)),
                    (None, Some(d)) => rows.zip(d.par_chunks_mut(w)).for_each(|((r, ev), dr)| merge(r, ev, Some(dr), None)),
                    (Some((dn, cv, fl)), None) => rows
                        .zip(dn.par_chunks_mut(w).zip(cv.par_chunks(w)))
                        .for_each(|((r, ev), (dnr, cvr))| merge(r, ev, None, Some((dnr, cvr, fl)))),
                    (Some((dn, cv, fl)), Some(d)) => rows
                        .zip(d.par_chunks_mut(w))
                        .zip(dn.par_chunks_mut(w).zip(cv.par_chunks(w)))
                        .for_each(|(((r, ev), dr), (dnr, cvr))| merge(r, ev, Some(dr), Some((dnr, cvr, fl)))),
                }
            }
            if let Some(s) = &support {
                let i = s.len() - 1;
                select_by_support(&mut top_s.data, &top.data, &mut best_s[i], &s[i], None, top.w, nc, code);
            }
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
    if p.halo_reduction && !best_s.is_empty() {
        acc.push(top_s);
    } else {
        top_e.data.iter_mut().zip(&top_d.data).for_each(|(e, d)| *e = (*e + d) / 2.0);
        acc.push(top_e);
    }
    let image = energy::collapse(acc, max);
    Ok(StackOutput { image, depth: depth_out, transforms: reg.transforms(), crop: reg.crop(), warnings: reg.warnings() })
}

/// Halo reduction: take the new frame's samples where its focus support `sv` beats the best so far
/// `bs`, rows of `w` pixels in parallel, writing its depth code into `d`.
#[allow(clippy::too_many_arguments)]
fn select_by_support(o: &mut [f32], px: &[f32], bs: &mut [f32], sv: &[f32], d: Option<&mut [u16]>, w: usize, nc: usize, code: u16) {
    let rows = o.par_chunks_mut(w * nc).zip(px.par_chunks(w * nc)).zip(bs.par_chunks_mut(w).zip(sv.par_chunks(w)));
    match d {
        Some(d) => rows.zip(d.par_chunks_mut(w)).for_each(|(((o, px), (bs, sv)), dr)| select_row(o, px, bs, sv, Some(dr), nc, code)),
        None => rows.for_each(|((o, px), (bs, sv))| select_row(o, px, bs, sv, None, nc, code)),
    }
}

/// One row of [`select_by_support`].
fn select_row(o: &mut [f32], px: &[f32], bs: &mut [f32], sv: &[f32], mut d: Option<&mut [u16]>, nc: usize, code: u16) {
    for (j, (b, &s)) in bs.iter_mut().zip(sv).enumerate() {
        if s > *b {
            *b = s;
            o[j * nc..(j + 1) * nc].copy_from_slice(&px[j * nc..(j + 1) * nc]);
            if let Some(d) = d.as_deref_mut() {
                d[j] = code;
            }
        }
    }
}

/// One row of a Method D level: take or blend in the new frame's samples by local energy.
#[allow(clippy::too_many_arguments)]
fn merge_energy_row(
    o: &mut [f32],
    px: &[f32],
    bv: &mut [f32],
    ev: &[f32],
    mut d: Option<&mut [u16]>,
    blend: Option<(&mut [f32], &[f32], f32)>,
    nc: usize,
    code: u16,
) {
    let rows = o.chunks_mut(nc).zip(px.chunks(nc)).zip(bv.iter_mut().zip(ev));
    match blend {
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
        Some((dn, cv, fl)) => {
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
}

fn depth_stack(src: &dyn FrameSource, p: &Params, pyramid_merge: bool, progress: &dyn Progress) -> Result<StackOutput> {
    let n = src.len();
    let step = depth::depth_step(n);
    let mut reg = Registration::new(p, src.area());
    let pass1 = if pyramid_merge { 0.35 } else { 0.4 };
    // Analysis forward, merge backward.
    src.plan(&(0..n).map(Request::Analysis).chain((0..n).rev().map(Request::Full)).collect::<Vec<_>>());

    let mut accum: Option<DepthAccum> = None;
    let mut fulls = Vec::with_capacity(n);
    let mut nc = 3;
    for k in 0..n {
        check(progress)?;
        let an = src.load_analysis(k)?;
        let (reduced, full) = reg.register(&an.gray, an.scale, (an.w, an.h), p, k)?;
        nc = an.c;
        let o = contrast_map(&an.gray, p.radius, p.radius);
        let o = align::resample_contrast(&o, &reduced, Bounds::of(reg.area, an.scale, o.w, o.h));
        let a = accum.get_or_insert_with(|| DepthAccum::new(o.w, o.h, n));
        a.add(&o, k as u32 * step);
        fulls.push(full);
        progress.report(Stage::Analyze, (k + 1) as f32 / n as f32 * pass1);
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

    Ok(StackOutput { image, depth: Some(depth_full), transforms: reg.transforms(), crop: reg.crop(), warnings: reg.warnings() })
}
