//! The tools' work, run on the job thread. Each returns the JSON for the model and its images.

use crate::images::{self, Picture};
use crate::paths::{self, Roots};
use crate::progress::Reporter;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use stackrr_app::export::{Export, default_name};
use stackrr_app::output::Output;
use stackrr_app::project::{Project, ProjectSource};
use stackrr_app::regions::{TILE, measure};
use stackrr_app::settings::{ExportFormat, SortOrder, StackSettings};
use stackrr_app::sheet;
use stackrr_app::sources::PreviewKind;
use stackrr_app::stack::{PreviewOut, Stack};
use stackrr_core::metrics::{Agreement, Scores, luma};
use stackrr_core::{Image, Rect, Warning};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Share of sharp pixels where neighbors disagree, below which a stack counts as still and above
/// which as moved. Developed previews: from the blind picks of 2026-12-01, still stacks 0 to 4 %,
/// the moved butterfly-2 19 % (preview size, gross motion only, fine motion shows in compare).
/// The camera's JPEGs read about a quarter higher: on 20 test-card brackets measured both ways
/// (2026-12-02) these give the same verdict 19 times, the other was 4.6 % developed.
fn thresholds(kind: PreviewKind) -> (f32, f32) {
    match kind {
        PreviewKind::Developed => (0.05, 0.12),
        PreviewKind::Embedded => (0.075, 0.16),
    }
}

fn kind_name(kind: PreviewKind) -> &'static str {
    match kind {
        PreviewKind::Developed => "developed",
        PreviewKind::Embedded => "embedded",
    }
}

/// Longest side of a sheet. Claude scales larger images down anyway.
const SHEET_SIDE: usize = 1568;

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

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub struct Opened {
    pub stack: Stack,
    pub name: String,
    pub baseline: PreviewOut,
    pub report: Value,
}

/// Load and align a stack, stack a first preview with the default settings, and describe every
/// frame.
pub fn open_stack(roots: &Roots, folder: Option<&str>, files: Option<&[String]>, name: Option<&str>, side: usize, p: &Reporter) -> Result<Opened> {
    let files: Vec<PathBuf> = match (folder, files) {
        (Some(f), None) => stackrr_io::collect_inputs(&[roots.readable(Path::new(f))?])?,
        (None, Some(list)) if !list.is_empty() => list.iter().map(|f| roots.readable(Path::new(f))).collect::<Result<_>>()?,
        _ => bail!("give either folder or files"),
    };
    let name =
        name.map(str::to_string).unwrap_or_else(|| files[0].file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "stack".into()));
    let settings = StackSettings::default();
    p.task("Loading previews", 0.0, 0.85);
    let mut stack = Stack::open(files, side, PreviewKind::Developed, &settings, p)?;
    p.task("Stacking a first preview", 0.85, 1.0);
    let all: Vec<usize> = (0..stack.len()).collect();
    let baseline = stack.preview(&settings, &all, p)?;
    let report = frame_report(&mut stack);
    Ok(Opened { stack, name, baseline, report })
}

