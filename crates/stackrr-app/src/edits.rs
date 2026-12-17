//! Retouching an output: the edited image, its depth map and the stroke history with undo.

use stackrr_core::detail::DetailTarget;
use stackrr_core::image::{Image16, Plane16};
use stackrr_core::retouch::{Point, Stroker, clone_dab, copy_detail_dab, copy_from_source_dab, erase_dab};
use stackrr_core::tone::ToneTarget;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Tool {
    CopySource,
    Clone,
    Erase,
    /// The source frame's fine detail where it is sharper, on the result's own tones.
    Detail,
}

impl Tool {
    /// Whether the tool paints from a source frame.
    pub fn uses_source(self) -> bool {
        matches!(self, Tool::CopySource | Tool::Detail)
    }
}

#[derive(Clone, Debug)]
pub struct Brush {
    pub tool: Tool,
    pub size: i32,
    pub hardness: i32,
    pub brightness: i32,
    /// 0 to 100. 100 disables colour selection.
    pub tolerance: i32,
    /// Copy: frame's structure in result's tone.
    pub keep_tone: bool,
    /// Copy & keep_tone: frame's tone too where it is darker.
    pub clear_glows: bool,
}

impl Default for Brush {
    fn default() -> Self {
        Self { tool: Tool::CopySource, size: 60, hardness: 50, brightness: 0, tolerance: 100, keep_tone: true, clear_glows: false }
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
    /// What a detail stroke paints toward.
    detail: Option<DetailTarget>,
    /// What keep-tone copy points paint toward.
    tone: ToneTarget,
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
    /// Aligned source frames to paint from, by frame index.
    pub sources: HashMap<usize, Arc<Image16>>,
    /// Bumped on every change of `current` or `depth`.
    pub version: u64,
    /// Pixels of the edited image per canvas pixel: 0.5 for the color planes of a raw.
    pub pixel_scale: f32,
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
            version: 0,
            pixel_scale: 1.0,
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
            detail: (tool == Tool::Detail).then(|| DetailTarget::new(self.pixel_scale)),
            tone: ToneTarget::new(),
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
                if p.keep_tone {
                    a.tone.prepare(&a.snapshot, &src, p.radius, a.stroker.bbox(&p, self.current.w, self.current.h));
                }
                let depth = self.depth.as_mut().map(|d| (d, frame_code));
                copy_from_source_dab(&mut a.stroker, &mut self.current, depth, &src, Some(&a.tone), reference, &p)
            }
            Tool::Clone => clone_dab(&mut a.stroker, &mut self.current, &a.snapshot, a.stroke.offset, reference, &p),
            Tool::Erase => erase_dab(&mut a.stroker, &mut self.current, self.depth.as_mut().zip(self.base_depth.as_ref()), &self.base, reference, &p),
            Tool::Detail => {
                let src = a.stroke.frame.and_then(|f| self.sources.get(&f))?.clone();
                let target = a.detail.as_mut()?;
                target.prepare(&a.snapshot, &src, a.stroker.bbox(&p, self.current.w, self.current.h));
                copy_detail_dab(&mut a.stroker, &mut self.current, self.depth.as_mut().map(|d| (d, frame_code)), &src, target, reference, &p)
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize, f: impl Fn(usize, usize) -> f32) -> Image16 {
        let mut img = Image16::new(w, h, 3);
        for y in 0..h {
            for x in 0..w {
                img.data[(y * w + x) * 3..][..3].fill((f(x, y).clamp(0.0, 1.0) * 65535.0).round() as u16);
            }
        }
        img
    }

    fn point(x: i32, y: i32, segment: bool) -> Point {
        Point { x, y, segment, radius: 30, brightness: 100, inv_tolerance: 0, hardness: 50, keep_tone: false, clear_glows: false, preview: false }
    }

