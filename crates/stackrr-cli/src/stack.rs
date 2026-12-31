use anyhow::{Result, bail};
use clap::ValueEnum;
use stackrr_core::depth::{LayerAlpha, layer_alpha};
use stackrr_core::resample::Kernel;
use stackrr_core::resample::resize_to_u16;
use stackrr_core::{Fixes, Image, Image16, Limits, Method, Params, Plane16, Prefetch, Progress, Rect, Stage, Transform, Warning, stack};
use stackrr_io::export::{write_animation, write_layers, write_model};
use stackrr_io::transforms::{load_transforms, save_transforms};
use stackrr_io::{SaveOptions, collect_inputs, is_raw_path, read_icc, read_metadata, save_gray16, save_image};
use stackrr_raw::{Decoder, DngOut, FileSource, FrameView, Look, RawMerge, RawStack, crop_rect, stack_raw};
use std::io::{IsTerminal, Write};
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
    /// stackrr's corrections: rounded 8-bit output, exact 8-bit input, Method C with the mean of
    /// all frames as base level, clamped weights and colors limited to those of the frames, depth
    /// maps smoothed with a registered guide, alignment refined below the search grid's steps, hot
    /// and dead pixels of raws fixed
    Default,
    /// The reference stacker's behavior without these corrections and with its alignment limits
    /// (no rotation), for regression checks
    Reference,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum AlignArg {
    /// Shift 3 %, rotation 1°, scale 10 %, brightness on (the default)
    Standard,
    /// Shift 3 %, rotation 0°, scale 5 %, brightness on (the default of --preset reference)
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
enum DngArg {
    /// The sensor's color mosaic. Raw editors demosaic, denoise and correct it as usual
    Mosaic,
    /// Demosaiced camera colors. Keeps more fine detail (and some raw viewers show it more accurately)
    Linear,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum NearArg {
    /// From focus distance in the files, else guessed from magnification change
    Auto,
    /// The first frame is focused nearest
    First,
    /// The last frame is focused nearest
    Last,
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
    #[arg(long, value_enum)]
    align: Option<AlignArg>,
    /// Alignment limits: horizontal,vertical,rotation,scale,brightness (e.g. 3,3,0,5,1)
    #[arg(long, value_delimiter = ',')]
    align_limits: Option<Vec<f64>>,
    /// Write the depth map (16-bit gray .tif or .png, half resolution for raw stacks)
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
    /// Methods C and D, experimental: broad tones near edges from the frame where the edge is sharp. Can reduce halos, results vary
    #[arg(long)]
    halo_reduction: bool,
    /// Raw stacks: keep hot and dead pixels (samples that stand out from their neighbors in every frame)
    #[arg(long)]
    no_hot_pixels: bool,
    /// Raw stacks: how frames are aligned and merged
    #[arg(long, value_enum, default_value = "demosaiced")]
    raw_merge: RawMergeArg,
    /// Raw stacks: what a .dng output holds
    #[arg(long, value_enum, default_value = "mosaic")]
    dng: DngArg,
    /// Convert raws that are unsupported with the installed Adobe DNG Converter
    #[arg(long, value_name = "PATH", num_args = 0..=1, require_equals = true, hide = cfg!(not(any(target_os = "macos", windows))))]
    adobe_dng_converter: Option<Option<PathBuf>>,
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
    /// Write an animation of the aligned frames and the result (.webp, .mp4, or .gif)
    #[arg(long)]
    animation_out: Option<PathBuf>,
    /// Show the frames of the animation as shot
    #[arg(long)]
    animation_unaligned: bool,
    /// Longer side of the animation in pixels
    #[arg(long, default_value_t = 1080)]
    animation_side: usize,
    /// Write the relief with the result on it as a 3D model (.glb)
    #[arg(long)]
    glb_out: Option<PathBuf>,
    /// Height of the model's relief in % of the image width, 0 to 100
    #[arg(long, default_value_t = 30.0)]
    glb_depth: f64,
    /// The end of the stack focused nearest. Set it when the relief is inside out
    #[arg(long, value_enum, default_value = "auto")]
    glb_near: NearArg,
}

/// Progress on stderr: one line redrawn in place on a terminal and
/// a line per stage in logs and scripts.
struct Report {
    tty: bool,
    last: Mutex<(Option<Stage>, i32)>,
}

impl Report {
    fn new() -> Self {
        Self { tty: std::io::stderr().is_terminal(), last: Mutex::new((None, -1)) }
    }

    /// End line a terminal shows progress on
    fn end(&self) {
        let mut last = self.last.lock().unwrap();
        if self.tty && last.0.is_some() {
            eprintln!();
        }
        *last = (None, -1);
    }
}

impl Progress for Report {
    fn report(&self, stage: Stage, fraction: f32) {
        let pct = (fraction * 100.0) as i32;
        let mut last = self.last.lock().unwrap();
        if self.tty && *last != (Some(stage), pct) {
            *last = (Some(stage), pct);
            eprint!("\r  {:<8} {pct:3}%", format!("{stage:?}"));
            let _ = std::io::stderr().flush();
        } else if !self.tty && last.0 != Some(stage) {
            *last = (Some(stage), pct);
            eprintln!("  {stage:?}");
        }
    }
}

fn params(a: &Args) -> Params {
    let reference = a.preset == PresetArg::Reference;
    let align = match (&a.align_limits, a.align.unwrap_or(if reference { AlignArg::Gui } else { AlignArg::Standard })) {
        (Some(v), _) => Some(Limits { horizontal: v[0], vertical: v[1], rotation: v[2], scale: v[3], brightness: v[4] != 0.0 }),
        (None, AlignArg::Standard) => Some(Limits::default()),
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
        fixes: if reference { Fixes::reference() } else { Fixes::default() },
        depth_map: a.depth_out.is_some() || (a.layers_out.is_some() && a.layer_alpha != LayerAlphaArg::Opaque),
        align,
        auto_crop: !a.no_autocrop,
        warp_kernel: match a.warp_kernel {
            Some(KernelArg::Lanczos3) => Kernel::Lanczos3,
            _ => Kernel::Cubic,
        },
        transforms: None,
        halo_reduction: a.halo_reduction && matches!(a.method, MethodArg::C | MethodArg::D),
    }
}

/// What the stack found: `area` in pixels of the result + warnings.
fn report(progress: &Report, area: Option<Rect>, warnings: &[Warning], files: &[PathBuf]) {
    progress.end();
    if let Some(r) = area {
        eprintln!("  area covered by all frames: {} \u{d7} {} at ({}, {})", r.width(), r.height(), r.x1, r.y1);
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
    for (name, v, lo, hi) in [
        ("radius", a.radius, 1.0, 50.0),
        ("smoothing", a.smoothing, 1.0, 10.0),
        ("feathering", a.feathering, 0.0, 10.0),
        ("glb-depth", a.glb_depth, 0.0, 100.0),
    ] {
        if !(lo..=hi).contains(&v) {
            bail!("--{name} {v} is outside {lo} to {hi}");
        }
    }
    if a.bits != 8 && a.bits != 16 {
        bail!("--bits must be 8 or 16");
    }
    if a.align_limits.as_ref().is_some_and(|v| v.len() != 5) {
        bail!("--align-limits takes five values: horizontal,vertical,rotation,scale,brightness");
    }
    let mut p = params(&a);
    let files = unique(collect_inputs(&a.inputs)?);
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
    let raw = n_raw > 0 && !stackrr_raw::linear_dngs(&files)?;
    check_outputs(&a, &files, raw)?;
    let n = files.len();
    eprintln!("{n} frame{}, method {} R{} S{} F{}", if n == 1 { "" } else { "s" }, p.method.short(), p.radius, p.smoothing, p.feathering);
    let t0 = Instant::now();
    let progress = Report::new();
    let decoder = a.adobe_dng_converter.clone().map_or_else(Decoder::default, Decoder::with_adobe);
    decoder.prepare(&files, &progress)?;
    if raw {
        run_raw(&a, files, p, &decoder, &progress)?;
    } else {
        // linear DNGs develop to sRGB like other raws
        let (icc, look) = match n_raw {
            0 => (read_icc(&files[0]), Look::default()),
            _ => (None, decoder.decode(&files[0]).map(|r| stackrr_raw::camera_look(&r)).unwrap_or_default()),
        };
        let metadata = read_metadata(&files[0]);
        let out = stack(&Prefetch::new(FileSource::new(files.clone(), look, decoder.clone()), 3), &p, &progress)?;
        report(&progress, out.crop, &out.warnings, &files);
        write_transforms(&a, &files, &out.transforms)?;
        let software = software();
        let opts =
            SaveOptions { bits: a.bits, round8: p.fixes.round_8bit, icc: icc.as_deref(), metadata: metadata.as_ref(), software: Some(&software) };
        save_image(&out.image, &a.output, &opts)?;
        if let (Some(path), Some(d)) = (&a.depth_out, &out.depth) {
            save_gray16(d, path)?;
        }
        let view = FrameView::Images { crop: out.crop.filter(|_| p.auto_crop), look };
        export_frames(&a, &files, &view, &out.transforms, out.depth.as_ref(), &out.image, &p, &opts, &decoder)?;
    }
    eprintln!("done in {:.1} s: {}", t0.elapsed().as_secs_f64(), a.output.display());
    Ok(())
}

fn run_raw(a: &Args, files: Vec<PathBuf>, mut p: Params, decoder: &Decoder, progress: &Report) -> Result<()> {
    let hot = !a.no_hot_pixels && a.preset != PresetArg::Reference;
    if a.warp_kernel.is_none() {
        p.warp_kernel = Kernel::Lanczos3;
    }
    let desc = format!("Stacked from {} images, method {} R{} S{}", files.len(), p.method.short(), p.radius, p.smoothing);
    let merge = match a.raw_merge {
        RawMergeArg::Demosaiced => RawMerge::Demosaiced,
        RawMergeArg::Planes => RawMerge::Planes,
    };
    let s = stack_raw(files.clone(), &p, hot, merge, decoder, progress)?;
    report(progress, raw_area(&s), &s.warnings, &files);
    if !s.defects.is_empty() {
        eprintln!("  hot and dead pixels fixed: {}", s.defects.len());
    }
    write_transforms(a, &files, &s.transforms)?;
    let look = stackrr_raw::camera_look(&s.first);
    let metadata = stackrr_raw::metadata(&s.first);
    let software = software();
    let opts = SaveOptions { bits: a.bits, round8: p.fixes.round_8bit, metadata: metadata.as_ref(), software: Some(&software), ..Default::default() };
    let developed = || -> Result<Image> { Ok(stackrr_raw::develop(&s.raw, &look, None)?.oriented(s.first.orientation())) };
    if is_dng(&a.output) {
        let linear = a.dng == DngArg::Linear;
        let dout = DngOut { source: &s.first, look, software: software.clone(), copy_raw_tags: !linear, description: Some(desc) };
        if linear {
            let lin = s.linear.clone().unwrap_or_else(|| stackrr_raw::linear_from_planes(&s.raw, &Image16::from_unit(&s.planes), &s.codec));
            stackrr_raw::write_cfa_dng(&a.output, &lin, &dout)?;
        } else {
            stackrr_raw::write_cfa_dng(&a.output, &s.raw, &dout)?;
        }
    } else {
        save_image(&developed()?, &a.output, &opts)?;
    }
    if let (Some(path), Some(d)) = (&a.depth_out, &s.depth) {
        save_gray16(d, path)?;
    }
    if a.layers_out.is_some() || a.animation_out.is_some() || a.glb_out.is_some() {
        let view = FrameView::Raw { codec: &s.codec, defects: &s.defects, stacked: &s.raw, look, orientation: s.first.orientation() };
        export_frames(a, &files, &view, &s.transforms, s.depth.as_ref(), &developed()?, &p, &opts, decoder)?;
    }
    Ok(())
}

/// Layers, animation and 3D model of the aligned frames, as requested.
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
    decoder: &Decoder,
) -> Result<()> {
    let n = files.len();
    let frame = |k: usize| view.frame(&files[k], &transforms.get(k).copied().unwrap_or_else(Transform::zero), decoder);
    if let Some(dir) = &a.layers_out {
        let mode = match a.layer_alpha {
            LayerAlphaArg::Opaque => LayerAlpha::Opaque,
            LayerAlphaArg::Regions => LayerAlpha::Regions,
            LayerAlphaArg::Pyramid => LayerAlpha::Pyramid,
        };
        let depth =
            depth.map(|d| if (d.w, d.h) == (result.w, result.h) { d.clone() } else { resize_to_u16(d, result.w, result.h, Kernel::Triangle) });
        let alpha = |k: usize| depth.as_ref().and_then(|d| layer_alpha(d, p.method, k, n, mode));
        let stem = a.output.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "stack".into());
        let written = write_layers(dir, &stem, &a.layer_format, n, frame, alpha, opts)?;
        eprintln!("  {} layers in {}", written.len(), dir.display());
    }
    if let Some(path) = &a.animation_out {
        if a.animation_unaligned {
            write_animation(path, n, |k| view.frame(&files[k], &Transform::zero(), decoder), result, a.animation_side)?;
        } else {
            write_animation(path, n, frame, result, a.animation_side)?;
        }
        eprintln!("  animation: {}", path.display());
    }
    if let Some(path) = &a.glb_out {
        let near_first = match a.glb_near {
            NearArg::Auto => stackrr_app::card::meta::near_first(files).unwrap_or_else(|| stackrr_core::relief::near_first(transforms)),
            NearArg::First => true,
            NearArg::Last => false,
        };
        write_model(path, n, frame, result, a.glb_depth as f32 / 100.0, near_first)?;
        eprintln!("  3D model: {}", path.display());
    }
    Ok(())
}

fn is_dng(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))
}

