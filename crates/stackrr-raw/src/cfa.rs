//! Stacking in the CFA domain. Frames are either demosaiced, aligned and merged at full
//! resolution and sampled back into the mosaic, or split into their four 2x2 sample planes at half
//! resolution, aligned on a quad-binned gray proxy with every plane warped at its own sample phase.
//! Either way the result is a mosaic of the sensor's layout.

use crate::decode::{Decoder, RawFile, pixels_u16};
use crate::rcd::rcd;
use anyhow::{Result, bail};
use rawler::rawimage::RawPhotometricInterpretation;
use rawler::{RawImage, RawImageData};
use rayon::prelude::*;
use stackrr_core::resample::Kernel;
use stackrr_core::stack::aligned;
use stackrr_core::{Analysis, Encoding, Error, Frame, FrameSource, Image, Image16, Plane16, Rect, Tabulated, Transform};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Mutex;

/// How raw frames are aligned and merged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RawMerge {
    /// Demosaiced frames at full resolution, sampled back into the mosaic.
    #[default]
    Demosaiced,
    /// The four sample planes at half resolution. Faster, but thin detail near the sampling limit
    /// breaks up where frames are resampled.
    Planes,
}

/// Pedestal of raws without samples below black: the encoding's slope at black is then about 13,
/// close to the sRGB toe.
const MIN_PEDESTAL: f32 = 2e-3;

/// Per-sample encoding of CFA data for stacking: black-subtracted, white-balanced with
/// multipliers `<= 1`, lifted by a pedestal so noise below black survives, gamma-encoded.
#[derive(Clone, Debug)]
pub struct CfaCodec {
    /// Color (0 = R, 1 = G, 2 = B) of the 2x2 positions, index `py * 2 + px`.
    pub color: [usize; 4],
    pub black: [f32; 4],
    pub white: f32,
    pub mult: [f32; 4],
    pub pedestal: f32,
    pub gamma: f32,
    pub merge: RawMerge,
}

impl CfaCodec {
    pub fn from_raw(raw: &RawImage) -> Result<Self> {
        const INSTEAD: &str = "Stack TIFFs from your raw editor instead";
        let RawPhotometricInterpretation::Cfa(cfg) = &raw.photometric else {
            bail!("This raw has no color mosaic (monochrome or linear DNG). {INSTEAD}");
        };
        if cfg.cfa.width != 2 || cfg.cfa.height != 2 {
            let sensor = match (cfg.cfa.width, cfg.cfa.height) {
                (6, 6) => "X-Trans".to_string(),
                (w, h) => format!("{w}\u{d7}{h} color filter"),
            };
            bail!("{sensor} raws are not supported yet. {INSTEAD}");
        }
        let mut color = [0usize; 4];
        for py in 0..2 {
            for px in 0..2 {
                color[py * 2 + px] = cfg.cfa.color_at(py, px);
            }
        }
        if color.iter().any(|&c| c > 2) {
            bail!("Raws with a {} color filter are not supported yet. {INSTEAD}", cfg.cfa.name);
        }
        let bl = raw.blacklevel.as_bayer_array();
        let wl = raw.whitelevel.as_bayer_array();
        let white = wl.iter().cloned().fold(0.0f32, f32::max);
        let wb = if raw.wb_coeffs[0].is_nan() || raw.wb_coeffs[1] <= 0.0 { [1.0; 4] } else { raw.wb_coeffs };
        let wmax = wb[0].max(wb[1]).max(wb[2]);
        let mult = color.map(|c| wb[c] / wmax);
        let black = [bl[0], bl[1], bl[2], bl[3]];
        let pedestal = depth_below_black(pixels_u16(raw)?, raw.width, black, white, mult) * 1.25 + MIN_PEDESTAL;
        Ok(Self { color, black, white, mult, pedestal, gamma: 2.2, merge: RawMerge::default() })
    }

    /// Black-subtracted, white-balanced linear value. 1 is white of the strongest channel.
    #[inline]
    pub fn linear(&self, v: f32, pos: usize) -> f32 {
        (v - self.black[pos]) / (self.white - self.black[pos]) * self.mult[pos]
    }

    #[inline]
    pub fn encode(&self, v: f32, pos: usize) -> f32 {
        self.encode_linear(self.linear(v, pos))
    }

    #[inline]
    pub fn encode_linear(&self, lin: f32) -> f32 {
        ((lin + self.pedestal) / (1.0 + self.pedestal)).max(0.0).powf(1.0 / self.gamma)
    }

