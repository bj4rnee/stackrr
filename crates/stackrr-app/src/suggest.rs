//! Brush suggestions: places where an output keeps a halo or loses detail, each with the frame to
//! paint from and a stroke that was tried first on full-resolution crops of the frames, as the
//! retouch brush paints it. The person or agent judges each one; a stroke that scores better can
//! still look worse.

use crate::edits::Tool;
use crate::halo;
use crate::output::Output;
use crate::regions::{TILE, hard_regions, measure};
use crate::stack::Stack;
use anyhow::{Context, Result};
use rayon::prelude::*;
use stackrr_core::detail::detail_target;
use stackrr_core::metrics::{Reference, Scores, amplitude, gaussian, luma, quantile};
use stackrr_core::retouch::{Point, Stroker};
use stackrr_core::{Image, Image16, Progress, Rect};

/// Brush radius of suggested strokes in canvas pixels, and their hardness.
pub const RADIUS: f32 = 6.0;
pub const HARDNESS: i32 = 50;
/// Halo places scoring below this look like the reference: most clean places score below, few
/// places with a halo do.
pub const MIN_HALO: f32 = 0.15;
/// Least share of a place's detail a stroke must win back. A place that loses less than this
/// can never be offered a stroke: on 16 stacks from a card a quarter of the lost detail places
/// lost less, none got a stroke, and the least loss of a place that did was 6 %.
pub const MIN_LOST: f32 = 0.02;
/// Largest tone step a stroke may leave along its edge, in display-encoded values: about 5 of 255
/// levels, barely visible as a soft edge on a smooth area.
pub const SEAM_MAX: f32 = 0.02;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The output's broad tone near an edge departs from a halo-reduced reference.
    Halo,
    /// The output keeps less fine detail than the sharpest frames.
    Lost,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Halo => "halo",
            Kind::Lost => "lost detail",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub kind: Kind,
    /// Canvas rectangle of the comparison tile size.
    pub rect: Rect,
}

/// A stroke to paint with `tool` from `frame` (as numbered in the stack), circles of [`RADIUS`] at
/// `dabs`, canvas pixels.
#[derive(Clone, Debug)]
pub struct Stroke {
    pub tool: Tool,
    pub frame: usize,
    pub dabs: Vec<(f32, f32)>,
}

#[derive(Clone, Debug)]
pub struct Refused {
    pub tool: Tool,
    /// As numbered in the stack.
    pub frame: usize,
    /// Lost detail and halo score with its stroke, the tone step along the stroke's edge.
    pub lost: f32,
    pub halo: Option<f32>,
    pub seam: f32,
    pub reason: &'static str,
}

pub struct Suggestion {
    pub place: Place,
    /// The part of the place the output covers, canvas pixels.
    pub rect: Rect,
    /// `None` when no single frame improves the place.
    pub stroke: Option<Stroke>,
    /// Mean opacity of the stroke over the place.
    pub painted: f32,
    pub before: Scores,
    pub after: Scores,
    /// Share of the place's detail the output keeps below 60 % of the sharpest frame, before and
    /// after. Detail here: pixels where the sharpest frame has clearly more fine structure than the
    /// frames on average, unlike the scores, which look only at the strongest 15 %.
    pub lost: (f32, f32),
    /// Halo score before and after, where a reference was given.
    pub halo: Option<(f32, f32)>,
    /// Without a stroke: the frame that would have helped most and why it was not taken.
    pub refused: Option<Refused>,
    /// The output, the output after the stroke, the reference, the frame painted from.
    pub crops: [Option<Image>; 4],
}

/// Up to `count` places where `out` departs from the halo-reduced `reference` near edges.
pub fn halo_places(out: &Output, reference: &Output, count: usize) -> Vec<Place> {
    halo::candidates(out, reference, count).into_iter().filter(|&(_, s)| s >= MIN_HALO).map(|(rect, _)| Place { kind: Kind::Halo, rect }).collect()
}

