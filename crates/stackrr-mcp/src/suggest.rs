//! suggest_retouch: brush suggestions on a sheet. The server stores each suggested stroke, so
//! retouch can paint it by its number.

use crate::images::{self, Picture};
use crate::ops::{Priorities, SCORE_COLUMNS, SHEET_SIDE, cell, name_of, r, score_row};
use crate::progress::Reporter;
use anyhow::Result;
use serde_json::{Value, json};
use stackrr_app::edits::Tool;
use stackrr_app::output::Output;
use stackrr_app::regions::TILE;
use stackrr_app::sheet;
use stackrr_app::stack::Stack;
use stackrr_app::suggest::{self, Kind, Place, Stroke, overlap};
use stackrr_core::Image;

pub struct Request<'a> {
    pub output: &'a str,
    /// The halo-reduced reference and its handle; no halo places without it.
    pub reference: Option<(&'a str, &'a Output)>,
    pub lost: bool,
    /// Places per kind.
    pub count: usize,
    pub zoom: usize,
    pub priorities: Priorities,
}

const NOTE: &str = "lost_pct: share of the place's detail (wherever the sharpest frame clearly beats the frames' mean, not only the strongest detail the scores look at) kept below 60 % of the sharpest frame. Each row: the output now, after the suggested stroke (tried on full-resolution crops of every frame, painted as retouch paints it), the halo-reduced reference, the frame painted from. Paint one with retouch, the action it names (copy or detail) and its suggestion number, then judge the before and after. A row without a frame: no single frame improves the place. A halo the reference and the frames show too is in the frames. Where the output is clean and the reference glows, the reference is the worse one: skip the row. Scores can favor a stroke that looks worse: look at every row.";

