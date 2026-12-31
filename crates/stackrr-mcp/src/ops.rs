//! The tools' work, run on the job thread. Each returns the JSON for the model and its images.

use crate::args::{AnimationFormatArg, OrderArg, PartArg, SettingsArgs};
use crate::images::{self, Picture};
use crate::paths::{self, Roots};
use crate::progress::Reporter;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use stackrr_app::export::{Export, FramesExport, default_name, shown_depth};
use stackrr_app::output::Output;
use stackrr_app::project::{Project, ProjectOutput, ProjectSource};
use stackrr_app::regions::{TILE, measure};
use stackrr_app::settings::{ExportFormat, StackSettings, natural_cmp};
use stackrr_app::sheet;
use stackrr_app::sources::{PreviewKind, aligned_regions, aligned_source, load_embedded};
use stackrr_app::stack::{PreviewOut, Stack};
use stackrr_core::depth::LayerAlpha;
use stackrr_core::metrics::{Agreement, Scores, SoleArea, luma};
use stackrr_core::{Image, Rect, Transform, Warning};
use stackrr_raw::Decoder;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Share of sharp pixels where neighbors disagree, below which a stack counts as still and above
/// which as moved. At preview size this sees gross motion only, fine motion shows in compare. The
/// camera's JPEGs read about a quarter higher than developed previews.
pub(crate) fn thresholds(kind: PreviewKind) -> (f32, f32) {
    match kind {
        PreviewKind::Developed => (0.05, 0.12),
        PreviewKind::Embedded => (0.075, 0.16),
    }
}

pub(crate) fn kind_name(kind: PreviewKind) -> &'static str {
    match kind {
        PreviewKind::Developed => "developed",
        PreviewKind::Embedded => "embedded",
    }
}

/// Longest side of a sheet. Claude scales larger images down anyway.
pub(crate) const SHEET_SIDE: usize = 1568;

/// Longest side of an enlarged region. A whole 20 MP frame at zoom 8 would be a gigapixel.
const ZOOMED_SIDE: usize = 4096;

/// `zoom` (1 to 8) lowered until a crop of `w` x `h` pixels enlarged by it fits `ZOOMED_SIDE`, never below 1.
fn fitting_zoom(w: usize, h: usize, zoom: usize) -> usize {
    let mut z = zoom.clamp(1, 8);
    while z > 1 && w.max(h) * z > ZOOMED_SIDE {
        z -= 1;
    }
    z
}

/// `x` rounded to `digits` decimals, for compact JSON.
pub fn r(x: f32, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (x as f64 * f).round() / f
}

/// How much each flaw costs in the ranking. The agent sets them from what its user cares about.
#[derive(Clone, Copy, Debug, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct Priorities {
    /// Doubled or overlapping structure (moved subject, misalignment, background drawn over the subject). Default 3
    pub doubling: Option<f32>,
    /// Detail lost against the sharpest frame. Default 2
    pub lost: Option<f32>,
    /// Pixels brighter or darker than every frame: glare, added contrast, dark rims. Default 1
    pub range: Option<f32>,
    /// Detail overshooting the sharpest frame: ringing, crunch. Default 1
    pub over: Option<f32>,
    /// Grain away from that of an average frame, per factor e. Default 0.1
    pub grain: Option<f32>,
}

impl Priorities {
    /// One number to rank variants, higher is better: detail kept minus the weighted flaws.
    pub fn score(&self, s: &Scores) -> f32 {
        s.r50
            - self.doubling.unwrap_or(3.0) * s.doubling
            - self.lost.unwrap_or(2.0) * s.lost
            - self.range.unwrap_or(1.0) * s.range
            - self.over.unwrap_or(1.0) * s.over
            - self.grain.unwrap_or(0.1) * s.grain.max(1e-3).ln().abs()
    }
}

pub const SCORE_COLUMNS: [&str; 8] = ["r50", "r10", "lost_pct", "doubling_pct", "range_pct", "over_pct", "grain", "score"];

pub fn score_row(s: &Scores, p: &Priorities) -> Vec<Value> {
    vec![
        json!(r(s.r50, 3)),
        json!(r(s.r10, 3)),
        json!(r(100.0 * s.lost, 2)),
        json!(r(100.0 * s.doubling, 1)),
        json!(r(100.0 * s.range, 2)),
        json!(r(100.0 * s.over, 2)),
        json!(r(s.grain, 3)),
        json!(r(p.score(s), 3)),
    ]
}

pub(crate) fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Longer side of previews for `n` frames: 1800 pixels, smaller for deep stacks so their
/// previews stay near 4 GB (16-bit RGB at 4:3, about 15 MB a frame at 1800).
pub fn preview_side(n: usize) -> usize {
    const BUDGET: f64 = 4e9;
    let per_pixel = 6.0 * 0.75;
    let side = (BUDGET / (n.max(1) as f64 * per_pixel)).sqrt();
    (side as usize).clamp(800, 1800)
}

/// Frame numbers of a stack of `n` without `exclude`.
pub fn included(n: usize, exclude: &[usize]) -> Vec<usize> {
    (0..n).filter(|k| !exclude.contains(k)).collect()
}

/// Where the frames of a stack come from.
pub enum Frames {
    Folder(String),
    Files(Vec<String>),
    Project(String),
}

pub struct Opened {
    pub stack: Stack,
    pub name: String,
    /// Settings new variants start from.
    pub base: StackSettings,
    pub baseline: PreviewOut,
    pub report: Value,
    /// Frames a project had unchecked.
    pub excluded: Vec<usize>,
    /// A project's outputs rendered again, with how many strokes each got back.
    pub outputs: Vec<(Output, usize)>,
}