/// Up to `count` places where `out` as it is now, strokes included, keeps the least of the
/// frames' detail, found on the preview reference of its frames.
pub fn lost_places(stack: &mut Stack, out: &Output, count: usize, progress: &dyn Progress) -> Result<Vec<Place>> {
    stack.analyze(&out.settings, &out.frames, progress)?;
    let scale = stack.scale;
    let (_, crop, reference) = stack.last_reference().context("no reference of the frames")?;
    let offset = crop.map_or((0, 0), |c| (c.x1, c.y1));
    let small = shrunk(out, scale, offset, (reference.w, reference.h));
    let tile = ((TILE.0 as f32 * scale).round() as usize, (TILE.1 as f32 * scale).round() as usize);
    let found = hard_regions(reference, &[&small], tile, count * 2);
    let c = out.canvas_rect();
    let mut places: Vec<Place> = Vec::new();
    for (pr, _) in found {
        let Some(rect) = inside(stack.tile_on_canvas(pr, offset), c) else { continue };
        if places.iter().all(|p| overlap(p.rect, rect) < 0.5) {
            places.push(Place { kind: Kind::Lost, rect });
        }
        if places.len() == count {
            break;
        }
    }
    Ok(places)
}

/// `r` moved inside `c`, `None` when it does not fit.
fn inside(r: Rect, c: Rect) -> Option<Rect> {
    if r.width() > c.width() || r.height() > c.height() {
        return None;
    }
    let x1 = r.x1.clamp(c.x1, c.x2 - r.width());
    let y1 = r.y1.clamp(c.y1, c.y2 - r.height());
    Some(Rect { x1, y1, x2: x1 + r.width(), y2: y1 + r.height() })
}

/// Share of `a` that `b` covers.
pub fn overlap(a: Rect, b: Rect) -> f32 {
    let w = (a.x2.min(b.x2) - a.x1.max(b.x1)).max(0);
    let h = (a.y2.min(b.y2) - a.y1.max(b.y1)).max(0);
    (w * h) as f32 / (a.width() * a.height()).max(1) as f32
}

/// The output's luma on the preview reference's pixels: preview pixel `(x, y)` of a reference
/// cropped at `offset` is the mean of the canvas pixels it covers. Read in bands, so an edited raw
/// output develops a band at a time.
fn shrunk(out: &Output, scale: f32, (cx, cy): (i32, i32), (w, h): (usize, usize)) -> Image {
    let c = out.canvas_rect();
    // canvas pixels under preview pixel i, kept inside lo..hi
    let span = |i: usize, o: i32, lo: i32, hi: i32| -> (i32, i32) {
        let a = (((i as i32 + o) as f32) / scale).floor() as i32;
        let b = (((i as i32 + o + 1) as f32) / scale).ceil() as i32;
        let a = a.clamp(lo, hi - 1);
        (a, b.clamp(a + 1, hi))
    };
    let mut img = Image::new(w, h, 1);
    const BAND: usize = 64;
    for j0 in (0..h).step_by(BAND) {
        let j1 = (j0 + BAND).min(h);
        let (y0, y1) = (span(j0, cy, c.y1, c.y2).0, span(j1 - 1, cy, c.y1, c.y2).1);
        let Some((band, cov)) = out.display_crop(Rect { x1: c.x1, y1: y0, x2: c.x2, y2: y1 }) else { continue };
        let l = luma(&band);
        img.data[j0 * w..j1 * w].par_chunks_mut(w).enumerate().for_each(|(dj, row)| {
            let (ya, yb) = span(j0 + dj, cy, cov.y1, cov.y2);
            for (i, v) in row.iter_mut().enumerate() {
                let (xa, xb) = span(i, cx, cov.x1, cov.x2);
                let mut s = 0.0;
                for y in ya..yb {
                    let r = (y - cov.y1) as usize * band.w;
                    s += l[r + (xa - cov.x1) as usize..r + (xb - cov.x1) as usize].iter().sum::<f32>();
                }
                *v = s / ((yb - ya) * (xb - xa)) as f32;
            }
        });
    }
    img
}

