use crate::display::{self, DisplayTransform};
use crate::raw_edit::RawEdit;
use crate::update::Release;
use eframe::egui::{ColorImage, Context};
pub use stackrr_app::sources::ArcSource;
use stackrr_core::resample::Kernel;
use stackrr_core::{Frame, Image, Params, Plane16, Progress, Rect, Stage, Transform, Warning, stack};
use stackrr_raw::{Decoder, Defects, Look};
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

    pub fn is_canceled(&self) -> bool {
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

/// A finished render and what the display needs of it.
pub struct Rendered {
    pub result: stackrr_app::render::Rendered,
    pub levels: Vec<ColorImage>,
    pub depth_levels: Option<Vec<ColorImage>>,
    pub thumb: ColorImage,
}

pub struct AlignedSource {
    pub image: stackrr_core::Image16,
    pub levels: Vec<ColorImage>,
}

pub enum Msg {
    Loaded {
        session: u64,
        /// Load count of the session when the request was made. A new preview size starts a new load, so
        /// results of older loads are dropped.
        load: u64,
        key: usize,
        result: Result<Box<Loaded>, Unread>,
    },
    /// Fraction of the raws of a load converted to DNGs.
    Converting {
        session: u64,
        load: u64,
        fraction: f32,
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
    /// Newer release if there is one.
    Update(Result<Option<Release>, String>),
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
    pub decoder: Decoder,
    pub cancel: Cancel,
}

pub struct Jobs {
    /// Reads the raws of all jobs.
    pub decoder: Decoder,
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

    fn is_canceled(&self) -> bool {
        self.cancel.is_canceled()
    }
}

/// Why a source can't be read.
pub struct Unread {
    pub why: String,
    /// A raw that needs Adobe DNG Converter.
    pub unsupported: bool,
}

/// Progress of the conversion before a load.
struct LoadProgress<'a> {
    session: u64,
    load: u64,
    tx: Sender<Msg>,
    ctx: Context,
    cancel: &'a Cancel,
}

impl Progress for LoadProgress<'_> {
    fn report(&self, _: Stage, fraction: f32) {
        let _ = self.tx.send(Msg::Converting { session: self.session, load: self.load, fraction });
        self.ctx.request_repaint();
    }

    fn is_canceled(&self) -> bool {
        self.cancel.is_canceled()
    }
}

impl Progress for Cancel {
    fn is_canceled(&self) -> bool {
        Cancel::is_canceled(self)
    }
}

const THUMB_SIDE: usize = 160;