/// `files` in `order`: names compare digits as numbers, capture times fall back to names.
fn sorted(mut files: Vec<PathBuf>, order: OrderArg, reverse: bool) -> Vec<PathBuf> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match order {
        OrderArg::Name => files.sort_by(|a, b| natural_cmp(&name(a), &name(b))),
        OrderArg::Time => {
            let mut timed: Vec<(Option<f64>, PathBuf)> =
                files.into_iter().map(|f| (stackrr_app::card::meta::read(&f, false).ok().and_then(|m| m.seconds), f)).collect();
            timed.sort_by(|(ta, a), (tb, b)| {
                let by_name = || natural_cmp(&name(a), &name(b));
                match (ta, tb) {
                    (Some(x), Some(y)) => x.total_cmp(y).then_with(by_name),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => by_name(),
                }
            });
            files = timed.into_iter().map(|(_, f)| f).collect();
        }
        OrderArg::Given => {}
    }
    if reverse {
        files.reverse();
    }
    files
}

/// Load and align a stack, stack a first preview with its settings, and describe every frame. A
/// project brings its settings, unchecked frames and outputs, which are rendered again with their
/// alignment and strokes.
#[allow(clippy::too_many_arguments)]
pub fn open_stack(
    roots: &Roots,
    from: Frames,
    order: Option<OrderArg>,
    reverse: bool,
    settings: Option<&SettingsArgs>,
    name: Option<&str>,
    side: Option<usize>,
    decoder: &Decoder,
    p: &Reporter,
) -> Result<Opened> {
    let (files, project, default_order) = match from {
        Frames::Folder(f) => {
            // each file checked too: a link in the folder may lead outside the roots
            let files = stackrr_io::collect_inputs(&[roots.readable(Path::new(&f))?])?;
            (files.iter().map(|f| roots.readable(f)).collect::<Result<_>>()?, None, OrderArg::Name)
        }
        Frames::Files(list) => {
            ensure!(!list.is_empty(), "no files given");
            (list.iter().map(|f| roots.readable(Path::new(f))).collect::<Result<_>>()?, None, OrderArg::Given)
        }
        Frames::Project(path) => {
            let path = roots.readable(Path::new(&path))?;
            ensure!(order.is_none() && !reverse, "a project keeps its frame order, leave out order and reverse");
            let pr = Project::load(&path)?;
            let (mut files, mut missing) = (Vec::new(), Vec::new());
            for s in &pr.sources {
                // absolute on another system (`/Volumes/...` on Windows): nothing to look for here
                if !s.path.is_absolute() {
                    missing.push(s.path.clone());
                    continue;
                }
                match roots.readable(&s.path) {
                    Ok(f) => files.push(f),
                    // only inside the roots: outside, the error says so whether the file is there or not
                    Err(e) if e.root_cause().downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {
                        missing.push(s.path.clone())
                    }
                    Err(e) => return Err(e).context("a frame of the project"),
                }
            }
            if let Some(first) = missing.first() {
                bail!(stackrr_app::project::missing_message(first, missing.len(), pr.sources.len()));
            }
            (files, Some((path, pr)), OrderArg::Given)
        }
    };
    let files = sorted(files, order.unwrap_or(default_order), reverse);
    let side = side.unwrap_or_else(|| preview_side(files.len()));
    let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "stack".into());
    let name = name.map(str::to_string).or_else(|| project.as_ref().map(|(p, _)| stem(p))).unwrap_or_else(|| stem(&files[0]));
    let saved = project.as_ref().map(|(_, pr)| pr.settings.clone()).unwrap_or_default();
    let base = settings.map_or_else(|| saved.clone(), |s| s.over(&saved));
    let excluded: Vec<usize> =
        project.as_ref().map(|(_, pr)| pr.sources.iter().enumerate().filter(|(_, s)| !s.enabled).map(|(k, _)| k).collect()).unwrap_or_default();
    let project_path = project.as_ref().map(|(p, _)| p.clone());
    let to_render = project.map(|(_, pr)| pr.outputs).unwrap_or_default();
    let loading = if to_render.is_empty() { 0.85 } else { 0.4 };
    p.task("Loading previews", 0.0, loading);
    let mut stack = Stack::open(files, side, PreviewKind::Developed, &base, decoder, p)?;
    p.task("Stacking a first preview", loading, loading + 0.1);
    let first = Some(included(stack.len(), &excluded)).filter(|f| f.len() >= 2).unwrap_or_else(|| (0..stack.len()).collect());
    let baseline = stack.preview(&base, &first, p)?;
    let report = frame_report(&mut stack).json;
    let mut outputs = Vec::new();
    let n = to_render.len() as f32;
    for (i, po) in to_render.into_iter().enumerate() {
        let from = loading + 0.1 + (0.9 - loading) * i as f32 / n;
        p.task(&format!("Rendering output {} of the project", i + 1), from, from + (0.9 - loading) / n);
        let transforms = Some(po.transforms).filter(|t| !t.is_empty());
        let mut out = stack.render_with(&po.settings, &po.frames, transforms, p)?;
        out.replay(&po.strokes, decoder).context("painting the project's strokes")?;
        if let Some(path) = &project_path {
            out.mark_saved(path);
        }
        outputs.push((out, po.strokes.len()));
    }
    Ok(Opened { stack, name, base, baseline, report, excluded, outputs })
}

/// A short description of settings: the method's label, plus what differs from the defaults.
pub fn describe(s: &StackSettings) -> String {
    let d = StackSettings::default();
    let mut parts = vec![s.label()];
    if !s.align {
        parts.push("not aligned".into());
    } else if s.limits != d.limits {
        let l = &s.limits;
        parts.push(format!("limits shift {}/{} %, scale {} %, rotation {} deg", l.horizontal, l.vertical, l.scale, l.rotation));
        if !l.brightness {
            parts.push("brightness not matched".into());
        }
    }
    if !s.auto_crop {
        parts.push("not cropped".into());
    }
    if !s.hot_pixels {
        parts.push("hot pixels kept".into());
    }
    if s.raw_planes {
        parts.push("raw planes".into());
    }
    parts.join(", ")
}

