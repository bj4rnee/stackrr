//! A camera card or a folder of shots: every file's metadata and a small preview, and the focus
//! brackets found in them.

pub mod group;
pub mod meta;
pub mod thumbs;
pub mod tiff;

use anyhow::Result;
use group::{Grouping, Options, Shot};
use rayon::prelude::*;
use stackrr_core::{Progress, Stage};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Files left out of a scan, with the reason.
pub type Skipped = Vec<(PathBuf, String)>;

/// A file read for a scan: its metadata and visual features, or why it could not be read.
type Read = (PathBuf, Result<(meta::FileMeta, Option<thumbs::Visual>)>);

pub struct Card {
    pub root: PathBuf,
    /// In capture order.
    pub shots: Vec<Shot>,
    /// Thumbnails as JPEG, by shot.
    pub thumbs: Vec<Option<thumbs::Visual>>,
    pub grouping: Grouping,
    /// Files left out, with the reason.
    pub skipped: Skipped,
    /// Names, sizes and modification times of the files found, see `fingerprint`.
    pub fingerprint: u64,
}

/// Files below `root` worth a look, and the ones left out with the reason.
fn walk(root: &Path) -> Result<(Vec<PathBuf>, Skipped)> {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        let mut here: Vec<PathBuf> = Vec::new();
        for e in std::fs::read_dir(&d)?.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b".")) {
                continue;
            }
            if p.is_dir() {
                dirs.push(p);
            } else if stackrr_io::load::is_stackable(&p) {
                here.push(p);
            } else {
                let why = match p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()) {
                    Some(e) if ["mov", "mp4", "avi", "mts"].contains(&e.as_str()) => "video",
                    Some(e) if ["xmp", "thm", "lrv", "dat", "ctg", "bin", "xml", "json"].contains(&e.as_str()) => "sidecar or camera file",
                    _ => "not an image stackrr reads",
                };
                skipped.push((p, why.to_string()));
            }
        }
        // the camera's JPEGs of raw + JPEG shots, and exports named like a raw
        let raws: HashSet<_> = here.iter().filter(|q| stackrr_io::is_raw_path(q)).filter_map(|q| q.file_stem().map(|s| s.to_owned())).collect();
        for p in here {
            if !stackrr_io::is_raw_path(&p) && p.file_stem().is_some_and(|s| raws.contains(s)) {
                skipped.push((p, "twin of a raw".into()));
            } else {
                files.push(p);
            }
        }
    }
    files.sort();
    skipped.sort();
    Ok((files, skipped))
}

/// Names, sizes and modification times of the files below `root`: equal for a folder that holds
/// the same shots as when it was scanned.
pub fn fingerprint(root: &Path) -> Result<u64> {
    let (files, skipped) = walk(root)?;
    Ok(fingerprint_of(&files, &skipped))
}

fn fingerprint_of(files: &[PathBuf], skipped: &Skipped) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    for p in files.iter().chain(skipped.iter().map(|(p, _)| p)) {
        p.hash(&mut h);
        let m = std::fs::metadata(p).ok();
        m.as_ref().map(|m| m.len()).hash(&mut h);
        m.and_then(|m| m.modified().ok()).hash(&mut h);
    }
    h.finish()
}

