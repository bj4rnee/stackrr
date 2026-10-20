//! Stacking in the CFA domain: the mosaic is split into its four 2×2 sample planes at half
//! resolution, alignment and the focus measure run on a quad-binned grey proxy, every plane is
//! warped with its own sample phase, and the merged planes are interleaved back into a mosaic.

use crate::decode::{RawFile, decode, pixels_u16};
use anyhow::{Result, bail};
use rawler::rawimage::RawPhotometricInterpretation;
use rawler::{RawImage, RawImageData};
use rayon::prelude::*;
use stackrr_core::{Encoding, Error, Frame, FrameSource, Image, Image16, Plane16};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Per-sample encoding of CFA data for stacking: black-subtracted, white-balanced with
/// multipliers `≤ 1`, lifted by a pedestal so noise below black survives, gamma-encoded.
#[derive(Clone, Debug)]
pub struct CfaCodec {
    /// Colour (0 = R, 1 = G, 2 = B) of the 2×2 positions, index `py * 2 + px`.
    pub color: [usize; 4],
    pub black: [f32; 4],
    pub white: f32,
    pub mult: [f32; 4],
    pub pedestal: f32,
    pub gamma: f32,
}

impl CfaCodec {
    pub fn from_raw(raw: &RawImage) -> Result<Self> {
        let RawPhotometricInterpretation::Cfa(cfg) = &raw.photometric else {
            bail!("not a CFA raw");
        };
        if cfg.cfa.width != 2 || cfg.cfa.height != 2 {
            bail!("only 2×2 Bayer patterns are supported ({} is {}×{})", cfg.cfa.name, cfg.cfa.width, cfg.cfa.height);
        }
        let mut color = [0usize; 4];
        for py in 0..2 {
            for px in 0..2 {
                color[py * 2 + px] = cfg.cfa.color_at(py, px);
            }
        }
        if color.iter().any(|&c| c > 2) {
            bail!("unsupported CFA colours in pattern {}", cfg.cfa.name);
        }
        let bl = raw.blacklevel.as_bayer_array();
        let wl = raw.whitelevel.as_bayer_array();
        let white = wl.iter().cloned().fold(0.0f32, f32::max);
        let wb = if raw.wb_coeffs[0].is_nan() || raw.wb_coeffs[1] <= 0.0 { [1.0; 4] } else { raw.wb_coeffs };
        let wmax = wb[0].max(wb[1]).max(wb[2]);
        let mult = color.map(|c| wb[c] / wmax);
        let black = [bl[0], bl[1], bl[2], bl[3]];
        let pedestal = (0..4).map(|i| black[i] / (white - black[i])).fold(0.0f32, f32::max) * 1.25 + 1e-4;
        Ok(Self { color, black, white, mult, pedestal, gamma: 2.2 })
    }

    /// Black-subtracted, white-balanced linear value; 1 is white of the strongest channel.
    #[inline]
    pub fn linear(&self, v: f32, pos: usize) -> f32 {
        (v - self.black[pos]) / (self.white - self.black[pos]) * self.mult[pos]
    }

    #[inline]
    pub fn encode(&self, v: f32, pos: usize) -> f32 {
        let y = (self.linear(v, pos) + self.pedestal) / (1.0 + self.pedestal);
        y.max(0.0).powf(1.0 / self.gamma)
    }

    #[inline]
    pub fn decode(&self, z: f32, pos: usize) -> f32 {
        let y = z.max(0.0).powf(self.gamma);
        let lin = y * (1.0 + self.pedestal) - self.pedestal;
        lin / self.mult[pos] * (self.white - self.black[pos]) + self.black[pos]
    }

    /// Sample phase of each position relative to the quad centre, in plane pixels (±¼).
    pub fn phases() -> Vec<[f32; 2]> {
        (0..4).map(|pos| [((pos % 2) as f32 - 0.5) * 0.5, ((pos / 2) as f32 - 0.5) * 0.5]).collect()
    }

    pub fn encoding(&self) -> Encoding {
        Encoding::PedestalGamma { pedestal: self.pedestal, gamma: self.gamma }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HotPixels {
    /// Minimum level as a fraction of the raw range.
    pub threshold: f32,
    /// How many times brighter than its neighbours a hot sample is.
    pub factor: f32,
    /// How many of the four same-colour neighbours it must exceed.
    pub min_neighbours: usize,
}

impl Default for HotPixels {
    fn default() -> Self {
        Self { threshold: 0.05, factor: 4.0, min_neighbours: 4 }
    }
}

/// Replace hot samples by the largest of their exceeded same-colour neighbours. Returns the
/// number of fixed samples.
pub fn fix_hot_pixels(raw: &mut RawImage, hp: HotPixels) -> Result<usize> {
    let (w, h) = (raw.width, raw.height);
    let bl = raw.blacklevel.as_bayer_array();
    let white = raw.whitelevel.as_bayer_array().iter().cloned().fold(0.0f32, f32::max);
    let RawImageData::Integer(data) = &mut raw.data else { bail!("float raw data is not supported") };
    Ok(fix_hot_pixels_mosaic(data, w, h, bl, white, hp))
}

pub fn fix_hot_pixels_mosaic(data: &mut [u16], w: usize, h: usize, black: [f32; 4], white: f32, hp: HotPixels) -> usize {
    let src: Vec<u16> = data.to_vec();
    let fixed = AtomicUsize::new(0);
    data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        if y < 2 || y + 2 >= h {
            return;
        }
        let mut n = 0;
        for x in 2..w - 2 {
            let b = black[(y % 2) * 2 + x % 2];
            let v = src[y * w + x] as f32 - b;
            if v <= hp.threshold * (white - b) {
                continue;
            }
            let mut count = 0;
            let mut maxn = 0.0f32;
            for (dx, dy) in [(-2i32, 0i32), (2, 0), (0, -2), (0, 2)] {
                let o = src[(y as i32 + dy) as usize * w + (x as i32 + dx) as usize] as f32 - b;
                if v > hp.factor * o.max(0.0) {
                    count += 1;
                    maxn = maxn.max(o);
                }
            }
            if count >= hp.min_neighbours {
                row[x] = (maxn + b).round().clamp(0.0, 65535.0) as u16;
                n += 1;
            }
        }
        fixed.fetch_add(n, Ordering::Relaxed);
    });
    fixed.into_inner()
}

