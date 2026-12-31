//! Painting on an output the way the app's brushes do: from a source frame, from another spot of
//! the output, or back to the rendered result, with undo. Shapes in canvas pixels become brush
//! strokes; a raw output is painted on its color planes, so DNG exports keep the strokes.

use crate::images::{self, Picture};
use crate::ops::{Priorities, SCORE_COLUMNS, score_row};
use crate::progress::Reporter;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use stackrr_app::edits::Tool;
use stackrr_app::output::Output;
use stackrr_app::regions::measure;
use stackrr_app::sheet;
use stackrr_app::stack::Stack;
use stackrr_core::depth::frame_code;
use stackrr_core::metrics::luma;
use stackrr_core::retouch::Point;
use stackrr_core::{Image, Rect};

/// What to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Paint from a source frame aligned onto the output.
    Copy,
    /// Paint a source frame's fine detail where it is sharper, on the output's own tones.
    Detail,
    /// Paint from another spot of the output.
    Clone,
    /// Paint the rendered result back.
    Erase,
    Undo,
    Redo,
    /// Remove every stroke.
    Clear,
}

/// A place to paint, in canvas pixels.
#[derive(Clone, Debug)]
pub enum Shape {
    Circle {
        x: f32,
        y: f32,
        r: f32,
    },
    /// A brush of radius `r` along the points.
    Line {
        points: Vec<(f32, f32)>,
        r: f32,
    },
    /// Filled with rows of a brush of radius `r`.
    Polygon {
        points: Vec<(f32, f32)>,
        r: f32,
    },
}

pub struct Request {
    pub action: Action,
    /// Copy: the source frame, as numbered in the stack.
    pub frame: Option<usize>,
    /// Clone: where to paint from, relative to the painted spot, canvas pixels.
    pub offset: (f32, f32),
    pub shapes: Vec<Shape>,
    pub hardness: i32,
    /// 0 to 100, 100 paints every pixel under the brush.
    pub tolerance: i32,
    /// Copy: -100 to 100, lighter or darker than the source frame.
    pub brightness: i32,
    /// Copy: the frame's structure on the output's own tone.
    pub keep_tone: bool,
    /// Copy with keep tone: the frame's tone too where it is darker.
    pub clear_glows: bool,
    pub zoom: usize,
}

/// The polylines that paint `shape`, each a list of canvas points, with the brush radius.
fn polylines(shape: &Shape) -> (Vec<Vec<(f32, f32)>>, f32) {
    match shape {
        Shape::Circle { x, y, r } => (vec![vec![(*x, *y)]], *r),
        Shape::Line { points, r } => (vec![points.clone()], *r),
        Shape::Polygon { points, r } => {
            // rows of the brush spread evenly so they overlap, each from edge to edge half a radius inside
            let (y0, y1) = points.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
            let (top, bottom) = (y0 + r / 2.0, y1 - r / 2.0);
            let n = if bottom <= top { 1 } else { ((bottom - top) / r).ceil() as usize + 1 };
            let mut rows = Vec::new();
            for i in 0..n {
                let y = if n == 1 { (y0 + y1) / 2.0 } else { top + (bottom - top) * i as f32 / (n - 1) as f32 };
                let mut xs: Vec<f32> = Vec::new();
                for (j, a) in points.iter().enumerate() {
                    let b = points[(j + 1) % points.len()];
                    if (a.1 <= y && b.1 > y) || (b.1 <= y && a.1 > y) {
                        xs.push(a.0 + (y - a.1) / (b.1 - a.1) * (b.0 - a.0));
                    }
                }
                xs.sort_by(f32::total_cmp);
                for pair in xs.chunks(2).filter(|p| p.len() == 2) {
                    let (a, b) = (pair[0] + r / 2.0, pair[1] - r / 2.0);
                    rows.push(if a < b { vec![(a, y), (b, y)] } else { vec![((pair[0] + pair[1]) / 2.0, y)] });
                }
            }
            (rows, *r)
        }
    }
}

