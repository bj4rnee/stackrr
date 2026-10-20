use crate::display::{self, DisplayTransform};
use crate::viewer::Layer;
use stackrr_core::image::{Image16, Plane16};
use stackrr_core::retouch::{Point, Stroker, clone_dab, copy_from_source_dab, erase_dab};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Tool {
    CopySource,
    Clone,
    Erase,
}

#[derive(Clone, Debug)]
pub struct Brush {
    pub tool: Tool,
    pub size: i32,
    pub hardness: i32,
    pub brightness: i32,
    /// 0 to 100; 100 disables the colour selection.
    pub tolerance: i32,
}

impl Default for Brush {
    fn default() -> Self {
        Self { tool: Tool::CopySource, size: 60, hardness: 50, brightness: 0, tolerance: 100 }
    }
}

#[derive(Clone, Copy)]
struct Bounds {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl Bounds {
    fn grow(b: Option<Bounds>, (x0, y0, x1, y1): (i32, i32, i32, i32)) -> Option<Bounds> {
        if x1 <= x0 || y1 <= y0 {
            return b;
        }
        let n = Bounds { x0: x0 as usize, y0: y0 as usize, x1: x1 as usize, y1: y1 as usize };
        Some(match b {
            None => n,
            Some(o) => Bounds { x0: o.x0.min(n.x0), y0: o.y0.min(n.y0), x1: o.x1.max(n.x1), y1: o.y1.max(n.y1) },
        })
    }
}

struct Patch {
    bounds: Bounds,
    image: Vec<u16>,
    depth: Vec<u16>,
}

impl Patch {
    fn take(img: &Image16, depth: Option<&Plane16>, b: Bounds) -> Self {
        let c = img.c;
        let mut image = Vec::with_capacity((b.x1 - b.x0) * (b.y1 - b.y0) * c);
        let mut dv = Vec::new();
        for y in b.y0..b.y1 {
            image.extend_from_slice(&img.data[(y * img.w + b.x0) * c..(y * img.w + b.x1) * c]);
            if let Some(d) = depth {
                dv.extend_from_slice(&d.data[y * d.w + b.x0..y * d.w + b.x1]);
            }
        }
        Self { bounds: b, image, depth: dv }
    }

    fn restore(&self, img: &mut Image16, depth: Option<&mut Plane16>) {
        let b = self.bounds;
        let (w, c) = (b.x1 - b.x0, img.c);
        for (k, y) in (b.y0..b.y1).enumerate() {
            img.data[(y * img.w + b.x0) * c..(y * img.w + b.x1) * c].copy_from_slice(&self.image[k * w * c..(k + 1) * w * c]);
        }
        if let Some(d) = depth
            && !self.depth.is_empty()
        {
            for (k, y) in (b.y0..b.y1).enumerate() {
                d.data[y * d.w + b.x0..y * d.w + b.x1].copy_from_slice(&self.depth[k * w..(k + 1) * w]);
            }
        }
    }
}

/// A stroke as stored in a project.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct StrokeRecord {
    pub tool: Tool,
    pub frame: Option<usize>,
    pub offset: (i32, i32),
    pub points: Vec<Point>,
}

pub struct Stroke {
    tool: Tool,
    frame: Option<usize>,
    offset: (i32, i32),
    points: Vec<Point>,
    before: Option<Patch>,
    after: Option<Patch>,
}

struct Active {
    stroke: Stroke,
    stroker: Stroker,
    snapshot: Image16,
    snapshot_depth: Option<Plane16>,
    /// RGB for the colour tolerance when the image is not RGB itself.
    reference: Option<Image16>,
    bounds: Option<Bounds>,
}

/// Retouching state of one output: the rendered image, the edited copy and the stroke history.
pub struct Edits {
    pub base: Image16,
    pub base_depth: Option<Plane16>,
    pub current: Image16,
    pub depth: Option<Plane16>,
    pub strokes: Vec<Stroke>,
    redo: Vec<Stroke>,
    active: Option<Active>,
    pub sources: HashMap<usize, Arc<Image16>>,
    pub source_layers: HashMap<usize, Layer>,
    pub requested: HashSet<usize>,
    /// Clone source picked with Option-click, in image pixels.
    pub clone_source: Option<(i32, i32)>,
    /// Offset fixed by the first clone stroke after picking the source.
    pub clone_offset: Option<(i32, i32)>,
    /// Bumped on every change of `current` or `depth`.
    pub version: u64,
    /// Source map overlay with the depth code and `version` it shows.
    pub source_map: Option<(u16, u64, Layer)>,
}

impl Edits {
    pub fn new(base: Image16, depth: Option<Plane16>) -> Self {
        Self {
            current: base.clone(),
            depth: depth.clone(),
            base,
            base_depth: depth,
            strokes: Vec::new(),
            redo: Vec::new(),
            active: None,
            sources: HashMap::new(),
            source_layers: HashMap::new(),
            requested: HashSet::new(),
            clone_source: None,
            clone_offset: None,
            version: 0,
            source_map: None,
        }
    }

    pub fn is_edited(&self) -> bool {
        !self.strokes.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.strokes.is_empty() && self.active.is_none()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty() && self.active.is_none()
    }

    pub fn painting(&self) -> bool {
        self.active.is_some()
    }

