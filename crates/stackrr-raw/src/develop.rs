use crate::decode::pixels_u16;
use anyhow::{Result, anyhow};
use rawler::RawImage;
use rawler::imgop::chromatic_adaption::adapt_bradford;
use rawler::imgop::develop::RawDevelop;
use rawler::imgop::matrix::{multiply, normalize, pseudo_inverse, transform_1d};
use rawler::imgop::raw::clip_euclidean_norm_avg;
use rawler::imgop::srgb::srgb_apply_gamma;
use rawler::imgop::xyz::{Illuminant, SRGB_TO_XYZ_D65};
use rawler::rawimage::RawPhotometricInterpretation;
use rayon::prelude::*;
use stackrr_core::Image;
use stackrr_core::resample::{Kernel, fit_within, resize_to};

fn fit(img: Image, max_side: Option<usize>) -> Image {
    match max_side {
        Some(m) if img.w.max(img.h) > m => {
            let (w, h) = fit_within(img.w, img.h, m);
            resize_to(&img, w, h, Kernel::Triangle)
        }
        _ => img,
    }
}

/// Default development (PPG demosaic, white balance, camera matrix, sRGB curve, default crop):
/// sRGB-encoded RGB in sensor orientation, downscaled to `max_side` if given.
pub fn develop(raw: &RawImage, max_side: Option<usize>) -> Result<Image> {
    let dev = RawDevelop::default().develop_intermediate(raw)?;
    let rgb = dev.to_dynamic_image().ok_or_else(|| anyhow!("unsupported raw layout"))?.into_rgb32f();
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    Ok(fit(Image { w, h, c: 3, data: rgb.into_raw() }, max_side))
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

/// Fast development at half resolution: every 2×2 quad becomes one pixel, no demosaicing.
/// Falls back to [`develop`] for non-Bayer data.
pub fn develop_binned(raw: &RawImage, max_side: Option<usize>) -> Result<Image> {
    let RawPhotometricInterpretation::Cfa(cfg) = &raw.photometric else {
        return develop(raw, max_side);
    };
    if cfg.cfa.width != 2 || cfg.cfa.height != 2 || (0..4).any(|i| cfg.cfa.color_at(i / 2, i % 2) > 2) {
        return develop(raw, max_side);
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
            let rgb = clip_euclidean_norm_avg(&rgb);
            for c in 0..3 {
                row[x * 3 + c] = srgb_apply_gamma(rgb[c].clamp(0.0, 1.0));
            }
        }
    });
    Ok(fit(out, max_side))
}
