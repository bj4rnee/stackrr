//! Sorting a card: its groups and shots as tables, contact sheets, metadata and the movement check.

use crate::images::{self, Picture};
use crate::ops::{frame_report, kind_name, name_of, r};
use crate::progress::Reporter;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use stackrr_app::card::Card;
use stackrr_app::settings::StackSettings;
use stackrr_app::sources::PreviewKind;
use stackrr_app::stack::Stack;
use stackrr_raw::Decoder;
use std::path::PathBuf;

/// Exposure time as photographers write it.
pub(crate) fn shutter(s: Option<f64>) -> Value {
    match s {
        Some(t) if t > 0.0 && t < 0.5 => json!(format!("1/{:.0}", 1.0 / t)),
        Some(t) => json!(format!("{t:.1} s")),
        None => Value::Null,
    }
}

pub(crate) fn group_id(g: usize) -> String {
    format!("g{}", g + 1)
}

/// The shots of a group, or the shot numbers given, checked against the card.
pub fn shots_of(card: &Card, group: Option<&str>, shots: Option<&[usize]>) -> Result<Vec<usize>> {
    let list = match (group, shots) {
        (Some(g), None) => card.grouping.groups[parse_group(card, g)?].frames.clone(),
        (None, Some(s)) if !s.is_empty() => s.to_vec(),
        _ => bail!("with a card, give group or shots"),
    };
    if let Some(bad) = list.iter().find(|&&i| i >= card.shots.len()) {
        bail!("shot {bad} does not exist, the card has {}", card.shots.len());
    }
    Ok(list)
}

/// Group number of a handle such as "g3".
pub fn parse_group(card: &Card, id: &str) -> Result<usize> {
    let g = id.trim_start_matches(['g', 'G']).parse::<usize>().ok().filter(|&g| g >= 1 && g <= card.grouping.groups.len());
    g.map(|g| g - 1).with_context(|| format!("no group {id}, the card has g1 to g{}", card.grouping.groups.len()))
}

/// The card's groups as a table, `page` of 25.
pub fn card_json(id: &str, card: &Card, page: usize) -> Value {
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
        "results": if page == 1 {
            let rows: Vec<Value> = card.results.iter().take(60).map(|(m, why)| json!([m.path.strip_prefix(&card.root).unwrap_or(&m.path), m.time, why])).collect();
            json!({ "columns": ["file", "time", "why"], "rows": rows, "note": "stacked or edited pictures, kept out of the brackets" })
        } else {
            json!("listed on page 1")
        },
        "page": page,
        "pages": pages,
    })
}