    #[inline]
    pub fn decode(&self, z: f32, pos: usize) -> f32 {
        self.decode_linear(z) / self.mult[pos] * (self.white - self.black[pos]) + self.black[pos]
    }

    /// Inverse of [`Self::encode_linear`].
    #[inline]
    pub fn decode_linear(&self, z: f32) -> f32 {
        z.max(0.0).powf(self.gamma) * (1.0 + self.pedestal) - self.pedestal
    }

    /// Sample phase of each position relative to the quad center, in plane pixels (±¼).
    pub fn phases() -> Vec<[f32; 2]> {
        (0..4).map(|pos| [((pos % 2) as f32 - 0.5) * 0.5, ((pos / 2) as f32 - 0.5) * 0.5]).collect()
    }

    pub fn encoding(&self) -> Encoding {
        Encoding::PedestalGamma { pedestal: self.pedestal, gamma: self.gamma }
    }
}

/// Linear depth below black that all but the deepest 0.01 % of the mosaic's samples stay above.
fn depth_below_black(px: &[u16], w: usize, black: [f32; 4], white: f32, mult: [f32; 4]) -> f32 {
    let mut below: Vec<f32> = px
        .par_chunks(w)
        .enumerate()
        .flat_map_iter(|(y, row)| {
            row.iter().enumerate().filter_map(move |(x, &v)| {
                let pos = (y % 2) * 2 + x % 2;
                let d = (black[pos] - v as f32) / (white - black[pos]) * mult[pos];
                (d > 0.0).then_some(d)
            })
        })
        .collect();
    let skip = px.len() / 10_000;
    if below.len() <= skip {
        return 0.0;
    }
    let k = below.len() - 1 - skip;
    *below.select_nth_unstable_by(k, f32::total_cmp).1
}

/// Frames sampled for defect detection, spread over the stack.
const DEFECT_FRAMES: usize = 5;
/// How far a defect stands out from the nearest of its four same-color neighbors in every
/// sampled frame: as a fraction of the raw range and of that neighbor's level.
const DEFECT_LEVEL: f32 = 0.005;
const DEFECT_RATIO: f32 = 0.2;

/// Hot and dead pixels of a stack's sensor: samples brighter or darker than all four same-color
/// neighbors in each of up to five frames spread over the stack. Scene detail moves and blurs
/// between the frames of a focus stack, sensor defects stay. Left in, they are aligned to a
/// different place in each frame and merged into streaks.
#[derive(Clone, Debug, Default)]
pub struct Defects {
    dims: (usize, usize),
    at: Vec<usize>,
}