/// The frame table and the frames worth leaving out, with reasons.
fn frame_report(stack: &mut Stack) -> Value {
    let n = stack.len();
    let wins = stack.last_reference_mut().map(|r| r.wins()).unwrap_or_default();
    let agree: Vec<Option<Agreement>> = stack.last_reference_mut().map(|r| r.agreement().to_vec()).unwrap_or_default();
    let luma = stack.last_reference().map(|(.., r)| r.frame_luma.clone()).unwrap_or_default();
    let t = stack.preview_transforms().to_vec();
    let (pw, ph) = stack.previews[0].size();
    let (cx, cy) = (pw as f32 / 2.0, ph as f32 / 2.0);
    let win = |k: usize| wins.get(k).copied().unwrap_or(0.0);
    let mut flags: Vec<Vec<&str>> = vec![Vec::new(); n];
    for k in (0..n).take_while(|&k| win(k) < 0.001).chain((0..n).rev().take_while(|&k| win(k) < 0.001)) {
        if !flags[k].contains(&"no_focus") {
            flags[k].push("no_focus");
        }
    }
    for (k, f) in flags.iter_mut().enumerate() {
        if win(k) < 0.001 && !f.contains(&"no_focus") {
            f.push("never_sharpest");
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
        if let Some(a) = a
            && (a.median < 0.4 || a.unsteady > 0.5)
        {
            flags[k].push("moved_after");
            flags[k + 1].push("moved_before");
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
            let next = agree.get(k).copied().flatten().map(|a| json!([r(a.median, 2), r(100.0 * a.unsteady, 0)]));
            json!([
                k,
                name_of(&stack.files[k]),
                r(100.0 * win(k), 1),
                next,
                r(gain, 3),
                r(scale, 2),
                r(rot, 2),
                r(sx, 1),
                r(sy, 1),
                r(luma.get(k).copied().unwrap_or(0.0), 3),
                flags[k]
            ])
        })
        .collect();
    let mut suggest = Vec::new();
    for (k, f) in flags.iter().enumerate() {
        let why = if f.contains(&"no_focus") {
            Some("exclude: sharpest nowhere. End frames like this only add blur and halos to C and D")
        } else if f.contains(&"brightness_jump") {
            Some("exclude or check: brightness differs from its neighbors (flash did not fire?)")
        } else if f.contains(&"moved_after") || f.contains(&"moved_before") {
            Some(
                "check: its fine structure disagrees with a neighbor (subject moved or misaligned). C and D double it, A and B less, leaving it out may help",
            )
        } else if f.contains(&"never_sharpest") {
            Some("check: sharpest nowhere in the middle of the stack (blurred or a duplicate)")
        } else {
            None
        };
        if let Some(why) = why {
            suggest.push(json!({ "frame": k, "file": name_of(&stack.files[k]), "why": why }));
        }
    }
    // the share of all compared sharp pixels where neighbors disagree
    let (mut bad, mut total) = (0.0f64, 0usize);
    for a in agree.iter().flatten() {
        bad += (a.unsteady * a.pixels as f32) as f64;
        total += a.pixels;
    }
    let share = (total > 0).then(|| (bad / total as f64) as f32);
    let (still, moved) = thresholds(stack.kind);
    let verdict = match share {
        Some(s) if s < still => "still: neighboring frames agree where they are sharp",
        Some(s) if s < moved => "unsteady: parts disagree between neighbors, expect doubling there, most with C and D",
        Some(_) => "moved: the subject moved, every method doubles structure. Stack the steady runs of frames apart, or skip the stack",
        None => "unknown: too little sharp overlap between neighbors",
    };
    let pairs: Vec<Value> = agree
        .iter()
        .enumerate()
        .filter_map(|(k, a)| a.filter(|a| a.median < 0.4 || a.unsteady > 0.5).map(|a| json!([k, k + 1, r(a.median, 2), r(100.0 * a.unsteady, 0)])))
        .collect();
    json!({
        "agreement": {
            "unsteady_pct": share.map(|s| r(100.0 * s, 1)),
            "verdict": verdict,
            "previews": kind_name(stack.kind),
            "still_below_pct": r(100.0 * still, 1),
            "moved_above_pct": r(100.0 * moved, 1),
            "disagreeing_pairs": { "columns": ["frame", "next", "median", "unsteady_pct"], "rows": pairs },
        },
        "columns": ["frame", "file", "wins_pct", "agree_next", "gain", "scale_pct", "rotation", "shift_x", "shift_y", "mean", "flags"],
        "rows": rows,
        "suggested": suggest,
        "warnings": stack.warnings().iter().map(|w| warning_json(w, &stack.files)).collect::<Vec<_>>(),
    })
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
fn cell(crop: Option<(Image, Rect)>, r: Rect) -> Option<Image> {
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
    let frames = first.1.lock().unwrap().frames.clone();
    let canvas: Vec<Rect> = match regions {
        Some(r) => r,
        None => {
            // previews of every output on the first output's frames, for the region finder
            p.task("Finding the hard regions", 0.0, 0.3);
            let mut shown: Vec<Arc<PreviewOut>> = Vec::new();
            for ((_, o), kept) in outputs.iter().zip(previews) {
                let settings = o.lock().unwrap().settings.clone();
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
        let out = first.1.lock().unwrap();
        measure(stack, &out, &canvas, p)?
    };
    p.step(0.9, "Composing the sheet");
    let mut cells: Vec<Vec<Option<Image>>> = Vec::new();
    let mut regions_json = Vec::new();
    for (j, rect) in canvas.iter().enumerate() {
        let crops: Vec<Option<(Image, Rect)>> = outputs.iter().map(|(_, o)| o.lock().unwrap().display_crop(*rect)).collect();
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
    let mut columns: Vec<String> = outputs.iter().map(|(id, o)| format!("{id} {}", o.lock().unwrap().settings.label())).collect();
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
    let zoom = zoom.clamp(1, 8);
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
fn import(stack: &Stack, dir: &Path, p: &Reporter) -> Result<Vec<PathBuf>> {
    if !stack.files.iter().any(|f| paths::card_root(f).is_some()) {
        return Ok(stack.files.clone());
    }
    let to = dir.join("sources");
    std::fs::create_dir_all(&to)?;
    let n = stack.files.len() as f32;
    let mut out = Vec::new();
    for (i, f) in stack.files.iter().enumerate() {
        p.step(0.5 * i as f32 / n, "Copying the frames from the card");
        let dest = to.join(f.file_name().context("frame without a name")?);
        let size = std::fs::metadata(f)?.len();
        if std::fs::metadata(&dest).map(|m| m.len()).ok() != Some(size) {
            std::fs::copy(f, &dest).with_context(|| format!("copying {}", f.display()))?;
            if std::fs::metadata(&dest)?.len() != size {
                bail!("copy of {} is incomplete", f.display());
            }
        }
        out.push(dest);
    }
    Ok(out)
}

/// Write an output and its project.
#[allow(clippy::too_many_arguments)]
pub fn export(
    roots: &Roots,
    stack: &Stack,
    out: &Output,
    format: ExportFormat,
    dir: &Path,
    name: Option<&str>,
    project: bool,
    overwrite: bool,
    p: &Reporter,
) -> Result<Value> {
    let dir = roots.writable(dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = match name {
        Some(n) if Path::new(n).extension().is_some() => n.to_string(),
        Some(n) => format!("{n}.{}", format.extension()),
        None => default_name(&out.files, &out.settings, format.extension(), ""),
    };
    let path = dir.join(&file);
    let project_path = path.with_extension(stackrr_app::project::EXTENSION);
    for f in [&path, &project_path] {
        if f.exists() && !overwrite && (f == &path || project) {
            bail!("{} exists, pass overwrite or another name", f.display());
        }
    }
    let t0 = Instant::now();
    let sources = if project { import(stack, &dir, p)? } else { stack.files.clone() };
    p.step(0.5, "Writing");
    Export::new(format, &out.files, &out.settings, &out.result, &out.edits, out.raw.as_ref(), stack.icc.clone()).write(&path)?;
    let mut written = vec![json!({ "path": path, "bytes": std::fs::metadata(&path)?.len() })];
    if project {
        let included: Vec<bool> = (0..stack.len()).map(|k| out.frames.contains(&k)).collect();
        let pr = Project {
            version: 1,
            sources: sources.iter().zip(&included).map(|(s, &enabled)| ProjectSource { path: s.clone(), enabled }).collect(),
            order: SortOrder::Name,
            reversed: false,
            selected: 0,
            settings: out.settings.clone(),
            outputs: vec![out.project_output(|k| k)],
        };
        pr.save(&project_path)?;
        written.push(json!({ "path": project_path, "bytes": std::fs::metadata(&project_path)?.len() }));
    }
    let imported = sources.first() != stack.files.first();
    Ok(json!({ "written": written, "sources_copied": imported, "seconds": r(t0.elapsed().as_secs_f32(), 1) }))
}

/// Exposure time as photographers write it.
fn shutter(s: Option<f64>) -> Value {
    match s {
        Some(t) if t > 0.0 && t < 0.5 => json!(format!("1/{:.0}", 1.0 / t)),
        Some(t) => json!(format!("{t:.1} s")),
        None => Value::Null,
    }
}

fn group_id(g: usize) -> String {
    format!("g{}", g + 1)
}

/// Group number of a handle such as "g3".
pub fn parse_group(card: &stackrr_app::card::Card, id: &str) -> Result<usize> {
    let g = id.trim_start_matches(['g', 'G']).parse::<usize>().ok().filter(|&g| g >= 1 && g <= card.grouping.groups.len());
    g.map(|g| g - 1).with_context(|| format!("no group {id}, the card has g1 to g{}", card.grouping.groups.len()))
}

/// The card's groups as a table, `page` of 25.
pub fn card_json(id: &str, card: &stackrr_app::card::Card, page: usize) -> Value {
    const PER: usize = 25;
    let name = |i: usize| name_of(&card.shots[i].meta.path);
    let groups = &card.grouping.groups;
    let pages = groups.len().div_ceil(PER).max(1);
    let page = page.clamp(1, pages);
    let rows: Vec<Value> = groups
        .iter()
        .enumerate()
        .skip((page - 1) * PER)
        .take(PER)
        .map(|(k, g)| {
            let first = &card.shots[g.frames[0]].meta;
            let last = &card.shots[*g.frames.last().unwrap_or(&g.frames[0])].meta;
            let secs = first.seconds.zip(last.seconds).map(|(a, b)| r((b - a) as f32, 1));
            let flash = g.frames.iter().filter(|&&i| card.shots[i].meta.flash_fired == Some(true)).count();
            json!([
                group_id(k),
                g.frames.len(),
                name(g.frames[0]),
                name(*g.frames.last().unwrap_or(&g.frames[0])),
                g.frames[0],
                first.time,
                secs,
                first.model,
                first.lens,
                first.f_number.map(|f| r(f as f32, 1)),
                shutter(first.exposure_s),
                first.iso,
                format!("{flash}/{}", g.frames.len()),
                r(g.confidence, 2),
                g.evidence.join("; "),
                g.notes,
                g.odd.iter().map(|(i, why)| json!([i, name(*i), why])).collect::<Vec<_>>(),
                g.may_join_next,
            ])
        })
        .collect();
    let mut skipped: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (_, why) in &card.skipped {
        *skipped.entry(why.split(':').next().unwrap_or(why)).or_insert(0) += 1;
    }
    let singles: Vec<Value> = card.grouping.singles.iter().take(60).map(|&i| json!([i, name(i), card.shots[i].meta.time])).collect();
    json!({
        "card": id,
        "root": card.root,
        "shots": card.shots.len(),
        "groups": groups.len(),
        "singles": card.grouping.singles.len(),
        "skipped": skipped,
        "table": {
            "columns": ["group", "frames", "first", "last", "first_shot", "start", "seconds", "camera", "lens", "f", "exposure", "iso", "flash", "confidence", "evidence", "notes", "odd", "next_group"],
            "rows": rows,
        },
        "single_shots": if page == 1 { json!({ "columns": ["shot", "file", "time"], "rows": singles }) } else { json!("listed on page 1") },
        "page": page,
        "pages": pages,
    })
}

/// The evidence per shot: metadata, bracket hints and the link to the previous shot, `count` from
/// `from` or of one group.
pub fn files_json(card: &stackrr_app::card::Card, group: Option<usize>, from: usize, count: usize) -> Value {
    let list: Vec<usize> = match group {
        Some(g) => card.grouping.groups[g].frames.clone(),
        None => (0..card.shots.len()).collect(),
    };
    let group_of = |i: usize| card.grouping.groups.iter().position(|g| g.frames.contains(&i)).map(group_id);
    let rows: Vec<Value> = list
        .iter()
        .skip(from)
        .take(count.clamp(1, 200))
        .map(|&i| {
            let m = &card.shots[i].meta;
            let v = m.vendor.clone().unwrap_or_default();
            let link = (i > 0).then(|| &card.grouping.links[i - 1]);
            json!([
                i,
                name_of(&m.path),
                m.time,
                group_of(i),
                v.shot,
                v.focus_step,
                v.focus_distance_m.map(|d| r(d as f32, 3)),
                m.flash_fired,
                shutter(m.exposure_s),
                m.f_number.map(|f| r(f as f32, 1)),
                m.iso,
                link.and_then(|l| l.dt).map(|d| r(d as f32, 1)),
                link.and_then(|l| l.similarity).map(|s| r(s, 2)),
                link.and_then(|l| l.travel).map(|t| r(t, 2)),
                link.map(|l| l.reasons.join("; ")).filter(|s| !s.is_empty()),
            ])
        })
        .collect();
    json!({
        "columns": ["shot", "file", "time", "group", "bracket_shot", "focus_step", "focus_m", "flash", "exposure", "f", "iso", "dt_prev", "similar_prev", "travel_prev", "split_before"],
        "rows": rows,
        "from": from,
        "total": list.len(),
    })
}

/// Contact sheets of groups, at most 8 per sheet.
pub fn groups_sheet(card: &stackrr_app::card::Card, groups: &[usize], per_group: usize) -> Result<(Value, Picture)> {
    let img = stackrr_app::card::contact_sheet(card, groups, per_group);
    let picture = images::png(&img)?;
    let json = json!({ "groups": groups.iter().map(|&g| group_id(g)).collect::<Vec<_>>(), "image": picture.info(), "note": "odd frames have a red frame, captions are file names" });
    Ok((json, picture))
}

/// Everything readable about files: stackrr's reader, and exiftool's full dump when asked and
/// installed.
pub fn metadata(paths: &[PathBuf], exiftool: bool) -> Result<Value> {
    let mut out = Vec::new();
    for p in paths {
        let m = stackrr_app::card::meta::read(p, true)?;
        let mut v = serde_json::to_value(&m)?;
        if exiftool {
            let dump = std::process::Command::new("exiftool").args(["-j", "-n", "-G1", "-a"]).arg(p).output();
            v["exiftool"] = match dump {
                Ok(o) if o.status.success() => serde_json::from_slice::<Value>(&o.stdout).map(|j| j[0].clone()).unwrap_or(Value::Null),
                _ => json!("exiftool is not installed"),
            };
        }
        out.push(v);
    }
    Ok(json!(out))
}

/// Frame numbers folded into ranges: "3, 7-9, 12".
fn ranges(mut v: Vec<usize>) -> String {
    v.sort_unstable();
    v.dedup();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let mut j = i;
        while j + 1 < v.len() && v[j + 1] == v[j] + 1 {
            j += 1;
        }
        out.push(if j > i { format!("{}-{}", v[i], v[j]) } else { v[i].to_string() });
        i = j + 1;
    }
    out.join(", ")
}

/// Load, align and measure groups of a card one after the other, without stacking: per group
/// the agreement verdict, the frames that disagree with a neighbor and the suggested exclusions.
pub fn check_groups(card: &stackrr_app::card::Card, groups: &[usize], p: &Reporter) -> Result<Value> {
    let settings = StackSettings::default();
    let mut rows = Vec::new();
    let n = groups.len().max(1) as f32;
    for (k, &g) in groups.iter().enumerate() {
        p.task(&format!("Checking g{}", g + 1), k as f32 / n, (k + 1) as f32 / n);
        let files: Vec<PathBuf> = card.grouping.groups[g].frames.iter().map(|&i| card.shots[i].meta.path.clone()).collect();
        let row = (|| -> Result<Value> {
            let mut stack = Stack::open(files, 1800, PreviewKind::Embedded, &settings, p)?;
            let all: Vec<usize> = (0..stack.len()).collect();
            stack.analyze(&settings, &all, p)?;
            let report = frame_report(&mut stack);
            let ag = &report["agreement"];
            let moved: Vec<usize> = ag["disagreeing_pairs"]["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|r| [r[0].as_u64().unwrap_or(0) as usize, r[1].as_u64().unwrap_or(0) as usize])
                .collect();
            // suggestions folded per kind: {"exclude": "0-22", "check": "24, 28-33"}
            let mut by_kind: std::collections::BTreeMap<String, Vec<usize>> = std::collections::BTreeMap::new();
            for s in report["suggested"].as_array().into_iter().flatten() {
                let kind = s["why"].as_str().unwrap_or("").split(':').next().unwrap_or("").to_string();
                by_kind.entry(kind).or_default().push(s["frame"].as_u64().unwrap_or(0) as usize);
            }
            let suggested: serde_json::Map<String, Value> = by_kind.into_iter().map(|(k, v)| (k, json!(ranges(v)))).collect();
            Ok(json!([
                group_id(g),
                stack.len(),
                ag["unsteady_pct"],
                ag["verdict"].as_str().unwrap_or("").split(':').next(),
                ranges(moved),
                suggested,
                kind_name(stack.kind)
            ]))
        })();
        rows.push(row.unwrap_or_else(|e| json!([group_id(g), Value::Null, Value::Null, format!("failed: {e:#}"), "", {}, Value::Null])));
        if stackrr_core::Progress::is_cancelled(p) {
            bail!("canceled");
        }
    }
    Ok(json!({
        "columns": ["group", "frames", "unsteady_pct", "verdict", "disagreeing_frames", "suggested", "previews"],
        "rows": rows,
        "note": "frame numbers count within each group, as open_stack and preview use them. suggested lists frames by kind: exclude (sharpest nowhere at an end, flash), check (disagrees with a neighbor, blurred or duplicate). previews: embedded are the camera's JPEGs (still below 7.5 %, moved above 16 %), developed are raws developed like the result (5 %, 12 %), open_stack measures on those",
    }))
}

/// Read size for copies and hashes. Uncached reads from the SMB share of 2026-12-02 ran at 2 MB/s
/// in 1 MB requests and 4.5 MB/s in 16 MB ones.
const CHUNK: usize = 16 << 20;

/// `path` opened to read past this machine's file cache where the system allows it, so a read
/// back shows what the drive holds rather than what was just written to it.
fn open_uncached(path: &Path) -> Result<std::fs::File> {
    let f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: fcntl with an integer argument on a descriptor owned by `f`
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) };
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: drops the file's clean pages from the cache, on a descriptor owned by `f`
        unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    }
    Ok(f)
}

/// Hash and length of a file's content.
fn content_hash(path: &Path, uncached: bool) -> Result<(u64, u64)> {
    use std::hash::Hasher;
    use std::io::Read;
    let mut f = if uncached { open_uncached(path)? } else { std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))? };
    let mut h = std::hash::DefaultHasher::new();
    let mut buf = vec![0u8; CHUNK];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.write(&buf[..k]);
        n += k as u64;
    }
    Ok((h.finish(), n))
}

/// Flush `f` to its drive. SMB shares refuse the full flush macOS asks for (F_FULLFSYNC gives
/// ENOTSUP), a plain fsync still pushes the data to the server. Where no flush exists at all, the
/// uncached read back is the check.
fn flush(f: &std::fs::File) -> std::io::Result<()> {
    #[cfg(unix)]
    let unsupported = |e: &std::io::Error| {
        e.kind() == std::io::ErrorKind::Unsupported || matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP)
    };
    match f.sync_all() {
        #[cfg(unix)]
        Err(e) if unsupported(&e) => {
            use std::os::fd::AsRawFd;
            // SAFETY: fsync on a descriptor borrowed from `f`
            if unsafe { libc::fsync(f.as_raw_fd()) } == 0 {
                return Ok(());
            }
            let e = std::io::Error::last_os_error();
            if unsupported(&e) { Ok(()) } else { Err(e) }
        }
        r => r,
    }
}