/// The places, the strokes that help there, a sheet, and per row the stroke for retouch.
pub fn suggest_retouch(stack: &mut Stack, out: &Output, req: &Request, p: &Reporter) -> Result<(Value, Option<Picture>, Vec<Option<Stroke>>)> {
    p.task("Looking for halos", 0.0, 0.1);
    let mut places: Vec<Place> = req.reference.map(|(_, r)| suggest::halo_places(out, r, req.count)).unwrap_or_default();
    if req.lost {
        p.task("Looking for lost detail", 0.1, 0.3);
        for pl in suggest::lost_places(stack, out, req.count, p)? {
            if places.iter().all(|q| overlap(q.rect, pl.rect) < 0.5) {
                places.push(pl);
            }
        }
    }
    let none = || {
        let why = match (req.reference.is_some(), req.lost) {
            (true, true) => "no place departs from the reference near edges or loses detail against the frames",
            (true, false) => "no place departs from the reference near edges",
            _ => "no place loses detail against the frames",
        };
        json!({ "output": req.output, "suggestions": [], "note": why })
    };
    if places.is_empty() {
        return Ok((none(), None, Vec::new()));
    }
    p.task("Trying every frame at full resolution", 0.3, 1.0);
    let priorities = req.priorities;
    let found = suggest::suggest(stack, out, req.reference.map(|(_, r)| r), &places, &|s| priorities.score(s), p)?;
    // a place that loses less than a stroke must win back is no place to fix
    let found: Vec<_> = found.into_iter().filter(|s| s.place.kind != Kind::Lost || s.lost.0 >= suggest::MIN_LOST).collect();
    if found.is_empty() {
        return Ok((none(), None, Vec::new()));
    }

    let mut rows = Vec::new();
    let mut labels = Vec::new();
    let mut cells: Vec<Vec<Option<Image>>> = Vec::new();
    let mut strokes = Vec::new();
    for (j, s) in found.into_iter().enumerate() {
        let n = j + 1;
        let rect = s.rect;
        let mut v = json!({
            "n": n,
            "kind": s.place.kind.name(),
            "x": rect.x1, "y": rect.y1, "w": rect.width(), "h": rect.height(),
            "before": score_row(&s.before, &priorities),
            "lost_pct_before": r(100.0 * s.lost.0, 1),
        });
        if let Some((h0, _)) = s.halo {
            v["halo_before"] = json!(r(h0, 2));
        }
        match &s.stroke {
            Some(st) => {
                v["frame"] = json!(st.frame);
                v["file"] = json!(name_of(&stack.files[st.frame]));
                v["painted_pct"] = json!(r(100.0 * s.painted, 1));
                v["after"] = json!(score_row(&s.after, &priorities));
                v["lost_pct_after"] = json!(r(100.0 * s.lost.1, 1));
                if let Some((_, h1)) = s.halo {
                    v["halo_after"] = json!(r(h1, 2));
                }
                v["brush"] = json!(action_name(st.tool));
                v["apply"] = json!({ "output": req.output, "action": action_name(st.tool), "suggestion": n });
                labels.push(format!("{n} {} {} F{}", short(s.place.kind), action_name(st.tool), st.frame));
            }
            None => {
                v["note"] = json!(match s.place.kind {
                    Kind::Halo => "no single frame brings this place closer to the reference without a cost",
                    Kind::Lost => "no single frame brings back detail here without a cost",
                });
                if let Some(t) = &s.refused {
                    let mut tried = json!({
                        "brush": action_name(t.tool),
                        "frame": t.frame,
                        "lost_pct_after": r(100.0 * t.lost, 1),
                        "seam": r(t.seam, 3),
                        "refused_because": t.reason,
                    });
                    if let Some(h) = t.halo {
                        tried["halo_after"] = json!(r(h, 2));
                    }
                    v["best_frame_tried"] = tried;
                }
                labels.push(format!("{n} {} -", short(s.place.kind)));
            }
        }
        rows.push(v);
        let [o, after, reference, frame] = s.crops;
        let mut row = vec![cell(o.map(|i| (i, rect)), rect), cell(after.map(|i| (i, rect)), rect)];
        if req.reference.is_some() {
            row.push(cell(reference.map(|i| (i, rect)), rect));
        }
        row.push(cell(frame.map(|i| (i, rect)), rect));
        cells.push(row);
        strokes.push(s.stroke);
    }
    let mut columns = vec![format!("{} {}", req.output, out.settings.label()), "after the stroke".to_string()];
    if let Some((id, r)) = req.reference {
        columns.push(format!("{id} {}", r.settings.label()));
    }
    columns.push("frame painted from".into());
    let mut zoom = req.zoom.clamp(1, 6);
    let mut img = sheet::grid(&columns, &labels, &cells, TILE, zoom);
    while img.w.max(img.h) > SHEET_SIDE && zoom > 1 {
        zoom -= 1;
        img = sheet::grid(&columns, &labels, &cells, TILE, zoom);
    }
    let picture = images::png(&img)?;
    let mut json = json!({
        "output": req.output,
        "columns": columns,
        "score_columns": SCORE_COLUMNS,
        "zoom": zoom,
        "suggestions": rows,
        "note": NOTE,
        "image": picture.info(),
    });
    if let Some((id, _)) = req.reference {
        json["reference"] = json!(id);
    }
    // Points to halo reduction when a plain C or D output has halo places.
    let halos = rows.iter().filter(|v| v["kind"] == Kind::Halo.name()).count();
    let plain = matches!(out.settings.method, stackrr_core::Method::C | stackrr_core::Method::D) && !out.settings.halo_reduction;
    if halos > 0 && plain {
        json["advice"] = json!(
            "this output was rendered without halo_reduction. The experimental option may reduce these halos but can make other parts worse. The reference is such a render: compare it with this output before using it"
        );
    }
    Ok((json, Some(picture), strokes))
}

/// The retouch action that paints with `tool`.
pub fn action_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Detail => "detail",
        Tool::Clone => "clone",
        Tool::Erase => "erase",
        Tool::CopySource => "copy",
    }
}

fn short(k: Kind) -> &'static str {
    match k {
        Kind::Halo => "halo",
        Kind::Lost => "lost",
    }
}