/// The four encoded half-resolution planes (channel `py * 2 + px`) and the grey proxy for
/// alignment and the focus measure: mean of the balanced quad, gamma 1/2.2.
pub fn cfa_frame(raw: &RawImage, codec: &CfaCodec) -> Result<Frame> {
    let px = pixels_u16(raw)?;
    let (w, h) = (raw.width / 2, raw.height / 2);
    let rw = raw.width;
    let mut planes = Image::new(w, h, 4);
    let mut grey = Plane16::new(w, h);
    planes.data.par_chunks_mut(w * 4).zip(grey.data.par_chunks_mut(w)).enumerate().for_each(|(y, (row, grow))| {
        for x in 0..w {
            let mut gsum = [0.0f32; 3];
            let mut gcnt = [0u32; 3];
            for pos in 0..4 {
                let (dx, dy) = (pos % 2, pos / 2);
                let v = px[(2 * y + dy) * rw + 2 * x + dx] as f32;
                row[x * 4 + pos] = codec.encode(v, pos);
                let c = codec.color[pos];
                gsum[c] += codec.linear(v, pos).max(0.0);
                gcnt[c] += 1;
            }
            let lin: f32 = (0..3).map(|c| gsum[c] / gcnt[c].max(1) as f32).sum();
            let g = (lin / 3.0).clamp(0.0, 1.0).powf(1.0 / codec.gamma);
            grow[x] = (g * 65535.0 + 0.5) as u16;
        }
    });
    let mut f = Frame::new(planes, 16);
    f.detect = Some((grey, 1.0));
    f.phases = Some(CfaCodec::phases());
    f.encoding = codec.encoding();
    Ok(f)
}

/// Interleave stacked planes into a mosaic in raw units × `scale`. Samples the planes do not
/// cover (an odd last row or column) come from `template`.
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

/// The mosaic samples `x0..x1` × `y0..y1` of 16-bit stacked planes in raw units × `scale`;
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

/// Largest power of two that keeps `white × factor ≤ 65535`.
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
    pub hot_pixels: Option<HotPixels>,
    pub dims: (usize, usize),
}

impl CfaSource {
    pub fn new(files: Vec<PathBuf>, first: &RawFile, hot_pixels: Option<HotPixels>) -> Result<Self> {
        Ok(Self { files, codec: CfaCodec::from_raw(&first.image)?, hot_pixels, dims: (first.image.width, first.image.height) })
    }

    /// Decode frame `i` with hot-pixel correction applied.
    pub fn decode_frame(&self, i: usize) -> Result<RawImage> {
        let mut f = decode(&self.files[i])?;
        if (f.image.width, f.image.height) != self.dims {
            bail!("{}: {}×{}, expected {}×{}", self.files[i].display(), f.image.width, f.image.height, self.dims.0, self.dims.1);
        }
        if let Some(h) = self.hot_pixels {
            fix_hot_pixels(&mut f.image, h)?;
        }
        Ok(f.image)
    }
}

impl FrameSource for CfaSource {
    fn len(&self) -> usize {
        self.files.len()
    }

    fn load(&self, i: usize) -> stackrr_core::Result<Frame> {
        self.decode_frame(i).and_then(|r| cfa_frame(&r, &self.codec)).map_err(Error::source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_is_invertible_below_black() {
        let c = CfaCodec { color: [0, 1, 1, 2], black: [254.0; 4], white: 4000.0, mult: [1.0, 0.383, 0.383, 0.581], pedestal: 0.085, gamma: 2.2 };
        for pos in 0..4 {
            for v in [240.0f32, 254.0, 255.0, 300.0, 1000.0, 2500.0, 4000.0] {
                let z = c.encode(v, pos);
                assert!((0.0..=1.0).contains(&z), "encoded {z} out of range");
                assert!((c.decode(z, pos) - v).abs() < 0.02, "pos {pos} v {v} -> {}", c.decode(z, pos));
            }
        }
    }

    #[test]
    fn hot_pixel_becomes_its_brightest_neighbour() {
        let (w, h) = (10, 10);
        let mut m = vec![300u16; w * h];
        m[4 * w + 4] = 3000;
        m[4 * w + 6] = 310;
        let n = fix_hot_pixels_mosaic(&mut m, w, h, [254.0; 4], 4000.0, HotPixels::default());
        assert_eq!(n, 1);
        assert_eq!(m[4 * w + 4], 310);
    }

    #[test]
    fn mosaic_scale_fills_16_bits() {
        assert_eq!(mosaic_scale(4095.0), 16.0);
        assert_eq!(mosaic_scale(16383.0), 4.0);
    }
}
