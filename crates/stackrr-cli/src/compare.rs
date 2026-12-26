use anyhow::{Result, bail};
use stackrr_core::Image;
use stackrr_io::{SaveOptions, load_frame, save_image};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    a: PathBuf,
    b: PathBuf,
    /// Ignore this many pixels at every border
    #[arg(long, default_value_t = 0)]
    crop: usize,
    /// Write |a - b| * gain as an image
    #[arg(long)]
    diff: Option<PathBuf>,
    #[arg(long, default_value_t = 8.0)]
    gain: f32,
}

pub fn run(a: Args) -> Result<()> {
    let x = load_frame(&a.a)?.image;
    let y = load_frame(&a.b)?.image;
    let (w, h) = (x.w.min(y.w), x.h.min(y.h));
    if (x.w, x.h) != (y.w, y.h) {
        eprintln!("note: sizes differ ({}\u{d7}{} vs {}\u{d7}{}), comparing the top-left {w}\u{d7}{h}", x.w, x.h, y.w, y.h);
    }
    if 2 * a.crop >= w || 2 * a.crop >= h {
        bail!("crop too large");
    }
    let mut d = Image::new(w, h, 3);
    let (mut sum, mut sum2, mut max, mut n) = (0f64, 0f64, 0f32, 0usize);
    for yy in 0..h {
        for xx in 0..w {
            let (pa, pb) = (x.px(xx, yy), y.px(xx, yy));
            let inside = xx >= a.crop && yy >= a.crop && xx < w - a.crop && yy < h - a.crop;
            for c in 0..3 {
                let e = (pa[c] - pb[c]).abs() * 255.0;
                d.data[(yy * w + xx) * 3 + c] = (e * a.gain / 255.0).min(1.0);
                if inside {
                    sum += e as f64;
                    sum2 += (e * e) as f64;
                    max = max.max(e);
                    n += 1;
                }
            }
        }
    }
    let rmse = (sum2 / n as f64).sqrt();
    let psnr = if rmse > 0.0 { 20.0 * (255.0 / rmse).log10() } else { f64::INFINITY };
    println!("MAE {:.3} | RMSE {rmse:.3} | PSNR {psnr:.2} dB | max {max:.1} (8-bit units, {n} samples)", sum / n as f64);
    if let Some(p) = a.diff {
        save_image(&d, &p, &SaveOptions { bits: 8, round8: true, ..Default::default() })?;
    }
    Ok(())
}
