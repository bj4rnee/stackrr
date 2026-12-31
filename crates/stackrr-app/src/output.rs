//! A full-resolution output of a stack: the render, its edits, its place on the canvas, and its
//! entry in a project file.

use crate::edits::{Edits, StrokeRecord};
use crate::project::ProjectOutput;
use crate::raw_edit::RawEdit;
use crate::render::Rendered;
use crate::settings::StackSettings;
use crate::sources::aligned_source;
use stackrr_core::depth::frame_code;
use stackrr_core::{Image, Image16, Rect};
use stackrr_raw::Decoder;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Output {
    pub settings: StackSettings,
    /// Frame numbers in the stack.
    pub frames: Vec<usize>,
    pub files: Vec<PathBuf>,
    pub result: Rendered,
    pub edits: Edits,
    pub raw: Option<Arc<RawEdit>>,
    /// The project that holds the strokes as they are, with the edits' version then: written to it
    /// or read from it.
    pub saved: Option<(u64, PathBuf)>,
}

impl Edits {
    /// The edits of a fresh render: its image and depth map, or its CFA planes for a raw.
    pub fn of(r: &Rendered) -> Self {
        match &r.raw {
            // the color planes have half the canvas resolution
            Some(raw) => {
                let mut e = Edits::new(raw.planes.clone(), raw.plane_depth.clone());
                e.pixel_scale = 0.5;
                e
            }
            None => Edits::new(r.image.clone(), r.depth.clone().filter(|d| (d.w, d.h) == (r.image.w, r.image.h))),
        }
    }
}

impl Output {
    pub fn new(settings: StackSettings, frames: Vec<usize>, files: Vec<PathBuf>, result: Rendered) -> Self {
        let raw = result.raw.as_ref().map(|r| Arc::new(RawEdit::of(r)));
        let edits = Edits::of(&result);
        Self { settings, frames, files, result, edits, raw, saved: None }
    }

    /// Whether the output has strokes no project holds: closing it would lose them.
    pub fn unsaved_strokes(&self) -> bool {
        self.edits.is_edited() && self.saved.as_ref().is_none_or(|(v, _)| *v != self.edits.version)
    }

    /// Note that `project` holds the strokes as they are now.
    pub fn mark_saved(&mut self, project: &Path) {
        self.saved = Some((self.edits.version, project.to_path_buf()));
    }

    /// Size of the shown image (developed for raws).
    pub fn size(&self) -> (usize, usize) {
        (self.result.image.w, self.result.image.h)
    }

    /// Canvas position of the output's top-left pixel.
    pub fn origin(&self) -> (i32, i32) {
        match (&self.raw, self.result.crop) {
            (Some(raw), _) => (raw.origin.0.round() as i32, raw.origin.1.round() as i32),
            (None, Some(c)) => (c.x1, c.y1),
            (None, None) => (0, 0),
        }
    }

    /// The output's area on the canvas.
    pub fn canvas_rect(&self) -> Rect {
        let (x, y) = self.origin();
        let (w, h) = self.size();
        Rect { x1: x, y1: y, x2: x + w as i32, y2: y + h as i32 }
    }

    /// The edited image as shown, inside canvas rectangle `r`, with the canvas rectangle it covers.
    /// `None` when `r` misses the output.
    pub fn display_crop(&self, r: Rect) -> Option<(Image, Rect)> {
        let (ox, oy) = self.origin();
        let local = Rect { x1: r.x1 - ox, y1: r.y1 - oy, x2: r.x2 - ox, y2: r.y2 - oy };
        let (w, h) = self.size();
        let (x1, y1, x2, y2) = local.clip(w, h)?;
        let covered = Rect { x1: x1 as i32 + ox, y1: y1 as i32 + oy, x2: x2 as i32 + ox, y2: y2 as i32 + oy };
        let clip = Rect { x1: x1 as i32, y1: y1 as i32, x2: x2 as i32, y2: y2 as i32 };
        match &self.raw {
            Some(raw) if self.edits.is_edited() => raw.develop_canvas(&self.edits.current, covered),
            Some(_) => Some((crop16(&self.result.image, clip), covered)),
            None => Some((crop16(&self.edits.current, clip), covered)),
        }
    }

    /// Align frames `ks` (positions in `frames`) onto the output so copy-source strokes can paint
    /// from them. Frames loaded before are kept.
    pub fn load_sources(&mut self, ks: &[usize], decoder: &Decoder) -> anyhow::Result<()> {
        let defects = self.result.raw.as_ref().map(|r| r.defects.clone()).unwrap_or_default();
        for &k in ks {
            if self.edits.sources.contains_key(&k) {
                continue;
            }
            let (Some(path), Some(t)) = (self.files.get(k), self.result.transforms.get(k)) else {
                anyhow::bail!("frame {k} is not part of this output");
            };
            let src = aligned_source(path, t, self.result.crop, self.raw.as_deref().map(|r| (r, &defects)), &self.result.look, decoder)?;
            self.edits.sources.insert(k, Arc::new(src.image));
        }
        Ok(())
    }

    /// Paint recorded strokes, as when a project opens: their source frames are aligned first.
    pub fn replay(&mut self, records: &[StrokeRecord], decoder: &Decoder) -> anyhow::Result<()> {
        let needed: Vec<usize> = records.iter().filter(|r| r.tool.uses_source()).filter_map(|r| r.frame).collect();
        self.load_sources(&needed, decoder)?;
        let (method, n, raw) = (self.settings.method, self.frames.len(), self.raw.clone());
        self.edits.replay(records, |k| frame_code(method, k, n), |img| raw.as_ref().map(|r| r.rgb(img)));
        Ok(())
    }

    /// The output as a project entry. `positions` maps frame numbers to the project's sources.
    pub fn project_output(&self, positions: impl Fn(usize) -> usize) -> ProjectOutput {
        ProjectOutput {
            settings: self.settings.clone(),
            frames: self.frames.iter().map(|&k| positions(k)).collect(),
            transforms: self.result.transforms.clone(),
            strokes: self.edits.records(),
        }
    }
}

/// The part `r` (inside the image) of a 16-bit image, as unit floats.
fn crop16(img: &Image16, r: Rect) -> Image {
    let (x1, y1, x2, y2) = (r.x1 as usize, r.y1 as usize, r.x2 as usize, r.y2 as usize);
    let mut out = Image::new(x2 - x1, y2 - y1, img.c);
    for y in y1..y2 {
        let row = &img.data[(y * img.w + x1) * img.c..(y * img.w + x2) * img.c];
        out.row_mut(y - y1).iter_mut().zip(row).for_each(|(o, &v)| *o = v as f32 / 65535.0);
    }
    out
}