/// Try every frame at every place and keep the stroke that helps most. `score` ranks scores,
/// higher is better; `reference` (halo-reduced, same stack) measures halos.
pub fn suggest(
    stack: &Stack,
    out: &Output,
    reference: Option<&Output>,
    places: &[Place],
    score: &(dyn Fn(&Scores) -> f32 + Sync),
    progress: &dyn Progress,
) -> Result<Vec<Suggestion>> {
    let rects: Vec<Rect> = places.iter().map(|p| p.rect).collect();
    let m = measure(stack, out, &rects, progress)?;
    let (crops, mut refs) = (m.crops, m.refs);
    let mut found = Vec::new();
    for (j, place) in places.iter().enumerate() {
        let Some((o, covered)) = out.display_crop(place.rect) else { continue };
        let Some(r) = refs[j].as_mut().filter(|r| (r.w, r.h) == (o.w, o.h)) else { continue };
        let same = |img: &Image, c: &Rect| *c == covered && (img.w, img.h) == (o.w, o.h);
        let frames: Vec<Option<&Image>> = crops.iter().map(|f| f[j].as_ref().filter(|(img, c)| same(img, c)).map(|(img, _)| img)).collect();
        let halo_ref = reference.and_then(|h| h.display_crop(place.rect)).filter(|(img, c)| same(img, c)).map(|(img, _)| img);
        let mut s = at_place(*place, &o, halo_ref.as_ref(), &frames, r, score);
        s.rect = covered;
        if let Some(r) = s.refused.as_mut() {
            r.frame = out.frames[r.frame];
        }
        if let Some(st) = s.stroke.as_mut() {
            st.frame = out.frames[st.frame];
            st.dabs.iter_mut().for_each(|d| *d = (d.0 + covered.x1 as f32, d.1 + covered.y1 as f32));
        }
        s.crops[0] = Some(o);
        s.crops[2] = halo_ref;
        found.push(s);
    }
    Ok(found)
}

/// Halo measure of one place: near the reference's edges (not on them), how far the broad tone
/// departs from the reference, relative to its brightness.
struct HaloMap {
    w: usize,
    h: usize,
    band: Vec<bool>,
    tone: Vec<f32>,
}

impl HaloMap {
    fn new(reference: &[f32], w: usize, h: usize) -> Self {
        let b = gaussian(reference, w, h, 1.0);
        let g: Vec<f32> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if x == 0 || y == 0 || x + 1 >= w || y + 1 >= h {
                    return 0.0;
                }
                ((b[i + 1] - b[i - 1]).hypot(b[i + w] - b[i - w])) / 2.0
            })
            .collect();
        let t = quantile(&mut g.clone(), 0.9).max(0.02);
        let edge: Vec<bool> = g.iter().map(|&v| v >= t).collect();
        let near = halo::grow(&edge, w, h, 24);
        let band = near.iter().zip(&edge).map(|(&n, &e)| n && !e).collect();
        Self { w, h, band, tone: gaussian(reference, w, h, 2.0) }
    }

    /// Per pixel the departure of `l`, 0 off the band.
    fn departure(&self, l: &[f32]) -> Vec<f32> {
        let g = gaussian(l, self.w, self.h, 2.0);
        g.iter().zip(&self.tone).zip(&self.band).map(|((a, r), &b)| if b { (a - r).abs() / (r + 0.05) } else { 0.0 }).collect()
    }

    /// The 99th percentile of the departure on the band.
    fn score(&self, d: &[f32]) -> f32 {
        let mut v: Vec<f32> = d.iter().zip(&self.band).filter(|(_, b)| **b).map(|(d, _)| *d).collect();
        if v.is_empty() { 0.0 } else { quantile(&mut v, 0.99) }
    }
}

/// A stroke from one frame, tried on a place.
struct Trial {
    tool: Tool,
    gain: f32,
    /// Position in the output's frames.
    frame: usize,
    dabs: Vec<(f32, f32)>,
    alpha: Vec<f32>,
    /// What the stroke paints toward: the frame for copy, the output with the frame's detail.
    target: Image,
    after: Scores,
    halo: Option<f32>,
    lost: f32,
}

/// What one frame of a place offers, measured once.
struct FrameData {
    amp: Vec<f32>,
    departure: Option<Vec<f32>>,
}