/// What open_stack and check_groups say about the frames of a stack.
pub(crate) struct FrameReport {
    /// The frame table, the agreement and the suggestions, for the model.
    pub json: Value,
    /// Share of the compared sharp pixels where neighbors disagree.
    pub share: Option<f32>,
    /// still, unsteady, moved or unknown.
    pub verdict: &'static str,
    /// Frames on either side of a pair of neighbors that disagree.
    pub disagreeing: Vec<usize>,
    /// Frames worth leaving out or checking: kind ("exclude", "exclude or check", "check", or
    /// "small_area" for a frame that is the only sharp source of a small part) and frame.
    pub suggested: Vec<(&'static str, usize)>,
}

/// Pixels per preview pixel a frame needs where it is clearly the sharpest, for that area to count.
const SMALL_AREA_SHARE: f32 = 5e-5;
/// Least share of the area's box those pixels fill: thin structure in one place, not noise
/// scattered over the image.
const SMALL_AREA_DENSITY: f32 = 0.02;

/// The frames at either end of `measured` (in stack order) for which `out` holds, up to the first
/// one it does not: end frames that only add blur. A frame kept for its small sharp area ends the
/// run, the frames past it lie inside the stack.
fn end_runs(measured: &[usize], out: impl Fn(usize) -> bool) -> Vec<usize> {
    let front: Vec<usize> = measured.iter().copied().take_while(|&k| out(k)).collect();
    let back = measured.iter().rev().copied().take_while(|&k| out(k)).filter(|k| !front.contains(k));
    front.iter().copied().chain(back).collect()
}

#[cfg(test)]
#[test]
fn end_runs_stop_at_a_kept_frame() {
    // 0 and 1 show nothing, 2 holds a small sharp area, 3 nothing, 4 and 5 the subject, 6 nothing
    let empty = [true, true, false, true, false, false, true];
    let small = [false, false, true, false, false, false, false];
    let runs = end_runs(&[0, 1, 2, 3, 4, 5, 6], |k| empty[k] && !small[k]);
    assert_eq!(runs, [0, 1, 6]);
    assert_eq!(end_runs(&[0, 1], |_| true), [0, 1]);
}

#[cfg(test)]
#[test]
fn enlarged_regions_stay_bounded() {
    assert_eq!([fitting_zoom(100, 80, 8), fitting_zoom(1000, 600, 8), fitting_zoom(5184, 3888, 8), fitting_zoom(10, 10, 0)], [8, 4, 1, 1]);
}

/// The frame table and the frames worth leaving out, with reasons. The measures come from the last
/// analysis of the stack, which may cover only some of its frames: the others show no measures.
pub(crate) fn frame_report(stack: &mut Stack) -> FrameReport {
    let n = stack.len();
    let measured: Vec<usize> = stack.last_reference().map(|(f, ..)| f.to_vec()).unwrap_or_default();
    let offset = stack.last_reference().and_then(|(_, c, _)| c).map_or((0, 0), |c| (c.x1, c.y1));
    let mut wins: Vec<Option<f32>> = vec![None; n];
    let mut luma: Vec<Option<f32>> = vec![None; n];
    // agreement of each measured frame with the next measured one
    let mut agree: Vec<Option<(usize, Agreement)>> = vec![None; n];
    let mut sole: Vec<Option<SoleArea>> = vec![None; n];
    let mut preview_area = 0.0;
    if let Some(r) = stack.last_reference_mut() {
        let w = r.wins();
        let a = r.agreement().to_vec();
        let s = r.sole_areas();
        preview_area = (r.w * r.h) as f32;
        for (i, &k) in measured.iter().enumerate() {
            wins[k] = w.get(i).copied();
            luma[k] = r.frame_luma.get(i).copied();
            sole[k] = s.get(i).copied();
            if let (Some(Some(x)), Some(&next)) = (a.get(i), measured.get(i + 1)) {
                agree[k] = Some((next, *x));
            }
        }
    }
    // where a frame without a share of the strongest detail is still clearly the sharpest
    let small_area = |k: usize| -> Option<Rect> {
        let a = sole[k]?;
        let (x0, y0, x1, y1) = a.rect;
        let boxed = ((x1 - x0) * (y1 - y0)).max(1) as f32;
        (a.pixels as f32 >= SMALL_AREA_SHARE * preview_area && a.pixels as f32 >= SMALL_AREA_DENSITY * boxed).then(|| {
            let r = Rect { x1: x0 as i32 + offset.0, y1: y0 as i32 + offset.1, x2: x1 as i32 + offset.0, y2: y1 as i32 + offset.1 };
            stack.to_canvas(r)
        })
    };
    let areas: Vec<Option<Rect>> = (0..n).map(small_area).collect();
    let t = stack.preview_transforms().to_vec();
    let (pw, ph) = stack.previews[0].size();
    let (cx, cy) = (pw as f32 / 2.0, ph as f32 / 2.0);
    let empty = |k: usize| wins[k].is_some_and(|w| w < 0.001);
    let mut flags: Vec<Vec<&str>> = vec![Vec::new(); n];
    for k in 0..n {
        if wins[k].is_none() {
            flags[k].push("not_measured");
        }
    }
    for k in end_runs(&measured, |k| empty(k) && areas[k].is_none()) {
        if !flags[k].contains(&"no_focus") {
            flags[k].push("no_focus");
        }
    }
    for (k, f) in flags.iter_mut().enumerate() {
        if empty(k) && !f.contains(&"no_focus") && !f.contains(&"small_area") {
            f.push(if areas[k].is_some() { "small_area" } else { "never_sharpest" });
        }
    }
    if !t.is_empty() {
        for (k, f) in flags.iter_mut().enumerate() {
            let mut near: Vec<f32> = (k.saturating_sub(2)..(k + 3).min(n)).filter(|&j| j != k).map(|j| t[j].brightness).collect();
            near.sort_by(f32::total_cmp);
            if let Some(&m) = near.get(near.len() / 2)
                && (t[k].brightness / m - 1.0).abs() > 0.1
            {
                f.push("brightness_jump");
            }
        }
    }
    // the subject moved, or the frames are misaligned, between neighbors that disagree
    for (k, a) in agree.iter().enumerate() {
        if let Some((next, a)) = a
            && (a.median < 0.4 || a.unsteady > 0.5)
        {
            flags[k].push("moved_after");
            flags[*next].push("moved_before");
        }
    }
    for w in stack.warnings() {
        if let Warning::AbnormalMagnification(k) = w
            && *k < n
        {
            flags[*k].push("out_of_focus_order");
        }
    }
    let rows: Vec<Value> = (0..n)
        .map(|k| {
            let (gain, scale, rot, sx, sy) = match t.get(k) {
                Some(t) => {
                    let (fx, fy) = t.mapping().forward(cx, cy);
                    (t.brightness, (t.mag[0] - 1.0) * 100.0, t.rotation, (fx - cx) / stack.scale, (fy - cy) / stack.scale)
                }
                None => (1.0, 0.0, 0.0, 0.0, 0.0),
            };
            let next = agree[k].map(|(_, a)| json!([r(a.median, 2), r(100.0 * a.unsteady, 0)]));
            json!([
                k,
                name_of(&stack.files[k]),
                wins[k].map(|w| r(100.0 * w, 1)),
                next,
                r(gain, 3),
                r(scale, 2),
                r(rot, 2),
                r(sx, 1),
                r(sy, 1),
                luma[k].map(|l| r(l, 3)),
                flags[k]
            ])
        })
        .collect();
    let mut suggest = Vec::new();
    let mut suggested = Vec::new();
    for (k, f) in flags.iter().enumerate() {
        let why = if f.contains(&"no_focus") {
            Some(("exclude", "sharpest nowhere. End frames like this only add blur and halos to C and D".to_string()))
        } else if f.contains(&"brightness_jump") {
            Some(("exclude or check", "brightness differs from its neighbors (flash did not fire?)".to_string()))
        } else if let Some(a) = areas[k].filter(|_| f.contains(&"small_area")) {
            Some((
                "check",
                format!(
                    "sharpest only in a small area, x {} y {} w {} h {}: often a thin or faint part of the subject (an antenna tip, a leg, a near petal) that no other frame holds. View the frame aligned onto an output there before leaving it out",
                    a.x1,
                    a.y1,
                    a.width(),
                    a.height()
                ),
            ))
        } else if f.contains(&"moved_after") || f.contains(&"moved_before") {
            Some((
                "check",
                "its fine structure disagrees with a neighbor (subject moved or misaligned). C and D double it, A and B less, leaving it out may help".to_string(),
            ))
        } else if f.contains(&"never_sharpest") {
            Some(("check", "sharpest nowhere in the middle of the stack (blurred or a duplicate)".to_string()))
        } else {
            None
        };
        if let Some((kind, why)) = why {
            suggest.push(json!({ "frame": k, "file": name_of(&stack.files[k]), "why": format!("{kind}: {why}") }));
            // check_groups lists these apart, they are the reason to keep a frame
            let key = if kind == "check" && f.contains(&"small_area") && areas[k].is_some() { "small_area" } else { kind };
            suggested.push((key, k));
        }
    }
    // the share of all compared sharp pixels where neighbors disagree
    let (mut bad, mut total) = (0.0f64, 0usize);
    for (_, a) in agree.iter().flatten() {
        bad += (a.unsteady * a.pixels as f32) as f64;
        total += a.pixels;
    }
    let share = (total > 0).then_some((bad / total as f64) as f32);
    let (still, moved) = thresholds(stack.kind);
    let (verdict, says) = match share {
        Some(s) if s < still => ("still", "neighboring frames agree where they are sharp"),
        Some(s) if s < moved => ("unsteady", "parts disagree between neighbors, expect doubling there, most with C and D"),
        Some(_) => ("moved", "the subject moved, every method doubles structure. Stack the steady runs of frames apart, or skip the stack"),
        None => ("unknown", "too little sharp overlap between neighbors"),
    };
    let disagree: Vec<(usize, usize, Agreement)> =
        agree.iter().enumerate().filter_map(|(k, a)| a.filter(|(_, a)| a.median < 0.4 || a.unsteady > 0.5).map(|(next, a)| (k, next, a))).collect();
    let pairs: Vec<Value> = disagree.iter().map(|(k, next, a)| json!([k, next, r(a.median, 2), r(100.0 * a.unsteady, 0)])).collect();
    let json = json!({
        "agreement": {
            "unsteady_pct": share.map(|s| r(100.0 * s, 1)),
            "verdict": format!("{verdict}: {says}"),
            "previews": kind_name(stack.kind),
            "still_below_pct": r(100.0 * still, 1),
            "moved_above_pct": r(100.0 * moved, 1),
            "disagreeing_pairs": { "columns": ["frame", "next", "median", "unsteady_pct"], "rows": pairs },
        },
        "columns": ["frame", "file", "wins_pct", "agree_next", "gain", "scale_pct", "rotation", "shift_x", "shift_y", "mean", "flags"],
        "rows": rows,
        "suggested": suggest,
        "warnings": stack.warnings().iter().map(|w| warning_json(w, &stack.files)).collect::<Vec<_>>(),
    });
    let disagreeing = disagree.iter().flat_map(|(k, next, _)| [*k, *next]).collect();
    FrameReport { json, share, verdict, disagreeing, suggested }
}

pub fn warning_json(w: &Warning, files: &[PathBuf]) -> Value {
    match w {
        Warning::BrightnessDeviation(d) => json!({ "kind": "brightness_varies", "pct": r(100.0 * d, 1) }),
        Warning::AbnormalMagnification(k) => {
            json!({ "kind": "out_of_focus_order", "frame": k, "file": files.get(*k).map(|f| name_of(f)).unwrap_or_default() })
        }
        Warning::WrappedWeights(n) => json!({ "kind": "wrapped_weights", "count": n }),
    }
}

/// Stack `variants` of the previews on `frames`, one after the other.
pub fn previews(stack: &mut Stack, variants: &[StackSettings], frames: &[usize], p: &Reporter) -> Result<Vec<PreviewOut>> {
    let n = variants.len().max(1) as f32;
    variants
        .iter()
        .enumerate()
        .map(|(i, s)| {
            p.task(&format!("Preview {}", s.label()), i as f32 / n, (i + 1) as f32 / n);
            stack.preview(s, frames, p)
        })
        .collect()
}

/// `crop` (covering canvas `covered`) placed in a cell for canvas rectangle `r`.
pub(crate) fn cell(crop: Option<(Image, Rect)>, r: Rect) -> Option<Image> {
    let (img, covered) = crop?;
    let (w, h) = (r.width() as usize, r.height() as usize);
    let mut c = Image::new(w, h, 3);
    c.data.chunks_mut(3).for_each(|p| p.copy_from_slice(&[0.11, 0.11, 0.12]));
    let (dx, dy) = ((covered.x1 - r.x1).max(0) as usize, (covered.y1 - r.y1).max(0) as usize);
    for y in 0..img.h.min(h.saturating_sub(dy)) {
        for x in 0..img.w.min(w.saturating_sub(dx)) {
            let p = img.px(x, y);
            let last = img.c - 1;
            c.data[((y + dy) * w + x + dx) * 3..][..3].copy_from_slice(&[p[0], p[1.min(last)], p[2.min(last)]]);
        }
    }
    Some(c)
}

pub struct CompareOut {
    pub json: Value,
    pub sheet: Picture,
}

/// A sheet of the hard regions (or `regions`) across outputs, with the sharpest source frame of
/// each region in the last column, scored at full resolution.
#[allow(clippy::too_many_arguments)]
pub fn compare(
    stack: &mut Stack,
    outputs: &[(String, Arc<Mutex<Output>>)],
    previews: Vec<Option<Arc<PreviewOut>>>,
    regions: Option<Vec<Rect>>,
    count: usize,
    zoom: usize,
    best_frame: bool,
    priorities: &Priorities,
    p: &Reporter,
) -> Result<CompareOut> {
    let first = outputs.first().context("no outputs to compare")?;
    let frames = crate::locked(&first.1)?.frames.clone();
    let canvas: Vec<Rect> = match regions {
        Some(r) => r,
        None => {
            // previews of every output on the first output's frames, for the region finder
            p.task("Finding the hard regions", 0.0, 0.3);
            let mut shown: Vec<Arc<PreviewOut>> = Vec::new();
            for ((_, o), kept) in outputs.iter().zip(previews) {
                let settings = crate::locked(o)?.settings.clone();
                let pv = match kept.filter(|k| k.frames == frames) {
                    Some(k) => k,
                    None => Arc::new(stack.preview(&settings, &frames, p)?),
                };
                shown.push(pv);
            }
            let refs: Vec<&PreviewOut> = shown.iter().map(|s| &**s).collect();
            stack.hard_regions(&refs, count, p)?
        }
    };
    if canvas.is_empty() {
        bail!("no detailed regions found, give regions by hand");
    }
    p.task("Measuring the frames at full resolution", 0.3, 0.9);
    let mut m = {
        let out = crate::locked(&first.1)?;
        measure(stack, &out, &canvas, p)?
    };
    p.step(0.9, "Composing the sheet");
    let mut cells: Vec<Vec<Option<Image>>> = Vec::new();
    let mut regions_json = Vec::new();
    for (j, rect) in canvas.iter().enumerate() {
        let crops: Vec<Option<(Image, Rect)>> =
            outputs.iter().map(|(_, o)| crate::locked(o).map(|o| o.display_crop(*rect))).collect::<Result<_>>()?;
        let mut v = json!({ "n": j + 1, "x": rect.x1, "y": rect.y1, "w": rect.width(), "h": rect.height() });
        let sharpest = m.refs[j].as_ref().and_then(|r| {
            let shares = r.shares((0, 0, r.w, r.h));
            shares.into_iter().enumerate().max_by(|a, b| a.1.total_cmp(&b.1))
        });
        if let Some((i, share)) = sharpest {
            let k = frames[i];
            v["sharpest_frame"] = json!(k);
            v["file"] = json!(name_of(&stack.files[k]));
            v["share"] = json!(r(share, 2));
        }
        if let Some(reference) = m.refs[j].as_mut() {
            let rows: Vec<Value> = crops
                .iter()
                .map(|c| match c {
                    Some((img, _)) if (img.w, img.h) == (reference.w, reference.h) => json!(score_row(&reference.score(&luma(img)), priorities)),
                    _ => Value::Null,
                })
                .collect();
            v["scores"] = json!(rows);
        }
        regions_json.push(v);
        let mut row: Vec<Option<Image>> = crops.into_iter().map(|c| cell(c, *rect)).collect();
        if best_frame {
            row.push(sharpest.and_then(|(i, _)| cell(m.crops[i][j].clone(), *rect)));
        }
        cells.push(row);
    }
    let mut columns: Vec<String> =
        outputs.iter().map(|(id, o)| crate::locked(o).map(|o| format!("{id} {}", o.settings.label()))).collect::<Result<_>>()?;
    if best_frame {
        columns.push("sharpest frame".into());
    }
    let rows: Vec<String> = regions_json
        .iter()
        .map(|v| match (best_frame, v["sharpest_frame"].as_u64()) {
            (true, Some(k)) => format!("{} F{k}", v["n"]),
            _ => format!("{}", v["n"]),
        })
        .collect();
    let mut zoom = zoom.clamp(1, 6);
    let mut img = sheet::grid(&columns, &rows, &cells, TILE, zoom);
    while img.w.max(img.h) > SHEET_SIDE && zoom > 1 {
        zoom -= 1;
        img = sheet::grid(&columns, &rows, &cells, TILE, zoom);
    }
    let picture = images::png(&img)?;
    let json = json!({
        "columns": columns,
        "score_columns": SCORE_COLUMNS,
        "zoom": zoom,
        "regions": regions_json,
        "image": picture.info(),
    });
    Ok(CompareOut { json, sheet: picture })
}

/// A crop of an output with a ruler, the frames ranked by detail inside it at full resolution,
/// and which frames the output took there.
pub fn inspect(stack: &mut Stack, out: &Output, rect: Rect, zoom: usize, p: &Reporter) -> Result<(Value, Picture)> {
    let (crop, covered) = out.display_crop(rect).context("the rectangle misses the output")?;
    let zoom = fitting_zoom(crop.w, crop.h, zoom);
    let img = sheet::ruled(&crop, (covered.x1, covered.y1), zoom, 20);
    let picture = images::png(&img)?;
    p.task("Measuring the frames at full resolution", 0.0, 1.0);
    let m = measure(stack, out, &[covered], p)?;
    let (sharp, scores) = match m.refs.into_iter().next().flatten() {
        Some(mut reference) => {
            let mut ranked: Vec<(usize, f32)> = reference
                .shares((0, 0, reference.w, reference.h))
                .into_iter()
                .enumerate()
                .map(|(i, s)| (out.frames[i], s))
                .filter(|(_, s)| *s > 0.0)
                .collect();
            ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
            let sharp: Vec<Value> =
                ranked.iter().take(5).map(|(k, s)| json!({ "frame": k, "file": name_of(&stack.files[*k]), "share": r(*s, 2) })).collect();
            let scores = ((crop.w, crop.h) == (reference.w, reference.h)).then(|| score_row(&reference.score(&luma(&crop)), &Priorities::default()));
            (sharp, scores)
        }
        None => (Vec::new(), None),
    };
    // the frames the output took inside the rectangle, from its depth map
    let used = stackrr_app::export::shown_depth(&out.edits, out.raw.as_deref()).map(|d| {
        let (ox, oy) = out.origin();
        let f = d.w as f32 / out.size().0 as f32;
        let at = |v: i32, o: i32| ((v - o) as f32 * f) as i32;
        let local = Rect { x1: at(covered.x1, ox), y1: at(covered.y1, oy), x2: at(covered.x2, ox), y2: at(covered.y2, oy) };
        let n = out.frames.len();
        let mut count = vec![0usize; n];
        if let Some((x1, y1, x2, y2)) = local.clip(d.w, d.h) {
            for y in y1..y2 {
                for x in x1..x2 {
                    count[stackrr_core::depth::frame_at(out.settings.method, d.get(x, y), n).min(n - 1)] += 1;
                }
            }
        }
        let total: usize = count.iter().sum();
        let mut v: Vec<(usize, f32)> =
            count.iter().enumerate().filter(|(_, c)| **c > 0).map(|(i, c)| (out.frames[i], *c as f32 / total.max(1) as f32)).collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        v.into_iter().take(5).map(|(k, s)| json!({ "frame": k, "share": r(s, 2) })).collect::<Vec<_>>()
    });
    let json = json!({
        "rect": { "x": covered.x1, "y": covered.y1, "w": covered.width(), "h": covered.height() },
        "zoom": zoom,
        "scores": scores,
        "score_columns": SCORE_COLUMNS,
        "sharpest_frames": sharp,
        "frames_used": used,
        "image": picture.info(),
    });
    Ok((json, picture))
}

/// Where outputs of a stack go: `<root>/<capture date>/<name>/`.
pub fn default_dir(root: &Path, stack: &Stack, name: &str) -> PathBuf {
    let date = stack.captured.as_deref().and_then(|c| c.get(..10)).map(|d| d.replace(':', "-")).unwrap_or_else(|| "undated".into());
    root.join(date).join(name)
}

/// Copy the stack's frames into `dir/sources` when they sit on a camera card, so the project
/// still finds them after the card is formatted. Returns the paths the project refers to.
fn import(roots: &Roots, stack: &Stack, dir: &Path, p: &Reporter) -> Result<Vec<PathBuf>> {
    if !stack.files.iter().any(|f| paths::card_root(f).is_some()) {
        return Ok(stack.files.clone());
    }
    // checked again once it exists: a link of that name may lead elsewhere
    let to = roots.writable(&dir.join("sources"))?;
    std::fs::create_dir_all(&to).with_context(|| format!("creating {}", to.display()))?;
    let to = roots.writable(&to)?;
    let n = stack.files.len() as f32;
    let mut out = Vec::new();
    for (i, f) in stack.files.iter().enumerate() {
        p.step(0.5 * i as f32 / n, "Copying the frames from the card");
        let dest = to.join(f.file_name().context("frame without a name")?);
        // verified like an archive copy: an earlier identical copy is kept, a different file of
        // the same name stops the export
        crate::archive::copy_verified(f, &dest)?;
        out.push(dest);
    }
    Ok(out)
}

/// Where an export writes and what.
pub struct ExportJob<'a> {
    pub format: ExportFormat,
    pub parts: &'a [PartArg],
    pub alpha: LayerAlpha,
    pub animation: AnimationFormatArg,
    pub aligned: bool,
    /// Height of a model's relief in % of the width.
    pub model_depth: f64,
    /// Whether first frame is nearest in a model, `None` for auto.
    pub model_near: Option<bool>,
    pub dir: &'a Path,
    pub name: Option<&'a str>,
    pub overwrite: bool,
    pub default_parts: bool,
}

