//! LinearRaw output: the stack as demosaiced camera RGB instead of a mosaic. Raw editors then
//! skip their demosaic, so the merge reaches them without a second one

use crate::cfa::CfaCodec;
use crate::develop::DEVELOP_MARGIN;
use crate::rcd::rcd;
use rawler::RawImage;
use rawler::rawimage::{BlackLevel, RawPhotometricInterpretation, WhiteLevel};
use rayon::prelude::*;
use stackrr_core::{Image, Image16};

/// Planes position of each colour.
fn positions(codec: &CfaCodec) -> [usize; 3] {
    std::array::from_fn(|c| codec.color.iter().position(|&k| k == c).expect("colour in pattern"))
}

fn to_unit(v: f32) -> u16 {
    (v * 65535.0).round().clamp(0.0, 65535.0) as u16
}

/// A LinearRaw image with the geometry, crop and colour tags of the stacked mosaic `cfa`: camera
/// RGB without white balance, black-subtracted, white at 65535 (darktable ignores the black level
/// of LinearRaw DNGs). Values below black clip.
fn linear_like(cfa: &RawImage, data: Vec<u16>) -> RawImage {
    let mut r = cfa.clone();
    r.data = rawler::RawImageData::Integer(data);
    r.cpp = 3;
    r.photometric = RawPhotometricInterpretation::LinearRaw;
    r.blacklevel = BlackLevel::new(&[0u32, 0, 0], 1, 1, 3);
    r.whitelevel = WhiteLevel::new(vec![65535; 3]);
    r
}

/// The encoded full-resolution RGB of a demosaiced merge as LinearRaw, see [`linear_like`].
pub fn linear_raw(cfa: &RawImage, rgb: &Image, codec: &CfaCodec) -> RawImage {
    let pos = positions(codec);
    let data = rgb.data.par_chunks(3).flat_map_iter(|px| (0..3).map(move |c| to_unit(codec.decode_linear(px[c]) / codec.mult[pos[c]]))).collect();
    linear_like(cfa, data)
}

/// LinearRaw of stacked planes demosaiced with RCD, for merges that have no full-resolution RGB.
pub fn linear_from_planes(cfa: &RawImage, planes: &Image16, codec: &CfaCodec) -> RawImage {
    let mut r = linear_like(cfa, vec![0; cfa.width * cfa.height * 3]);
    if let rawler::RawImageData::Integer(data) = &mut r.data {
        patch(data, cfa.width, cfa.height, planes, None, codec, &[(0, 0, planes.w, planes.h)]);
    }
    r
}

/// Bring the retouched plane rectangles `rects` (`x0, y0, x1, y1`) of `planes` into a LinearRaw
/// image of the unretouched planes `original`: RCD of the retouched planes replaces the pixels
/// near changed samples, feathered over a few pixels, the rest keeps the merge.
pub fn patch_linear(linear: &mut RawImage, planes: &Image16, original: &Image16, codec: &CfaCodec, rects: &[(usize, usize, usize, usize)]) {
    let (w, h) = (linear.width, linear.height);
    if let rawler::RawImageData::Integer(data) = &mut linear.data {
        patch(data, w, h, planes, Some(original), codec, rects);
    }
}

/// Plane pixels around a changed sample that take the new demosaic fully, then as many again
/// to blend into the old values.
const PATCH_REACH: usize = 2;

