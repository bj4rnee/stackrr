use anyhow::{Result, bail};
use clap::ValueEnum;
use stackrr_core::depth::{LayerAlpha, layer_alpha};
use stackrr_core::resample::Kernel;
use stackrr_core::resample::resize_to_u16;
use stackrr_core::{Fixes, Image, Limits, Method, Params, Plane16, Prefetch, Progress, Rect, Stage, Transform, Warning, stack};
use stackrr_io::export::{write_animation, write_layers};
use stackrr_io::transforms::{load_transforms, save_transforms};
use stackrr_io::{PathSource, SaveOptions, collect_inputs, is_raw_path, read_icc, read_metadata, save_gray16, save_image};
use stackrr_raw::FrameView;
use stackrr_raw::{DngOut, HotPixels, RawMerge, stack_raw};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, ValueEnum)]
enum MethodArg {
    A,
    B,
    Bl,
    C,
    /// Local-energy pyramid from shinestacker. Smoothing 1 picks single frames,
    /// higher values blend frames of similar sharpness
    D,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum PresetArg {
    /// Reference behavior
    Default,
    /// Every fix enabled
    Fixed,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum FixArg {
    /// Method A: weighted average with weights w^(11 - smoothing) instead of maximum selection
    AWeighted,
    /// Method A: contrast not scaled by the frame's brightness factor
    AContrastUnscaled,
    /// Method C: coarsest level is the mean of all frames
    CBaseAverage,
    /// Method C: clamp weights instead of wrapping at 65536
    CWeightsClamp,
    /// Rec. 709 luma for the focus measure
    Luma,
    /// Method B depth codes span 0..=65535
    DepthFullRange,
    /// A/C depth map smoothed with a guide of matching resolution
    DepthGuide,
    /// Round instead of truncate when writing 8-bit output
    Round8,
    /// Methods A/C: expand 8-bit sources by 257
    Exact8bit,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum AlignArg {
    /// Shift 3 %, rotation 0°, scale 5 %, brightness on
    Gui,
    /// Shift 5 %, rotation 0°, scale 3 %, brightness on
    Cli,
    /// Frames are already registered
    None,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum KernelArg {
    Cubic,
    Lanczos3,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum RawMergeArg {
    /// Demosaic the frames, merge at full resolution, sample back into the mosaic
    Demosaiced,
    /// Merge the four color planes at half resolution (faster, thin detail can break up)
    Planes,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum LayerAlphaArg {
    /// No transparency
    Opaque,
    /// Each layer shows where its frame contributes
    Regions,
    /// Stacked in frame order the layers give the Method B legacy result
    Pyramid,
}

#[derive(clap::Args)]
pub struct Args {
    /// Input images or directories, stacked in file name order
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    /// Output file (.tif, .png, .jpg; .dng for raw stacks)
    #[arg(short, long)]
    output: PathBuf,
    #[arg(short, long, value_enum, default_value = "b")]
    method: MethodArg,
    /// 1 to 50
    #[arg(short, long, default_value_t = 8.0)]
    radius: f64,
    /// 1 to 10
    #[arg(short, long, default_value_t = 4.0)]
    smoothing: f64,
    /// Depth-map feathering, 0 to 10
    #[arg(short, long, default_value_t = 3.0)]
    feathering: f64,
    #[arg(long, value_enum, default_value = "default")]
    preset: PresetArg,
    /// Enable individual fixes (comma separated)
    #[arg(long, value_enum, value_delimiter = ',')]
    fix: Vec<FixArg>,
    #[arg(long, value_enum, default_value = "gui")]
    align: AlignArg,
    /// Alignment limits: horizontal,vertical,rotation,scale,brightness (e.g. 3,3,0,5,1)
    #[arg(long, value_delimiter = ',')]
    align_limits: Option<Vec<f64>>,
    /// Write the depth map (16-bit gray)
    #[arg(long)]
    depth_out: Option<PathBuf>,
    /// Output bit depth, 8 or 16
    #[arg(long, default_value_t = 16)]
    bits: u8,
    /// Write the per-frame transforms (JSON)
    #[arg(long)]
    transforms_out: Option<PathBuf>,
    /// Use these transforms instead of detecting them
    #[arg(long)]
    transforms_in: Option<PathBuf>,
    /// Keep the area not covered by all frames
    #[arg(long)]
    no_autocrop: bool,
    /// Raw stacks: hot-pixel correction as threshold,factor,min_neighbors (the last two optional), e.g. 0.05,4,4
    #[arg(long, value_delimiter = ',')]
    hot_pixels: Option<Vec<f32>>,
    /// Raw stacks: how frames are aligned and merged
    #[arg(long, value_enum, default_value = "demosaiced")]
    raw_merge: RawMergeArg,
    /// Frame warp kernel (default: cubic, lanczos3 for raw stacks)
    #[arg(long, value_enum)]
    warp_kernel: Option<KernelArg>,
    /// Write the aligned frames as layers into this folder (TIFF, PNG with --layer-format png)
    #[arg(long)]
    layers_out: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "pyramid")]
    layer_alpha: LayerAlphaArg,
    /// tif or png
    #[arg(long, default_value = "tif")]
    layer_format: String,
    /// Write an animation of the aligned frames and the result (.webp, or .gif for older viewers)
    #[arg(long)]
    animation_out: Option<PathBuf>,
    /// Longer side of the animation in pixels
    #[arg(long, default_value_t = 1080)]
    animation_side: usize,
}

struct Report {
    last: Mutex<(Option<Stage>, i32)>,
}

impl Progress for Report {
    fn report(&self, stage: Stage, fraction: f32) {
        let pct = (fraction * 100.0) as i32;
        let mut last = self.last.lock().unwrap();
        if *last != (Some(stage), pct) {
            *last = (Some(stage), pct);
            eprint!("\r  {stage:?} {pct:3}%");
            let _ = std::io::stderr().flush();
        }
    }
}

fn fixes(a: &Args) -> Fixes {
    let mut f = if a.preset == PresetArg::Fixed { Fixes::all() } else { Fixes::default() };
    for fix in &a.fix {
        match fix {
            FixArg::AWeighted => f.a_weighted_average = true,
            FixArg::AContrastUnscaled => f.a_contrast_unscaled = true,
            FixArg::CBaseAverage => f.c_base_average = true,
            FixArg::CWeightsClamp => f.c_weights_clamp = true,
            FixArg::Luma => f.luma_grey = true,
            FixArg::DepthFullRange => f.depth_full_range = true,
            FixArg::DepthGuide => f.depth_guide_registered = true,
            FixArg::Round8 => f.round_8bit = true,
            FixArg::Exact8bit => f.exact_8bit = true,
        }
    }
    f
}

fn params(a: &Args) -> Params {
    let align = match (&a.align_limits, a.align) {
        (Some(v), _) => Some(Limits { horizontal: v[0], vertical: v[1], rotation: v[2], scale: v[3], brightness: v[4] != 0.0 }),
        (None, AlignArg::Gui) => Some(Limits::gui_default()),
        (None, AlignArg::Cli) => Some(Limits::cli_default()),
        (None, AlignArg::None) => None,
    };
    Params {
        method: match a.method {
            MethodArg::A => Method::A,
            MethodArg::B => Method::B,
            MethodArg::Bl => Method::BLegacy,
            MethodArg::C => Method::C,
            MethodArg::D => Method::D,
        },
        radius: a.radius,
        smoothing: a.smoothing,
        feathering: a.feathering,
        fixes: fixes(a),
        depth_map: a.depth_out.is_some() || (a.layers_out.is_some() && a.layer_alpha != LayerAlphaArg::Opaque),
        align,
        auto_crop: !a.no_autocrop,
        warp_kernel: match a.warp_kernel {
            Some(KernelArg::Lanczos3) => Kernel::Lanczos3,
            _ => Kernel::Cubic,
        },
        transforms: None,
    }
}

fn report(crop: Option<Rect>, warnings: &[Warning], files: &[PathBuf]) {
    eprintln!();
    if let Some(r) = crop {
        eprintln!("  area covered by all frames: ({}, {}) to ({}, {})", r.x1, r.y1, r.x2, r.y2);
    }
    for w in warnings {
        match w {
            Warning::BrightnessDeviation(d) => eprintln!("  warning: brightness varies by {:.0} %", d * 100.0),
            Warning::AbnormalMagnification(k) => {
                let name = files.get(*k).and_then(|f| f.file_name()).map(|n| n.to_string_lossy()).unwrap_or_default();
                eprintln!("  warning: the magnification jumps at {name}, the frames may be out of focus order")
            }
            Warning::WrappedWeights(n) => eprintln!("  note: {n} Method C weights wrapped"),
        }
    }
}

fn software() -> String {
    format!("stackrr {}", env!("CARGO_PKG_VERSION"))
}

pub fn run(a: Args) -> Result<()> {
    if !(1.0..=50.0).contains(&a.radius) || !(1.0..=10.0).contains(&a.smoothing) || !(0.0..=10.0).contains(&a.feathering) {
        eprintln!("warning: parameters outside the usual ranges (radius 1 to 50, smoothing 1 to 10, feathering 0 to 10)");
    }
    if a.bits != 8 && a.bits != 16 {
        bail!("--bits must be 8 or 16");
    }
    if a.align_limits.as_ref().is_some_and(|v| v.len() != 5) {
        bail!("--align-limits takes five values: horizontal,vertical,rotation,scale,brightness");
    }
    let mut p = params(&a);
    let files = collect_inputs(&a.inputs)?;
    if let Some(t) = &a.transforms_in {
        let tf = load_transforms(t)?;
        if tf.frames.len() != files.len() {
            bail!("{}: {} transforms for {} frames", t.display(), tf.frames.len(), files.len());
        }
        for (name, stored) in tf.mismatches(&files) {
            eprintln!("  note: transform for {name} was saved for {stored}");
        }
        p.transforms = Some(tf.transforms());
    }
    let n_raw = files.iter().filter(|f| is_raw_path(f)).count();
    if n_raw > 0 && n_raw != files.len() {
        bail!("mixed raw and non-raw inputs");
    }
    eprintln!("{} frames, method {} R{} S{} F{}", files.len(), p.method.short(), p.radius, p.smoothing, p.feathering);
    let t0 = Instant::now();
    let progress = Report { last: Mutex::new((None, -1)) };
    if n_raw > 0 {
        run_raw(&a, files, p, &progress)?;
    } else {
        let icc = read_icc(&files[0]);
        let metadata = read_metadata(&files[0]);
        let out = stack(&Prefetch::new(PathSource(files.clone()), 3), &p, &progress)?;
        report(out.crop, &out.warnings, &files);
        write_transforms(&a, &files, &out.transforms)?;
        let software = software();
        let opts =
            SaveOptions { bits: a.bits, round8: p.fixes.round_8bit, icc: icc.as_deref(), metadata: metadata.as_ref(), software: Some(&software) };
        save_image(&out.image, &a.output, &opts)?;
        if let (Some(path), Some(d)) = (&a.depth_out, &out.depth) {
            save_gray16(d, path)?;
        }
        let view = FrameView::Images { crop: out.crop.filter(|_| p.auto_crop) };
        export_frames(&a, &files, &view, &out.transforms, out.depth.as_ref(), &out.image, &p, &opts)?;
    }
    eprintln!("done in {:.1} s: {}", t0.elapsed().as_secs_f64(), a.output.display());
    Ok(())
}

fn run_raw(a: &Args, files: Vec<PathBuf>, mut p: Params, progress: &Report) -> Result<()> {
    let hot = a.hot_pixels.as_ref().map(|v| {
        let d = HotPixels::default();
        HotPixels {
            threshold: v.first().copied().unwrap_or(d.threshold),
            factor: v.get(1).copied().unwrap_or(d.factor),
            min_neighbours: v.get(2).map(|&x| x as usize).unwrap_or(d.min_neighbours),
        }
    });
    if a.warp_kernel.is_none() {
        p.warp_kernel = Kernel::Lanczos3;
    }
    let desc = format!("Stacked from {} images, method {} R{} S{}", files.len(), p.method.short(), p.radius, p.smoothing);
    let merge = match a.raw_merge {
        RawMergeArg::Demosaiced => RawMerge::Demosaiced,
        RawMergeArg::Planes => RawMerge::Planes,
    };
    let s = stack_raw(files.clone(), &p, hot, merge, progress)?;
    report(s.crop, &s.warnings, &files);
    write_transforms(a, &files, &s.transforms)?;
    let look = stackrr_raw::camera_look(&s.first);
    let metadata = stackrr_raw::metadata(&s.first);
    let software = software();
    let opts = SaveOptions { bits: a.bits, round8: true, metadata: metadata.as_ref(), software: Some(&software), ..Default::default() };
    let developed = || -> Result<Image> { Ok(stackrr_raw::develop(&s.raw, &look, None)?.oriented(s.first.orientation())) };
    if is_dng(&a.output) {
        let dout = DngOut { source: &s.first, look, software: software.clone(), copy_raw_tags: true, description: Some(desc) };
        stackrr_raw::write_cfa_dng(&a.output, &s.raw, &dout)?;
    } else {
        save_image(&developed()?, &a.output, &opts)?;
    }
    if let (Some(path), Some(d)) = (&a.depth_out, &s.depth) {
        save_gray16(d, path)?;
    }
    if a.layers_out.is_some() || a.animation_out.is_some() {
        let view = FrameView::Raw { codec: &s.codec, hot_pixels: hot, stacked: &s.raw, look, orientation: s.first.orientation() };
        export_frames(a, &files, &view, &s.transforms, s.depth.as_ref(), &developed()?, &p, &opts)?;
    }
    Ok(())
}

/// Layers and animation of the aligned frames, as requested.
#[allow(clippy::too_many_arguments)]
fn export_frames(
    a: &Args,
    files: &[PathBuf],
    view: &FrameView,
    transforms: &[Transform],
    depth: Option<&Plane16>,
    result: &Image,
    p: &Params,
    opts: &SaveOptions,
) -> Result<()> {
    let n = files.len();
    let frame = |k: usize| view.frame(&files[k], &transforms.get(k).copied().unwrap_or_else(Transform::zero));
    if let Some(dir) = &a.layers_out {
        let mode = match a.layer_alpha {
            LayerAlphaArg::Opaque => LayerAlpha::Opaque,
            LayerAlphaArg::Regions => LayerAlpha::Regions,
            LayerAlphaArg::Pyramid => LayerAlpha::Pyramid,
        };
        let depth =
            depth.map(|d| if (d.w, d.h) == (result.w, result.h) { d.clone() } else { resize_to_u16(d, result.w, result.h, Kernel::Triangle) });
        let alpha = |k: usize| depth.as_ref().and_then(|d| layer_alpha(d, p.method, &p.fixes, k, n, mode));
        let stem = a.output.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "stack".into());
        let written = write_layers(dir, &stem, &a.layer_format, n, frame, alpha, opts)?;
        eprintln!("  {} layers in {}", written.len(), dir.display());
    }
    if let Some(path) = &a.animation_out {
        write_animation(path, n, frame, result, a.animation_side)?;
        eprintln!("  animation: {}", path.display());
    }
    Ok(())
}

fn is_dng(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))
}

fn write_transforms(a: &Args, files: &[PathBuf], transforms: &[Transform]) -> Result<()> {
    if let Some(p) = &a.transforms_out {
        if transforms.is_empty() {
            bail!("--transforms-out: no alignment was computed");
        }
        save_transforms(p, files, transforms)?;
    }
    Ok(())
}