/// Copy `src` to `dst` through `dst.partial`, flush it, keep the modification time, then read the
/// copy back past the cache and compare hashes. Returns the bytes copied, 0 when an identical copy
/// is already there. A different file at `dst` is never replaced.
fn copy_verified(src: &Path, dst: &Path) -> Result<u64> {
    use std::hash::Hasher;
    use std::io::{Read, Write};
    if dst.exists() {
        if content_hash(src, false)? == content_hash(dst, true)? {
            return Ok(0);
        }
        bail!("{} exists with other content and is left as it is", dst.display());
    }
    let name = dst.file_name().context("no file name")?.to_string_lossy().into_owned();
    let partial = dst.with_file_name(format!("{name}.partial"));
    let copied = (|| -> Result<(u64, u64)> {
        let mut r = std::fs::File::open(src).with_context(|| format!("reading {}", src.display()))?;
        let mut w = std::fs::File::create(&partial).with_context(|| format!("creating {}", partial.display()))?;
        let mut h = std::hash::DefaultHasher::new();
        let mut buf = vec![0u8; CHUNK];
        let mut n = 0u64;
        loop {
            let k = r.read(&mut buf)?;
            if k == 0 {
                break;
            }
            h.write(&buf[..k]);
            w.write_all(&buf[..k]).with_context(|| format!("writing {}", partial.display()))?;
            n += k as u64;
        }
        flush(&w).with_context(|| format!("flushing {}", partial.display()))?;
        drop(w);
        if let Ok(t) = std::fs::metadata(src).and_then(|m| m.modified()) {
            let _ = std::fs::File::options().write(true).open(&partial).and_then(|f| f.set_modified(t));
        }
        std::fs::rename(&partial, dst).with_context(|| format!("renaming {}", partial.display()))?;
        Ok((h.finish(), n))
    })();
    let (hash, n) = match copied {
        Ok(v) => v,
        Err(e) => {
            // our own temp file, never anything that was there before
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
    };
    if content_hash(dst, true)? != (hash, n) {
        // our own copy, just written and wrong: it must not stay in an archive looking complete
        let _ = std::fs::remove_file(dst);
        bail!("the copy of {} differs from its source after writing, check the target drive", src.display());
    }
    Ok(n)
}

/// Today's date where this machine is.
fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// The facts of a bracket as Markdown, for its folder.
fn bracket_md(name: &str, card: &stackrr_app::card::Card, shots: &[usize], notes: Option<&str>) -> String {
    let m = |i: usize| &card.shots[i].meta;
    let (first, last) = (m(shots[0]), m(*shots.last().unwrap_or(&shots[0])));
    let file = |i: usize| name_of(&m(i).path);
    let focus = |i: usize| m(i).vendor.as_ref().and_then(|v| v.focus_step);
    let flash = shots.iter().filter(|&&i| m(i).flash_fired == Some(true)).count();
    let mut lines = vec![
        format!("# {name}"),
        String::new(),
        "| | |".into(),
        "|---|---|".into(),
        format!("| Shot | {} to {} |", first.time.as_deref().unwrap_or("?"), last.time.as_deref().unwrap_or("?")),
        format!("| Camera | {} {} |", first.model.as_deref().unwrap_or("?"), first.lens.as_deref().map(|l| format!("with {l}")).unwrap_or_default()),
        format!(
            "| Exposure | f/{} {} ISO {}, flash on {flash} of {} frames |",
            first.f_number.map_or("?".into(), |f| format!("{f:.1}")),
            shutter(first.exposure_s).as_str().unwrap_or("?"),
            first.iso.map_or("?".into(), |i| format!("{i:.0}")),
            shots.len()
        ),
        format!("| Frames | {} ({} to {}) |", shots.len(), file(shots[0]), file(*shots.last().unwrap_or(&shots[0]))),
    ];
    if let (Some(a), Some(b)) = (focus(shots[0]), focus(*shots.last().unwrap_or(&shots[0]))) {
        let drive = first.vendor.as_ref().and_then(|v| v.drive.clone()).unwrap_or_default();
        lines.push(format!("| Bracket | {drive}, focus position {a} to {b} |"));
    }
    lines.push(format!("| Source | {} |", first.path.parent().map(|p| p.display().to_string()).unwrap_or_default()));
    lines.push(format!("| Archived | {} by stackrr {} |", today(), env!("CARGO_PKG_VERSION")));
    if let Some(n) = notes.filter(|n| !n.trim().is_empty()) {
        lines.push(String::new());
        lines.push(n.trim().to_string());
    }
    lines.push(String::new());
    lines.join("\n")
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) || name.starts_with('.') {
        bail!("\"{name}\" is not a plain file or folder name");
    }
    Ok(())
}

