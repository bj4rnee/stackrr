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
    let steps = [Rescale, Demosaic, FujiRotate, CropActiveArea, WhiteBalance, Calibrate, CropDefault];
    let img = match RawDevelop::new_with(&steps).develop_intermediate(raw)? {
        Intermediate::ThreeColor(px) => Image { w: px.dim().w, h: px.dim().h, c: 3, data: px.flatten() },
        Intermediate::Monochrome(px) => Image { w: px.dim().w, h: px.dim().h, c: 3, data: px.data.iter().flat_map(|&v| [v; 3]).collect() },
        Intermediate::FourColor(_) => return Err(anyhow!("unsupported raw layout")),
    };
    Ok(fit(img, max_side))
}

/// Mosaic pixels around a region that its development needs. A sub-mosaic with this margin
/// develops the region exactly like the whole mosaic, and the default crop never starts in RCD's
/// bilinear border.
pub const DEVELOP_MARGIN: usize = 16;

/// RCD on the white-balanced 2×2 Bayer mosaic, then the camera matrix and rawler's highlight
/// clipping, cropped to the default crop. `None` for other layouts.
fn develop_bayer(raw: &RawImage) -> Result<Option<Image>> {
    let RawPhotometricInterpretation::Cfa(cfg) = &raw.photometric else {
        return Ok(None);
    };
    if cfg.cfa.width != 2 || cfg.cfa.height != 2 || (0..4).any(|i| cfg.cfa.color_at(i / 2, i % 2) > 2) || raw.fuji_rotation_width.is_some() {
        return Ok(None);
    }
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
    let m = camera_to_srgb(raw);
    let (ow, oh) = (cx1 - cx0, cy1 - cy0);
    let mut out = Image::new(ow, oh, 3);
    out.data.par_chunks_mut(ow * 3).enumerate().for_each(|(y, row)| {
        let src = &rgb[((cy0 - y0 + y) * w + cx0 - x0) * 3..];
        for (o, p) in row.chunks_mut(3).zip(src.chunks(3)) {
            let cam = [p[0] * wmax, p[1] * wmax, p[2] * wmax];
            let srgb: [f32; 3] = std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2]);
            o.copy_from_slice(&clip_euclidean_norm_avg(&srgb));
        }
    });
    Ok(Some(out))
}

/// A linear raw (three samples per pixel) developed like [`develop_bayer`] without the demosaic,
/// averaged over blocks for a `max_side` at most half its size. `None` for other layouts.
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
    // black levels may repeat in a pattern from the active area's corner (Samsung: 2×2)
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
    let m = camera_to_srgb(raw);
    if m.iter().flatten().any(|v| !v.is_finite()) {
        return Err(anyhow!("the raw's color matrix can't be inverted"));
    }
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
            o.copy_from_slice(&clip_euclidean_norm_avg(&srgb));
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

/// Camera RGB to linear sRGB, as in the default development.
fn camera_to_srgb(raw: &RawImage) -> [[f32; 4]; 3] {
    let order = [Illuminant::D65, Illuminant::A, Illuminant::D50, Illuminant::D55, Illuminant::D75, Illuminant::Daylight, Illuminant::Flash];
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
    pseudo_inverse(normalize(multiply(&xyz2cam, &SRGB_TO_XYZ_D65)))
}

/// [`develop_binned_linear`] rendered with `look`: sRGB-encoded.
pub fn develop_binned(raw: &RawImage, look: &Look, max_side: Option<usize>) -> Result<Image> {
    let mut img = develop_binned_linear(raw, max_side)?;
    look.apply(&mut img);
    Ok(img)
}

/// Fast linear development at half resolution: every 2×2 quad becomes one pixel, no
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
    let m = camera_to_srgb(raw);
    let area = raw.crop_area.or(raw.active_area);
    let (x0, y0, cw, ch) = match area {
        Some(r) => (r.p.x & !1, r.p.y & !1, r.d.w, r.d.h),
        None => (0, 0, raw.width, raw.height),
    };
    let (w, h) = (cw / 2, ch / 2);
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
            row[x * 3..x * 3 + 3].copy_from_slice(&clip_euclidean_norm_avg(&rgb));
        }
    });
    Ok(fit(out, max_side))
}