impl Defects {
    pub fn detect(files: &[PathBuf], dims: (usize, usize), codec: &CfaCodec, decoder: &Decoder) -> Result<Self> {
        let n = files.len();
        if n < 2 {
            return Ok(Self { dims, at: Vec::new() });
        }
        let k = n.min(DEFECT_FRAMES);
        let picks: Vec<usize> = (0..k).map(|i| (i * (n - 1) + (k - 1) / 2) / (k - 1)).collect();
        let found = picks
            .par_iter()
            .map(|&i| {
                let f = decoder.decode(&files[i])?;
                if (f.image.width, f.image.height) != dims {
                    bail!("{}: {}\u{d7}{}, expected {}\u{d7}{}", files[i].display(), f.image.width, f.image.height, dims.0, dims.1);
                }
                Ok(defect_candidates(pixels_u16(&f.image)?, dims.0, dims.1, codec))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut found = found.into_iter();
        let mut at = found.next().unwrap_or_default();
        for c in found {
            at.retain(|i| c.binary_search(i).is_ok());
        }
        Ok(Self { dims, at: at.into_iter().map(|i| i / 2).collect() })
    }

    pub fn len(&self) -> usize {
        self.at.len()
    }

    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }

    /// Replaces each defect by the mean of the middle two of its four same-color neighbors.
    pub fn fix(&self, raw: &mut RawImage) -> Result<()> {
        if self.at.is_empty() {
            return Ok(());
        }
        if (raw.width, raw.height) != self.dims {
            bail!("{}\u{d7}{} raw, defects found on {}\u{d7}{}", raw.width, raw.height, self.dims.0, self.dims.1);
        }
        let RawImageData::Integer(data) = &mut raw.data else { bail!("float raw data is not supported") };
        self.fix_mosaic(data);
        Ok(())
    }

    fn fix_mosaic(&self, data: &mut [u16]) {
        let w = self.dims.0;
        let fixed: Vec<u16> = self
            .at
            .iter()
            .map(|&i| {
                let mut n = [data[i - 2], data[i + 2], data[i - 2 * w], data[i + 2 * w]];
                n.sort_unstable();
                (n[1] as u32 + n[2] as u32).div_ceil(2) as u16
            })
            .collect();
        for (&i, v) in self.at.iter().zip(fixed) {
            data[i] = v;
        }
    }
}

/// Samples of one frame that stand out from all four same-color neighbors, as `2 * index` if
/// brighter and `2 * index + 1` if darker, in ascending order.
fn defect_candidates(px: &[u16], w: usize, h: usize, codec: &CfaCodec) -> Vec<usize> {
    if w < 5 || h < 5 {
        return Vec::new();
    }
    (2..h - 2)
        .into_par_iter()
        .flat_map_iter(|y| {
            (2..w - 2).filter_map(move |x| {
                let pos = (y % 2) * 2 + x % 2;
                let b = codec.black[pos];
                let t = DEFECT_LEVEL * (codec.white - b);
                let i = y * w + x;
                let v = px[i] as f32 - b;
                let n = [px[i - 2], px[i + 2], px[i - 2 * w], px[i + 2 * w]].map(|s| s as f32 - b);
                let (lo, hi) = n.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &s| (lo.min(s), hi.max(s)));
                if v - hi > t && v - hi > DEFECT_RATIO * hi.max(0.0) {
                    Some(2 * i)
                } else if lo - v > t && lo - v > DEFECT_RATIO * lo.max(0.0) {
                    Some(2 * i + 1)
                } else {
                    None
                }
            })
        })
        .collect()
}

/// The gray proxy for alignment and the focus measure at half resolution: mean of the balanced
/// quad, gamma 1/2.2.
fn quad_gray(px: &[u16], rw: usize, w: usize, h: usize, codec: &CfaCodec) -> Plane16 {
    let mut gray = Plane16::new(w, h);
    gray.data.par_chunks_mut(w).enumerate().for_each(|(y, grow)| {
        for (x, g) in grow.iter_mut().enumerate() {
            let mut gsum = [0.0f32; 3];
            let mut gcnt = [0u32; 3];
            for pos in 0..4 {
                let (dx, dy) = (pos % 2, pos / 2);
                let v = px[(2 * y + dy) * rw + 2 * x + dx] as f32;
                let c = codec.color[pos];
                gsum[c] += codec.linear(v, pos).max(0.0);
                gcnt[c] += 1;
            }
            let lin: f32 = (0..3).map(|c| gsum[c] / gcnt[c].max(1) as f32).sum();
            let v = (lin / 3.0).clamp(0.0, 1.0).powf(1.0 / codec.gamma);
            *g = (v * 65535.0 + 0.5) as u16;
        }
    });
    gray
}

/// Gray proxy for the demosaiced merge, from the mosaic without demosaicing: every sample's own
/// balanced, encoded value, reduced like the gray of a demosaiced frame. Aligns and measures focus
/// as well as the gray of the RCD frame, and lets the depth-map analysis skip demosaicing.
fn mosaic_gray(px: &[u16], w: usize, h: usize, codec: &CfaCodec) -> (Plane16, f32) {
    let enc = Tabulated::new(|v| codec.encode_linear(v), 0.02 * (1.0 + codec.pedestal) - codec.pedestal, 4.0, 1 << 17);
    let mut full = Plane16::new(w, h);
    full.data.par_chunks_mut(w).zip(px.par_chunks(w)).enumerate().for_each(|(y, (o, row))| {
        for (x, (o, &v)) in o.iter_mut().zip(row).enumerate() {
            let z = enc.get(codec.linear(v as f32, (y % 2) * 2 + x % 2));
            *o = (z * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16;
        }
    });
    (stackrr_core::focus::gray_reduced(&full), stackrr_core::focus::detection_scale(w))
}

/// The four encoded half-resolution planes (channel `py * 2 + px`) with the quad gray for
/// detection.
pub fn cfa_frame(raw: &RawImage, codec: &CfaCodec) -> Result<Frame> {
    Ok(cfa_frame_of(pixels_u16(raw)?, raw.width, raw.height, codec))
}

/// [`cfa_frame`] of a mosaic of `rw` by `rh` samples.
fn cfa_frame_of(px: &[u16], rw: usize, rh: usize, codec: &CfaCodec) -> Frame {
    let (w, h) = (rw / 2, rh / 2);
    let mut planes = Image::new(w, h, 4);
    planes.data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            for pos in 0..4 {
                let (dx, dy) = (pos % 2, pos / 2);
                row[x * 4 + pos] = codec.encode(px[(2 * y + dy) * rw + 2 * x + dx] as f32, pos);
            }
        }
    });
    let mut f = Frame::new(planes, 16);
    f.detect = Some((quad_gray(px, rw, w, h, codec), 1.0));
    f.phases = Some(CfaCodec::phases());
    f.encoding = codec.encoding();
    f
}