    /// Start a stroke; `reference` replaces the image as colour reference.
    pub fn begin(&mut self, tool: Tool, frame: Option<usize>, offset: (i32, i32), reference: Option<Image16>) {
        self.active = Some(Active {
            stroke: Stroke { tool, frame, offset, points: Vec::new(), before: None, after: None },
            stroker: Stroker::new(),
            snapshot: self.current.clone(),
            snapshot_depth: self.depth.clone(),
            reference,
            bounds: None,
        });
    }

    pub fn records(&self) -> Vec<StrokeRecord> {
        self.strokes.iter().map(|s| StrokeRecord { tool: s.tool, frame: s.frame, offset: s.offset, points: s.points.clone() }).collect()
    }

    /// Paint recorded strokes; `code` gives a frame's depth code, `reference` the colour
    /// reference of an image that is not RGB.
    pub fn replay(&mut self, records: &[StrokeRecord], code: impl Fn(usize) -> u16, reference: impl Fn(&Image16) -> Option<Image16>) {
        for r in records {
            let colour = r.points.iter().any(|p| p.inv_tolerance != 0).then(|| reference(&self.current)).flatten();
            self.begin(r.tool, r.frame, r.offset, colour);
            for p in &r.points {
                self.add_point(*p, r.frame.map(&code).unwrap_or(0));
            }
            self.end();
        }
    }

    /// Bounding boxes of the strokes, `(x0, y0, x1, y1)`.
    pub fn edited_rects(&self) -> Vec<(usize, usize, usize, usize)> {
        self.strokes.iter().filter_map(|s| s.after.as_ref()).map(|p| (p.bounds.x0, p.bounds.y0, p.bounds.x1, p.bounds.y1)).collect()
    }

    /// Apply one point of the active stroke; returns the dirty rectangle.
    pub fn add_point(&mut self, p: Point, frame_code: u16) -> Option<(usize, usize, usize, usize)> {
        let a = self.active.as_mut()?;
        let reference = Some(a.reference.as_ref().unwrap_or(&a.snapshot));
        let bbox = match a.stroke.tool {
            Tool::CopySource => {
                let src = a.stroke.frame.and_then(|f| self.sources.get(&f))?.clone();
                copy_from_source_dab(&mut a.stroker, &mut self.current, self.depth.as_mut().map(|d| (d, frame_code)), &src, reference, &p)
            }
            Tool::Clone => clone_dab(&mut a.stroker, &mut self.current, &a.snapshot, a.stroke.offset, reference, &p),
            Tool::Erase => erase_dab(&mut a.stroker, &mut self.current, self.depth.as_mut().zip(self.base_depth.as_ref()), &self.base, reference, &p),
        };
        a.stroke.points.push(p);
        a.bounds = Bounds::grow(a.bounds, bbox);
        self.version += 1;
        let (x0, y0, x1, y1) = bbox;
        (x1 > x0 && y1 > y0).then_some((x0 as usize, y0 as usize, x1 as usize, y1 as usize))
    }

    pub fn end(&mut self) {
        let Some(mut a) = self.active.take() else { return };
        let Some(b) = a.bounds else { return };
        a.stroke.before = Some(Patch::take(&a.snapshot, a.snapshot_depth.as_ref(), b));
        a.stroke.after = Some(Patch::take(&self.current, self.depth.as_ref(), b));
        self.strokes.push(a.stroke);
        self.redo.clear();
    }

    /// Undo the last stroke; returns the dirty rectangle.
    pub fn undo(&mut self) -> Option<(usize, usize, usize, usize)> {
        let s = self.strokes.pop()?;
        let p = s.before.as_ref()?;
        p.restore(&mut self.current, self.depth.as_mut());
        let b = p.bounds;
        self.redo.push(s);
        self.version += 1;
        Some((b.x0, b.y0, b.x1, b.y1))
    }

    pub fn redo(&mut self) -> Option<(usize, usize, usize, usize)> {
        let s = self.redo.pop()?;
        let p = s.after.as_ref()?;
        p.restore(&mut self.current, self.depth.as_mut());
        let b = p.bounds;
        self.strokes.push(s);
        self.version += 1;
        Some((b.x0, b.y0, b.x1, b.y1))
    }

    pub fn revert_all(&mut self) {
        self.current = self.base.clone();
        self.depth = self.base_depth.clone();
        self.strokes.clear();
        self.redo.clear();
        self.active = None;
        self.version += 1;
    }
}

pub fn refresh(layer: &mut Layer, img: &Image16, transform: &DisplayTransform, (x0, y0, x1, y1): (usize, usize, usize, usize)) {
    let mut patch = Image16::new(x1 - x0, y1 - y0, 3);
    let row = patch.w * 3;
    for y in y0..y1 {
        patch.data[(y - y0) * row..(y - y0 + 1) * row].copy_from_slice(&img.data[(y * img.w + x0) * 3..(y * img.w + x1) * 3]);
    }
    layer.update_region(x0, y0, &display::color_image16(&patch, transform));
}

pub fn refresh_depth(layer: &mut Layer, depth: &Plane16, (x0, y0, x1, y1): (usize, usize, usize, usize)) {
    let mut patch = Plane16::new(x1 - x0, y1 - y0);
    for y in y0..y1 {
        patch.row_mut(y - y0).copy_from_slice(&depth.row(y)[x0..x1]);
    }
    layer.update_region(x0, y0, &display::depth_image(&patch));
}
