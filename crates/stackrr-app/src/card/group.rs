//! Brackets in a sequence of shots: where one ends and the next starts, how sure that is, and the
//! frames inside a bracket that do not fit. Every split and every odd frame comes with its
//! reason, so an agent can check the evidence and regroup.

use super::meta::FileMeta;
use serde::Serialize;

/// What grouping knows about a shot, in capture order.
#[derive(Clone, Debug, Default)]
pub struct Shot {
    pub meta: FileMeta,
    /// Normalized miniature for scene similarity, see `thumbs::similarity`.
    pub mini: Option<Vec<f32>>,
    /// Tile sharpness grid.
    pub tiles: Option<Vec<f32>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub min_frames: usize,
    /// A pause this long ends a bracket, unless the shots around it come as slowly (a rail, long
    /// exposures).
    pub gap_s: f64,
    /// Use maker-note hints (shot counter, focus position).
    pub vendor: bool,
    /// Below this scene similarity neighbors belong to different scenes.
    pub similarity: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self { min_frames: 3, gap_s: 30.0, vendor: true, similarity: 0.5 }
    }
}

/// The evidence between a shot and the next one.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Link {
    pub split: bool,
    pub reasons: Vec<String>,
    pub dt: Option<f64>,
    pub similarity: Option<f32>,
    /// Correlation of the two tile sharpness grids: high while the focus moves in small steps.
    pub travel: Option<f32>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Group {
    /// Positions in the shot list.
    pub frames: Vec<usize>,
    pub confidence: f32,
    pub evidence: Vec<String>,
    pub notes: Vec<String>,
    /// Frames that do not fit, with the reason.
    pub odd: Vec<(usize, String)>,
    /// Why the next group may be the second half of this one.
    pub may_join_next: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Grouping {
    pub groups: Vec<Group>,
    /// Shots that are no part of a bracket.
    pub singles: Vec<usize>,
    /// `links[i]` is between shot `i` and `i + 1`.
    pub links: Vec<Link>,
}

fn ratio(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) if a > 0.0 && b > 0.0 => Some((a / b).max(b / a)),
        _ => None,
    }
}

fn correlation(a: &[f32], b: &[f32]) -> f32 {
    let la: Vec<f32> = a.iter().map(|v| (v + 1e-4).ln()).collect();
    let lb: Vec<f32> = b.iter().map(|v| (v + 1e-4).ln()).collect();
    let n = la.len() as f32;
    let (ma, mb) = (la.iter().sum::<f32>() / n, lb.iter().sum::<f32>() / n);
    let (mut s, mut sa, mut sb) = (0f32, 0f32, 0f32);
    for (x, y) in la.iter().zip(&lb) {
        s += (x - ma) * (y - mb);
        sa += (x - ma) * (x - ma);
        sb += (y - mb) * (y - mb);
    }
    s / (sa * sb).sqrt().max(1e-9)
}

/// What differs in the camera settings between two shots, if anything does.
fn settings_change(a: &FileMeta, b: &FileMeta) -> Option<String> {
    if a.model != b.model || a.serial != b.serial {
        return Some("another camera".into());
    }
    if a.lens != b.lens {
        return Some("another lens".into());
    }
    if ratio(a.focal_mm, b.focal_mm).is_some_and(|r| r > 1.01) {
        return Some("focal length changed".into());
    }
    if ratio(a.f_number, b.f_number).is_some_and(|r| r > 1.01) {
        return Some("aperture changed".into());
    }
    if (a.width, a.height) != (b.width, b.height) {
        return Some("image size changed".into());
    }
    // 1/3 EV
    if ratio(a.exposure_s, b.exposure_s).is_some_and(|r| r > 1.26) || ratio(a.iso, b.iso).is_some_and(|r| r > 1.26) {
        return Some("exposure changed".into());
    }
    None
}