fn at_place(
    place: Place,
    o: &Image,
    halo_ref: Option<&Image>,
    frames: &[Option<&Image>],
    r: &mut Reference,
    score: &(dyn Fn(&Scores) -> f32 + Sync),
) -> Suggestion {
    let (w, h) = (o.w, o.h);
    let lo = luma(o);
    let before = r.score(&lo);
    let q0 = score(&before);
    let hm = halo_ref.map(|h_| HaloMap::new(&luma(h_), w, h));
    let d0 = hm.as_ref().map(|m| m.departure(&lo));
    let h0 = hm.as_ref().zip(d0.as_ref()).map(|(m, d)| m.score(d));
    let tone_o = gaussian(&lo, w, h, 3.0);
    let data: Vec<Option<FrameData>> = frames
        .par_iter()
        .map(|f| {
            f.map(|f| {
                let l = luma(f);
                FrameData { amp: amplitude(&l, w, h), departure: hm.as_ref().map(|m| m.departure(&l)) }
            })
        })
        .collect();
    // detail: the sharpest frame clearly above the frames' mean and well above the noise. At any
    // pixel most frames are out of focus, so their median amplitude is the noise there.
    let best_amp = r.best().to_vec();
    let amps: Vec<&Vec<f32>> = data.iter().flatten().map(|f| &f.amp).collect();
    let (mean, mut typical): (Vec<f32>, Vec<f32>) = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let mut v: Vec<f32> = amps.iter().map(|a| a[i]).collect();
            let mean = v.iter().sum::<f32>() / v.len().max(1) as f32;
            (mean, if v.is_empty() { 0.0 } else { quantile(&mut v, 0.5) })
        })
        .unzip();
    let noise = quantile(&mut typical, 0.5);
    let detail: Vec<bool> = (0..w * h).map(|i| best_amp[i] >= 3.0 * noise && best_amp[i] >= 1.5 * mean[i] && best_amp[i] > 0.0).collect();
    let lost_share = |l: &[f32]| -> f32 {
        let a = amplitude(l, w, h);
        let (n, lost) = (0..w * h).filter(|&i| detail[i]).fold((0usize, 0usize), |(n, k), i| (n + 1, k + usize::from(a[i] < 0.6 * best_amp[i])));
        lost as f32 / n.max(1) as f32
    };
    let amp_o = amplitude(&lo, w, h);
    let l0 = lost_share(&lo);
    let wanted = |f: &FrameData| -> Vec<bool> {
        match (place.kind, hm.as_ref(), d0.as_ref(), h0) {
            (Kind::Halo, Some(hm), Some(d0), Some(h0)) => {
                let t = (0.4 * h0).max(0.1);
                let df = f.departure.as_ref().expect("departure with a reference");
                (0..w * h).map(|i| hm.band[i] && d0[i] > t && df[i] < 0.5 * d0[i]).collect()
            }
            (Kind::Halo, ..) => vec![false; w * h],
            (Kind::Lost, ..) => (0..w * h).map(|i| detail[i] && amp_o[i] < 0.6 * best_amp[i] && f.amp[i] >= 0.8 * best_amp[i]).collect(),
        }
    };
    // detail the output keeps and the frame lacks: no dab reaches it
    let spared = |f: &FrameData| -> Vec<bool> {
        let lacks: Vec<bool> = (0..w * h).map(|i| detail[i] && amp_o[i] >= 0.6 * best_amp[i] && f.amp[i] < 0.6 * amp_o[i]).collect();
        halo::grow(&lacks, w, h, RADIUS.ceil() as usize + 1)
    };
    // where a stroke's edge would show a tone step: away from detail, which the stroke may change
    let smooth: Vec<bool> = halo::grow(&detail, w, h, 2).iter().map(|d| !d).collect();
    let enough = |gain: f32| match place.kind {
        Kind::Halo => gain >= (0.2 * h0.unwrap_or(0.0)).max(0.05),
        Kind::Lost => gain >= MIN_LOST,
    };
    // the broad tone of what a stroke paints toward, against the output's: shown values are
    // encoded for display, close to even steps for the eye, so the plain difference tells what shows
    let step = |target: &Image| -> Vec<f32> { gaussian(&luma(target), w, h, 3.0).iter().zip(&tone_o).map(|(t, o)| t - o).collect() };
    let o16 = Image16::from_unit(o);
    let mut best: Option<Trial> = None;
    let mut refused: Option<(f32, Refused)> = None;
    for (i, f) in data.iter().enumerate() {
        let (Some(f), Some(img)) = (f, frames[i]) else { continue };
        let lost_here: Vec<bool> = wanted(f);
        let mut tries: Vec<(Tool, Vec<bool>, Image)> = Vec::new();
        // copy: tight around what to fix, away from detail the frame lacks
        let keep = spared(f);
        let copy_mask: Vec<bool> = halo::grow(&lost_here, w, h, 2).iter().zip(&keep).map(|(&m, &k)| m && !k).collect();
        tries.push((Tool::CopySource, without_specks(&copy_mask, w, h, 40), (*img).clone()));
        // detail: it takes only what the frame has more of, so the stroke may be broad
        if place.kind == Kind::Lost {
            let (t, _) = detail_target(&o16, &Image16::from_unit(img), 1.0);
            tries.push((Tool::Detail, without_specks(&halo::grow(&lost_here, w, h, 8), w, h, 40), t.to_unit()));
        }
        for (tool, mask, target) in tries {
            if mask.iter().filter(|&&m| m).count() < 16 {
                continue;
            }
            let dabs = cover(&mask, w, h);
            let alpha = opacity(&dabs, w, h);
            let seam = seam(&alpha, &step(&target), &smooth);
            let la = luma(&blended(o, &target, &alpha));
            let s = r.score(&la);
            let q = score(&s);
            let ha = hm.as_ref().map(|m| m.score(&m.departure(&la)));
            let la_lost = lost_share(&la);
            let gain = match (place.kind, h0, ha) {
                (Kind::Halo, Some(h0), Some(ha)) => h0 - ha,
                (Kind::Halo, ..) => continue,
                (Kind::Lost, ..) => l0 - la_lost,
            };
            // no stroke may cost detail or leave a seam; one for lost detail must not cost the
            // scores (in a smooth place they measure noise, so a halo stroke goes by the detail
            // alone) or add a halo
            let reason = if la_lost > l0 + 0.01 {
                Some("costs detail")
            } else if seam > SEAM_MAX {
                Some("leaves a tone step along its edge")
            } else if place.kind == Kind::Lost && q < q0 - 0.02 {
                Some("lowers the scores")
            } else if place.kind == Kind::Lost && h0.zip(ha).is_some_and(|(h0, ha)| ha > h0 + 0.05) {
                Some("adds a halo")
            } else if !enough(gain) {
                Some("helps too little")
            } else {
                None
            };
            // between equal gains the detail brush, which cannot leave a seam
            let rank = gain + if tool == Tool::Detail { 0.005 } else { 0.0 };
            match reason {
                None if best.as_ref().is_none_or(|b| rank > b.gain) => {
                    best = Some(Trial { tool, gain: rank, frame: i, dabs, alpha, target, after: s, halo: ha, lost: la_lost })
                }
                Some(why) if gain > 0.0 && refused.as_ref().is_none_or(|r: &(f32, Refused)| gain > r.0) => {
                    refused = Some((gain, Refused { tool, frame: i, lost: la_lost, halo: ha, seam, reason: why }));
                }
                _ => {}
            }
        }
    }
    match best {
        Some(Trial { tool, frame: i, dabs, alpha, target, after, halo: ha, lost: l1, .. }) => {
            let img = frames[i].expect("a frame that was tried");
            Suggestion {
                place,
                rect: place.rect,
                stroke: Some(Stroke { tool, frame: i, dabs }),
                painted: alpha.iter().sum::<f32>() / alpha.len().max(1) as f32,
                before,
                after,
                lost: (l0, l1),
                halo: h0.zip(ha),
                refused: None,
                crops: [None, Some(blended(o, &target, &alpha)), None, Some(img.clone())],
            }
        }
        None => Suggestion {
            place,
            rect: place.rect,
            stroke: None,
            painted: 0.0,
            before,
            after: before,
            lost: (l0, l0),
            halo: h0.map(|h| (h, h)),
            refused: refused.map(|(_, r)| r),
            crops: [None, None, None, None],
        },
    }
}

