use crate::decode::{RawFile, pixels_u16};
use crate::look::Look;
use crate::rcd::rcd;
use anyhow::{Result, anyhow};
use rawler::RawImage;
use rawler::imgop::chromatic_adaption::adapt_bradford;
use rawler::imgop::develop::{Intermediate, ProcessingStep, RawDevelop};
use rawler::imgop::matrix::{multiply, normalize, pseudo_inverse, transform_1d};
use rawler::imgop::raw::clip_euclidean_norm_avg;
use rawler::imgop::xyz::{Illuminant, SRGB_TO_XYZ_D65};
use rawler::rawimage::RawPhotometricInterpretation;
use rayon::prelude::*;
use stackrr_core::Image;
use stackrr_core::resample::{Kernel, fit_within, resize_to};

fn fit(img: Image, max_side: Option<usize>) -> Image {
    match max_side {
        Some(m) if img.w.max(img.h) > m => {
            let (w, h) = fit_within(img.w, img.h, m);
            resize_to(&img, w, h, Kernel::Lanczos3)
        }
        _ => img,
    }
}

/// Values above white fade to rawler's highlight color over this range. rawler switches at white,
/// which turns saturated colors pale at a hard edge (without sensor clipping).
/// A wider fade keeps more color but tints whites the sensor clipped.
const HIGHLIGHT_FADE: f32 = 0.5; // 0.75 is also in ok range, 1 is too much

/// Linear sRGB clipped to white. Same as rawler up to white and above the fade.
#[inline]
fn clip_highlights(p: &[f32; 3]) -> [f32; 3] {
    let pale = clip_euclidean_norm_avg(p);
    let max = p[0].max(p[1]).max(p[2]);
    if !(max > 1.0 && max < 1.0 + HIGHLIGHT_FADE) {
        return pale;
    }
    let t = (max - 1.0) / HIGHLIGHT_FADE;
    let t = t * t * (3.0 - 2.0 * t);
    std::array::from_fn(|i| {
        let color = p[i].max(0.0) / max;
        color + (pale[i] - color) * t
    })
}

/// Default development (RCD demosaic of the white-balanced mosaic, camera matrix, default crop)
/// in linear sRGB, sensor orientation, downscaled to `max_side` if given. Linear raws skip the
/// demosaic, other layouts go through rawler's development.
pub fn develop_linear(raw: &RawImage, max_side: Option<usize>) -> Result<Image> {
    if let Some(img) = develop_bayer(raw)? {
        return Ok(fit(img, max_side));
    }
    if let Some(img) = develop_rgb(raw, max_side)? {
        return Ok(fit(img, max_side));
    }
    use ProcessingStep::*;
    let steps = [Rescale, Demosaic, FujiRotate, CropActiveArea, CropDefault];
    // rawler's development panics on layouts it can't demosaic
    let developed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| RawDevelop::new_with(&steps).develop_intermediate(raw)));
    let img = match developed.map_err(|_| anyhow!("the raw decoder can't develop this layout"))?? {
        Intermediate::ThreeColor(px) => Image { w: px.dim().w, h: px.dim().h, c: 3, data: calibrate(raw, &px.data)? },
        Intermediate::FourColor(px) => Image { w: px.dim().w, h: px.dim().h, c: 3, data: calibrate(raw, &px.data)? },
        Intermediate::Monochrome(px) => Image { w: px.dim().w, h: px.dim().h, c: 3, data: px.data.iter().flat_map(|&v| [v; 3]).collect() },
    };
    Ok(fit(img, max_side))
}

/// White balance and camera matrix of demosaiced samples with three or four colors.
fn calibrate<const N: usize>(raw: &RawImage, px: &[[f32; N]]) -> Result<Vec<f32>> {
    let wb = if raw.wb_coeffs[0].is_nan() { [1.0; 4] } else { raw.wb_coeffs };
    let m = camera_to_srgb(raw)?;
    let mut out = vec![0.0; px.len() * 3];
    out.par_chunks_mut(3 * 4096).zip(px.par_chunks(4096)).for_each(|(out, px)| {
        for (o, p) in out.chunks_mut(3).zip(px) {
            let srgb = std::array::from_fn(|i| (0..N).map(|c| m[i][c] * (p[c] * wb[c])).sum());
            o.copy_from_slice(&clip_highlights(&srgb));
        }
    });
    Ok(out)
}

