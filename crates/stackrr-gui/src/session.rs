use crate::display::{self, DisplayTransform};
use crate::jobs::{Cancel, Loaded, Unread};
use crate::settings::{SortOrder, StackSettings};
use crate::viewer::Layer;
use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions, Vec2};
pub use stackrr_app::settings::natural_cmp;
use stackrr_core::Frame;
use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::Arc;

pub struct Ready {
    /// Full-resolution size in display orientation.
    pub size: (usize, usize),
    pub bits: u8,
    pub thumb: TextureHandle,
    pub preview: Arc<Frame>,
    /// Sortable capture time from the EXIF data.
    pub captured: Option<String>,
    layer: Option<Layer>,
    full: Option<Layer>,
    full_requested: bool,
}

pub enum SourceState {
    Loading,
    Ready(Box<Ready>),
    Failed(String),
}

pub struct Source {
    /// Position in the list the session was opened with; stays fixed when the list is sorted.
    pub key: usize,
    pub path: PathBuf,
    pub name: String,
    /// Stays as it was for raws that need Adobe DNG Converter, see [`Source::checked`].
    pub enabled: bool,
    pub state: SourceState,
}

impl Source {
    /// Whether it is checked and can be read.
    pub fn checked(&self) -> bool {
        self.enabled && !matches!(self.state, SourceState::Failed(_))
    }

    pub fn ready(&self) -> Option<&Ready> {
        match &self.state {
            SourceState::Ready(r) => Some(r),
            _ => None,
        }
    }

    fn ready_mut(&mut self) -> Option<&mut Ready> {
        match &mut self.state {
            SourceState::Ready(r) => Some(r),
            _ => None,
        }
    }
}

/// Stack of source images with checks, order and settings. Only the active stack has previews loaded.
pub struct Session {
    /// stack's number in the outputs strip.
    pub id: u64,
    pub raw: bool,
    pub sources: Vec<Source>,
    pub icc: Option<Vec<u8>>,
    pub display: DisplayTransform,
    pub cancel: Cancel,
    /// Counts loads of sources' previews, see [`Session::reload`].
    pub load: u64,
    /// Fraction of the raws converted to DNGs, `None` when that is not running.
    pub converting: Option<f32>,
    /// Position of the selected source in `sources`.
    pub selected: usize,
    /// Selection the sources list last scrolled to.
    pub scrolled_to: Option<usize>,
    pub order: SortOrder,
    pub reversed: bool,
    /// Rendering of raw sources and outputs.
    pub look: stackrr_raw::Look,
    /// Whether a load finished, so look and color profile of sources are known.
    pub loaded_once: bool,
    /// Settings while another stack is active. The active stack's are `Prefs::stack`.
    pub settings: StackSettings,
    /// Outputs numbered so far.
    pub outputs: usize,
    /// Thumbnail of the last live preview.
    pub thumb: Option<TextureHandle>,
}

impl Session {
    pub fn new(id: u64, mut files: Vec<PathBuf>, order: SortOrder, settings: StackSettings) -> Self {
        let raw = files.first().is_some_and(|f| stackrr_raw::is_mosaic_raw(f));
        let name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        files.sort_by(|a, b| natural_cmp(&name(a), &name(b)));
        let sources = files
            .into_iter()
            .enumerate()
            .map(|(key, path)| Source { key, name: name(&path), path, enabled: true, state: SourceState::Loading })
            .collect();
        Self {
            id,
            raw,
            sources,
            icc: None,
            display: DisplayTransform::default(),
            cancel: Cancel::default(),
            load: 0,
            converting: None,
            selected: 0,
            scrolled_to: None,
            order,
            reversed: false,
            look: stackrr_raw::Look::default(),
            loaded_once: false,
            settings,
            outputs: 0,
            thumb: None,
        }
    }

    /// Stop loading and take out the previews for a stack that is no longer active.
    pub fn unload(&mut self) -> Vec<SourceState> {
        self.cancel.cancel();
        self.scrolled_to = None;
        self.sources.iter_mut().map(|s| std::mem::replace(&mut s.state, SourceState::Loading)).collect()
    }

