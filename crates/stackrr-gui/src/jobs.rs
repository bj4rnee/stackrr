use crate::display::{self, DisplayTransform};
use crate::raw_edit::RawEdit;
use eframe::egui::{ColorImage, Context};
use stackrr_core::resample::Kernel;
use stackrr_core::{Frame, FrameSource, Image, Image16, Params, Plane16, Prefetch, Progress, Rect, Stage, Transform, Warning, stack};
use stackrr_io::PathSource;
use stackrr_raw::{CfaCodec, Defects, Look, RawFile};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

pub struct Loaded {
    pub size: (usize, usize),
    pub bits: u8,
    pub thumb: ColorImage,
    pub preview: Arc<Frame>,
    pub icc: Option<Vec<u8>>,
    pub captured: Option<String>,
}

pub struct PreviewResult {
    /// The stacked files, for naming frames in warnings.
    pub files: Vec<PathBuf>,
    pub image: Image,
    pub crop: Option<Rect>,
    pub levels: Vec<ColorImage>,
    pub depth: Option<Plane16>,
    pub depth_levels: Option<Vec<ColorImage>>,
    pub elapsed: Duration,
    pub warnings: Vec<Warning>,
    /// Frame transforms at preview size, for 3D view
    pub transforms: Vec<Transform>,
}

pub struct RawRender {
    pub stacked: rawler::RawImage,
    pub first: Arc<RawFile>,
    pub look: Look,
    pub codec: CfaCodec,
    /// The merged CFA planes.
    pub planes: Image16,
    /// The merged RGB as LinearRaw, `None` for the planes merge.
    pub linear: Option<Arc<rawler::RawImage>>,
    pub plane_depth: Option<Plane16>,
    /// Hot and dead pixels fixed in the sources.
    pub defects: Defects,
}

pub struct Rendered {
    pub image: Image16,
    pub depth: Option<Plane16>,
    pub transforms: Vec<Transform>,
    /// Area of the sources the image was cropped to; `None` for raw stacks.
    pub crop: Option<Rect>,
    pub warnings: Vec<Warning>,
    pub raw: Option<RawRender>,
    pub levels: Vec<ColorImage>,
    pub depth_levels: Option<Vec<ColorImage>>,
    pub thumb: ColorImage,
}

pub struct AlignedSource {
    pub image: Image16,
    pub levels: Vec<ColorImage>,
}

pub enum Msg {
    Loaded {
        session: u64,
        /// The session's load the source belongs to: previews are loaded again when their size changes.
        load: u64,
        key: usize,
        result: Result<Box<Loaded>, String>,
    },
    /// Rendering of the raws of a session, fitted to the first raw's camera JPEG.
    Look {
        session: u64,
        look: Look,
    },
    Preview {
        generation: u64,
        result: Result<Box<PreviewResult>, String>,
    },
    Progress {
        id: usize,
        stage: Stage,
        fraction: f32,
    },
    Rendered {
        id: usize,
        result: Result<Box<Rendered>, String>,
        elapsed: Duration,
    },
    Aligned {
        output: usize,
        frame: usize,
        result: Result<Box<AlignedSource>, String>,
    },
    Full {
        session: u64,
        key: usize,
        result: Result<Vec<ColorImage>, String>,
    },
    Saved {
        id: usize,
        output: Option<usize>,
        result: Result<PathBuf, String>,
    },
    Relief {
        id: u64,
        result: Result<Box<crate::view3d::Mesh>, String>,
        elapsed: Duration,
    },
}

/// A save running in the background.
pub struct Saving {
    pub id: usize,
    /// Name of file or folder written.
    pub name: String,
    progress: SaveProgress,
}

impl Saving {
    /// Fraction done, `None` while unknown.
    pub fn progress(&self) -> Option<f32> {
        let v = self.progress.0.load(Ordering::Relaxed);
        (v > 0).then(|| (v - 1) as f32 / 1000.0)
    }
}

/// Lets a save report how far it got.
#[derive(Clone, Default)]
pub struct SaveProgress(Arc<AtomicU32>);

impl SaveProgress {
    pub fn set(&self, fraction: f32) {
        self.0.store(1 + (fraction.clamp(0.0, 1.0) * 1000.0) as u32, Ordering::Relaxed);
    }
}