/// Write the parts of an output: the image, a project with `others` (the stack's other outputs),
/// the depth map, layers, an animation, a 3D model, the transforms. Returns the project written, if
/// one was.
pub fn export(
    roots: &Roots,
    stack: &Stack,
    out: &Output,
    others: Vec<ProjectOutput>,
    job: &ExportJob,
    p: &Reporter,
) -> Result<(Value, Option<PathBuf>)> {
    if let Some(n) = job.name {
        crate::archive::check_name(n)?;
    }
    let dir = roots.writable(job.dir)?;
    let ext = job.format.extension();
    let (file, stem) = match job.name {
        Some(n) if Path::new(n).extension().is_some() => {
            (n.to_string(), Path::new(n).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())
        }
        Some(n) => (format!("{n}.{ext}"), n.to_string()),
        None => {
            let f = default_name(&out.files, &out.settings, ext, "");
            let stem = f.strip_suffix(&format!(".{ext}")).unwrap_or(&f).to_string();
            (f, stem)
        }
    };
    let target = |part: PartArg| match part {
        PartArg::Image => dir.join(&file),
        PartArg::Project => dir.join(format!("{stem}.{}", stackrr_app::project::EXTENSION)),
        PartArg::Depth => dir.join(format!("{stem}_depth.tif")),
        PartArg::Layers => dir.join(format!("{stem}_layers")),
        PartArg::Animation => dir.join(format!("{stem}_animation.{}", job.animation.extension())),
        PartArg::Model => dir.join(format!("{stem}_3d.glb")),
        PartArg::Transforms => dir.join(format!("{stem}_transforms.json")),
    };
    let mut parts: Vec<PartArg> = Vec::new();
    for &part in job.parts {
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    ensure!(!parts.is_empty(), "nothing to write, give parts");
    // project this output was saved to or opened from has ownership. Writing again updates.
    let ours =
        |t: &Path| out.saved.as_ref().is_some_and(|(_, s)| matches!((std::fs::canonicalize(s), std::fs::canonicalize(t)), (Ok(a), Ok(b)) if a == b));
    let mut kept = None;
    for &part in &parts {
        let t = target(part);
        if !t.exists() || job.overwrite || (part == PartArg::Project && ours(&t)) {
            continue;
        }
        if part == PartArg::Project && job.default_parts {
            kept = Some(t);
            continue;
        }
        bail!("{} exists, pass overwrite or another name", t.display());
    }
    if kept.is_some() {
        parts.retain(|&x| x != PartArg::Project);
    }
    if parts.contains(&PartArg::Transforms) && out.result.transforms.is_empty() {
        bail!("this output was not aligned, it has no transforms");
    }
    if parts.contains(&PartArg::Model) && !(0.0..=100.0).contains(&job.model_depth) {
        bail!("model_depth {} is outside 0 to 100", job.model_depth);
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let t0 = Instant::now();
    let mut written = Vec::new();
    let mut imported = false;
    let mut project = None;
    let n = parts.len() as f32;
    for (i, &part) in parts.iter().enumerate() {
        let path = target(part);
        p.task(&format!("Writing {}", path.file_name().map(|f| f.to_string_lossy()).unwrap_or_default()), i as f32 / n, (i + 1) as f32 / n);
        let frames_export =
            || FramesExport::new(&out.files, &out.settings, &out.result, &out.edits, out.raw.as_ref(), job.alpha, stack.icc.clone(), &stack.decoder);
        match part {
            PartArg::Image => {
                Export::new(job.format, &out.files, &out.settings, &out.result, &out.edits, out.raw.as_ref(), stack.icc.clone()).write(&path)?;
            }
            PartArg::Project => {
                let sources = import(roots, stack, &dir, p)?;
                imported = sources.first() != stack.files.first();
                let list = sources.iter().enumerate().map(|(k, s)| ProjectSource { path: s.clone(), enabled: out.frames.contains(&k) }).collect();
                let mut outputs = vec![out.project_output(|k| k)];
                outputs.extend(others.iter().map(|o| ProjectOutput {
                    settings: o.settings.clone(),
                    frames: o.frames.clone(),
                    transforms: o.transforms.clone(),
                    strokes: o.strokes.clone(),
                }));
                Project::of(list, out.settings.clone(), outputs).save(&path)?;
                project = Some(path.clone());
            }
            PartArg::Depth => {
                let depth =
                    shown_depth(&out.edits, out.raw.as_deref()).or_else(|| out.result.depth.clone()).context("this output has no depth map")?;
                stackrr_io::save_gray16(&depth, &path)?;
            }
            PartArg::Layers => {
                // the folder may be a link that leads elsewhere
                frames_export().write_layers(&roots.writable(&path)?, |_| ())?;
            }
            PartArg::Animation => {
                frames_export().write_animation(&path, job.aligned, |_| ())?;
            }
            PartArg::Model => {
                frames_export().write_model(&path, job.model_depth as f32 / 100.0, job.model_near, |_| ())?;
            }
            PartArg::Transforms => stackrr_io::transforms::save_transforms(&path, &out.files, &out.result.transforms)?,
        }
        let entry = if path.is_dir() {
            json!({ "path": path, "files": std::fs::read_dir(&path)?.count() })
        } else {
            json!({ "path": path, "bytes": std::fs::metadata(&path)?.len() })
        };
        written.push(entry);
    }
    let mut json = json!({ "written": written, "sources_copied": imported, "seconds": r(t0.elapsed().as_secs_f32(), 1) });
    if let Some(k) = kept {
        json["project_kept"] = json!({
            "path": k,
            "note": "a project of another output or session is there, left as it was. It does not hold this output: export parts [\"project\"] with another name, or with overwrite to replace it",
        });
    }
    Ok((json, project))
}

/// An image cropped to canvas or pixel rectangle `r` with a ruler, or fitted within `side`.
fn shown(img: &Image, at: (i32, i32), rect: Option<Rect>, zoom: usize, side: usize) -> Result<(Picture, Option<Rect>)> {
    match rect {
        Some(r) => {
            let local = Rect { x1: r.x1 - at.0, y1: r.y1 - at.1, x2: r.x2 - at.0, y2: r.y2 - at.1 };
            let (x1, y1, x2, y2) = local.clip(img.w, img.h).context("the rectangle misses the image")?;
            let clip = Rect { x1: x1 as i32, y1: y1 as i32, x2: x2 as i32, y2: y2 as i32 };
            let covered = Rect { x1: clip.x1 + at.0, y1: clip.y1 + at.1, x2: clip.x2 + at.0, y2: clip.y2 + at.1 };
            let crop = img.cropped(clip);
            let ruled = sheet::ruled(&crop, (covered.x1, covered.y1), fitting_zoom(crop.w, crop.h, zoom), 20);
            Ok((images::png(&ruled)?, Some(covered)))
        }
        None => Ok((images::jpeg(img, side)?, None)),
    }
}

fn rect_json(r: Option<Rect>) -> Value {
    r.map_or(Value::Null, |r| json!({ "x": r.x1, "y": r.y1, "w": r.width(), "h": r.height() }))
}

/// Any image file the server reads: whole (a raw as its embedded JPEG unless `develop`) or a region
/// in its own pixels, developed.
pub fn view_file(path: &Path, rect: Option<Rect>, zoom: usize, side: usize, develop: bool, decoder: &Decoder) -> Result<(Value, Picture)> {
    let raw = stackrr_io::is_raw_path(path);
    let embedded = if raw && rect.is_none() && !develop { load_embedded(path, side).ok().flatten() } else { None };
    let (img, size, how) = match embedded {
        Some(pv) => (pv.frame.image, pv.size, "the camera's embedded JPEG (regions develop the raw, which can be a few pixels smaller)"),
        None if raw => {
            let file = decoder.decode(path)?;
            let look = stackrr_raw::camera_look(&file);
            let o = file.orientation();
            let full = file.image.crop_area.map(|r| (r.d.w, r.d.h)).unwrap_or((file.image.width, file.image.height));
            // a region needs every pixel, a whole view only its size
            let img = match rect {
                Some(_) => stackrr_raw::develop(&file.image, &look, None)?,
                None => stackrr_raw::develop_binned(&file.image, &look, Some(side))?,
            };
            (img.oriented(o), o.display_size(full.0, full.1), "developed with the camera's white balance and tone curve")
        }
        None => {
            let f = stackrr_io::load_frame(path)?;
            let size = (f.image.w, f.image.h);
            (f.image, size, "as stored")
        }
    };
    let (picture, covered) = shown(&img, (0, 0), rect, zoom, side)?;
    let json = json!({
        "file": path,
        "size": [size.0, size.1],
        "shown": how,
        "rect": rect_json(covered),
        "image": picture.info(),
    });
    Ok((json, picture))
}

/// An output whole or a region of it (with what `inspect` measures there), or one of its frames
/// aligned onto it.
pub fn view_output(
    stack: &mut Stack,
    out: &Output,
    frame: Option<usize>,
    rect: Option<Rect>,
    zoom: usize,
    side: usize,
    p: &Reporter,
) -> Result<(Value, Picture)> {
    let Some(k) = frame else {
        if let Some(r) = rect {
            return inspect(stack, out, r, zoom, p);
        }
        let (img, covered) = out.display_crop(out.canvas_rect()).context("the output is empty")?;
        let picture = images::jpeg(&img, side)?;
        let json = json!({ "canvas_rect": rect_json(Some(covered)), "label": describe(&out.settings), "image": picture.info() });
        return Ok((json, picture));
    };
    let i = out.frames.iter().position(|&f| f == k).with_context(|| format!("frame {k} is not part of this output"))?;
    let t = out.result.transforms.get(i).copied().unwrap_or_else(Transform::zero);
    let defects = out.result.raw.as_ref().map(|r| r.defects.clone()).unwrap_or_default();
    let raw = out.raw.as_deref().map(|r| (r, &defects));
    p.task(&format!("Aligning frame {k}"), 0.0, 1.0);
    let (picture, covered) = match rect {
        Some(r) => {
            let parts = aligned_regions(&out.files[i], &t, out.result.crop, raw, &out.result.look, &stack.decoder, out.origin(), &[r])?;
            let (img, at) = parts.into_iter().next().flatten().context("the rectangle misses the output")?;
            shown(&img, (at.x1, at.y1), Some(at), zoom, side)?
        }
        None => {
            let src = aligned_source(&out.files[i], &t, out.result.crop, raw, &out.result.look, &stack.decoder)?;
            let img = src.developed.unwrap_or_else(|| src.image.to_unit());
            (images::jpeg(&img, side)?, None)
        }
    };
    let json = json!({
        "frame": k,
        "file": name_of(&out.files[i]),
        "rect": rect_json(covered),
        "note": "aligned onto the output as stacking saw it, canvas coordinates",
        "image": picture.info(),
    });
    Ok((json, picture))
}