/// The balanced mosaic demosaiced (RCD) at full resolution and encoded like the planes. Every
/// sample keeps its value in its own color.
pub fn rgb_frame(raw: &RawImage, codec: &CfaCodec) -> Result<Frame> {
    Ok(rgb_frame_of(pixels_u16(raw)?, raw.width, raw.height, codec))
}

/// [`rgb_frame`] of a mosaic of `w` by `h` samples.
fn rgb_frame_of(px: &[u16], w: usize, h: usize, codec: &CfaCodec) -> Frame {
    let mut lin = vec![0f32; w * h];
    lin.par_chunks_mut(w).zip(px.par_chunks(w)).enumerate().for_each(|(y, (out, row))| {
        for (x, (o, &v)) in out.iter_mut().zip(row).enumerate() {
            *o = codec.linear(v as f32, (y % 2) * 2 + x % 2);
        }
    });
    let mut data = rcd(&lin, w, h, codec.color);
    drop(lin);
    // Tabulated from just above the clip at -pedestal.
    let enc = Tabulated::new(|v| codec.encode_linear(v), 0.02 * (1.0 + codec.pedestal) - codec.pedestal, 4.0, 1 << 17);
    data.par_iter_mut().for_each(|v| *v = enc.get(*v));
    let mut f = Frame::new(Image { w, h, c: 3, data }, 16);
    f.detect = Some(mosaic_gray(px, w, h, codec));
    f.encoding = codec.encoding();
    f
}

/// The encoded planes of a full-resolution encoded RGB image: every sample site takes its color.
pub fn rgb_planes(img: &Image, codec: &CfaCodec) -> Image {
    let (w, h) = (img.w / 2, img.h / 2);
    let mut planes = Image::new(w, h, 4);
    planes.data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            for pos in 0..4 {
                row[x * 4 + pos] = img.px(2 * x + pos % 2, 2 * y + pos / 2)[codec.color[pos]];
            }
        }
    });
    planes
}

/// A transform between half-resolution planes as one between the full-resolution mosaics.
pub fn plane_to_full(t: &Transform) -> Transform {
    let mut f = *t;
    f.src = t.src.map(|v| 2.0 * v + 0.5);
    f.dst = t.dst.map(|v| 2.0 * v + 0.5);
    f
}

pub fn full_to_plane(t: &Transform) -> Transform {
    let mut p = *t;
    p.src = t.src.map(|v| (v - 0.5) / 2.0);
    p.dst = t.dst.map(|v| (v - 0.5) / 2.0);
    p
}

/// Frame `raw` warped by `t` (plane coordinates) onto the stack, as encoded planes.
pub fn aligned_planes(raw: &RawImage, codec: &CfaCodec, t: &Transform) -> Result<Image> {
    Ok(match codec.merge {
        RawMerge::Planes => aligned(&cfa_frame(raw, codec)?, t, Kernel::Lanczos3),
        RawMerge::Demosaiced => rgb_planes(&aligned(&rgb_frame(raw, codec)?, &plane_to_full(t), Kernel::Lanczos3), codec),
    })
}