/// Weight `0..=1` per plane pixel of `(x0, y0, x1, y1)`: 1 within [`PATCH_REACH`] of a sample
/// that differs between `planes` and `original`, falling to 0 over the next [`PATCH_REACH`].
fn changed_weights(planes: &Image16, original: &Image16, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> Vec<f32> {
    let (w, h) = (x1 - x0, y1 - y0);
    let changed: Vec<f32> = (0..w * h)
        .map(|i| {
            let o = ((y0 + i / w) * planes.w + x0 + i % w) * 4;
            (planes.data[o..o + 4] != original.data[o..o + 4]) as u8 as f32
        })
        .collect();
    let near = separable(&changed, w, h, |s| s.iter().copied().fold(0.0, f32::max));
    let soft = separable(&near, w, h, |s| s.iter().sum::<f32>() / s.len() as f32);
    near.iter().zip(soft).map(|(&n, s)| n.max(s)).collect()
}

/// `f` over windows of `2 PATCH_REACH + 1` pixels along rows, then columns, clipped at the edges.
fn separable(v: &[f32], w: usize, h: usize, f: fn(&[f32]) -> f32) -> Vec<f32> {
    let rows = |v: &[f32], w: usize, h: usize| -> Vec<f32> {
        let r = PATCH_REACH;
        (0..w * h).map(|i| (i / w, i % w)).map(|(y, x)| f(&v[y * w + x.saturating_sub(r)..y * w + (x + r + 1).min(w)])).collect()
    };
    let t = transpose(&rows(v, w, h), w, h);
    transpose(&rows(&t, h, w), h, w)
}

fn transpose(v: &[f32], w: usize, h: usize) -> Vec<f32> {
    (0..w * h).map(|i| v[(i % h) * w + i / h]).collect()
}

/// RCD of `planes` written into the rectangles `rects` of interleaved RGB `data` (`w × h`
/// pixels), only near changed samples if `original` is given.
fn patch(
    data: &mut [u16],
    w: usize,
    h: usize,
    planes: &Image16,
    original: Option<&Image16>,
    codec: &CfaCodec,
    rects: &[(usize, usize, usize, usize)],
) {
    let pos = positions(codec);
    for &(x0, y0, x1, y1) in rects {
        let (x1, y1) = (x1.min(planes.w), y1.min(planes.h));
        let (rx0, ry0, rx1, ry1) = (2 * x0, 2 * y0, (2 * x1).min(w), (2 * y1).min(h));
        if rx1 <= rx0 || ry1 <= ry0 {
            continue;
        }
        let weights = original.map(|o| changed_weights(planes, o, (x0, y0, x1, y1)));
        let mx0 = rx0.saturating_sub(DEVELOP_MARGIN) & !1;
        let my0 = ry0.saturating_sub(DEVELOP_MARGIN) & !1;
        let (mx1, my1) = ((rx1 + DEVELOP_MARGIN).min(w), (ry1 + DEVELOP_MARGIN).min(h));
        let mw = mx1 - mx0;
        let mut lin = vec![0f32; mw * (my1 - my0)];
        lin.par_chunks_mut(mw).enumerate().for_each(|(dy, row)| {
            let my = my0 + dy;
            let qy = (my / 2).min(planes.h - 1);
            for (dx, o) in row.iter_mut().enumerate() {
                let mx = mx0 + dx;
                let qx = (mx / 2).min(planes.w - 1);
                let p = (my % 2) * 2 + mx % 2;
                *o = codec.decode_linear(planes.data[(qy * planes.w + qx) * 4 + p] as f32 / 65535.0);
            }
        });
        let rgb = rcd(&lin, mw, my1 - my0, codec.color);
        data.par_chunks_mut(w * 3).enumerate().skip(ry0).take(ry1 - ry0).for_each(|(y, row)| {
            for x in rx0..rx1 {
                let k = weights.as_ref().map_or(1.0, |wt| wt[(y / 2 - y0) * (x1 - x0) + x / 2 - x0]);
                if k == 0.0 {
                    continue;
                }
                let s = ((y - my0) * mw + x - mx0) * 3;
                for c in 0..3 {
                    let v = rgb[s + c] / codec.mult[pos[c]];
                    let old = row[x * 3 + c] as f32 / 65535.0;
                    row[x * 3 + c] = to_unit(k * v + (1.0 - k) * old);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfa::RawMerge;

    /// A rectangle demosaiced on its own matches the whole image demosaiced at once, so patches
    /// leave no seams.
    #[test]
    fn patches_match_the_whole_image() {
        let codec = CfaCodec {
            color: [0, 1, 1, 2],
            black: [254.0; 4],
            white: 4000.0,
            mult: [1.0, 0.4, 0.4, 0.6],
            pedestal: 0.002,
            gamma: 2.2,
            merge: RawMerge::Demosaiced,
        };
        let (w, h) = (160, 120);
        let mut planes = Image16::new(w / 2, h / 2, 4);
        let mut s = 7u32;
        for v in planes.data.iter_mut() {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *v = 20000 + (s >> 18) as u16;
        }
        let mut whole = vec![0u16; w * h * 3];
        patch(&mut whole, w, h, &planes, None, &codec, &[(0, 0, w / 2, h / 2)]);
        let mut patched = whole.clone();
        patch(&mut patched, w, h, &planes, None, &codec, &[(20, 15, 50, 40)]);
        assert_eq!(patched, whole);
    }

    /// Only pixels near retouched samples change, the rest of the rectangle keeps the merge.
    #[test]
    fn patches_keep_untouched_pixels() {
        let codec = CfaCodec {
            color: [0, 1, 1, 2],
            black: [254.0; 4],
            white: 4000.0,
            mult: [1.0, 0.4, 0.4, 0.6],
            pedestal: 0.002,
            gamma: 2.2,
            merge: RawMerge::Demosaiced,
        };
        let (w, h) = (160, 120);
        let original = Image16 { w: w / 2, h: h / 2, c: 4, data: vec![30000; w * h] };
        let mut planes = original.clone();
        planes.data[(30 * planes.w + 40) * 4..][..4].fill(50000);
        let merged = vec![123u16; w * h * 3];
        let mut out = merged.clone();
        patch(&mut out, w, h, &planes, Some(&original), &codec, &[(10, 10, 70, 50)]);
        let changed: Vec<(usize, usize)> =
            (0..w * h).filter(|&i| out[i * 3..i * 3 + 3] != merged[i * 3..i * 3 + 3]).map(|i| (i % w, i / w)).collect();
        assert!(changed.contains(&(80, 60)));
        assert!(changed.iter().all(|&(x, y)| x.abs_diff(81) <= 9 && y.abs_diff(61) <= 9), "{changed:?}");
    }
}