/// Copy the shots of a bracket into `dir/name`, verified, with its Markdown notes and a project.
#[allow(clippy::too_many_arguments)]
pub fn archive(
    roots: &Roots,
    card: &stackrr_app::card::Card,
    shots: &[usize],
    dir: &Path,
    name: &str,
    notes: Option<&str>,
    project: bool,
    replace_notes: bool,
    p: &Reporter,
) -> Result<Value> {
    check_name(name)?;
    let dest = roots.writable(&dir.join(name))?;
    std::fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;
    let t0 = Instant::now();
    let (mut copied, mut present, mut bytes, mut retried) = (0usize, 0usize, 0u64, 0usize);
    let mut targets = Vec::new();
    for (k, &i) in shots.iter().enumerate() {
        p.step(k as f32 / shots.len() as f32, &format!("Copying and verifying {} of {}", k + 1, shots.len()));
        let src = &card.shots[i].meta.path;
        let dst = dest.join(src.file_name().context("shot without a name")?);
        let n = match copy_verified(src, &dst) {
            Ok(n) => n,
            // network shares drop a request now and then: one more try, checked like the first.
            // Never when something is at dst, that is a clash and stays one
            Err(e) if !dst.exists() => {
                retried += 1;
                std::thread::sleep(std::time::Duration::from_secs(3));
                copy_verified(src, &dst).with_context(|| format!("failed twice, the first time with: {e:#}"))?
            }
            Err(e) => return Err(e),
        };
        match n {
            0 => present += 1,
            n => {
                copied += 1;
                bytes += n;
            }
        }
        targets.push(dst);
        if stackrr_core::Progress::is_cancelled(p) {
            bail!("canceled after {copied} copies, they are complete and verified");
        }
    }
    let mut written = Vec::new();
    let md = dest.join("stack.md");
    if md.exists() && !replace_notes {
        written.push(json!({ "path": md, "note": "exists, left as it is (replace_notes rewrites it)" }));
    } else {
        let note = if md.exists() { "rewritten" } else { "new" };
        stackrr_io::write_atomic(&md, |mut w| {
            use std::io::Write;
            w.write_all(bracket_md(name, card, shots, notes).as_bytes())?;
            Ok(())
        })?;
        written.push(json!({ "path": md, "note": note }));
    }
    if project {
        let path = dest.join(format!("{name}.{}", stackrr_app::project::EXTENSION));
        if path.exists() {
            written.push(json!({ "path": path, "note": "exists, left as it is" }));
        } else {
            let pr = Project {
                version: 1,
                sources: targets.iter().map(|t| ProjectSource { path: t.clone(), enabled: true }).collect(),
                order: SortOrder::Name,
                reversed: false,
                selected: 0,
                settings: StackSettings::default(),
                outputs: Vec::new(),
            };
            pr.save(&path)?;
            written.push(json!({ "path": path }));
        }
    }
    Ok(json!({
        "folder": dest,
        "frames": shots.len(),
        "copied": copied,
        "already_there": present,
        "megabytes": r((bytes as f64 / 1e6) as f32, 0),
        "retried": retried,
        "verified": "every copy flushed, read back from the drive past the cache and compared with its source",
        "written": written,
        "seconds": r(t0.elapsed().as_secs_f32(), 0),
    }))
}