/// Interleave stacked planes into a mosaic in raw units times `scale`. Samples the planes do not
/// cover (an odd last row or column) come from `template`.
/// [`aligned_planes`] inside plane rectangle `(x0, y0, x1, y1)` only. Demosaics and warps just
/// the part of the frame the rectangle needs, so crops of many frames are quick.
pub fn aligned_planes_region(raw: &RawImage, codec: &CfaCodec, t: &Transform, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> Result<Image> {
    let px = pixels_u16(raw)?;
    let (rw, rh) = (raw.width, raw.height);
    // The frame area under the rectangle, in units of `f` mosaic samples, with room for the
    // kernel and the demosaic.
    let area = |t: &Transform, r: [usize; 4], margin: f32, lim: (usize, usize)| {
        let m = t.mapping();
        let c = [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])].map(|(x, y)| m.forward(x as f32, y as f32));
        let lo = |v: f32| (v - margin).floor().max(0.0) as usize & !1;
        let hi = |v: f32, n: usize| (((v + margin).ceil() as usize + 2) & !1).min(n);
        let (xs, ys) = (c.map(|p| p.0), c.map(|p| p.1));
        let fold = |v: [f32; 4], f: fn(f32, f32) -> f32, init: f32| v.into_iter().fold(init, f);
        (
            lo(fold(xs, f32::min, f32::INFINITY)),
            lo(fold(ys, f32::min, f32::INFINITY)),
            hi(fold(xs, f32::max, 0.0), lim.0),
            hi(fold(ys, f32::max, 0.0), lim.1),
        )
    };
    let sub = |bx0: usize, by0: usize, bx1: usize, by1: usize| -> Vec<u16> {
        (by0..by1).flat_map(|y| px[y * rw + bx0..y * rw + bx1].iter().copied()).collect()
    };
    Ok(match codec.merge {
        RawMerge::Planes => {
            let (bx0, by0, bx1, by1) = area(t, [x0, y0, x1, y1], 6.0, (rw / 2, rh / 2));
            let frame = cfa_frame_of(&sub(2 * bx0, 2 * by0, 2 * bx1, 2 * by1), 2 * (bx1 - bx0), 2 * (by1 - by0), codec);
            let q = Transform { src: [t.src[0] - x0 as f32, t.src[1] - y0 as f32], dst: [t.dst[0] - bx0 as f32, t.dst[1] - by0 as f32], ..*t };
            stackrr_core::stack::aligned_to(&frame, &q, Kernel::Lanczos3, x1 - x0, y1 - y0)
        }
        RawMerge::Demosaiced => {
            let tf = plane_to_full(t);
            let r = [2 * x0, 2 * y0, 2 * x1, 2 * y1];
            let (bx0, by0, bx1, by1) = area(&tf, r, 12.0, (rw, rh));
            let frame = rgb_frame_of(&sub(bx0, by0, bx1, by1), bx1 - bx0, by1 - by0, codec);
            let q =
                Transform { src: [tf.src[0] - r[0] as f32, tf.src[1] - r[1] as f32], dst: [tf.dst[0] - bx0 as f32, tf.dst[1] - by0 as f32], ..tf };
            rgb_planes(&stackrr_core::stack::aligned_to(&frame, &q, Kernel::Lanczos3, r[2] - r[0], r[3] - r[1]), codec)
        }
    })
}

pub fn cfa_mosaic(planes: &Image, codec: &CfaCodec, template: &RawImage, scale: f32) -> Result<Vec<u16>> {
    let tpl = pixels_u16(template)?;
    let (rw, rh) = (template.width, template.height);
    let mut out: Vec<u16> = tpl.iter().map(|&v| (v as f32 * scale).round().clamp(0.0, 65535.0) as u16).collect();
    out.par_chunks_mut(rw).enumerate().for_each(|(y, row)| {
        let qy = y / 2;
        if qy >= planes.h || y >= rh {
            return;
        }
        let dy = y % 2;
        for (x, o) in row.iter_mut().enumerate() {
            let qx = x / 2;
            if qx >= planes.w {
                continue;
            }
            let pos = dy * 2 + x % 2;
            let v = codec.decode(planes.px(qx, qy)[pos], pos);
            *o = (v * scale).round().clamp(0.0, 65535.0) as u16;
        }
    });
    Ok(out)
}

/// The mosaic samples `x0..x1` x `y0..y1` of 16-bit stacked planes in raw units times `scale`;
/// samples the planes do not cover come from `template`.
pub fn cfa_mosaic_region(planes: &Image16, codec: &CfaCodec, template: &RawImage, scale: f32, x: Range<usize>, y: Range<usize>) -> Result<Vec<u16>> {
    let tpl = pixels_u16(template)?;
    let rw = template.width;
    let mut out = vec![0u16; x.len() * y.len()];
    out.par_chunks_mut(x.len().max(1)).zip(y).for_each(|(row, my)| {
        for (o, mx) in row.iter_mut().zip(x.clone()) {
            let (qx, qy) = (mx / 2, my / 2);
            *o = if qx < planes.w && qy < planes.h {
                let pos = (my % 2) * 2 + mx % 2;
                let z = planes.data[(qy * planes.w + qx) * 4 + pos] as f32 / 65535.0;
                (codec.decode(z, pos) * scale).round().clamp(0.0, 65535.0) as u16
            } else {
                tpl[my * rw + mx]
            };
        }
    });
    Ok(out)
}