pub struct RenderJob {
    pub id: usize,
    pub files: Vec<PathBuf>,
    pub raw: bool,
    pub look: Look,
    pub params: Params,
    pub hot_pixels: bool,
    pub raw_merge: stackrr_raw::RawMerge,
    pub icc: Option<Vec<u8>>,
    pub cancel: Cancel,
}

pub struct Jobs {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: Context,
    renders: Sender<RenderJob>,
}

struct RenderProgress {
    id: usize,
    tx: Sender<Msg>,
    ctx: Context,
    cancel: Cancel,
    last: Mutex<Instant>,
}

impl Progress for RenderProgress {
    fn report(&self, stage: Stage, fraction: f32) {
        let mut last = self.last.lock().unwrap();
        if last.elapsed() > Duration::from_millis(50) || fraction >= 1.0 {
            *last = Instant::now();
            let _ = self.tx.send(Msg::Progress { id: self.id, stage, fraction });
            self.ctx.request_repaint();
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

impl Progress for Cancel {
    fn is_cancelled(&self) -> bool {
        Cancel::is_cancelled(self)
    }
}

pub struct ArcSource(pub Vec<Arc<Frame>>);

impl FrameSource for ArcSource {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn load(&self, index: usize) -> stackrr_core::Result<Frame> {
        Ok((*self.0[index]).clone())
    }
}

const THUMB_SIDE: usize = 160;

impl Jobs {
    pub fn new(ctx: Context) -> Self {
        let (tx, rx) = channel();
        let (renders, queue) = channel::<RenderJob>();
        let (wtx, wctx) = (tx.clone(), ctx.clone());
        std::thread::Builder::new()
            .name("render".into())
            .spawn(move || {
                for job in queue {
                    let t0 = Instant::now();
                    let id = job.id;
                    let result = render(job, &wtx, &wctx);
                    let _ = wtx.send(Msg::Rendered { id, result, elapsed: t0.elapsed() });
                    wctx.request_repaint();
                }
            })
            .expect("render thread");
        Self { tx, rx, ctx, renders }
    }

    pub fn poll(&self) -> Vec<Msg> {
        self.rx.try_iter().collect()
    }

    fn spawn(&self, name: &str, f: impl FnOnce(Sender<Msg>) + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                f(tx);
                ctx.request_repaint();
            })
            .expect("worker thread");
    }

    /// Load sources in the background; `files` is indexed by source key.
    pub fn load(&self, session: u64, load: u64, files: Vec<PathBuf>, preview_side: usize, cancel: Cancel) {
        let ctx = self.ctx.clone();
        self.spawn("load", move |tx| {
            use rayon::prelude::*;
            let look = match files.first().filter(|f| stackrr_io::is_raw_path(f)) {
                Some(f) => {
                    let look = stackrr_raw::decode(f).map(|r| stackrr_raw::camera_look(&r)).unwrap_or_default();
                    let _ = tx.send(Msg::Look { session, look });
                    look
                }
                None => Look::default(),
            };
            files.par_iter().enumerate().for_each(|(key, path)| {
                if cancel.is_cancelled() {
                    return;
                }
                let result = load_source(path, preview_side, &look).map(Box::new).map_err(|e| format!("{e:#}"));
                let _ = tx.send(Msg::Loaded { session, load, key, result });
                ctx.request_repaint();
            });
        });
    }

    pub fn preview(
        &self,
        generation: u64,
        frames: Vec<Arc<Frame>>,
        files: Vec<PathBuf>,
        params: Params,
        transform: DisplayTransform,
        cancel: Cancel,
    ) {
        self.spawn("preview", move |tx| {
            let t0 = Instant::now();
            let result = stack(&ArcSource(frames), &params, &cancel);
            let result = match result {
                Err(stackrr_core::Error::Cancelled) => return,
                Err(e) => Err(e.to_string()),
                Ok(out) => {
                    let levels = display::levels(display::color_image(&out.image, &transform), 64);
                    let depth_levels = out.depth.as_ref().map(|d| display::levels(display::depth_image(d), 64));
                    Ok(Box::new(PreviewResult {
                        files,
                        image: out.image,
                        crop: out.crop,
                        levels,
                        depth: out.depth,
                        depth_levels,
                        elapsed: t0.elapsed(),
                        warnings: out.warnings,
                        transforms: out.transforms,
                    }))
                }
            };
            let _ = tx.send(Msg::Preview { generation, result });
        });
    }

    /// Measure the relief of preview frames for the 3D view.
    pub fn relief(&self, id: u64, frames: Vec<Arc<Frame>>, params: Params, cancel: Cancel) {
        self.spawn("relief", move |tx| {
            let t0 = Instant::now();
            let preview_w = frames.first().map_or(1, |f| f.image.w);
            let result = match stackrr_core::relief::relief(&ArcSource(frames), &params, &cancel) {
                Err(stackrr_core::Error::Cancelled) => return,
                Err(e) => Err(e.to_string()),
                Ok(r) => Ok(Box::new(crate::view3d::Mesh::new(id, &r, preview_w))),
            };
            let _ = tx.send(Msg::Relief { id, result, elapsed: t0.elapsed() });
        });
    }

    pub fn render(&self, job: RenderJob) {
        let _ = self.renders.send(job);
    }

    /// Warp a source frame onto an output: colour frames into its pixels, raws into its CFA
    /// planes (`raw`).
    #[allow(clippy::too_many_arguments)]
    pub fn align_source(
        &self,
        output: usize,
        frame: usize,
        path: PathBuf,
        transform: Transform,
        crop: Option<Rect>,
        display: DisplayTransform,
        raw: Option<(Arc<RawEdit>, Defects)>,
    ) {
        self.spawn("align", move |tx| {
            let result = (|| -> anyhow::Result<Box<AlignedSource>> {
                if let Some((edit, defects)) = raw {
                    let mut file = stackrr_raw::decode(&path)?;
                    defects.fix(&mut file.image)?;
                    let image = Image16::from_unit(&stackrr_raw::aligned_planes(&file.image, &edit.codec, &transform)?);
                    let developed = stackrr_raw::develop(&edit.raw(&image, &[(0, 0, image.w, image.h)])?, &edit.look, None)?;
                    let levels = display::levels(display::color_image(&developed.oriented(edit.orientation), &DisplayTransform::default()), 64);
                    return Ok(Box::new(AlignedSource { image, levels }));
                }
                let f = stackrr_io::load_frame(&path)?;
                let warped = stackrr_core::align::warp(&f.image, &transform, Kernel::Cubic);
                let warped = match crop {
                    Some(r) => warped.cropped(r),
                    None => warped,
                };
                let image = Image16::from_unit(&warped);
                let levels = display::levels(display::color_image16(&image, &display), 64);
                Ok(Box::new(AlignedSource { image, levels }))
            })();
            let _ = tx.send(Msg::Aligned { output, frame, result: result.map_err(|e| format!("{e:#}")) });
        });
    }

    pub fn load_full(&self, session: u64, key: usize, path: PathBuf, display: DisplayTransform, look: Look) {
        self.spawn("full", move |tx| {
            let result = (|| -> anyhow::Result<Vec<ColorImage>> {
                let rgb = if stackrr_io::is_raw_path(&path) {
                    let raw = stackrr_raw::decode(&path)?;
                    let img = stackrr_raw::develop(&raw.image, &look, None)?.oriented(raw.orientation());
                    display::color_image(&img, &DisplayTransform::default())
                } else {
                    display::color_image(&stackrr_io::load_frame(&path)?.image, &display)
                };
                Ok(display::levels(rgb, 64))
            })();
            let _ = tx.send(Msg::Full { session, key, result: result.map_err(|e| format!("{e:#}")) });
        });
    }

    /// Run save `id` of `name` in the background; `output` is marked saved when it succeeds.
    pub fn save(
        &self,
        id: usize,
        name: String,
        output: Option<usize>,
        f: impl FnOnce(&SaveProgress) -> anyhow::Result<PathBuf> + Send + 'static,
    ) -> Saving {
        let progress = SaveProgress::default();
        let p = progress.clone();
        self.spawn("save", move |tx| {
            let _ = tx.send(Msg::Saved { id, output, result: f(&p).map_err(|e| format!("{e:#}")) });
        });
        Saving { id, name, progress }
    }
}

fn load_source(path: &std::path::Path, preview_side: usize, look: &Look) -> anyhow::Result<Loaded> {
    use stackrr_core::resample::{fit_within, resize_to};
    if stackrr_io::is_raw_path(path) {
        let raw = stackrr_raw::decode(path)?;
        let o = raw.orientation();
        let img = stackrr_raw::develop_binned(&raw.image, look, Some(preview_side))?.oriented(o);
        let full = raw.image.crop_area.map(|r| (r.d.w, r.d.h)).unwrap_or((raw.image.width, raw.image.height));
        let size = o.display_size(full.0, full.1);
        let (tw, th) = fit_within(img.w, img.h, THUMB_SIDE);
        let thumb = display::color_image(&resize_to(&img, tw, th, Kernel::Triangle), &DisplayTransform::default());
        let captured = stackrr_raw::metadata(&raw).and_then(|m| m.capture_time());
        return Ok(Loaded { size, bits: 16, thumb, preview: Arc::new(Frame::new(img, 16)), icc: None, captured });
    }
    let frame = stackrr_io::load_frame(path)?;
    let icc = stackrr_io::read_icc(path);
    let (w, h) = (frame.image.w, frame.image.h);
    let (pw, ph) = fit_within(w, h, preview_side);
    let small = if (pw, ph) == (w, h) { frame.image } else { resize_to(&frame.image, pw, ph, Kernel::Lanczos3) };
    let (tw, th) = fit_within(pw, ph, THUMB_SIDE);
    let thumb = display::color_image(&resize_to(&small, tw, th, Kernel::Triangle), &DisplayTransform::from_icc(icc.as_deref()));
    let captured = stackrr_io::read_metadata(path).and_then(|m| m.capture_time());
    Ok(Loaded { size: (w, h), bits: frame.bits, thumb, preview: Arc::new(Frame::new(small, frame.bits)), icc, captured })
}

fn render(job: RenderJob, tx: &Sender<Msg>, ctx: &Context) -> Result<Box<Rendered>, String> {
    let progress = RenderProgress { id: job.id, tx: tx.clone(), ctx: ctx.clone(), cancel: job.cancel.clone(), last: Mutex::new(Instant::now()) };
    let result = if job.raw { render_raw(&job, &progress) } else { render_images(&job, &progress) };
    result.map(Box::new).map_err(|e| format!("{e:#}"))
}

fn finish(
    image: Image16,
    depth: Option<Plane16>,
    transforms: Vec<Transform>,
    crop: Option<Rect>,
    warnings: Vec<Warning>,
    raw: Option<RawRender>,
    transform: &DisplayTransform,
) -> Rendered {
    let levels = display::levels(display::color_image16(&image, transform), 64);
    let depth_levels = depth.as_ref().map(|d| display::levels(display::depth_image(d), 64));
    let thumb = display::level_at_most(&levels, THUMB_SIDE * 2).clone();
    Rendered { image, depth, transforms, crop, warnings, raw, levels, depth_levels, thumb }
}

fn render_images(job: &RenderJob, progress: &RenderProgress) -> anyhow::Result<Rendered> {
    let mut params = job.params.clone();
    params.depth_map = true;
    let out = stack(&Prefetch::new(PathSource(job.files.clone()), 3), &params, progress)?;
    let transform = DisplayTransform::from_icc(job.icc.as_deref());
    let crop = out.crop.filter(|_| params.auto_crop);
    Ok(finish(Image16::from_unit(&out.image), out.depth, out.transforms, crop, out.warnings, None, &transform))
}

fn render_raw(job: &RenderJob, progress: &RenderProgress) -> anyhow::Result<Rendered> {
    let params = Params { depth_map: true, warp_kernel: Kernel::Lanczos3, ..job.params.clone() };
    let s = stackrr_raw::stack_raw(job.files.clone(), &params, job.hot_pixels, job.raw_merge, progress)?;
    let rgb = stackrr_raw::develop(&s.raw, &job.look, None)?.oriented(s.first.orientation());
    let raw = RawRender {
        stacked: s.raw,
        first: Arc::new(s.first),
        look: job.look,
        codec: s.codec,
        planes: Image16::from_unit(&s.planes),
        linear: s.linear.map(Arc::new),
        plane_depth: s.plane_depth,
        defects: s.defects,
    };
    Ok(finish(Image16::from_unit(&rgb), s.depth, s.transforms, None, s.warnings, Some(raw), &DisplayTransform::default()))
}