/// Read every shot below `root` and group them.
pub fn scan(root: &Path, o: &Options, progress: &dyn Progress) -> Result<Card> {
    let (files, mut skipped) = walk(root)?;
    let fingerprint = fingerprint_of(&files, &skipped);
    let n = files.len().max(1) as f32;
    let done = AtomicUsize::new(0);
    let read: Vec<Read> = files
        .into_par_iter()
        .map(|f| {
            let r = meta::read(&f, false).map(|m| {
                let v = thumbs::visual(&m).ok();
                (m, v)
            });
            progress.report(Stage::Analyse, (done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / n);
            (f, r)
        })
        .collect();
    let mut items: Vec<(meta::FileMeta, Option<thumbs::Visual>)> = Vec::new();
    for (f, r) in read {
        match r {
            Ok(x) => items.push(x),
            Err(e) => skipped.push((f, format!("unreadable: {e:#}"))),
        }
    }
    // capture order, the file name within the same second
    items.sort_by(|(a, _), (b, _)| a.seconds.unwrap_or(f64::MAX).total_cmp(&b.seconds.unwrap_or(f64::MAX)).then_with(|| a.path.cmp(&b.path)));
    let (shots, thumbs): (Vec<Shot>, Vec<Option<thumbs::Visual>>) = items
        .into_iter()
        .map(|(meta, v)| {
            let shot = Shot { meta, mini: v.as_ref().map(|v| v.mini.clone()), tiles: v.as_ref().map(|v| v.tiles.clone()) };
            (shot, v)
        })
        .unzip();
    let grouping = group::group(&shots, o);
    Ok(Card { root: root.to_path_buf(), shots, thumbs, grouping, skipped, fingerprint })
}

/// Side of a contact sheet cell: thumbnails fit inside, portrait or landscape.
pub const CELL: usize = 150;

/// A thumbnail fitted into a cell, with a caption, framed in red when `odd`.
fn cell(card: &Card, i: usize, odd: bool) -> stackrr_core::Image {
    use stackrr_core::resample::{Kernel, fit_within, resize_to};
    let mut c = stackrr_core::Image::new(CELL, CELL, 3);
    c.data.chunks_mut(3).for_each(|p| p.copy_from_slice(&[0.16, 0.16, 0.17]));
    if let Some(v) = &card.thumbs[i]
        && let Ok(img) = image::load_from_memory_with_format(&v.jpeg, image::ImageFormat::Jpeg)
    {
        let rgb = img.into_rgb32f();
        let (w, h) = rgb.dimensions();
        let full = stackrr_core::Image { w: w as usize, h: h as usize, c: 3, data: rgb.into_raw() };
        let (tw, th) = fit_within(full.w, full.h, CELL - 4);
        let t = resize_to(&full, tw, th, Kernel::Triangle);
        let (ox, oy) = ((CELL - tw) / 2, (CELL - th) / 2);
        for y in 0..th {
            for x in 0..tw {
                c.data[((y + oy) * CELL + x + ox) * 3..][..3].copy_from_slice(&t.px(x, y)[..3]);
            }
        }
    }
    if odd {
        for k in 0..CELL {
            for d in 0..3 {
                for (x, y) in [(k, d), (k, CELL - 1 - d), (d, k), (CELL - 1 - d, k)] {
                    c.data[(y * CELL + x) * 3..][..3].copy_from_slice(&[0.95, 0.15, 0.1]);
                }
            }
        }
    }
    let name = card.shots[i].meta.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let label: String = name.chars().rev().take(10).collect::<Vec<_>>().into_iter().rev().collect();
    crate::sheet::text(&mut c, 4, CELL - crate::sheet::LINE - 4, &label, [0.95, 0.95, 0.95]);
    c
}

/// Contact sheet rows: per group its first and last frame, evenly spaced frames between and
/// every odd frame, up to `per_group` cells. Odd frames are framed in red.
pub fn contact_sheet(card: &Card, groups: &[usize], per_group: usize) -> stackrr_core::Image {
    let per_group = per_group.clamp(2, 12);
    let mut rows = Vec::new();
    let mut labels = Vec::new();
    for &g in groups {
        let grp = &card.grouping.groups[g];
        let n = grp.frames.len();
        let odd: Vec<usize> = grp.odd.iter().map(|o| o.0).collect();
        let mut pick: Vec<usize> = odd.iter().copied().take(per_group / 2).collect();
        let even = per_group.saturating_sub(pick.len()).max(2);
        for k in 0..even {
            let i = grp.frames[k * (n - 1) / (even - 1).max(1)];
            if !pick.contains(&i) {
                pick.push(i);
            }
        }
        pick.sort_by_key(|i| grp.frames.iter().position(|f| f == i));
        pick.truncate(per_group);
        rows.push(pick.iter().map(|&i| Some(cell(card, i, odd.contains(&i)))).collect::<Vec<_>>());
        labels.push(format!("G{} ({n})", g + 1));
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let columns: Vec<String> = (0..width).map(|_| String::new()).collect();
    crate::sheet::grid(&columns, &labels, &rows, (CELL, CELL), 1)
}