/// Largest power of two that keeps `white * factor <= 65535`.
pub fn mosaic_scale(white: f32) -> f32 {
    let mut s = 1.0f32;
    while white * s * 2.0 <= 65535.0 {
        s *= 2.0;
    }
    s
}

/// Raw files stacked in the CFA domain.
pub struct CfaSource {
    pub files: Vec<PathBuf>,
    pub codec: CfaCodec,
    pub defects: Defects,
    pub dims: (usize, usize),
    /// The first raw's active area in mosaic samples, see [`active_mosaic_area`].
    pub active: Option<Rect>,
    decoder: Decoder,
    /// One demosaic at a time: it uses all cores alone and its planes are a raw stack's largest
    /// allocation (about 1.6 GB at 45 MP). Prefetched frames demosaicing in parallel only add memory.
    demosaic: Mutex<()>,
}

impl CfaSource {
    /// With `hot_pixels`, the stack's hot and dead pixels are found and fixed in every frame.
    pub fn new(files: Vec<PathBuf>, first: &RawFile, hot_pixels: bool, merge: RawMerge, decoder: &Decoder) -> Result<Self> {
        let codec = CfaCodec { merge, ..CfaCodec::from_raw(&first.image)? };
        let dims = (first.image.width, first.image.height);
        let defects = if hot_pixels { Defects::detect(&files, dims, &codec, decoder)? } else { Defects { dims, at: Vec::new() } };
        let active = active_mosaic_area(&first.image);
        Ok(Self { files, codec, defects, dims, active, decoder: decoder.clone(), demosaic: Mutex::new(()) })
    }

    /// Frame `i` for the merge: [`CfaSource::decode_frame`], masked border filled from the active
    /// area's edge.
    fn merge_frame(&self, i: usize) -> Result<RawImage> {
        let mut raw = self.decode_frame(i)?;
        if let Some(a) = self.active {
            let (w, h) = (raw.width, raw.height);
            let RawImageData::Integer(data) = &mut raw.data else { bail!("float raw data is not supported") };
            fill_outside(data, w, h, a);
        }
        Ok(raw)
    }

    /// Decode frame `i` with its defects fixed.
    pub fn decode_frame(&self, i: usize) -> Result<RawImage> {
        let mut f = self.decoder.decode(&self.files[i])?;
        if (f.image.width, f.image.height) != self.dims {
            bail!("{}: {}\u{d7}{}, expected {}\u{d7}{}", self.files[i].display(), f.image.width, f.image.height, self.dims.0, self.dims.1);
        }
        // a linear DNG of the same size would pass for a mosaic
        if f.image.cpp != 1 {
            bail!("{}: linear DNGs and other raws can't be mixed in one stack", self.files[i].display());
        }
        self.defects.fix(&mut f.image)?;
        Ok(f.image)
    }
}

impl FrameSource for CfaSource {
    fn len(&self) -> usize {
        self.files.len()
    }

    fn area(&self) -> Option<Rect> {
        self.active.map(|a| match self.codec.merge {
            RawMerge::Demosaiced => a,
            RawMerge::Planes => Rect { x1: a.x1 / 2, y1: a.y1 / 2, x2: a.x2 / 2, y2: a.y2 / 2 },
        })
    }

    fn load(&self, i: usize) -> stackrr_core::Result<Frame> {
        let frame = |r: RawImage| match self.codec.merge {
            RawMerge::Demosaiced => {
                let _one = self.demosaic.lock().unwrap_or_else(|e| e.into_inner());
                rgb_frame(&r, &self.codec)
            }
            RawMerge::Planes => cfa_frame(&r, &self.codec),
        };
        self.merge_frame(i).and_then(frame).map_err(Error::source)
    }