/// Points every quarter radius along a polyline, as the app spaces a dragged brush.
fn densify(line: &[(f32, f32)], r: f32) -> Vec<(f32, f32)> {
    let step = (r / 4.0).max(1.0);
    let mut out = vec![line[0]];
    for w in line.windows(2) {
        let (a, b) = (w[0], w[1]);
        let n = ((b.0 - a.0).hypot(b.1 - a.1) / step).ceil().max(1.0) as usize;
        out.extend((1..=n).map(|i| (a.0 + (b.0 - a.0) * i as f32 / n as f32, a.1 + (b.1 - a.1) * i as f32 / n as f32)));
    }
    out
}

/// Most points the shapes of one call may hold, and most brush dabs they may paint.
const MAX_POINTS: usize = 100_000;
const MAX_DABS: f64 = 1_000_000.0;

/// Refuse shapes that cannot be painted: numbers that are not finite, points more than the output's
/// size away from it, a brush wider than the output, a shape that paints nothing, or more points and
/// dabs than one call may paint. Runs before anything walks the shapes.
fn check_shapes(shapes: &[Shape], offset: (f32, f32), c: Rect) -> Result<()> {
    let (w, h) = (c.width() as f32, c.height() as f32);
    let diagonal = w.hypot(h);
    ensure!(offset.0.is_finite() && offset.1.is_finite(), "offset needs finite numbers");
    let mut points = 0;
    let mut dabs = 0.0;
    for (i, s) in shapes.iter().enumerate() {
        let n = i + 1;
        let (pts, r) = match s {
            Shape::Circle { x, y, r } => (vec![(*x, *y)], *r),
            Shape::Line { points, r } | Shape::Polygon { points, r } => (points.clone(), *r),
        };
        ensure!(r.is_finite() && pts.iter().all(|p| p.0.is_finite() && p.1.is_finite()), "shape {n} holds a number that is not finite");
        ensure!(r <= diagonal, "shape {n}: r {r} is wider than the output");
        let near = |p: &(f32, f32)| (c.x1 as f32 - w..=c.x2 as f32 + w).contains(&p.0) && (c.y1 as f32 - h..=c.y2 as f32 + h).contains(&p.1);
        ensure!(pts.iter().all(near), "shape {n} has points far outside the output, which covers x {} to {} and y {} to {}", c.x1, c.x2, c.y1, c.y2);
        points += pts.len();
        ensure!(points <= MAX_POINTS, "the shapes hold more than {MAX_POINTS} points: paint them in several calls");
        let (lines, r) = polylines(s);
        ensure!(lines.iter().any(|l| !l.is_empty()), "shape {n} paints nothing: a line needs points, a polygon an area");
        let step = f64::from((r / 4.0).max(1.0));
        for line in lines.iter().filter(|l| !l.is_empty()) {
            let length: f64 = line.windows(2).map(|s| (f64::from(s[1].0 - s[0].0).hypot(f64::from(s[1].1 - s[0].1)) / step).ceil().max(1.0)).sum();
            dabs += 1.0 + length;
        }
    }
    ensure!(dabs <= MAX_DABS, "the shapes need {dabs} brush dabs, at most {MAX_DABS}: paint them in several calls or with a larger r");
    Ok(())
}

/// Canvas bounds of shapes with their brush.
fn bounds(shapes: &[Shape]) -> Option<Rect> {
    let mut b: Option<(f32, f32, f32, f32)> = None;
    for s in shapes {
        let (lines, r) = polylines(s);
        let pts: Vec<(f32, f32)> = match s {
            Shape::Polygon { points, .. } => points.clone(),
            _ => lines.concat(),
        };
        for (x, y) in pts {
            let (x0, y0, x1, y1) = b.unwrap_or((x, y, x, y));
            b = Some((x0.min(x - r), y0.min(y - r), x1.max(x + r), y1.max(y + r)));
        }
    }
    b.map(|(x0, y0, x1, y1)| Rect { x1: x0.floor() as i32, y1: y0.floor() as i32, x2: x1.ceil() as i32, y2: y1.ceil() as i32 })
}