/// Write a Markdown note inside the write roots.
pub fn write_note(roots: &Roots, dir: &Path, name: &str, markdown: &str, overwrite: bool) -> Result<Value> {
    check_name(name)?;
    if !name.ends_with(".md") {
        bail!("notes are Markdown files ending in .md");
    }
    let path = roots.writable(&dir.join(name))?;
    if path.exists() && !overwrite {
        bail!("{} exists, pass overwrite to replace it", path.display());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    stackrr_io::write_atomic(&path, |mut w| {
        use std::io::Write;
        w.write_all(markdown.as_bytes())?;
        Ok(())
    })?;
    Ok(json!({ "path": path, "bytes": markdown.len() }))
}

/// What a folder of archived brackets holds, and which groups of `card` are in it already.
pub fn archive_status(roots: &Roots, dir: &Path, card: Option<&stackrr_app::card::Card>, notes: bool) -> Result<Value> {
    let dir = roots.readable(dir)?;
    let hidden = |p: &Path| p.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"."));
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(&dir)?.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !hidden(p)).collect();
    subdirs.sort();
    // file name to size and folder of every archived image
    let mut archived: std::collections::HashMap<std::ffi::OsString, Vec<(u64, String)>> = std::collections::HashMap::new();
    let mut folders = Vec::new();
    let mut next = 1;
    for d in &subdirs {
        let name = name_of(d);
        if let Some(n) = name.split('-').next().and_then(|n| n.parse::<usize>().ok()) {
            next = next.max(n + 1);
        }
        let (mut images, mut bytes, mut unfinished) = (0usize, 0u64, Vec::new());
        for e in std::fs::read_dir(d)?.flatten() {
            let p = e.path();
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() || hidden(&p) {
                continue;
            }
            if p.extension().is_some_and(|x| x == "partial") {
                unfinished.push(name_of(&p));
            } else if stackrr_io::load::is_stackable(&p) {
                images += 1;
                bytes += m.len();
                archived.entry(p.file_name().unwrap_or_default().to_owned()).or_default().push((m.len(), name.clone()));
            }
        }
        let md = d.join("stack.md");
        let mut f = json!({
            "folder": name,
            "images": images,
            "megabytes": r((bytes as f64 / 1e6) as f32, 0),
            "stack_md": md.is_file(),
            "project": d.join(format!("{name}.{}", stackrr_app::project::EXTENSION)).is_file(),
        });
        if !unfinished.is_empty() {
            f["unfinished_copies"] = json!(unfinished);
        }
        if notes && md.is_file() {
            f["notes"] = json!(std::fs::read_to_string(&md)?);
        }
        folders.push(f);
    }
    let mut out = json!({ "dir": dir, "folders": folders, "next_number": format!("{next:02}") });
    let catalog = dir.join("catalog.md");
    if catalog.is_file() {
        out["catalog_md"] = json!(std::fs::read_to_string(&catalog)?);
    }
    if let Some(card) = card {
        let found = |i: usize| -> Option<&String> {
            let p = &card.shots[i].meta.path;
            let size = std::fs::metadata(p).ok()?.len();
            archived.get(p.file_name()?)?.iter().find(|(s, _)| *s == size).map(|(_, f)| f)
        };
        let rows: Vec<Value> = card
            .grouping
            .groups
            .iter()
            .enumerate()
            .filter_map(|(k, g)| {
                let hits: Vec<&String> = g.frames.iter().filter_map(|&i| found(i)).collect();
                let mut at = hits.clone();
                at.sort();
                at.dedup();
                (!hits.is_empty()).then(|| json!([group_id(k), g.frames.len(), hits.len(), at]))
            })
            .collect();
        let singles = card.grouping.singles.iter().filter(|&&i| found(i).is_some()).count();
        out["card_in_archive"] = json!({
            "columns": ["group", "frames", "archived", "folders"],
            "rows": rows,
            "singles_archived": singles,
            "note": "frames found here with the same file name and size, groups not listed have none here",
        });
    }
    Ok(out)
}