    /// The quad gray straight from the mosaic, without demosaicing.
    fn load_analysis(&self, i: usize) -> stackrr_core::Result<Analysis> {
        let analysis = |raw: RawImage| -> Result<Analysis> {
            let px = pixels_u16(&raw)?;
            Ok(match self.codec.merge {
                RawMerge::Demosaiced => {
                    let (gray, scale) = mosaic_gray(px, raw.width, raw.height, &self.codec);
                    Analysis { w: raw.width, h: raw.height, c: 3, gray, scale }
                }
                RawMerge::Planes => {
                    let gray = quad_gray(px, raw.width, raw.width / 2, raw.height / 2, &self.codec);
                    Analysis { w: raw.width / 2, h: raw.height / 2, c: 4, gray, scale: 1.0 }
                }
            })
        };
        self.merge_frame(i).and_then(analysis).map_err(Error::source)
    }
}

/// Raw's active area (samples holding picture) moved inward to even positions, so every corner
/// starts a CFA quad. `None` if it covers the whole mosaic.
pub fn active_mosaic_area(raw: &RawImage) -> Option<Rect> {
    let a = raw.active_area?;
    even_area((a.p.x, a.p.y, a.p.x + a.d.w, a.p.y + a.d.h), raw.width, raw.height)
}

/// [`active_mosaic_area`] of `(x1, y1, x2, y2)` in a `w` by `h` mosaic. Areas under half the
/// mosaic's width or height count as broken header and are ignored.
fn even_area((x1, y1, x2, y2): (usize, usize, usize, usize), w: usize, h: usize) -> Option<Rect> {
    let r = Rect { x1: (x1 as i32 + 1) & !1, y1: (y1 as i32 + 1) & !1, x2: x2 as i32 & !1, y2: y2 as i32 & !1 };
    let whole = Rect::full(w & !1, h & !1);
    let smaller = r.x1 > 0 || r.y1 > 0 || r.x2 < whole.x2 || r.y2 < whole.y2;
    (smaller && 2 * r.width() >= whole.x2 && 2 * r.height() >= whole.y2).then_some(r)
}