    #[test]
    fn a_detail_stroke_brings_detail_keeps_the_tone_and_replays_the_same() {
        let (w, h) = (160, 120);
        let base = image(w, h, |x, _| 0.4 + 0.001 * x as f32);
        let source = image(w, h, |x, y| 0.405 + 0.001 * x as f32 + if (x / 2 + y / 2) % 2 == 0 { 0.1 } else { -0.1 });
        let paint = |e: &mut Edits| {
            e.begin(Tool::Detail, Some(0), (0, 0), None);
            for (i, x) in (50..=110).step_by(8).enumerate() {
                e.add_point(point(x, 60, i > 0), 0);
            }
            e.end();
        };
        let mut e = Edits::new(base.clone(), None);
        e.sources.insert(0, Arc::new(source.clone()));
        paint(&mut e);
        let px = |img: &Image16, x: usize, y: usize| img.data[(y * w + x) * 3] as f32 / 65535.0;
        // the checkers arrive in the middle of the stroke
        assert!((px(&e.current, 80, 60) - px(&e.current, 82, 60)).abs() > 0.15);
        // the mean over a whole checker period stays the base's
        let mean = |img: &Image16| (76..84).flat_map(|x| (56..64).map(move |y| (x, y))).map(|(x, y)| px(img, x, y)).sum::<f32>() / 64.0;
        assert!((mean(&e.current) - mean(&base)).abs() < 0.004, "{} against {}", mean(&e.current), mean(&base));
        // far from the stroke nothing changes
        assert_eq!(px(&e.current, 5, 5), px(&base, 5, 5));
        // a project's records paint the same pixels again
        let mut again = Edits::new(base, None);
        again.sources.insert(0, Arc::new(source));
        again.replay(&e.records(), |_| 0, |_| None);
        assert_eq!(again.current.data, e.current.data);
        assert_eq!(again.records()[0].tool, Tool::Detail);
    }

    #[test]
    fn keep_tone_copy_stroke_keeps_the_tone_and_replays_the_same() {
        let (w, h) = (200, 120);
        let base = image(w, h, |x, _| 0.4 + 0.001 * x as f32);
        // a darker frame with fine checkers, black (outside the frame) left of x 20
        let source = image(w, h, |x, y| if x < 20 { 0.0 } else { 0.3 + 0.001 * x as f32 + if (x / 2 + y / 2) % 2 == 0 { 0.1 } else { -0.1 } });
        let paint = |e: &mut Edits, keep_tone: bool| {
            e.begin(Tool::CopySource, Some(0), (0, 0), None);
            for (i, x) in (10..=150).step_by(8).enumerate() {
                e.add_point(Point { keep_tone, brightness: 0, ..point(x, 60, i > 0) }, 0);
            }
            e.end();
        };
        let px = |img: &Image16, x: usize, y: usize| img.data[(y * w + x) * 3] as f32 / 65535.0;
        let mean = |img: &Image16| (96..104).flat_map(|x| (56..64).map(move |y| (x, y))).map(|(x, y)| px(img, x, y)).sum::<f32>() / 64.0;
        let mut copy = Edits::new(base.clone(), None);
        copy.sources.insert(0, Arc::new(source.clone()));
        paint(&mut copy, false);
        let mut kept = Edits::new(base.clone(), None);
        kept.sources.insert(0, Arc::new(source.clone()));
        paint(&mut kept, true);
        // plain copy darkens the stroke, keep tone brings the checkers on the base's tone
        assert!(mean(&copy.current) < mean(&base) - 0.08);
        assert!((mean(&kept.current) - mean(&base)).abs() < 0.004, "{} against {}", mean(&kept.current), mean(&base));
        assert!((px(&kept.current, 100, 60) - px(&kept.current, 102, 60)).abs() > 0.15);
        // outside the frame nothing is painted
        assert_eq!(px(&kept.current, 12, 60), px(&base, 12, 60));
        // through a project file the same pixels again
        let json = serde_json::to_string(&kept.records()).unwrap();
        assert!(json.contains("\"keep_tone\":true"));
        let records: Vec<StrokeRecord> = serde_json::from_str(&json).unwrap();
        let mut again = Edits::new(base, None);
        again.sources.insert(0, Arc::new(source));
        again.replay(&records, |_| 0, |_| None);
        assert_eq!(again.current.data, kept.current.data);
    }

    #[test]
    fn points_without_the_flags_paint_plain_copy() {
        let json = r#"{"x":5,"y":6,"segment":false,"radius":30,"brightness":0,"inv_tolerance":0,"hardness":50,"preview":false}"#;
        let p: Point = serde_json::from_str(json).unwrap();
        assert!(!p.keep_tone && !p.clear_glows);
    }
}