/// Mosaic pixels around a region that its development needs. A sub-mosaic with this margin
/// develops the region exactly like the whole mosaic, and the default crop never starts in RCD's
/// bilinear border.
pub const DEVELOP_MARGIN: usize = 16;

/// RCD on the white-balanced 2x2 Bayer mosaic, then the camera matrix and highlight clipping,
/// cropped to the default crop. `None` for other layouts.
fn develop_bayer(raw: &RawImage) -> Result<Option<Image>> {
    let RawPhotometricInterpretation::Cfa(cfg) = &raw.photometric else {
        return Ok(None);
    };
    if cfg.cfa.width != 2 || cfg.cfa.height != 2 || (0..4).any(|i| cfg.cfa.color_at(i / 2, i % 2) > 2) || raw.fuji_rotation_width.is_some() {
        return Ok(None);
    }
    let m = camera_to_srgb(raw)?;
    let px = pixels_u16(raw)?;
    let rw = raw.width;
    let color: [usize; 4] = std::array::from_fn(|i| cfg.cfa.color_at(i / 2, i % 2));
    let black = raw.blacklevel.as_bayer_array();
    let white = raw.whitelevel.as_bayer_array();
    let wb = if raw.wb_coeffs[0].is_nan() { [1.0; 4] } else { raw.wb_coeffs };
    let wmax = wb[0].max(wb[1]).max(wb[2]);
    let full = |r: rawler::imgop::Rect| (r.p.x, r.p.y, r.p.x + r.d.w, r.p.y + r.d.h);
    let active = raw.active_area.map(full).unwrap_or((0, 0, raw.width, raw.height));
    let (cx0, cy0, cx1, cy1) = raw.crop_area.map(full).unwrap_or(active);
    let x0 = cx0.saturating_sub(DEVELOP_MARGIN).max(active.0) & !1;
    let y0 = cy0.saturating_sub(DEVELOP_MARGIN).max(active.1) & !1;
    let x1 = (cx1 + DEVELOP_MARGIN).min(active.2);
    let y1 = (cy1 + DEVELOP_MARGIN).min(active.3);
    let (w, h) = (x1 - x0, y1 - y0);
    let mut lin = vec![0f32; w * h];
    lin.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let src = &px[(y0 + y) * rw + x0..];
        for (x, o) in row.iter_mut().enumerate() {
            let pos = (y % 2) * 2 + x % 2;
            *o = (src[x] as f32 - black[pos]) / (white[pos] - black[pos]) * wb[color[pos]] / wmax;
        }
    });
    let rgb = rcd(&lin, w, h, color);
    let (ow, oh) = (cx1 - cx0, cy1 - cy0);
    let mut out = Image::new(ow, oh, 3);
    out.data.par_chunks_mut(ow * 3).enumerate().for_each(|(y, row)| {
        let src = &rgb[((cy0 - y0 + y) * w + cx0 - x0) * 3..];
        for (o, p) in row.chunks_mut(3).zip(src.chunks(3)) {
            let cam = [p[0] * wmax, p[1] * wmax, p[2] * wmax];
            let srgb: [f32; 3] = std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2]);
            o.copy_from_slice(&clip_highlights(&srgb));
        }
    });
    Ok(Some(out))
}