    /// Name of the folder of the first source.
    pub fn folder(&self) -> String {
        self.sources.first().and_then(|s| s.path.parent()?.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Whether the stack is made of exactly `files`, in any order.
    pub fn has_files(&self, files: &[PathBuf]) -> bool {
        let mut mine = self.files_by_key();
        let mut theirs = files.to_vec();
        mine.sort();
        theirs.sort();
        mine == theirs
    }

    /// Start loading previews again, at a new size. Checked sources, order and selection stay.
    pub fn reload(&mut self) {
        self.cancel.cancel();
        self.cancel = Cancel::default();
        self.load += 1;
        self.converting = None;
        for s in &mut self.sources {
            s.state = SourceState::Loading;
        }
    }

    /// Paths in load order, indexed by source key.
    pub fn files_by_key(&self) -> Vec<PathBuf> {
        let mut v: Vec<&Source> = self.sources.iter().collect();
        v.sort_by_key(|s| s.key);
        v.into_iter().map(|s| s.path.clone()).collect()
    }

    pub fn position(&self, key: usize) -> Option<usize> {
        self.sources.iter().position(|s| s.key == key)
    }

    pub fn selected_key(&self) -> Option<usize> {
        self.sources.get(self.selected).map(|s| s.key)
    }

    pub fn select_key(&mut self, key: usize) {
        if let Some(i) = self.position(key) {
            self.selected = i;
        }
    }

    /// Sort the list; `CaptureTime` falls back to the name for sources without a capture time.
    pub fn apply_order(&mut self) {
        let selected = self.selected_key();
        let order = self.order;
        self.sources.sort_by(|a, b| {
            let by_name = || natural_cmp(&a.name, &b.name);
            match order {
                SortOrder::Name => by_name(),
                SortOrder::CaptureTime => {
                    let (ta, tb) = (a.ready().and_then(|r| r.captured.as_ref()), b.ready().and_then(|r| r.captured.as_ref()));
                    match (ta, tb) {
                        (Some(x), Some(y)) => x.cmp(y).then_with(by_name),
                        (Some(_), None) => Ordering::Less,
                        (None, Some(_)) => Ordering::Greater,
                        (None, None) => by_name(),
                    }
                }
            }
        });
        if self.reversed {
            self.sources.reverse();
        }
        if let Some(k) = selected {
            self.select_key(k);
        }
    }

    /// Check every `n`-th source and uncheck the others.
    pub fn check_every(&mut self, n: usize) {
        for (i, s) in self.sources.iter_mut().enumerate() {
            s.enabled = i % n == 0 && !matches!(s.state, SourceState::Failed(_));
        }
    }

    pub fn uncheck_all(&mut self) {
        self.sources.iter_mut().for_each(|s| s.enabled = false);
    }

    pub fn loaded(&self) -> usize {
        self.sources.iter().filter(|s| !matches!(s.state, SourceState::Loading)).count()
    }

    pub fn is_loading(&self) -> bool {
        self.sources.iter().any(|s| matches!(s.state, SourceState::Loading))
    }

    /// Positions of the enabled, loaded sources in list order.
    pub fn enabled(&self) -> Vec<usize> {
        self.sources.iter().enumerate().filter(|(_, s)| s.enabled && s.ready().is_some()).map(|(i, _)| i).collect()
    }

    pub fn enabled_keys(&self) -> Vec<usize> {
        self.enabled().into_iter().map(|i| self.sources[i].key).collect()
    }

    pub fn full_size(&self) -> Option<(usize, usize)> {
        self.sources.iter().find_map(|s| s.ready().map(|r| r.size))
    }

    pub fn preview_frames(&self) -> Vec<Arc<Frame>> {
        self.enabled().into_iter().filter_map(|i| self.sources[i].ready().map(|r| r.preview.clone())).collect()
    }

    pub fn install(&mut self, ctx: &Context, key: usize, result: Result<Box<Loaded>, Unread>) {
        self.converting = None;
        let Some(src) = self.sources.iter_mut().find(|s| s.key == key) else { return };
        src.state = match result {
            Ok(l) => {
                if key == 0 {
                    self.icc = l.icc.clone();
                    self.display = DisplayTransform::from_icc(self.icc.as_deref());
                }
                let thumb = ctx.load_texture(format!("thumb:{}:{key}", self.id), l.thumb, TextureOptions::LINEAR);
                SourceState::Ready(Box::new(Ready {
                    size: l.size,
                    bits: l.bits,
                    thumb,
                    preview: l.preview,
                    captured: l.captured,
                    layer: None,
                    full: None,
                    full_requested: false,
                }))
            }
            Err(e) => {
                // else a project saved without the converter would lose the checks
                src.enabled &= e.unsupported;
                SourceState::Failed(e.why)
            }
        };
        if !self.is_loading() {
            self.loaded_once = true;
            if self.order != SortOrder::Name {
                self.apply_order();
            }
        }
    }

    /// Display layer of a source at preview resolution, scaled to full-resolution canvas pixels.
    pub fn layer(&mut self, index: usize) -> Option<&mut Layer> {
        let display = self.display.clone();
        let id = self.id;
        let src = self.sources.get_mut(index)?;
        let key = src.key;
        let r = src.ready_mut()?;
        if r.layer.is_none() {
            let img = &r.preview.image;
            let scale = r.size.0 as f32 / img.w as f32;
            let levels = display::levels(display::color_image(img, &display), 64);
            r.layer = Some(Layer::new(format!("src:{id}:{key}"), levels, scale, Vec2::ZERO));
        }
        r.layer.as_mut()
    }

    /// Full-resolution layer of a source if loaded; `true` in the second value if it still has to
    /// be requested.
    pub fn full_layer(&mut self, index: usize) -> (Option<&mut Layer>, bool) {
        let Some(r) = self.sources.get_mut(index).and_then(Source::ready_mut) else { return (None, false) };
        let request = !r.full_requested;
        r.full_requested = true;
        (r.full.as_mut(), request)
    }

    pub fn forget_full(&mut self, key: usize) {
        if let Some(r) = self.sources.iter_mut().find(|s| s.key == key).and_then(Source::ready_mut) {
            r.full = None;
            r.full_requested = false;
        }
    }

    /// Keep the full-resolution layer of one source only.
    pub fn install_full(&mut self, key: usize, levels: Vec<ColorImage>) {
        let id = self.id;
        let mut levels = Some(levels);
        for s in &mut self.sources {
            let k = s.key;
            let Some(r) = s.ready_mut() else { continue };
            match levels.take_if(|_| k == key) {
                Some(l) => r.full = Some(Layer::new(format!("full:{id}:{key}"), l, 1.0, Vec2::ZERO)),
                None => {
                    r.full = None;
                    r.full_requested = false;
                }
            }
        }
    }

    pub fn step(&mut self, delta: i32) {
        let n = self.sources.len() as i32;
        if n > 0 {
            self.selected = (self.selected as i32 + delta).rem_euclid(n) as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["img10.tif", "img2.tif", "img1.tif", "a.tif"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a.tif", "img1.tif", "img2.tif", "img10.tif"]);
        assert_eq!(natural_cmp("IMG3.tif", "img20.tif"), Ordering::Less);
        assert_eq!(natural_cmp("PA110152.ORF", "PA110153.ORF"), Ordering::Less);
    }
}