/// Fill mosaic outside `a` (even corners) with nearest same-color samples inside, so the masked
/// border continues the picture edge instead of sensor black.
fn fill_outside(px: &mut [u16], w: usize, h: usize, a: Rect) {
    let (x1, y1, x2, y2) = (a.x1 as usize, a.y1 as usize, a.x2 as usize, a.y2 as usize);
    px.par_chunks_mut(w).skip(y1).take(y2 - y1).for_each(|row| {
        for x in 0..x1 {
            row[x] = row[x1 + (x & 1)];
        }
        for x in x2..w {
            row[x] = row[x2 - 2 + (x & 1)];
        }
    });
    for y in (0..y1).chain(y2..h) {
        let src = if y < y1 { y1 + (y & 1) } else { y2 - 2 + (y & 1) };
        px.copy_within(src * w..(src + 1) * w, y * w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_is_invertible_below_black() {
        let c = CfaCodec {
            color: [0, 1, 1, 2],
            black: [254.0; 4],
            white: 4000.0,
            mult: [1.0, 0.383, 0.383, 0.581],
            pedestal: 0.085,
            gamma: 2.2,
            merge: RawMerge::Planes,
        };
        for pos in 0..4 {
            for v in [240.0f32, 254.0, 255.0, 300.0, 1000.0, 2500.0, 4000.0] {
                let z = c.encode(v, pos);
                assert!((0.0..=1.0).contains(&z), "encoded {z} out of range");
                assert!((c.decode(z, pos) - v).abs() < 0.02, "pos {pos} v {v} -> {}", c.decode(z, pos));
            }
        }
    }

    #[test]
    fn depth_below_black_ignores_the_deepest_samples() {
        let (w, h) = (100, 200);
        let mut m = vec![300u16; w * h];
        assert_eq!(depth_below_black(&m, w, [254.0; 4], 4000.0, [1.0; 4]), 0.0);
        m[0] = 0;
        assert_eq!(depth_below_black(&m, w, [254.0; 4], 4000.0, [1.0; 4]), 0.0);
        m[1..20].fill(240);
        let d = depth_below_black(&m, w, [254.0; 4], 4000.0, [1.0; 4]);
        assert!((d - 14.0 / 3746.0).abs() < 1e-6, "{d}");
    }

    #[test]
    fn active_area_moves_to_even_samples() {
        // Canon R5 CR3: masked columns on the left, masked rows on top
        assert_eq!(even_area((260, 164, 8474, 5642), 8480, 5650), Some(Rect { x1: 260, y1: 164, x2: 8474, y2: 5642 }));
        assert_eq!(even_area((0, 5, 7752, 5189), 7872, 5196), Some(Rect { x1: 0, y1: 6, x2: 7752, y2: 5188 }));
        assert_eq!(even_area((0, 0, 5220, 3912), 5220, 3912), None);
        assert_eq!(even_area((0, 0, 4291, 2868), 4291, 2868), None);
        assert_eq!(even_area((0, 0, 4310, 2868), 4352, 2868), Some(Rect { x1: 0, y1: 0, x2: 4310, y2: 2868 }));
        assert_eq!(even_area((100, 100, 300, 300), 5220, 3912), None);
    }

    #[test]
    fn border_continues_the_active_area() {
        let (w, h) = (13, 10);
        let orig: Vec<u16> = (0..w * h).map(|i| (i / w * 100 + i % w) as u16).collect();
        let mut m = orig.clone();
        let a = Rect { x1: 4, y1: 2, x2: 10, y2: 8 };
        fill_outside(&mut m, w, h, a);
        for y in 0..h {
            for x in 0..w {
                let (v, src) = (m[y * w + x], orig[y * w + x]);
                let inside = (4..10).contains(&x) && (2..8).contains(&y);
                if inside {
                    assert_eq!(v, src);
                    continue;
                }
                let (sx, sy) = ((v % 100) as usize, (v / 100) as usize);
                assert!((4..10).contains(&sx) && (2..8).contains(&sy), "({x}, {y}) took ({sx}, {sy})");
                assert!((x + sx) % 2 == 0 && (y + sy) % 2 == 0, "({x}, {y}) took another color from ({sx}, {sy})");
                assert!(sx.abs_diff(x.clamp(4, 9)) <= 1 && sy.abs_diff(y.clamp(2, 7)) <= 1, "({x}, {y}) took ({sx}, {sy})");
            }
        }
    }

    #[test]
    fn defects_stand_out_in_every_frame() {
        let c =
            CfaCodec { color: [0, 1, 1, 2], black: [254.0; 4], white: 4000.0, mult: [1.0; 4], pedestal: 0.002, gamma: 2.2, merge: RawMerge::Planes };
        let (w, h) = (12, 12);
        let frame = |detail: usize| {
            let mut m: Vec<u16> = (0..w * h).map(|i| 400 + (i % 7) as u16).collect();
            m[4 * w + 4] = 600;
            m[6 * w + 7] = 300;
            m[detail] = 900;
            m
        };
        let (a, b) = (defect_candidates(&frame(8 * w + 6), w, h, &c), defect_candidates(&frame(7 * w + 8), w, h, &c));
        assert_eq!(a, [2 * (4 * w + 4), 2 * (6 * w + 7) + 1, 2 * (8 * w + 6)]);
        let d = Defects { dims: (w, h), at: a.into_iter().filter(|i| b.binary_search(i).is_ok()).map(|i| i / 2).collect() };
        assert_eq!(d.at, [4 * w + 4, 6 * w + 7]);
        let mut m = frame(0);
        d.fix_mosaic(&mut m);
        assert!((400..=406).contains(&m[4 * w + 4]) && (400..=406).contains(&m[6 * w + 7]));
    }

    #[test]
    fn mosaic_scale_fills_16_bits() {
        assert_eq!(mosaic_scale(4095.0), 16.0);
        assert_eq!(mosaic_scale(16383.0), 4.0);
    }

    #[test]
    fn plane_and_full_transforms_map_the_same_points() {
        let t = Transform { src: [1300.0, 980.0], dst: [1312.5, 971.25], rotation: 0.0, mag: [0.977, 0.977], brightness: 1.02 };
        let (mp, mf) = (t.mapping(), plane_to_full(&t).mapping());
        for (u, v) in [(0.0f32, 0.0f32), (100.0, 1500.0), (2609.0, 1955.0)] {
            let (pu, pv) = mp.forward(u, v);
            let (fx, fy) = mf.forward(2.0 * u + 0.5, 2.0 * v + 0.5);
            assert!((fx - (2.0 * pu + 0.5)).abs() < 1e-2 && (fy - (2.0 * pv + 0.5)).abs() < 1e-2);
        }
        let back = full_to_plane(&plane_to_full(&t));
        assert!((back.src[0] - t.src[0]).abs() < 1e-3 && (back.dst[1] - t.dst[1]).abs() < 1e-3);
    }
}
