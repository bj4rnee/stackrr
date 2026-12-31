//! A stack as an agent works with it: the frames, downscaled previews for quick variants, one
//! alignment shared by every variant, and a reference of the aligned frames to measure results
//! against.
//!
//! Coordinates: the canvas is the first frame at full resolution in display orientation (the
//! default crop for raws), the same for every variant and every subset of frames. Previews are the
//! canvas scaled by [`Stack::scale`].

use crate::output::Output;
use crate::regions::{TILE, hard_regions};
use crate::render::{RenderJob, render};
use crate::settings::StackSettings;
use crate::sources::{Compact, CompactSource, Preview, PreviewKind, load_embedded, load_preview};
use anyhow::{Result, bail};
use rayon::prelude::*;
use stackrr_core::metrics::{Reference, Scores, luma};
use stackrr_core::resample::Kernel;
use stackrr_core::{Alignment, Image, Limits, Plane16, Prefetch, Progress, Rect, Stage, Transform, Warning, align_frames, stack};
use stackrr_raw::{Decoder, FileSource, Look};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// Border left out of the scores at full resolution, as in the bench.
const MARGIN: f32 = 32.0;

/// What decides a stack's alignment.
#[derive(Clone, Debug, PartialEq)]
struct AlignKey {
    limits: Option<Limits>,
    hot_pixels: bool,
    raw_planes: bool,
}

impl AlignKey {
    fn of(s: &StackSettings) -> Self {
        Self { limits: s.align.then_some(s.limits), hot_pixels: s.hot_pixels, raw_planes: s.raw_planes }
    }
}

pub struct Stack {
    /// In stack order. Frame numbers index this list.
    pub files: Vec<PathBuf>,
    pub raw: bool,
    /// Where the previews came from.
    pub kind: PreviewKind,
    /// Rendering of raws, fitted to the first raw's camera JPEG. Worked out on the first render
    /// when the previews are the camera's JPEGs.
    look: Option<Look>,
    /// Profile of color sources.
    pub icc: Option<Vec<u8>>,
    /// Capture time of the first frame, sortable.
    pub captured: Option<String>,
    /// Canvas size at full resolution.
    pub size: (usize, usize),
    /// 16 bit, converted when the stacker reads them.
    pub previews: Vec<Arc<Compact>>,
    /// Preview pixels per canvas pixel.
    pub scale: f32,
    /// Reads the raws.
    pub decoder: Decoder,
    preview_align: Option<(AlignKey, Alignment)>,
    full_align: Option<(AlignKey, Vec<Transform>)>,
    reference: Option<(Vec<usize>, AlignKey, Option<Rect>, Reference)>,
}

/// A variant stacked from the previews.
pub struct PreviewOut {
    pub frames: Vec<usize>,
    pub settings: StackSettings,
    /// Cropped to `crop`.
    pub image: Image,
    pub depth: Option<Plane16>,
    /// Area covered by all frames, in preview pixels.
    pub crop: Option<Rect>,
    pub scores: Scores,
    pub millis: u64,
}

