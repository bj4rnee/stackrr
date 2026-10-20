use crate::display::{self, DisplayTransform};
use crate::jobs::{Cancel, Loaded};
use crate::viewer::Layer;
use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions, Vec2};
use stackrr_core::Frame;
use std::path::PathBuf;
use std::sync::Arc;

pub struct Ready {
    /// Full-resolution size in display orientation.
    pub size: (usize, usize),
    pub bits: u8,
    pub thumb: TextureHandle,
    pub preview: Arc<Frame>,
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
    pub path: PathBuf,
    pub name: String,
    pub enabled: bool,
    pub state: SourceState,
}

impl Source {
    pub fn ready(&self) -> Option<&Ready> {
        match &self.state {
            SourceState::Ready(r) => Some(r),
            _ => None,
        }
    }
}

pub struct Session {
    pub id: u64,
    pub raw: bool,
    pub sources: Vec<Source>,
    pub icc: Option<Vec<u8>>,
    pub display: DisplayTransform,
    pub cancel: Cancel,
    pub selected: usize,
    /// Selection the sources list last scrolled to.
    pub scrolled_to: Option<usize>,
}

impl Session {
    pub fn new(id: u64, files: Vec<PathBuf>) -> Self {
        let raw = files.first().is_some_and(|f| stackrr_io::is_raw_path(f));
        let sources = files
            .into_iter()
            .map(|path| {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                Source { path, name, enabled: true, state: SourceState::Loading }
            })
            .collect();
        Self { id, raw, sources, icc: None, display: DisplayTransform::default(), cancel: Cancel::default(), selected: 0, scrolled_to: None }
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.sources.iter().map(|s| s.path.clone()).collect()
    }

    pub fn loaded(&self) -> usize {
        self.sources.iter().filter(|s| !matches!(s.state, SourceState::Loading)).count()
    }

    pub fn is_loading(&self) -> bool {
        self.sources.iter().any(|s| matches!(s.state, SourceState::Loading))
    }

    pub fn enabled(&self) -> Vec<usize> {
        self.sources.iter().enumerate().filter(|(_, s)| s.enabled && s.ready().is_some()).map(|(i, _)| i).collect()
    }

    pub fn full_size(&self) -> Option<(usize, usize)> {
        self.sources.iter().find_map(|s| s.ready().map(|r| r.size))
    }

    pub fn preview_frames(&self) -> Vec<Arc<Frame>> {
        self.enabled().into_iter().filter_map(|i| self.sources[i].ready().map(|r| r.preview.clone())).collect()
    }

    pub fn install(&mut self, ctx: &Context, index: usize, result: Result<Box<Loaded>, String>) {
        let Some(src) = self.sources.get_mut(index) else { return };
        src.state = match result {
            Ok(l) => {
                if index == 0 {
                    self.icc = l.icc.clone();
                    self.display = DisplayTransform::from_icc(self.icc.as_deref());
                }
                let thumb = ctx.load_texture(format!("thumb:{}:{index}", self.id), l.thumb, TextureOptions::LINEAR);
                SourceState::Ready(Box::new(Ready {
                    size: l.size,
                    bits: l.bits,
                    thumb,
                    preview: l.preview,
                    layer: None,
                    full: None,
                    full_requested: false,
                }))
            }
            Err(e) => {
                src.enabled = false;
                SourceState::Failed(e)
            }
        };
    }

    /// Display layer of a source at preview resolution, scaled to full-resolution canvas pixels.
    pub fn layer(&mut self, index: usize) -> Option<&mut Layer> {
        let display = self.display.clone();
        let id = self.id;
        let SourceState::Ready(r) = &mut self.sources.get_mut(index)?.state else { return None };
        if r.layer.is_none() {
            let img = &r.preview.image;
            let scale = r.size.0 as f32 / img.w as f32;
            let levels = display::levels(display::color_image(img, &display), 64);
            r.layer = Some(Layer::new(format!("src:{id}:{index}"), levels, scale, Vec2::ZERO));
        }
        r.layer.as_mut()
    }

    /// Full-resolution layer of a source if loaded; `true` in the second value if it still has to
    /// be requested.
    pub fn full_layer(&mut self, index: usize) -> (Option<&mut Layer>, bool) {
        let Some(SourceState::Ready(r)) = self.sources.get_mut(index).map(|s| &mut s.state) else { return (None, false) };
        let request = !r.full_requested;
        r.full_requested = true;
        (r.full.as_mut(), request)
    }

    pub fn forget_full(&mut self, index: usize) {
        if let Some(SourceState::Ready(r)) = self.sources.get_mut(index).map(|s| &mut s.state) {
            r.full = None;
            r.full_requested = false;
        }
    }

    /// Keep the full-resolution layer of one source only.
    pub fn install_full(&mut self, index: usize, levels: Vec<ColorImage>) {
        for i in 0..self.sources.len() {
            if i != index {
                self.forget_full(i);
            }
        }
        let id = self.id;
        if let Some(SourceState::Ready(r)) = self.sources.get_mut(index).map(|s| &mut s.state) {
            r.full = Some(Layer::new(format!("full:{id}:{index}"), levels, 1.0, Vec2::ZERO));
        }
    }

    pub fn step(&mut self, delta: i32) {
        let n = self.sources.len() as i32;
        if n > 0 {
            self.selected = (self.selected as i32 + delta).rem_euclid(n) as usize;
        }
    }
}