/// The evidence per shot: metadata, bracket hints and the link to the previous shot, of shots
/// `list`, `count` from `from`.
pub fn files_json(card: &Card, list: &[usize], from: usize, count: usize) -> Value {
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
pub fn groups_sheet(card: &Card, groups: &[usize], per_group: usize) -> Result<(Value, Picture)> {
    let img = stackrr_app::card::contact_sheet(card, groups, per_group);
    let picture = images::png(&img)?;
    let json = json!({ "groups": groups.iter().map(|&g| group_id(g)).collect::<Vec<_>>(), "image": picture.info(), "note": "odd frames have a red frame, captions are file names" });
    Ok((json, picture))
}

/// Everything readable about files: stackrr's reader, and exiftool's full dump when asked and
/// installed.
pub fn metadata(paths: &[PathBuf], exiftool: bool, p: &Reporter) -> Result<Value> {
    let mut out = Vec::new();
    for path in paths {
        let m = stackrr_app::card::meta::read(path, true)?;
        let mut v = serde_json::to_value(&m)?;
        if exiftool {
            v["exiftool"] = exiftool_dump(std::ffi::OsStr::new("exiftool"), path, EXIFTOOL_LIMIT, p);
        }
        out.push(v);
    }
    Ok(json!(out))
}

/// How long exiftool may read one file.
const EXIFTOOL_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// `program`'s JSON dump of `path` (exiftool's), or why there is none. A run longer than `limit` or
/// a canceled request stops it.
fn exiftool_dump(program: &std::ffi::OsStr, path: &std::path::Path, limit: std::time::Duration, p: &Reporter) -> Value {
    use stackrr_core::Progress;
    use std::io::Read;
    use std::process::{Command, Stdio};
    let spawned =
        Command::new(program).args(["-j", "-n", "-G1", "-a"]).arg(path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return json!("exiftool is not installed"),
        Err(e) => return json!(format!("exiftool did not start: {e}")),
    };
    // read on a thread so a long dump cannot fill the pipe and stall exiftool
    let reader = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            out.read_to_end(&mut bytes).map(|_| bytes)
        })
    });
    let t0 = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if t0.elapsed() < limit && !p.is_canceled() => std::thread::sleep(std::time::Duration::from_millis(20)),
            Ok(None) => {
                // the reader thread ends when the pipe closes
                let _ = child.kill();
                let _ = child.wait();
                return json!(format!("exiftool took longer than {} s and was stopped", limit.as_secs()));
            }
            Err(e) => return json!(format!("exiftool: {e}")),
        }
    };
    if !status.success() {
        return json!(format!("exiftool could not read the file ({status})"));
    }
    match reader.map(|r| r.join()) {
        Some(Ok(Ok(bytes))) => serde_json::from_slice::<Value>(&bytes).map_or(Value::Null, |j| j[0].clone()),
        _ => json!("exiftool's output could not be read"),
    }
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
pub fn check_groups(card: &Card, groups: &[usize], decoder: &Decoder, p: &Reporter) -> Result<Value> {
    let settings = StackSettings::default();
    let mut rows = Vec::new();
    let n = groups.len().max(1) as f32;
    for (k, &g) in groups.iter().enumerate() {
        p.task(&format!("Checking g{}", g + 1), k as f32 / n, (k + 1) as f32 / n);
        let files: Vec<PathBuf> = card.grouping.groups[g].frames.iter().map(|&i| card.shots[i].meta.path.clone()).collect();
        let row = (|| -> Result<Value> {
            let side = crate::ops::preview_side(files.len());
            let mut stack = Stack::open(files, side, PreviewKind::Embedded, &settings, decoder, p)?;
            let all: Vec<usize> = (0..stack.len()).collect();
            stack.analyze(&settings, &all, p)?;
            let report = frame_report(&mut stack);
            // suggestions folded per kind: {"exclude": "0-22", "check": "24, 28-33"}
            let mut by_kind: std::collections::BTreeMap<&str, Vec<usize>> = std::collections::BTreeMap::new();
            for (kind, k) in report.suggested {
                by_kind.entry(kind).or_default().push(k);
            }
            let suggested: serde_json::Map<String, Value> = by_kind.into_iter().map(|(k, v)| (k.to_string(), json!(ranges(v)))).collect();
            Ok(json!([
                group_id(g),
                stack.len(),
                report.share.map(|s| r(100.0 * s, 1)),
                report.verdict,
                ranges(report.disagreeing),
                suggested,
                kind_name(stack.kind)
            ]))
        })();
        rows.push(row.unwrap_or_else(|e| json!([group_id(g), Value::Null, Value::Null, format!("failed: {e:#}"), "", {}, Value::Null])));
        if stackrr_core::Progress::is_canceled(p) {
            bail!("canceled");
        }
    }
    Ok(json!({
        "columns": ["group", "frames", "unsteady_pct", "verdict", "disagreeing_frames", "suggested", "previews"],
        "rows": rows,
        "note": "frame numbers count within each group, as open_stack and preview use them. suggested lists frames by kind: exclude (sharpest nowhere at an end, flash), check (disagrees with a neighbor, blurred or duplicate), small_area (sharpest nowhere else but the only sharp source of a small part, often an antenna tip or a leg: keep it unless it hurts, open_stack names the place). On embedded previews faint thin parts are often missed: before leaving out end frames listed as exclude, open_stack checks them on developed previews. previews: embedded are the camera's JPEGs (still below 7.5 %, moved above 16 %), developed are raws developed like the result (5 %, 12 %), open_stack measures on those",
    }))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// exiftool that hangs is stopped, and a failing or missing one is named as such.
    #[test]
    fn exiftool_is_stopped_and_its_failures_named() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("stackrr-exiftool-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let (slow, fails, works) = (fake("slow", "exec sleep 30"), fake("fails", "exit 1"), fake("works", "echo '[{\"Make\": \"X\"}]'"));
        let (file, r) = (dir.join("x.ORF"), Reporter::quiet());
        let t0 = Instant::now();
        let stopped = exiftool_dump(slow.as_os_str(), &file, Duration::from_millis(300), &r);
        let elapsed = t0.elapsed();
        let failed = exiftool_dump(fails.as_os_str(), &file, Duration::from_secs(10), &r);
        let dump = exiftool_dump(works.as_os_str(), &file, Duration::from_secs(10), &r);
        let missing = exiftool_dump(std::ffi::OsStr::new("stackrr-no-such-program"), &file, Duration::from_secs(10), &r);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(elapsed < Duration::from_secs(10) && stopped.as_str().is_some_and(|s| s.contains("took longer")), "{stopped} after {elapsed:?}");
        assert!(failed.as_str().is_some_and(|s| s.contains("could not read")), "{failed}");
        assert_eq!(dump["Make"], "X");
        assert_eq!(missing, "exiftool is not installed");
    }
}
