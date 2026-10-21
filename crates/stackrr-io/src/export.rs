use crate::animation::save_animation;
use crate::save::{SaveOptions, save_image};
use anyhow::{Result, bail};
use rayon::prelude::*;
use stackrr_core::resample::{Kernel, fit_within, resize_to};
use stackrr_core::{Image, Plane16};
use std::path::{Path, PathBuf};

/// Frames decoded at the same time while exporting.
const PARALLEL: usize = 4;

fn pool() -> Result<rayon::ThreadPool> {
    Ok(rayon::ThreadPoolBuilder::new().num_threads(PARALLEL).build()?)
}

/// Write `n` frames as `<stem>_layer_001.<ext>`… into `dir`, with the alpha `alpha(k)` (full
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
                            bail!("alpha of layer {} is {}×{}, the layer {}×{}", k + 1, a.w, a.h, img.w, img.h);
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

/// An animation of `n` frames and the result, scaled to fit `side` pixels; WebP or GIF by the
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