/// The tone step a stroke leaves along its edge: the 95th percentile of the frame's broad tone
/// against the output's where the stroke fades in or out over `smooth` pixels, display-encoded.
fn seam(alpha: &[f32], step: &[f32], smooth: &[bool]) -> f32 {
    let fading = |i: usize| alpha[i] > 0.1 && alpha[i] < 0.9 && smooth[i];
    let mut v: Vec<f32> = (0..alpha.len()).filter(|&i| fading(i)).map(|i| step[i].abs()).collect();
    if v.is_empty() { 0.0 } else { quantile(&mut v, 0.95) }
}

/// `mask` without its parts smaller than `min` pixels (8-connected): a stroke over scattered
/// pixels paints a patchwork.
fn without_specks(mask: &[bool], w: usize, h: usize, min: usize) -> Vec<bool> {
    let mut out = vec![false; w * h];
    let mut seen = vec![false; w * h];
    let mut part = Vec::new();
    for start in 0..w * h {
        if !mask[start] || seen[start] {
            continue;
        }
        part.clear();
        part.push(start);
        seen[start] = true;
        let mut k = 0;
        while k < part.len() {
            let i = part[k];
            k += 1;
            let (x, y) = ((i % w) as i64, (i / w) as i64);
            for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                    continue;
                }
                let j = ny as usize * w + nx as usize;
                if mask[j] && !seen[j] {
                    seen[j] = true;
                    part.push(j);
                }
            }
        }
        if part.len() >= min {
            part.iter().for_each(|&i| out[i] = true);
        }
    }
    out
}

