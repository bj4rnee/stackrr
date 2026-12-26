use crate::animation::save_animation;
use crate::glb::{TexturedMesh, save_glb};
use crate::save::{SaveOptions, save_image, to_u8};
use anyhow::{Result, bail, ensure};
use rayon::prelude::*;
use stackrr_core::model::Mesh;
use stackrr_core::resample::{Kernel, fit_within, resize_to};
use stackrr_core::{Frame, Image, MemSource, Params, Plane16};
use std::path::{Path, PathBuf};

/// Frames decoded at the same time while exporting.
const PARALLEL: usize = 4;
/// Longer side of the frames a model's relief is measured on, the relief's own analysis size.
const RELIEF_SIDE: usize = 900;
/// Longer side of a model's texture.
const TEXTURE_SIDE: usize = 4096;

fn pool() -> Result<rayon::ThreadPool> {
    Ok(rayon::ThreadPoolBuilder::new().num_threads(PARALLEL).build()?)
}

/// Write `n` frames as `<stem>_layer_001.<ext>` and so on into `dir`, with the alpha `alpha(k)` (full
/// resolution, `0..=65535`) where given.
pub fn write_layers(
    dir: &Path,
    stem: &str,
    ext: &str,
    n: usize,
    frame: impl Fn(usize) -> Result<Image> + Sync,
    alpha: impl Fn(usize) -> Option<Plane16> + Sync,
    opts: &SaveOptions,
) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    pool()?.install(|| {
        (0..n)
            .into_par_iter()
            .map(|k| {
                let img = frame(k)?;
                let img = match alpha(k) {
                    Some(a) => {
                        if (a.w, a.h) != (img.w, img.h) {
                            bail!("alpha of layer {} is {}\u{d7}{}, the layer {}\u{d7}{}", k + 1, a.w, a.h, img.w, img.h);
                        }
                        let data = img.data.chunks(3).zip(&a.data).flat_map(|(p, &v)| [p[0], p[1], p[2], v as f32 / 65535.0]).collect();
                        Image { w: img.w, h: img.h, c: 4, data }
                    }
                    None => img,
                };
                let path = dir.join(format!("{stem}_layer_{:03}.{ext}", k + 1));
                save_image(&img, &path, opts)?;
                Ok(path)
            })
            .collect()
    })
}

/// An animation of `n` frames and the result, scaled to fit `side` pixels. WebP, MP4 or GIF by the
/// extension of `path`.
pub fn write_animation(path: &Path, n: usize, frame: impl Fn(usize) -> Result<Image> + Sync, result: &Image, side: usize) -> Result<()> {
    let small = |img: &Image| {
        let (w, h) = fit_within(img.w, img.h, side);
        resize_to(img, w, h, Kernel::Lanczos3)
    };
    let shown = small(result);
    let mut frames: Vec<(Image, u32)> =
        pool()?.install(|| (0..n).into_par_iter().map(|k| frame(k).map(|f| (small(&f), 120))).collect::<Result<_>>())?;
    for (f, _) in &mut frames {
        if (f.w, f.h) != (shown.w, shown.h) {
            *f = resize_to(f, shown.w, shown.h, Kernel::Lanczos3);
        }
    }
    frames.push((shown, 2000));
    save_animation(&frames, path)
}

/// A GLB model of `n` frames aligned and cropped like `result`: their relief with `result` on it.
/// `depth` is height of relief over image width, `near_first` puts first frame in front.
pub fn write_model(path: &Path, n: usize, frame: impl Fn(usize) -> Result<Image> + Sync, result: &Image, depth: f32, near_first: bool) -> Result<()> {
    ensure!(n >= 2, "a 3D model needs at least two frames");
    ensure!(result.c == 3, "a 3D model needs an RGB result");
    // Relief needs only the gray of each frame at the size it is measured at, so long stacks fit in memory
    let gray = |k: usize| -> Result<Frame> {
        let f = frame(k)?;
        let (w, h) = fit_within(f.w, f.h, RELIEF_SIDE);
        let small = resize_to(&f, w, h, Kernel::Lanczos3);
        Ok(Frame::new(Image { w, h, c: 1, data: stackrr_core::energy::gray(&small) }, 16))
    };
    let frames = pool()?.install(|| (0..n).into_par_iter().map(gray).collect::<Result<Vec<_>>>())?;
    let relief = stackrr_core::relief::relief(&MemSource(frames), &Params { align: None, ..Params::default() }, |_| near_first, &())?;
    let m = Mesh::new(&relief).model([1.0, 1.0, 0.0, 0.0], depth, !near_first);
    let (w, h) = fit_within(result.w, result.h, TEXTURE_SIDE);
    let small = ((w, h) != (result.w, result.h)).then(|| resize_to(result, w, h, Kernel::Lanczos3));
    let rgb: Vec<u8> = small.as_ref().unwrap_or(result).data.iter().map(|&v| to_u8(v, true)).collect();
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mesh = TexturedMesh { positions: &m.positions, normals: &m.normals, uvs: &m.uvs, indices: &m.indices, rgb: &rgb, w, h, name: &name };
    save_glb(&mesh, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frame `k` of 4: a fine checkerboard in band `k` of the width, flat gray elsewhere.
    fn band_frame(k: usize) -> Image {
        let (w, h) = (360, 120);
        let mut img = Image::new(w, h, 3);
        for y in 0..h {
            for x in 0..w {
                let v = if x * 4 / w == k { if (x / 2 + y / 2) % 2 == 0 { 0.1 } else { 0.9 } } else { 0.5 };
                img.data[(y * w + x) * 3..][..3].fill(v);
            }
        }
        img
    }

    /// Depth (z) of the vertices of a model in the left and right quarter.
    fn quarters(glb: &[u8]) -> (f32, f32) {
        let u32_at = |i: usize| u32::from_le_bytes(glb[i..i + 4].try_into().unwrap()) as usize;
        let json_len = u32_at(12);
        let doc: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).unwrap();
        let bin = &glb[20 + json_len + 8..];
        let count = doc["accessors"][0]["count"].as_u64().unwrap() as usize;
        let f = |i: usize| f32::from_le_bytes(bin[4 * i..4 * i + 4].try_into().unwrap());
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for v in 0..count {
            let (x, z) = (f(3 * v), f(3 * v + 2));
            if x < -0.25 {
                left.push(z);
            } else if x > 0.25 {
                right.push(z);
            }
        }
        let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
        (mean(&left), mean(&right))
    }

    #[test]
    fn model_puts_each_band_at_the_depth_of_its_sharp_frame() {
        let dir = std::env::temp_dir().join(format!("stackrr-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let result = Image::new(360, 120, 3);
        for near_first in [true, false] {
            let path = dir.join(format!("near-first-{near_first}.glb"));
            write_model(&path, 4, |k| Ok(band_frame(k)), &result, 0.3, near_first).unwrap();
            let (left, right) = quarters(&std::fs::read(&path).unwrap());
            // the relief spans 0.3 of the width, the first frame's band toward the viewer when it is near
            if near_first {
                assert!(left > 0.08 && right < -0.08, "{left} {right}");
            } else {
                assert!(left < -0.08 && right > 0.08, "{left} {right}");
            }
        }
        assert!(write_model(&dir.join("one.glb"), 1, |k| Ok(band_frame(k)), &result, 0.3, true).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