impl Jobs {
    pub fn new(ctx: Context, decoder: Decoder) -> Self {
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
        Self { decoder, tx, rx, ctx, renders }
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

    /// Load sources in background. `files` is indexed by source key. A `look` measured by an
    /// earlier load saves decoding the first raw again.
    pub fn load(&self, session: u64, load: u64, files: Vec<PathBuf>, preview_side: usize, look: Option<Look>, cancel: Cancel) {
        let (ctx, decoder) = (self.ctx.clone(), self.decoder.clone());
        self.spawn("load", move |tx| {
            use rayon::prelude::*;
            if decoder.prepare(&files, &LoadProgress { session, load, tx: tx.clone(), ctx: ctx.clone(), cancel: &cancel }).is_err() {
                return;
            }
            let look = match (look, files.first().filter(|f| stackrr_io::is_raw_path(f))) {
                (Some(look), _) => look,
                (None, Some(f)) => {
                    let look = decoder.decode(f).map(|r| stackrr_raw::camera_look(&r)).unwrap_or_default();
                    let _ = tx.send(Msg::Look { session, look });
                    look
                }
                (None, None) => Look::default(),
            };
            files.par_iter().enumerate().for_each(|(key, path)| {
                if cancel.is_canceled() {
                    return;
                }
                let result = load_source(path, preview_side, &look, &decoder).map(Box::new);
                let result = result.map_err(|e| Unread { why: format!("{e:#}"), unsupported: e.is::<stackrr_raw::Unsupported>() });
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
            // sources failed to load have no frame, then frame numbers do not index `files`
            let named = frames.len() == files.len();
            let result = stack(&ArcSource(frames), &params, &cancel);
            let result = match result {
                Err(stackrr_core::Error::Canceled) => return,
                Err(stackrr_core::Error::SizeMismatch { frame, expected, found }) if named => {
                    let name = files[frame].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    Err(format!("{name} is {}\u{d7}{}, the first frame {}\u{d7}{}", found.0, found.1, expected.0, expected.1))
                }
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

    /// Measure relief of preview frames for the 3D view, `swap` flips near and far.
    pub fn relief(&self, id: u64, frames: Vec<Arc<Frame>>, files: Vec<PathBuf>, params: Params, swap: bool, cancel: Cancel) {
        self.spawn("relief", move |tx| {
            let t0 = Instant::now();
            let preview_w = frames.first().map_or(1, |f| f.image.w);
            let near = stackrr_app::card::meta::near_first(&files);
            let near_first = |t: &[Transform]| near.unwrap_or_else(|| stackrr_core::relief::near_first(t)) != swap;
            let result = match stackrr_core::relief::relief(&ArcSource(frames), &params, near_first, &cancel) {
                Err(stackrr_core::Error::Canceled) => return,
                Err(e) => Err(e.to_string()),
                Ok(r) => Ok(Box::new(crate::view3d::Mesh::new(id, &r, preview_w))),
            };
            let _ = tx.send(Msg::Relief { id, result, elapsed: t0.elapsed() });
        });
    }

    /// Ask GitHub for a newer release.
    pub fn check_for_updates(&self) {
        self.spawn("update", |tx| {
            let _ = tx.send(Msg::Update(crate::update::check().map_err(|e| format!("{e:#}"))));
        });
    }

    pub fn render(&self, job: RenderJob) {
        let _ = self.renders.send(job);
    }

    /// Warp a source frame onto an output: color frames into its pixels, raws into its CFA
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
        look: Look,
    ) {
        let decoder = self.decoder.clone();
        self.spawn("align", move |tx| {
            let result = (|| -> anyhow::Result<Box<AlignedSource>> {
                let a = stackrr_app::sources::aligned_source(&path, &transform, crop, raw.as_ref().map(|(e, d)| (&**e, d)), &look, &decoder)?;
                let shown = match &a.developed {
                    Some(developed) => display::color_image(developed, &DisplayTransform::default()),
                    None => display::color_image16(&a.image, &display),
                };
                Ok(Box::new(AlignedSource { image: a.image, levels: display::levels(shown, 64) }))
            })();
            let _ = tx.send(Msg::Aligned { output, frame, result: result.map_err(|e| format!("{e:#}")) });
        });
    }

    pub fn load_full(&self, session: u64, key: usize, path: PathBuf, display: DisplayTransform, look: Look) {
        let decoder = self.decoder.clone();
        self.spawn("full", move |tx| {
            let result = (|| -> anyhow::Result<Vec<ColorImage>> {
                let rgb = if stackrr_io::is_raw_path(&path) {
                    let raw = decoder.decode(&path)?;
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

    /// Run save `id` of `name` in the background. `output` is marked saved when it succeeds.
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

/// Drop `x` on another thread after 100ms. Freeing buffers of a render or
/// previews takes tens of ms, which would stall the window. Timeout because first frames after switch are busy.
pub fn free_later(x: impl Send + 'static) {
    let _ = std::thread::Builder::new().name("free".into()).spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(x)
    });
}

fn load_source(path: &std::path::Path, preview_side: usize, look: &Look, decoder: &Decoder) -> anyhow::Result<Loaded> {
    use stackrr_core::resample::{fit_within, resize_to};
    let p = stackrr_app::sources::load_preview(path, preview_side, look, decoder)?;
    let transform = if stackrr_io::is_raw_path(path) { DisplayTransform::default() } else { DisplayTransform::from_icc(p.icc.as_deref()) };
    let (tw, th) = fit_within(p.frame.image.w, p.frame.image.h, THUMB_SIDE);
    let thumb = display::color_image(&resize_to(&p.frame.image, tw, th, Kernel::Triangle), &transform);
    Ok(Loaded { size: p.size, bits: p.bits, thumb, preview: Arc::new(p.frame), icc: p.icc, captured: p.captured })
}

fn render(job: RenderJob, tx: &Sender<Msg>, ctx: &Context) -> Result<Box<Rendered>, String> {
    let progress = RenderProgress { id: job.id, tx: tx.clone(), ctx: ctx.clone(), cancel: job.cancel.clone(), last: Mutex::new(Instant::now()) };
    let app_job = stackrr_app::render::RenderJob {
        files: job.files,
        raw: job.raw,
        look: job.look,
        params: job.params,
        hot_pixels: job.hot_pixels,
        raw_merge: job.raw_merge,
        decoder: job.decoder,
    };
    let result = stackrr_app::render::render(&app_job, &progress).map_err(|e| format!("{e:#}"))?;
    // raw results are developed to sRGB, color results keep the sources' profile
    let transform = if result.raw.is_some() { DisplayTransform::default() } else { DisplayTransform::from_icc(job.icc.as_deref()) };
    let levels = display::levels(display::color_image16(&result.image, &transform), 64);
    let depth_levels = result.depth.as_ref().map(|d| display::levels(display::depth_image(d), 64));
    let thumb = display::level_at_most(&levels, THUMB_SIDE * 2).clone();
    Ok(Box::new(Rendered { result, levels, depth_levels, thumb }))
}