/// A LinearRaw image (three samples per pixel) developed like [`develop_bayer`] without the
/// demosaic. With a `max_side` of half its size or less, blocks of pixels are averaged first.
/// `None` for other layouts.
fn develop_rgb(raw: &RawImage, max_side: Option<usize>) -> Result<Option<Image>> {
    if raw.photometric != RawPhotometricInterpretation::LinearRaw || raw.cpp != 3 {
        return Ok(None);
    }
    let px = pixels_u16(raw)?;
    if px.len() < raw.width * raw.height * 3 {
        return Err(anyhow!("the raw has fewer samples than its size needs"));
    }
    let full = |r: rawler::imgop::Rect| (r.p.x, r.p.y, r.p.x + r.d.w, r.p.y + r.d.h);
    let (x0, y0, x1, y1) = raw.crop_area.or(raw.active_area).map(full).unwrap_or((0, 0, raw.width, raw.height));
    let f = max_side.map_or(1, |m| ((x1 - x0).max(y1 - y0) / m.max(1)).max(1));
    let (w, h) = ((x1 - x0) / f, (y1 - y0) / f);
    if w == 0 || h == 0 {
        return Err(anyhow!("the raw's crop is empty"));
    }
    // BlackLevelRepeatDim: three levels per pixel of a pattern that starts at the active area
    let bl = &raw.blacklevel;
    let black = bl.as_vec();
    let white = raw.whitelevel.as_vec();
    let repeat = bl.width.checked_mul(bl.height).and_then(|n| n.checked_mul(3));
    let (bw, bh) = if !black.is_empty() && repeat == Some(black.len()) { (bl.width, bl.height) } else { (1, 1) };
    let (ax, ay) = raw.active_area.map_or((0, 0), |r| (r.p.x, r.p.y));
    let first = |v: &[f32], c: usize, default: f32| v.get(c).or(v.first()).copied().unwrap_or(default);
    let pattern: Vec<[(f32, f32); 3]> = (0..bw * bh)
        .map(|i| {
            std::array::from_fn(|c| {
                let b = if (bw, bh) == (1, 1) { first(&black, c, 0.0) } else { black[i * 3 + c] };
                (b, 1.0 / (first(&white, c, 65535.0) - b).max(1.0))
            })
        })
        .collect();
    let wb = if raw.wb_coeffs[0].is_nan() { [1.0; 4] } else { raw.wb_coeffs }.map(|v| if v.is_finite() && v > 0.0 { v } else { 1.0 });
    let m = camera_to_srgb(raw)?;
    let n = (f * f) as f32;
    let mut out = Image::new(w, h, 3);
    out.data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        for (x, o) in row.chunks_mut(3).enumerate() {
            let mut cam = [0f32; 3];
            for sy in y0 + y * f..y0 + (y + 1) * f {
                for sx in x0 + x * f..x0 + (x + 1) * f {
                    let p = &px[(sy * raw.width + sx) * 3..][..3];
                    let levels = &pattern[(sy.saturating_sub(ay) % bh) * bw + sx.saturating_sub(ax) % bw];
                    for c in 0..3 {
                        cam[c] += (p[c] as f32 - levels[c].0) * levels[c].1;
                    }
                }
            }
            let cam: [f32; 3] = std::array::from_fn(|c| cam[c] / n * wb[c]);
            let srgb: [f32; 3] = std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2]);
            o.copy_from_slice(&clip_highlights(&srgb));
        }
    });
    Ok(Some(out))
}

/// [`develop_linear`] rendered with `look`: sRGB-encoded.
pub fn develop(raw: &RawImage, look: &Look, max_side: Option<usize>) -> Result<Image> {
    let mut img = develop_linear(raw, max_side)?;
    look.apply(&mut img);
    Ok(img)
}

/// The look fitted to the camera's JPEG embedded in `raw`'s file, else the default.
pub fn camera_look(raw: &RawFile) -> Look {
    develop_binned_linear(&raw.image, Some(1024)).ok().and_then(|lin| Look::from_camera(&raw.path, &lin)).unwrap_or_default()
}