/// Whether `p` lies in a folder a camera made: DCF names, three digits from 100 and five
/// characters (100OMSYS, 101CANON, 100_FUJI). A bracket can roll over into the next one.
fn camera_folder(p: &std::path::Path) -> bool {
    let Some(name) = p.parent().and_then(|d| d.file_name()).and_then(|n| n.to_str()) else { return false };
    let b = name.as_bytes();
    b.len() == 8
        && (b'1'..=b'9').contains(&b[0])
        && b[1..3].iter().all(u8::is_ascii_digit)
        && b[3..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// Group `shots`, which must be in capture order.
pub fn group(shots: &[Shot], o: &Options) -> Grouping {
    let n = shots.len();
    let dts: Vec<Option<f64>> = (0..n.saturating_sub(1)).map(|i| shots[i].meta.seconds.zip(shots[i + 1].meta.seconds).map(|(x, y)| y - x)).collect();
    // the pace around link `i`: the median interval of up to three links on either side
    let cadence = |i: usize| median((i.saturating_sub(3)..(i + 4).min(dts.len())).filter(|&j| j != i).filter_map(|j| dts[j]).collect());
    let mut links: Vec<Link> = Vec::with_capacity(n.saturating_sub(1));
    let mut run_dts: Vec<f64> = Vec::new();
    for i in 0..n.saturating_sub(1) {
        let (a, b) = (&shots[i], &shots[i + 1]);
        let mut l = Link {
            dt: a.meta.seconds.zip(b.meta.seconds).map(|(x, y)| y - x),
            similarity: a.mini.as_deref().zip(b.mini.as_deref()).map(|(x, y)| super::thumbs::similarity(x, y)),
            travel: a.tiles.as_deref().zip(b.tiles.as_deref()).map(|(x, y)| correlation(x, y)),
            ..Default::default()
        };
        let (va, vb) = (a.meta.vendor.as_ref().filter(|_| o.vendor), b.meta.vendor.as_ref().filter(|_| o.vendor));
        let counter = va.and_then(|v| v.shot).zip(vb.and_then(|v| v.shot));
        let continues = counter.is_some_and(|(x, y)| y == x + 1);
        if let Some(why) = settings_change(&a.meta, &b.meta) {
            l.reasons.push(why);
        }
        // folders a person made hold one bracket each, a camera's folders only fill up
        if a.meta.path.parent() != b.meta.path.parent() && !(camera_folder(&a.meta.path) && camera_folder(&b.meta.path)) {
            l.reasons.push("another folder".into());
        }
        if let Some((_, y)) = counter
            && y == 1
        {
            l.reasons.push("bracket counter starts again".into());
        }
        if let Some(dt) = l.dt {
            // shots on both sides coming at this pace: the cadence of a rail or of long exposures
            let steady = cadence(i).is_some_and(|c| dt <= 3.0 * c);
            if !steady && dt > o.gap_s {
                l.reasons.push(format!("{dt:.0} s pause"));
            } else if !steady && !continues {
                match median(run_dts.clone()) {
                    Some(typical) if dt > (5.0 * typical).max(2.0) => {
                        l.reasons.push(format!("{dt:.0} s pause, the run had {typical:.1} s between shots"))
                    }
                    None if dt > 5.0 => l.reasons.push(format!("{dt:.0} s pause before a second shot")),
                    _ => {}
                }
            }
        }
        if !continues && l.similarity.is_some_and(|s| s < o.similarity) {
            l.reasons.push(format!("another scene (similarity {:.2})", l.similarity.unwrap_or(0.0)));
        }
        // a focus position jumping back against the run's direction: refocused for a new bracket
        if !continues
            && let (Some(fa), Some(fb)) = (va.and_then(|v| v.focus_step), vb.and_then(|v| v.focus_step))
            && i > 0
            && let Some(fp) = shots[i - 1].meta.vendor.as_ref().and_then(|v| v.focus_step)
        {
            let step = (fa - fp) as f64;
            let jump = (fb - fa) as f64;
            if step != 0.0 && jump.signum() != step.signum() && jump.abs() > 10.0 * step.abs() {
                l.reasons.push("focus jumped back".into());
            }
        }
        l.split = !l.reasons.is_empty();
        if l.split {
            run_dts.clear();
        } else if let Some(dt) = l.dt {
            run_dts.push(dt);
        }
        links.push(l);
    }
    // runs between splits
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut cur = vec![0];
    for i in 1..n {
        if links[i - 1].split {
            runs.push(std::mem::take(&mut cur));
        }
        cur.push(i);
    }
    if n > 0 {
        runs.push(cur);
    }
    let mut out = Grouping { links, ..Default::default() };
    for r in runs {
        if r.len() >= o.min_frames {
            out.groups.push(describe(shots, &out.links, r, o));
        } else {
            out.singles.extend(r);
        }
    }
    for g in 0..out.groups.len().saturating_sub(1) {
        let (a, b) = (&out.groups[g], &out.groups[g + 1]);
        out.groups[g].may_join_next = may_join(shots, a, b, o);
    }
    out
}

/// Evidence, confidence and odd frames of one run.
fn describe(shots: &[Shot], links: &[Link], frames: Vec<usize>, o: &Options) -> Group {
    let mut g = Group { frames, ..Default::default() };
    let f = &g.frames;
    let vendor = |i: usize| shots[i].meta.vendor.as_ref().filter(|_| o.vendor);
    let shots_n: Vec<Option<u32>> = f.iter().map(|&i| vendor(i).and_then(|v| v.shot)).collect();
    let counter_ok = shots_n.iter().all(Option::is_some) && shots_n.windows(2).all(|w| w[1] == w[0].map(|x| x + 1));
    let mut confidence: f32 = 0.5;
    if counter_ok {
        let drive = vendor(f[0]).and_then(|v| v.drive.clone()).unwrap_or_default();
        g.evidence.push(format!("{drive} shots {} to {}", shots_n[0].unwrap_or(0), shots_n[f.len() - 1].unwrap_or(0)));
        confidence = if drive == "focus bracketing" { 0.97 } else { 0.85 };
        if shots_n[0] != Some(1) {
            g.notes.push(format!("starts at shot {}, the first shots are missing", shots_n[0].unwrap_or(0)));
        }
    } else if f.iter().all(|&i| vendor(i).is_some_and(|v| v.drive.as_deref() == Some("single"))) {
        g.notes.push("single shots without a bracket counter: a manual bracket (focus ring or rail) or separate shots".into());
        confidence = 0.4;
    } else if shots_n.iter().any(Option::is_some) {
        let gaps: Vec<String> = f
            .windows(2)
            .zip(shots_n.windows(2))
            .filter(|(_, s)| s[1] != s[0].map(|x| x + 1))
            .map(|(w, s)| format!("{:?} to {:?} at frame {}", s[0], s[1], w[1]))
            .collect();
        if !gaps.is_empty() {
            g.notes.push(format!("shot counter jumps: {}", gaps.join(", ")));
        }
    }
    // focus position
    let steps: Vec<Option<i32>> = f.iter().map(|&i| vendor(i).and_then(|v| v.focus_step)).collect();
    if steps.iter().all(Option::is_some) && f.len() > 1 {
        let s: Vec<i32> = steps.iter().map(|x| x.unwrap_or(0)).collect();
        let d: Vec<i32> = s.windows(2).map(|w| w[1] - w[0]).collect();
        let up = d.iter().filter(|&&x| x > 0).count();
        let down = d.iter().filter(|&&x| x < 0).count();
        g.evidence.push(format!("focus position {} to {}", s[0], s[s.len() - 1]));
        if (up == 0 || down == 0) && confidence > 0.45 {
            confidence = confidence.max(0.85);
        } else {
            g.notes.push(format!("focus moves both ways ({up} steps one way, {down} the other)"));
            confidence -= 0.1;
        }
        for (k, &delta) in d.iter().enumerate() {
            if delta == 0 {
                g.odd.push((f[k + 1], "focus did not move from the previous frame (a duplicate)".into()));
            }
        }
    }
    let dts: Vec<f64> = f.windows(2).filter_map(|w| links[w[0]].dt).collect();
    let whole = dts.iter().all(|d| d.fract() == 0.0);
    if let (Some(m), Some(first), Some(last)) =
        (median(dts), f.first().and_then(|&i| shots[i].meta.seconds), f.last().and_then(|&i| shots[i].meta.seconds))
    {
        g.evidence.push(if m < 1.0 && whole {
            format!("{} shots in {:.0} s", f.len(), last - first + 1.0)
        } else {
            format!("{m:.1} s between shots")
        });
    }
    let sims: Vec<f32> = f.windows(2).filter_map(|w| links[w[0]].similarity).collect();
    if !sims.is_empty() {
        let mut sorted = sims.clone();
        sorted.sort_by(f32::total_cmp);
        let med = sorted[sorted.len() / 2];
        g.evidence.push(format!("neighbors look alike (median similarity {med:.2})"));
        if !counter_ok {
            confidence = confidence.max(if med > 0.8 { 0.75 } else { 0.6 });
        }
        // a frame unlike both neighbors
        for (k, &i) in f.iter().enumerate() {
            let before = (k > 0).then(|| links[f[k - 1]].similarity).flatten();
            let after = (k + 1 < f.len()).then(|| links[i].similarity).flatten();
            let low = |s: Option<f32>| s.is_none_or(|s| s < med - 0.3);
            if (before.is_some() || after.is_some()) && low(before) && low(after) {
                g.odd.push((
                    i,
                    format!(
                        "looks unlike its neighbors (similarity {:.2} and {:.2}, median {med:.2})",
                        before.unwrap_or(f32::NAN),
                        after.unwrap_or(f32::NAN)
                    ),
                ));
            }
        }
    }
    // flash and exposure against the group
    let flashes: Vec<bool> = f.iter().filter_map(|&i| shots[i].meta.flash_fired).collect();
    let fired = flashes.iter().filter(|&&x| x).count();
    if fired * 2 > flashes.len() {
        for &i in f {
            if shots[i].meta.flash_fired == Some(false) {
                g.odd.push((i, "flash did not fire".into()));
            }
        }
    }
    // the travel of focus: in a bracket the sharpest tile moves, in a burst it stays
    let tiles: Vec<&Vec<f32>> = f.iter().filter_map(|&i| shots[i].tiles.as_ref()).collect();
    if tiles.len() == f.len() && f.len() >= 3 {
        let t = tiles[0].len();
        let peaks: Vec<usize> = (0..t).map(|j| (0..tiles.len()).max_by(|&a, &b| tiles[a][j].total_cmp(&tiles[b][j])).unwrap_or(0)).collect();
        let spread = peaks.iter().copied().max().unwrap_or(0) - peaks.iter().copied().min().unwrap_or(0);
        if spread * 3 >= f.len() {
            g.evidence.push("the sharp area moves through the frames".into());
        } else if !counter_ok {
            g.notes.push("the sharp area barely moves: a burst or repeats, maybe no focus bracket".into());
            confidence -= 0.2;
        }
    }
    g.odd.sort();
    g.odd.dedup_by_key(|o| o.0);
    g.confidence = confidence.clamp(0.05, 0.99);
    g
}

/// How group `b` relates to the group `a` before it, when they show the same scene with the same
/// settings within a minute: one deep stack shot as two brackets ("continues"), or a second
/// attempt after refocusing ("repeat").
fn may_join(shots: &[Shot], a: &Group, b: &Group, o: &Options) -> Option<String> {
    let (la, fb) = (*a.frames.last()?, *b.frames.first()?);
    if fb != la + 1 || settings_change(&shots[la].meta, &shots[fb].meta).is_some() {
        return None;
    }
    let dt = shots[la].meta.seconds.zip(shots[fb].meta.seconds).map(|(x, y)| y - x)?;
    if dt > 60.0 {
        return None;
    }
    let sim = shots[la].mini.as_deref().zip(shots[fb].mini.as_deref()).map(|(x, y)| super::thumbs::similarity(x, y));
    if sim.is_some_and(|s| s < o.similarity) {
        return None;
    }
    let step = |i: usize| shots[i].meta.vendor.as_ref().filter(|_| o.vendor).and_then(|v| v.focus_step);
    match (step(a.frames[a.frames.len().saturating_sub(2)]), step(la), step(fb), step(*b.frames.get(1)?)) {
        (Some(p), Some(q), Some(r), Some(s)) => {
            let (da, dj, db) = ((q - p) as f64, (r - q) as f64, (s - r) as f64);
            let span = (step(a.frames[0]).unwrap_or(p) - q).abs();
            if da.signum() == db.signum() && dj.signum() == da.signum() && dj.abs() < 20.0 * da.abs().max(1.0) {
                Some(format!(
                    "continues: same scene {dt:.0} s later, this group's focus ends at {q}, the next starts at {r} and goes on the same way. One deep stack shot in two parts, or a second attempt started where this one ended: compare before joining, keep them apart when unsure"
                ))
            } else {
                Some(format!(
                    "repeat: same scene {dt:.0} s later, but refocused (this group's focus ends at {q}, the next starts at {r}, {} steps back over a range of {span}). A second attempt: stack the better one, joining them doubles the range",
                    (r - q).abs()
                ))
            }
        }
        _ => (dt < 10.0)
            .then(|| format!("same scene and settings {dt:.0} s later, no focus data to tell a continuation from a second attempt: compare them")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::meta::Vendor;

    /// An OM-1 focus bracket shot: second `t`, shot number `shot`, focus position `focus`.
    fn om(t: f64, shot: u32, focus: i32) -> Shot {
        let vendor =
            Vendor { maker: "OM System", drive: Some("focus bracketing".into()), shot: Some(shot), focus_step: Some(focus), ..Default::default() };
        Shot {
            meta: FileMeta {
                model: Some("OM-1".into()),
                seconds: Some(t),
                exposure_s: Some(0.01),
                iso: Some(200.0),
                f_number: Some(6.3),
                flash_fired: Some(true),
                vendor: Some(vendor),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// A shot of a camera without bracket hints.
    fn plain(t: f64) -> Shot {
        Shot {
            meta: FileMeta { model: Some("Cam".into()), seconds: Some(t), exposure_s: Some(0.01), iso: Some(100.0), ..Default::default() },
            ..Default::default()
        }
    }

    #[test]
    fn a_restarting_counter_splits_brackets_a_second_apart() {
        let mut shots: Vec<Shot> = (0..10).map(|k| om(100.0 + k as f64 / 10.0, k + 1, -1000 - 40 * k as i32)).collect();
        shots.extend((0..6).map(|k| om(102.0 + k as f64 / 10.0, k + 1, -1500 - 40 * k as i32)));
        let g = group(&shots, &Options::default());
        assert_eq!(g.groups.len(), 2);
        assert_eq!(g.groups[0].frames.len(), 10);
        assert!(g.links[9].reasons.iter().any(|r| r.contains("counter")));
        assert!(g.groups[0].confidence > 0.9);
    }

    #[test]
    fn a_bracket_in_two_parts_may_join() {
        let mut shots: Vec<Shot> = (0..8).map(|k| om(100.0 + k as f64 / 10.0, k + 1, -1000 - 40 * k as i32)).collect();
        // the second bracket starts where the first one stopped and goes on the same way
        shots.extend((0..8).map(|k| om(104.0 + k as f64 / 10.0, k + 1, -1320 - 40 * k as i32)));
        let g = group(&shots, &Options::default());
        assert_eq!(g.groups.len(), 2);
        assert!(g.groups[0].may_join_next.as_deref().is_some_and(|j| j.starts_with("continues")), "{:?}", g.groups[0]);
        // refocused back instead: a second attempt
        let mut back: Vec<Shot> = (0..8).map(|k| om(100.0 + k as f64 / 10.0, k + 1, -1000 - 40 * k as i32)).collect();
        back.extend((0..8).map(|k| om(104.0 + k as f64 / 10.0, k + 1, -900 - 40 * k as i32)));
        let g = group(&back, &Options::default());
        assert!(g.groups[0].may_join_next.as_deref().is_some_and(|j| j.starts_with("repeat")), "{:?}", g.groups[0]);
    }

    #[test]
    fn folders_split_unless_the_camera_made_them() {
        let at = |dir: &str, k: usize| {
            let mut s = plain(100.0 + k as f64);
            s.meta.path = std::path::PathBuf::from(format!("{dir}/P{k:04}.ORF"));
            s
        };
        let mut sorted: Vec<Shot> = (0..5).map(|k| at("shoot/6", k)).collect();
        sorted.extend((5..10).map(|k| at("shoot/8", k)));
        assert_eq!(group(&sorted, &Options::default()).groups.len(), 2);
        let mut card: Vec<Shot> = (0..5).map(|k| at("DCIM/100OMSYS", k)).collect();
        card.extend((5..10).map(|k| at("DCIM/101OMSYS", k)));
        assert_eq!(group(&card, &Options::default()).groups.len(), 1);
    }

    #[test]
    fn a_slow_rail_stays_one_bracket() {
        // 40 s between frames (long exposures on a rail), a five minute pause, another stack
        let mut shots: Vec<Shot> = (0..12).map(|k| plain(1000.0 + 40.0 * k as f64)).collect();
        shots.extend((0..12).map(|k| plain(1800.0 + 40.0 * k as f64)));
        let g = group(&shots, &Options::default());
        assert_eq!(g.groups.iter().map(|g| g.frames.len()).collect::<Vec<_>>(), [12, 12], "{:?}", g.links);
        assert!(g.links[11].reasons.iter().any(|r| r.contains("pause")));
    }

    #[test]
    fn pauses_split_shots_without_hints() {
        let mut shots: Vec<Shot> = (0..12).map(|k| plain(10.0 + k as f64 * 0.2)).collect();
        shots.push(plain(60.0));
        shots.extend((0..5).map(|k| plain(70.0 + k as f64 * 0.5)));
        shots.extend((0..5).map(|k| plain(74.0 + k as f64 * 0.5)));
        let g = group(&shots, &Options::default());
        assert_eq!(g.groups.iter().map(|g| g.frames.len()).collect::<Vec<_>>(), vec![12, 10]);
        assert_eq!(g.singles, vec![12]);
    }

    #[test]
    fn odd_frames_are_named() {
        let mut shots: Vec<Shot> = (0..10).map(|k| om(100.0 + k as f64 / 10.0, k + 1, -1000 - 40 * k as i32)).collect();
        shots[4].meta.flash_fired = Some(false);
        if let Some(v) = shots[7].meta.vendor.as_mut() {
            v.focus_step = Some(-1000 - 40 * 6);
        }
        let g = group(&shots, &Options::default());
        let odd: Vec<usize> = g.groups[0].odd.iter().map(|o| o.0).collect();
        assert_eq!(odd, vec![4, 7]);
    }

    #[test]
    fn an_exposure_change_splits() {
        let mut shots: Vec<Shot> = (0..6).map(|k| plain(10.0 + k as f64 * 0.2)).collect();
        for s in shots.iter_mut().skip(3) {
            s.meta.exposure_s = Some(0.02);
        }
        let g = group(&shots, &Options::default());
        assert_eq!(g.groups.len(), 2);
        assert!(g.links[2].reasons.iter().any(|r| r.contains("exposure")));
    }
}