impl Stack {
    /// Load previews of `files` fitted within `side` pixels and align them. `Embedded` takes the
    /// camera's JPEGs if every file has one that large, else all frames are developed: a stack
    /// never mixes the two.
    pub fn open(
        files: Vec<PathBuf>,
        side: usize,
        kind: PreviewKind,
        settings: &StackSettings,
        decoder: &Decoder,
        progress: &dyn Progress,
    ) -> Result<Self> {
        if files.len() < 2 {
            bail!("a stack needs at least two frames");
        }
        let raws = files.iter().filter(|f| stackrr_io::is_raw_path(f)).count();
        if raws > 0 && raws != files.len() {
            bail!("raws and other images can't be mixed in one stack");
        }
        let raw = raws > 0 && !stackrr_raw::linear_dngs(&files)?;
        // a few at a time: each decode holds a whole raw, and cards read no faster in parallel
        let pool = rayon::ThreadPoolBuilder::new().num_threads(6).build()?;
        let load_all = |load: &(dyn Fn(&PathBuf) -> Result<Option<Preview>> + Sync)| -> Result<Vec<Option<Preview>>> {
            let done = AtomicUsize::new(0);
            pool.install(|| {
                files
                    .par_iter()
                    .map(|f| {
                        let p = load(f).map_err(|e| e.context(f.display().to_string()));
                        progress.report(Stage::Analyze, 0.8 * (done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / files.len() as f32);
                        p
                    })
                    .collect()
            })
        };
        let embedded = match kind {
            // a missing, small or unreadable JPEG means developing them all
            PreviewKind::Embedded => load_all(&|f| Ok(load_embedded(f, side).unwrap_or(None)))?.into_iter().collect::<Option<Vec<_>>>(),
            PreviewKind::Developed => None,
        };
        let (kind, look, loaded) = match embedded {
            Some(l) => (PreviewKind::Embedded, None, l),
            None => {
                decoder.prepare(&files, progress)?;
                let look =
                    if raws > 0 { decoder.decode(&files[0]).map(|r| stackrr_raw::camera_look(&r)).unwrap_or_default() } else { Look::default() };
                let l = load_all(&|f| load_preview(f, side, &look, decoder).map(Some))?;
                (PreviewKind::Developed, Some(look), l.into_iter().flatten().collect())
            }
        };
        let mut previews = Vec::with_capacity(files.len());
        let (mut size, mut icc, mut captured) = ((0, 0), None, None);
        for (k, p) in loaded.into_iter().enumerate() {
            if k == 0 {
                (size, icc, captured) = (p.size, p.icc.clone(), p.captured.clone());
            } else if p.size != size {
                bail!("{} is {}x{}, the first frame {}x{}", files[k].display(), p.size.0, p.size.1, size.0, size.1);
            }
            previews.push(Arc::new(Compact::of(&p.frame)));
        }
        let scale = previews[0].size().0 as f32 / size.0 as f32;
        let decoder = decoder.clone();
        let mut stack =
            Self { files, raw, kind, look, icc, captured, size, previews, scale, decoder, preview_align: None, full_align: None, reference: None };
        stack.preview_alignment(settings, progress)?;
        Ok(stack)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    fn look(&mut self) -> Look {
        let first = &self.files[0];
        *self.look.get_or_insert_with(|| {
            if stackrr_io::is_raw_path(first) {
                self.decoder.decode(first).map(|r| stackrr_raw::camera_look(&r)).unwrap_or_default()
            } else {
                Look::default()
            }
        })
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The alignment of all previews for these settings, computed once.
    pub fn preview_alignment(&mut self, settings: &StackSettings, progress: &dyn Progress) -> Result<&Alignment> {
        let key = AlignKey::of(settings);
        if self.preview_align.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut params = settings.params();
            params.depth_map = false;
            let a = align_frames(&CompactSource(self.previews.clone()), &params, progress)?;
            self.preview_align = Some((key, a));
        }
        Ok(&self.preview_align.as_ref().expect("just aligned").1)
    }

    fn check(&self, frames: &[usize]) -> Result<()> {
        if frames.len() < 2 {
            bail!("a stack needs at least two frames");
        }
        if let Some(k) = frames.iter().find(|&&k| k >= self.len()) {
            bail!("frame {k} does not exist, the stack has {}", self.len());
        }
        if frames.windows(2).any(|w| w[0] >= w[1]) {
            bail!("frames must be listed once, in stack order");
        }
        Ok(())
    }

    /// Stack `frames` of the previews with `settings`, on the shared alignment, and score the result.
    pub fn preview(&mut self, settings: &StackSettings, frames: &[usize], progress: &dyn Progress) -> Result<PreviewOut> {
        self.check(frames)?;
        let t0 = Instant::now();
        let key = AlignKey::of(settings);
        let all = self.preview_alignment(settings, progress)?.transforms.clone();
        let transforms: Option<Vec<Transform>> = (!all.is_empty()).then(|| frames.iter().map(|&k| all[k]).collect());
        let mut params = settings.params();
        params.transforms = transforms.clone();
        let src = CompactSource(frames.iter().map(|&k| self.previews[k].clone()).collect());
        let out = stack(&src, &params, progress)?;
        let crop = out.crop.filter(|_| params.auto_crop);
        let reference = self.reference(frames, &key, transforms.as_deref(), crop);
        let scores = reference.score(&luma(&out.image));
        Ok(PreviewOut {
            frames: frames.to_vec(),
            settings: settings.clone(),
            image: out.image,
            depth: out.depth,
            crop,
            scores,
            millis: t0.elapsed().as_millis() as u64,
        })
    }

    /// The reference of `frames` aligned by `transforms` and cropped to `crop`, cached for the last
    /// set of frames.
    fn reference(&mut self, frames: &[usize], key: &AlignKey, transforms: Option<&[Transform]>, crop: Option<Rect>) -> &mut Reference {
        let fresh = self.reference.as_ref().is_none_or(|(f, k, c, _)| f != frames || k != key || *c != crop);
        if fresh {
            let margin = (MARGIN * self.scale).round().max(4.0) as usize;
            let (w, h) = match crop {
                Some(c) => (c.width() as usize, c.height() as usize),
                None => self.previews[0].size(),
            };
            let mut r = Reference::new(w, h, margin);
            // warped in chunks, added in order: all aligned frames at once would not fit big stacks
            for chunk in frames.iter().enumerate().collect::<Vec<_>>().chunks(8) {
                let lumas: Vec<Vec<f32>> = chunk
                    .par_iter()
                    .map(|&(i, &k)| {
                        let f = self.previews[k].frame();
                        let img = match transforms {
                            Some(t) => stackrr_core::stack::aligned(&f, &t[i], Kernel::Cubic),
                            None => f.image,
                        };
                        luma(&match crop {
                            Some(c) => img.cropped(c),
                            None => img,
                        })
                    })
                    .collect();
                for l in &lumas {
                    r.add(l);
                }
            }
            self.reference = Some((frames.to_vec(), key.clone(), crop, r));
        }
        &mut self.reference.as_mut().expect("reference was just built").3
    }

    /// Measure `frames` without stacking them: the reference of the aligned previews, cropped to the
    /// area all of them cover, for the frame report and neighbor agreement.
    pub fn analyze(&mut self, settings: &StackSettings, frames: &[usize], progress: &dyn Progress) -> Result<()> {
        self.check(frames)?;
        let key = AlignKey::of(settings);
        let align = self.preview_alignment(settings, progress)?;
        let all = align.transforms.clone();
        let transforms: Option<Vec<Transform>> = (!all.is_empty()).then(|| frames.iter().map(|&k| all[k]).collect());
        // the area every chosen frame covers, as a stack of them would crop it
        let crop = match &transforms {
            Some(t) => {
                let params = stackrr_core::Params { transforms: Some(t.clone()), ..settings.params() };
                let src = CompactSource(frames.iter().map(|&k| self.previews[k].clone()).collect());
                align_frames(&src, &params, progress)?.crop.filter(|_| settings.auto_crop)
            }
            None => None,
        };
        self.reference(frames, &key, transforms.as_deref(), crop);
        Ok(())
    }

    /// The reference of the last preview: frames, crop (preview pixels) and the per-pixel data.
    pub fn last_reference(&self) -> Option<(&[usize], Option<Rect>, &Reference)> {
        self.reference.as_ref().map(|(f, _, c, r)| (f.as_slice(), *c, r))
    }

    /// Mutable access, for scores of further results with the same frames and crop.
    pub fn last_reference_mut(&mut self) -> Option<&mut Reference> {
        self.reference.as_mut().map(|(.., r)| r)
    }

    /// Warnings of the preview alignment of all frames.
    pub fn warnings(&self) -> &[Warning] {
        self.preview_align.as_ref().map_or(&[], |(_, a)| &a.warnings)
    }

    /// Transforms of all frames at preview size.
    pub fn preview_transforms(&self) -> &[Transform] {
        self.preview_align.as_ref().map_or(&[], |(_, a)| &a.transforms)
    }

    /// Render `frames` at full resolution. Every render uses the alignment of all frames, so
    /// subsets share the canvas. The first render of all frames aligns them itself, a first
    /// render of a subset aligns all frames first.
    pub fn render(&mut self, settings: &StackSettings, frames: &[usize], progress: &dyn Progress) -> Result<Output> {
        self.render_with(settings, frames, None, progress)
    }

    /// Render `frames` with their `transforms` (one per frame, from a project) instead of the
    /// stack's alignment, so an output and its strokes come back as they were saved.
    pub fn render_with(
        &mut self,
        settings: &StackSettings,
        frames: &[usize],
        transforms: Option<Vec<Transform>>,
        progress: &dyn Progress,
    ) -> Result<Output> {
        self.check(frames)?;
        if transforms.as_ref().is_some_and(|t| t.len() != frames.len()) {
            bail!("{} transforms for {} frames", transforms.as_ref().map_or(0, Vec::len), frames.len());
        }
        let key = AlignKey::of(settings);
        let all: Vec<usize> = (0..self.len()).collect();
        let known = match &self.full_align {
            _ if transforms.is_some() => None,
            Some((k, t)) if *k == key => Some(t.clone()),
            _ if settings.align && frames != all => Some(self.align_full(settings, progress)?),
            _ => None,
        };
        let given = transforms.is_some();
        let mut params = settings.params();
        params.transforms = transforms.or_else(|| known.as_ref().filter(|t| !t.is_empty()).map(|t| frames.iter().map(|&k| t[k]).collect()));
        let files: Vec<PathBuf> = frames.iter().map(|&k| self.files[k].clone()).collect();
        let job = RenderJob {
            files: files.clone(),
            raw: self.raw,
            look: self.look(),
            params,
            hot_pixels: settings.hot_pixels,
            raw_merge: settings.raw_merge(),
            decoder: self.decoder.clone(),
        };
        let result = render(&job, progress)?;
        if known.is_none() && !given && settings.align && !result.transforms.is_empty() {
            self.full_align = Some((key, result.transforms.clone()));
        }
        Ok(Output::new(settings.clone(), frames.to_vec(), files, result))
    }

    /// Align all frames at full resolution without merging them (plane coordinates for raws).
    fn align_full(&mut self, settings: &StackSettings, progress: &dyn Progress) -> Result<Vec<Transform>> {
        let mut params = settings.params();
        params.depth_map = false;
        self.decoder.prepare(&self.files, progress)?;
        let t = if self.raw {
            stackrr_raw::align_raw(self.files.clone(), &params, settings.hot_pixels, settings.raw_merge(), &self.decoder, progress)?.0
        } else {
            let source = FileSource::new(self.files.clone(), self.look(), self.decoder.clone());
            align_frames(&Prefetch::new(source, 3), &params, progress)?.transforms
        };
        self.full_align = Some((AlignKey::of(settings), t.clone()));
        Ok(t)
    }

    /// Up to `count` canvas regions of the comparison tile size where `previews` (all of the same
    /// frames) differ most or lose detail.
    pub fn hard_regions(&mut self, previews: &[&PreviewOut], count: usize, progress: &dyn Progress) -> Result<Vec<Rect>> {
        let Some(first) = previews.first() else { return Ok(Vec::new()) };
        if self.last_reference().is_none_or(|(f, c, _)| f != first.frames.as_slice() || c != first.crop) {
            let s = first.settings.clone();
            self.preview(&s, &first.frames.clone(), progress)?;
        }
        let (_, crop, reference) = self.last_reference().expect("reference of the previews");
        let tile = ((TILE.0 as f32 * self.scale).round() as usize, (TILE.1 as f32 * self.scale).round() as usize);
        let images: Vec<&Image> = previews.iter().map(|p| &p.image).collect();
        let offset = crop.map_or((0, 0), |c| (c.x1, c.y1));
        Ok(hard_regions(reference, &images, tile, count).into_iter().map(|(pr, _)| self.tile_on_canvas(pr, offset)).collect())
    }

    /// The canvas tile of the comparison size centered on rectangle `pr` of a preview reference
    /// cropped at `(ox, oy)`, kept on the canvas.
    pub fn tile_on_canvas(&self, pr: Rect, (ox, oy): (i32, i32)) -> Rect {
        let cx = ((pr.x1 + pr.x2) as f32 / 2.0 + ox as f32) / self.scale;
        let cy = ((pr.y1 + pr.y2) as f32 / 2.0 + oy as f32) / self.scale;
        let (w, h) = (TILE.0 as i32, TILE.1 as i32);
        let x1 = (cx.round() as i32 - w / 2).clamp(0, (self.size.0 as i32 - w).max(0));
        let y1 = (cy.round() as i32 - h / 2).clamp(0, (self.size.1 as i32 - h).max(0));
        Rect { x1, y1, x2: x1 + w, y2: y1 + h }
    }

    /// Canvas rectangle of a preview rectangle.
    pub fn to_canvas(&self, r: Rect) -> Rect {
        r.scaled(1.0 / self.scale as f64)
    }

    /// Preview rectangle of a canvas rectangle.
    pub fn to_preview(&self, r: Rect) -> Rect {
        r.scaled(self.scale as f64)
    }
}