/// Dab centers on a grid that cover `mask`: every masked pixel lies within about half a radius
/// of a center.
fn cover(mask: &[bool], w: usize, h: usize) -> Vec<(f32, f32)> {
    let step = (0.7 * RADIUS).round().max(1.0) as usize;
    let reach = halo::grow(mask, w, h, step.div_ceil(2) + 1);
    let mut dabs = Vec::new();
    for y in (step / 2..h).step_by(step) {
        for x in (step / 2..w).step_by(step) {
            if reach[y * w + x] {
                dabs.push((x as f32, y as f32));
            }
        }
    }
    dabs
}

/// Opacity of circle dabs painted one after the other, as the brush engine blends them.
fn opacity(dabs: &[(f32, f32)], w: usize, h: usize) -> Vec<f32> {
    let mut a = vec![0f32; w * h];
    let mut stroker = Stroker::new();
    for &(x, y) in dabs {
        let p = Point {
            x: x.round() as i32,
            y: y.round() as i32,
            segment: false,
            radius: RADIUS.round() as i32,
            brightness: 0,
            inv_tolerance: 0,
            hardness: HARDNESS,
            keep_tone: false,
            clear_glows: false,
            preview: false,
        };
        stroker.dab(&p, w, h, None, |x, y, q| {
            let v = &mut a[y as usize * w + x as usize];
            *v += (1.0 - *v) * (q.min(1024) as f32 / 1024.0);
        });
    }
    a
}

/// `o` with `src` painted over it at `alpha`. Black source pixels (outside the frame) stay.
fn blended(o: &Image, src: &Image, alpha: &[f32]) -> Image {
    let mut out = o.clone();
    let c = o.c;
    out.data.par_chunks_mut(c).zip(src.data.par_chunks(c)).zip(alpha.par_iter()).for_each(|((d, s), &a)| {
        if a > 0.0 && s.iter().any(|&v| v > 0.0) {
            d.iter_mut().zip(s).for_each(|(d, &s)| *d += a * (s - *d));
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dabs_cover_the_mask_and_little_else() {
        let (w, h) = (120, 90);
        // a thin diagonal line, like a hair
        let mask: Vec<bool> = (0..w * h).map(|i| ((i % w) as i32 - (i / w) as i32).abs() <= 1).collect();
        let a = opacity(&cover(&mask, w, h), w, h);
        // inside the tile: at its borders fewer dabs overlap
        let inner = |i: usize| (6..w - 6).contains(&(i % w)) && (6..h - 6).contains(&(i / w));
        let on: Vec<f32> = (0..w * h).filter(|&i| mask[i] && inner(i)).map(|i| a[i]).collect();
        assert!(on.iter().all(|&v| v > 0.9), "min opacity on the mask {}", on.iter().copied().fold(1.0, f32::min));
        // nothing far from the line
        let far = (0..w * h).filter(|&i| ((i % w) as i32 - (i / w) as i32).abs() > 14).any(|i| a[i] > 0.0);
        assert!(!far);
    }

    #[test]
    fn places_move_inside_the_output() {
        let c = Rect { x1: 10, y1: 20, x2: 400, y2: 300 };
        let r = inside(Rect { x1: 0, y1: 250, x2: 160, y2: 370 }, c).unwrap();
        assert_eq!((r.x1, r.y1, r.x2, r.y2), (10, 180, 170, 300));
        assert!(inside(Rect { x1: 0, y1: 0, x2: 500, y2: 120 }, c).is_none());
        assert!((overlap(r, r) - 1.0).abs() < 1e-6);
    }
}