/// Canvas rectangle of an edit rectangle `(x0, y0, x1, y1)`.
fn to_canvas(out: &Output, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> Rect {
    match &out.raw {
        Some(raw) => {
            let (a, b) = (raw.to_canvas(x0 as f32, y0 as f32), raw.to_canvas(x1 as f32, y1 as f32));
            Rect { x1: a.0.min(b.0).floor() as i32, y1: a.1.min(b.1).floor() as i32, x2: a.0.max(b.0).ceil() as i32, y2: a.1.max(b.1).ceil() as i32 }
        }
        None => {
            let (ox, oy) = out.origin();
            Rect { x1: x0 as i32 + ox, y1: y0 as i32 + oy, x2: x1 as i32 + ox, y2: y1 as i32 + oy }
        }
    }
}

/// Before and after side by side, each with a ruler.
fn before_after(before: &Image, after: &Image, at: (i32, i32), zoom: usize) -> Result<Picture> {
    let zoom = zoom.clamp(1, 6).min((780 / before.w.max(1)).max(1));
    let (a, b) = (sheet::ruled(before, at, zoom, 20), sheet::ruled(after, at, zoom, 20));
    let gap = 12;
    let mut img = Image::new(a.w + gap + b.w, a.h.max(b.h), 3);
    img.data.chunks_mut(3).for_each(|p| p.copy_from_slice(&[0.11, 0.11, 0.12]));
    for (src, dx) in [(&a, 0), (&b, a.w + gap)] {
        for y in 0..src.h {
            let row = &src.data[y * src.w * 3..(y + 1) * src.w * 3];
            img.data[(y * img.w + dx) * 3..(y * img.w + dx + src.w) * 3].copy_from_slice(row);
        }
    }
    if img.w > 1568 { images::jpeg(&img, 1568) } else { images::png(&img) }
}

/// Canvas rectangle of `r` clipped to the output.
fn clipped(out: &Output, r: Rect) -> Option<Rect> {
    let c = out.canvas_rect();
    let local = Rect { x1: r.x1 - c.x1, y1: r.y1 - c.y1, x2: r.x2 - c.x1, y2: r.y2 - c.y1 };
    let (x1, y1, x2, y2) = local.clip(c.width() as usize, c.height() as usize)?;
    Some(Rect { x1: x1 as i32 + c.x1, y1: y1 as i32 + c.y1, x2: x2 as i32 + c.x1, y2: y2 as i32 + c.y1 })
}

/// Union of edit rectangles.
fn union(rects: &[(usize, usize, usize, usize)]) -> Option<(usize, usize, usize, usize)> {
    rects.iter().copied().reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
}

/// Paint the shapes with `tool`: one stroke, one step to undo.
fn paint(out: &mut Output, tool: Tool, k: Option<usize>, req: &Request) -> Result<()> {
    let raw = out.raw.clone();
    let (ox, oy) = out.origin();
    let to_edit = |(x, y): (f32, f32)| match &raw {
        Some(r) => r.to_plane((x, y)),
        None => (x - ox as f32, y - oy as f32),
    };
    // raw outputs are painted on their color planes, half the canvas resolution
    let scale = if raw.is_some() { 2.0 } else { 1.0 };
    let offset = match tool {
        Tool::Clone => {
            let first = polylines(&req.shapes[0]).0.into_iter().flatten().next().context("the first shape paints nothing")?;
            let (a, b) = (to_edit(first), to_edit((first.0 + req.offset.0, first.1 + req.offset.1)));
            ((b.0 - a.0).round() as i32, (b.1 - a.1).round() as i32)
        }
        _ => (0, 0),
    };
    let reference = raw.as_ref().filter(|_| req.tolerance < 100).map(|r| r.rgb(&out.edits.current));
    let code = k.map(|k| frame_code(out.settings.method, k, out.frames.len())).unwrap_or(0);
    out.edits.begin(tool, k, offset, reference);
    for shape in &req.shapes {
        let (lines, radius) = polylines(shape);
        for line in lines.iter().filter(|l| !l.is_empty()) {
            for (i, q) in densify(line, radius).into_iter().enumerate() {
                let (x, y) = to_edit(q);
                let point = Point {
                    x: x.round() as i32,
                    y: y.round() as i32,
                    segment: i > 0,
                    radius: ((radius / scale).round() as i32).max(1),
                    brightness: match tool {
                        Tool::CopySource if req.keep_tone => 0,
                        Tool::CopySource => req.brightness.clamp(-100, 100),
                        _ => 100,
                    },
                    inv_tolerance: 100 - req.tolerance.clamp(0, 100),
                    hardness: req.hardness.clamp(0, 100),
                    keep_tone: tool == Tool::CopySource && req.keep_tone,
                    clear_glows: tool == Tool::CopySource && req.keep_tone && req.clear_glows,
                    preview: false,
                };
                out.edits.add_point(point, code);
            }
        }
    }
    out.edits.end();
    Ok(())
}

/// Paint, undo, redo or clear, and show the region before and after with its scores.
pub fn retouch(stack: &Stack, out: &mut Output, req: &Request, p: &Reporter) -> Result<(Value, Picture)> {
    let c = out.canvas_rect();
    let crop = |out: &Output, r: Rect| out.display_crop(r).map(|(img, _)| img).context("the region misses the output");
    let (rect, before) = match req.action {
        Action::Copy | Action::Detail | Action::Clone | Action::Erase => {
            ensure!(!req.shapes.is_empty(), "give shapes to paint");
            check_shapes(&req.shapes, req.offset, c)?;
            let rect = bounds(&req.shapes)
                .and_then(|b| clipped(out, b))
                .with_context(|| format!("the shapes miss the output, which covers x {} to {} and y {} to {}", c.x1, c.x2, c.y1, c.y2))?;
            let before = crop(out, rect)?;
            let (tool, k) = match req.action {
                Action::Copy | Action::Detail => {
                    let f = req.frame.context("copy and detail need the frame to paint from")?;
                    let k = out.frames.iter().position(|&x| x == f).with_context(|| format!("frame {f} is not part of this output"))?;
                    p.task(&format!("Aligning frame {f} onto the output"), 0.0, 0.4);
                    out.load_sources(&[k], &stack.decoder)?;
                    (if req.action == Action::Copy { Tool::CopySource } else { Tool::Detail }, Some(k))
                }
                Action::Clone => (Tool::Clone, None),
                _ => (Tool::Erase, None),
            };
            p.task("Painting", 0.4, 0.5);
            paint(out, tool, k, req)?;
            (rect, before)
        }
        Action::Undo => {
            let last = *out.edits.edited_rects().last().context("nothing to undo")?;
            let rect = clipped(out, to_canvas(out, last)).context("the stroke lies outside the output")?;
            let before = crop(out, rect)?;
            out.edits.undo();
            (rect, before)
        }
        Action::Redo => {
            // the stroke's place is known once it is back: look, step back for the before, redo
            let dirty = out.edits.redo().context("nothing to redo")?;
            let rect = clipped(out, to_canvas(out, dirty)).context("the stroke lies outside the output")?;
            out.edits.undo();
            let before = crop(out, rect)?;
            out.edits.redo();
            (rect, before)
        }
        Action::Clear => {
            let all = union(&out.edits.edited_rects()).context("no strokes to clear")?;
            let rect = clipped(out, to_canvas(out, all)).context("the strokes lie outside the output")?;
            let before = crop(out, rect)?;
            out.edits.revert_all();
            (rect, before)
        }
    };
    let after = crop(out, rect)?;
    p.task("Measuring the frames there", 0.5, 1.0);
    let m = measure(stack, out, &[rect], p)?;
    let scores = m.refs.into_iter().next().flatten().map(|mut reference| {
        let mut row =
            |img: &Image| ((img.w, img.h) == (reference.w, reference.h)).then(|| score_row(&reference.score(&luma(img)), &Priorities::default()));
        let b = row(&before);
        json!({ "before": b, "after": row(&after) })
    });
    let picture = before_after(&before, &after, (rect.x1, rect.y1), req.zoom)?;
    let json = json!({
        "rect": { "x": rect.x1, "y": rect.y1, "w": rect.width(), "h": rect.height() },
        "strokes": out.edits.strokes.len(),
        "can_undo": out.edits.can_undo(),
        "can_redo": out.edits.can_redo(),
        "scores": scores,
        "score_columns": SCORE_COLUMNS,
        "note": "left before, right after. The scores compare the region with the sharpest frames there. Judge by the image: where the stroke edge mixes two frames, doubling_pct rises a little even when nothing doubled",
        "image": picture.info(),
    });
    Ok((json, picture))
}