/// `files` without repeats: a file given twice, or given and in a folder given, is stacked once (Issue #5)
fn unique(files: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    files
        .into_iter()
        .filter(|f| {
            let first = seen.insert(f.canonicalize().unwrap_or_else(|_| f.clone()));
            if !first {
                eprintln!("  note: {} is given more than once, stacked once", f.display());
            }
            first
        })
        .collect()
}

/// Refuse before loading what would fail after the stack (output format, missing folder) or
/// overwrite an input frame.
fn check_outputs(a: &Args, files: &[PathBuf], raw: bool) -> Result<()> {
    let ext = |p: &Path| p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext(&a.output).as_str() {
        "tif" | "tiff" | "png" | "jpg" | "jpeg" => {}
        "dng" if raw => {}
        "dng" => bail!("{}: DNG needs raws with a color mosaic, write .tif, .png or .jpg", a.output.display()),
        _ => bail!("{}: unsupported output format, write .tif, .png, .jpg{}", a.output.display(), if raw { " or .dng" } else { "" }),
    }
    if let Some(d) = &a.depth_out
        && !matches!(ext(d).as_str(), "tif" | "tiff" | "png")
    {
        bail!("--depth-out {}: write .tif or .png", d.display());
    }
    if let Some(an) = &a.animation_out
        && !matches!(ext(an).as_str(), "webp" | "mp4" | "gif")
    {
        bail!("--animation-out {}: write .webp, .mp4 or .gif", an.display());
    }
    if let Some(m) = &a.glb_out
        && ext(m) != "glb"
    {
        bail!("--glb-out {}: write .glb", m.display());
    }
    if a.layers_out.is_some() && !matches!(a.layer_format.as_str(), "tif" | "png") {
        bail!("--layer-format {}: tif or png", a.layer_format);
    }
    let sources: Vec<PathBuf> = files.iter().filter_map(|f| f.canonicalize().ok()).collect();
    for p in [Some(&a.output), a.depth_out.as_ref(), a.transforms_out.as_ref(), a.animation_out.as_ref(), a.glb_out.as_ref()].into_iter().flatten() {
        let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if !dir.is_dir() {
            bail!("{}: the folder {} does not exist", p.display(), dir.display());
        }
        if p.canonicalize().is_ok_and(|c| sources.contains(&c)) {
            bail!("{} is one of the input frames, write to another file", p.display());
        }
    }
    Ok(())
}

/// Area covered by all frames of a raw stack in result pixels: full resolution, from camera
/// crop on, turned like the photo (Issue #5).
fn raw_area(s: &RawStack) -> Option<Rect> {
    let c = s.crop?;
    let cam = crop_rect(&s.first.image);
    let r = Rect {
        x1: (2 * c.x1).max(cam.x1) - cam.x1,
        y1: (2 * c.y1).max(cam.y1) - cam.y1,
        x2: (2 * c.x2).min(cam.x2) - cam.x1,
        y2: (2 * c.y2).min(cam.y2) - cam.y1,
    };
    let (w, h) = (cam.width() as f32, cam.height() as f32);
    let o = s.first.orientation();
    let (ax, ay) = o.display_point(r.x1 as f32, r.y1 as f32, w, h);
    let (bx, by) = o.display_point(r.x2 as f32, r.y2 as f32, w, h);
    Some(Rect { x1: ax.min(bx) as i32, y1: ay.min(by) as i32, x2: ax.max(bx) as i32, y2: ay.max(by) as i32 })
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