/// Camera RGB to linear sRGB, as in the default development. An error for a color matrix that
/// can't be inverted, which would turn every pixel into NaN.
fn camera_to_srgb(raw: &RawImage) -> Result<[[f32; 4]; 3]> {
    use Illuminant::*;
    let order = [D65, A, B, C, D50, D55, D75, Daylight, Flash];
    let mut xyz2cam = [[0.0f32; 3]; 4];
    if let Some((illu, m)) = raw.color_matrix_find_first(order) {
        let m = match (illu, transform_1d::<3, 3>(&m)) {
            (Illuminant::D65, _) | (_, None) => m,
            (_, Some(t)) => adapt_bradford(&illu, &Illuminant::D65, &t).as_flattened().to_vec(),
        };
        for (i, row) in m.chunks(3).take(4).enumerate() {
            xyz2cam[i].copy_from_slice(row);
        }
    } else {
        xyz2cam[..3].copy_from_slice(&[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    }
    let m = pseudo_inverse(normalize(multiply(&xyz2cam, &SRGB_TO_XYZ_D65)));
    if m.iter().flatten().any(|v| !v.is_finite()) {
        return Err(anyhow!("the raw's color matrix can't be inverted"));
    }
    Ok(m)
}

/// [`develop_binned_linear`] rendered with `look`: sRGB-encoded.
pub fn develop_binned(raw: &RawImage, look: &Look, max_side: Option<usize>) -> Result<Image> {
    let mut img = develop_binned_linear(raw, max_side)?;
    look.apply(&mut img);
    Ok(img)
}

/// Fast linear development at half resolution: every 2x2 quad becomes one pixel, no
/// demosaicing. Falls back to [`develop_linear`] for non-Bayer data.
pub fn develop_binned_linear(raw: &RawImage, max_side: Option<usize>) -> Result<Image> {
    let RawPhotometricInterpretation::Cfa(cfg) = &raw.photometric else {
        return develop_linear(raw, max_side);
    };
    if cfg.cfa.width != 2 || cfg.cfa.height != 2 || (0..4).any(|i| cfg.cfa.color_at(i / 2, i % 2) > 2) {
        return develop_linear(raw, max_side);
    }
    let px = pixels_u16(raw)?;
    let color: [usize; 4] = std::array::from_fn(|i| cfg.cfa.color_at(i / 2, i % 2));
    let black = raw.blacklevel.as_bayer_array();
    let white = raw.whitelevel.as_bayer_array();
    let wb = if raw.wb_coeffs[0].is_nan() { [1.0; 4] } else { raw.wb_coeffs };
    let m = camera_to_srgb(raw)?;
    let area = raw.crop_area.or(raw.active_area);
    let (x0, y0, cw, ch) = match area {
        Some(r) => (r.p.x & !1, r.p.y & !1, r.d.w, r.d.h),
        None => (0, 0, raw.width, raw.height),
    };
    let (w, h) = (cw / 2, ch / 2);
    if w == 0 || h == 0 {
        return Err(anyhow!("the raw's crop is empty"));
    }
    let rw = raw.width;
    let mut out = Image::new(w, h, 3);
    out.data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut sum = [0.0f32; 3];
            let mut cnt = [0.0f32; 3];
            for pos in 0..4 {
                let (dx, dy) = (pos % 2, pos / 2);
                let v = px[(y0 + 2 * y + dy) * rw + x0 + 2 * x + dx] as f32;
                let c = color[pos];
                sum[c] += (v - black[pos]) / (white[pos] - black[pos]);
                cnt[c] += 1.0;
            }
            let cam: [f32; 3] = std::array::from_fn(|c| sum[c] / cnt[c].max(1.0) * wb[c]);
            let rgb: [f32; 3] = std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2]);
            row[x * 3..x * 3 + 3].copy_from_slice(&clip_highlights(&rgb));
        }
    });
    Ok(fit(out, max_side))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testraw::{self, BLACK, sample};
    use rawler::imgop::{Dim2, Point, Rect};
    use rawler::rawimage::BlackLevel;

    fn neutral(w: usize, h: usize, v: f32) -> Vec<u16> {
        (0..w * h).flat_map(|_| [sample(v, 0), sample(v, 1), sample(v, 2)]).collect()
    }

    /// Levels and white balance: a neutral subject develops to the same value in every channel.
    #[test]
    fn linear_raws_develop_neutral() {
        let raw = testraw::linear(40, 30, neutral(40, 30, 0.25));
        let img = develop_linear(&raw, None).unwrap();
        assert_eq!((img.w, img.h), (40, 30));
        assert!(img.data.iter().all(|v| (v - 0.25).abs() < 1e-3), "{:?}", &img.data[..6]);
    }

    /// Black levels repeating in a 2x2 pattern from the active area's corner.
    #[test]
    fn black_level_patterns_repeat_from_the_active_area() {
        let (w, h) = (40, 30);
        // the pattern starts at the active area's corner (1, 1)
        let black = |x: usize, y: usize, c: usize| BLACK as f32 + (((y - 1) % 2) * 2 + (x - 1) % 2) as f32 * 40.0 + c as f32;
        let mut data = vec![0u16; w * h * 3];
        for y in 1..h {
            for x in 1..w {
                for c in 0..3 {
                    let b = black(x, y, c);
                    data[(y * w + x) * 3 + c] = (b + 0.5 * (testraw::WHITE as f32 - b) / testraw::WB[c]).round() as u16;
                }
            }
        }
        let mut raw = testraw::linear(w, h, data);
        let levels: Vec<u32> = (0..4).flat_map(|i| (0..3).map(move |c| BLACK + i as u32 * 40 + c)).collect();
        raw.blacklevel = BlackLevel::new(&levels, 2, 2, 3);
        raw.active_area = Some(Rect { p: Point { x: 1, y: 1 }, d: Dim2 { w: w - 1, h: h - 1 } });
        raw.crop_area = raw.active_area;
        let img = develop_linear(&raw, None).unwrap();
        assert_eq!((img.w, img.h), (w - 1, h - 1));
        assert!(img.data.iter().all(|v| (v - 0.5).abs() < 1e-3), "{:?}", &img.data[..6]);
    }

    /// A color matrix that can't be inverted is an error, not an image of NaN.
    #[test]
    fn broken_color_matrices_are_refused() {
        let mut raw = testraw::bayer(40, 30, vec![testraw::sample(0.25, 1); 40 * 30]);
        assert!(develop_linear(&raw, None).unwrap().data.iter().all(|v| v.is_finite()));
        raw.color_matrix.insert(Illuminant::D65, vec![0.0; 9]);
        assert!(develop_linear(&raw, None).is_err());
        assert!(develop_binned_linear(&raw, None).is_err());
        let mut raw = testraw::linear(40, 30, neutral(40, 30, 0.25));
        raw.color_matrix.insert(Illuminant::D65, vec![0.0; 9]);
        assert!(develop_linear(&raw, None).is_err());
    }

    /// No jump at white and none at the end of the fade. Outside it the clip equals rawler's.
    #[test]
    fn highlights_fade_without_an_edge() {
        let colors = [[1.0, 0.82, 0.04], [1.0, 0.1, 0.05], [0.3, 0.2, 1.0], [0.9, 0.4, 1.0], [1.0; 3], [1.0, 0.5, -0.1]];
        for c in colors {
            let at = |max: f32| c.map(|v| v * max);
            for max in [0.2, 0.999, 1.0, 1.0 + HIGHLIGHT_FADE, 2.0, 5.0] {
                assert_eq!(clip_highlights(&at(max)), clip_euclidean_norm_avg(&at(max)));
            }
            for k in 0..800 {
                let (a, b) = (clip_highlights(&at(0.9 + k as f32 * 1e-3)), clip_highlights(&at(0.901 + k as f32 * 1e-3)));
                assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 5e-3), "{c:?} at {}: {a:?} {b:?}", 0.9 + k as f32 * 1e-3);
            }
        }
    }

    /// Every layout ends in the same clip: Bayer, X-Trans through rawler's demosaic, linear raws and
    /// the half-size development.
    #[test]
    fn every_layout_fades_highlights() {
        let xtrans = "GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG";
        let color = [1.2f32, 1.0, 0.1];
        let flat = |cfa: &[u8], n: usize| -> Vec<u16> {
            let c = |x: usize, y: usize| "RGB".find(cfa[(y % n) * n + x % n] as char).unwrap();
            (0..48 * 48).map(|i| (i % 48, i / 48)).map(|(x, y)| sample(color[c(x, y)], c(x, y))).collect()
        };
        let want = clip_highlights(&color);
        assert!((want[2] - clip_euclidean_norm_avg(&color)[2]).abs() > 0.1);
        // XYZ to linear sRGB: camera colors are sRGB
        let matrix = vec![3.2404542, -1.5371385, -0.4985314, -0.969266, 1.8760108, 0.041556, 0.0556434, -0.2040259, 1.0572252];
        let srgb = |mut raw: RawImage| {
            raw.color_matrix.insert(Illuminant::D65, matrix.clone());
            raw
        };
        let bayer = srgb(testraw::bayer(48, 48, flat(b"RGGB", 2)));
        let linear = srgb(testraw::linear(48, 48, (0..48 * 48).flat_map(|_| [0, 1, 2].map(|c| sample(color[c], c))).collect()));
        let images = [
            develop_linear(&bayer, None).unwrap(),
            develop_binned_linear(&bayer, None).unwrap(),
            develop_linear(&linear, None).unwrap(),
            develop_linear(&srgb(testraw::mosaic(48, 48, xtrans, flat(xtrans.as_bytes(), 6))), None).unwrap(),
        ];
        for (i, img) in images.iter().enumerate() {
            let p = img.px(img.w / 2, img.h / 2);
            assert!(p.iter().zip(want).all(|(a, b)| (a - b).abs() < 5e-3), "layout {i}: {p:?}, expected {want:?}");
        }
    }

    #[test]
    fn linear_raws_crop_and_shrink() {
        let mut raw = testraw::linear(400, 300, neutral(400, 300, 0.1));
        raw.crop_area = Some(Rect { p: Point { x: 10, y: 6 }, d: Dim2 { w: 380, h: 280 } });
        let img = develop_linear(&raw, Some(100)).unwrap();
        assert_eq!((img.w, img.h), (100, 74));
        assert!(img.data.iter().all(|v| (v - 0.1).abs() < 1e-3));
    }
}
