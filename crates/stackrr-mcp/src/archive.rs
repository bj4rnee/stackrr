//! Archiving brackets: verified copies, their notes, and the contents of an archive folder.

use crate::card::{group_id, shutter};
use crate::ops::{name_of, r};
use crate::paths::Roots;
use crate::progress::Reporter;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use stackrr_app::card::Card;
use stackrr_app::project::{Project, ProjectSource};
use stackrr_app::settings::StackSettings;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Read size for copies and hashes. Uncached reads from network shares run about twice as fast in
/// 16 MB requests as in 1 MB ones.
const CHUNK: usize = 16 << 20;

/// `path` opened to read past this machine's file cache where the system allows it, so a read
/// back shows what the drive holds rather than what was just written to it.
fn open_uncached(path: &Path) -> Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // reads straight from the drive. They must be whole sectors into sector-aligned memory,
        // which `content_hash` reads into. Where the flag is refused, a plain read
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        if let Ok(f) = std::fs::File::options().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path) {
            return Ok(f);
        }
    }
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
    // whole pages from a page boundary, as uncached reads on Windows need
    const PAGE: usize = 4096;
    let mut mem = vec![0u8; CHUNK + PAGE];
    let at = (PAGE - mem.as_ptr().addr() % PAGE) % PAGE;
    let buf = &mut mem[at..at + CHUNK];
    let mut n = 0u64;
    loop {
        let k = f.read(buf).with_context(|| format!("reading {}", path.display()))?;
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
pub(crate) fn copy_verified(src: &Path, dst: &Path) -> Result<u64> {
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
        let mut w = stackrr_io::create_new(&partial)?;
        // macOS keeps written pages in its cache, and a read with F_NOCACHE still gets them from there:
        // written uncached, the read back below comes from the drive
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: fcntl with an integer argument on a descriptor owned by `w`
            unsafe { libc::fcntl(w.as_raw_fd(), libc::F_NOCACHE, 1) };
        }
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
        // Explorer shows the creation date, which Windows sets to now for a new file
        #[cfg(windows)]
        if let Ok(t) = std::fs::metadata(src).and_then(|m| m.created()) {
            use std::os::windows::fs::FileTimesExt;
            let _ = std::fs::File::options().write(true).open(&partial).and_then(|f| f.set_times(std::fs::FileTimes::new().set_created(t)));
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
fn bracket_md(name: &str, card: &Card, shots: &[usize], notes: Option<&str>) -> String {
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

pub(crate) fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) || name.starts_with('.') {
        bail!("\"{name}\" is not a plain file or folder name");
    }
    #[cfg(windows)]
    if let Some(why) = stackrr_app::paths::win32_name_problem(name) {
        bail!("\"{name}\" {why}, give another name");
    }
    Ok(())
}

/// Copy the shots of a bracket into `dir/name`, verified, with its Markdown notes and a project.
#[allow(clippy::too_many_arguments)]
pub fn archive(
    roots: &Roots,
    card: &Card,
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
        if stackrr_core::Progress::is_canceled(p) {
            bail!("canceled after {copied} copies, they are complete and verified");
        }
    }
    let mut written = Vec::new();
    let md = dest.join("stack.md");
    if md.exists() && !replace_notes {
        written.push(json!({ "path": md, "note": "exists, left as it is (replace_notes rewrites it)" }));
    } else {
        let note = if md.exists() { "rewritten" } else { "new" };
        stackrr_io::write_atomic(&md, |w| {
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
            let list = targets.iter().map(|t| ProjectSource { path: t.clone(), enabled: true }).collect();
            Project::of(list, StackSettings::default(), Vec::new()).save(&path)?;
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
    stackrr_io::write_atomic(&path, |w| {
        use std::io::Write;
        w.write_all(markdown.as_bytes())?;
        Ok(())
    })?;
    Ok(json!({ "path": path, "bytes": markdown.len() }))
}

/// The number of a bracket folder named "NN-name", any count of digits, so a month may hold more
/// than 999 brackets. A name that starts with a date ("2026-10-11 bees", "2026-10") is a dated
/// folder, not number 2026.
fn bracket_number(name: &str) -> Option<usize> {
    let (n, rest) = name.split_once('-')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: usize = n.parse().ok()?;
    let r = rest.as_bytes();
    let month = r.len() >= 2 && r[..2].iter().all(u8::is_ascii_digit) && (r.len() == 2 || !r[2].is_ascii_digit());
    let dated = (1900..=2099).contains(&n) && month && (1..=12).contains(&rest[..2].parse::<u32>().unwrap_or(0));
    (!dated).then_some(n)
}

/// Note the images in the folders below `dir`, `depth` levels deep, by their folder's path below
/// the archive (`label/...`). Links and hidden folders are left out.
fn index_nested(dir: &Path, label: &str, depth: usize, archived: &mut std::collections::HashMap<std::ffi::OsString, Vec<(u64, String)>>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        if name.as_encoded_bytes().starts_with(b".") || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let here = format!("{label}/{}", name.to_string_lossy());
        let Ok(inner) = std::fs::read_dir(e.path()) else { continue };
        for f in inner.flatten() {
            let p = f.path();
            if f.file_type().is_ok_and(|t| t.is_file())
                && !f.file_name().as_encoded_bytes().starts_with(b".")
                && stackrr_io::load::is_stackable(&p)
                && let Ok(m) = f.metadata()
            {
                archived.entry(f.file_name()).or_default().push((m.len(), here.clone()));
            }
        }
        index_nested(&e.path(), &here, depth - 1, archived);
    }
}

/// The bracket folders below `dir` with their contents and the next free number, the folders of
/// such folders (years, months) apart, and which groups of `card` are archived there already.
pub fn archive_status(roots: &Roots, dir: &Path, card: Option<&Card>, notes: bool) -> Result<Value> {
    let dir = roots.readable(dir)?;
    let hidden = |p: &Path| p.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"."));
    // a note or project that is a link may lead outside the folders stackrr may read: none is there
    let is_file = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    // links are left out: they may lead outside the folders stackrr may read
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| !hidden(p))
        .collect();
    subdirs.sort();
    // file name to size and folder of every archived image
    let mut archived: std::collections::HashMap<std::ffi::OsString, Vec<(u64, String)>> = std::collections::HashMap::new();
    let mut folders = Vec::new();
    // folders without images that hold folders themselves: years or months of a layout
    let mut groups = Vec::new();
    let mut next = 1;
    // folders this user may not open, like System Volume Information at the top of a Windows drive
    let mut unreadable = Vec::new();
    for d in &subdirs {
        let name = name_of(d);
        let (mut images, mut bytes, mut unfinished, mut inner, mut visible) = (0usize, 0u64, Vec::new(), 0usize, 0usize);
        let entries = match std::fs::read_dir(d) {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                unreadable.push(name);
                continue;
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", d.display())),
        };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(m) = e.metadata() else { continue };
            if !hidden(&p) {
                visible += 1;
            }
            if m.is_dir() && !hidden(&p) {
                inner += 1;
            }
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
        if images == 0 && inner > 0 && !is_file(&md) {
            groups.push(json!({ "folder": name, "folders": inner }));
            // the brackets of years and months, for the card's groups found here
            if card.is_some() {
                index_nested(d, &name, 2, &mut archived);
            }
            continue;
        }
        if let Some(n) = bracket_number(&name) {
            next = next.max(n + 1);
        }
        let mut f = json!({
            "folder": name,
            "images": images,
            "megabytes": r((bytes as f64 / 1e6) as f32, 0),
            "stack_md": is_file(&md),
            "project": is_file(&d.join(format!("{name}.{}", stackrr_app::project::EXTENSION))),
        });
        if !unfinished.is_empty() {
            f["unfinished_copies"] = json!(unfinished);
        }
        if visible == 0 {
            // made ahead or left over: its number counts as taken
            f["empty"] = json!(true);
        }
        if notes && is_file(&md) {
            f["notes"] = json!(std::fs::read_to_string(&md)?);
        }
        folders.push(f);
    }
    let mut out = json!({ "dir": dir, "folders": folders, "next_number": format!("{next:02}") });
    if !unreadable.is_empty() {
        out["unreadable_folders"] = json!(unreadable);
    }
    if !groups.is_empty() {
        out["folders_of_folders"] = json!(groups);
        if folders.is_empty() {
            out["next_number"] = Value::Null;
            out["note"] =
                json!("this folder holds folders of bracket folders (years or months, for example): call archive_status on the one you write to");
        }
    }
    let catalog = dir.join("catalog.md");
    if is_file(&catalog) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracket_numbers_and_dated_folders() {
        let n = |s: &str| bracket_number(s);
        assert_eq!([n("01-bee"), n("7-fly"), n("999-x"), n("1000-wasp"), n("12345-ant")], [Some(1), Some(7), Some(999), Some(1000), Some(12345)]);
        // dates are not numbers, brackets past them still are
        assert_eq!([n("2026-10-11-bees"), n("2026-10"), n("2026-10-11"), n("1999-12-31 party")], [None; 4]);
        assert_eq!([n("2026-bees"), n("2026-13-x"), n("2200-10-x"), n("1500-10-x")], [Some(2026), Some(2026), Some(2200), Some(1500)]);
        assert_eq!([n("bee"), n("-bee"), n("1a-bee"), n("2026")], [None; 4]);
    }

    /// Notes that are links are left out: they may lead outside the folders stackrr may read.
    #[cfg(unix)]
    #[test]
    fn notes_behind_links_stay_unread() {
        let root = std::env::temp_dir().join(format!("stackrr-notes-test-{}", std::process::id()));
        let (arch, outside) = (root.join("arch"), root.join("outside"));
        std::fs::create_dir_all(arch.join("01-bee")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.md"), "secret").unwrap();
        std::fs::write(arch.join("01-bee").join("a.tif"), b"").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), arch.join("catalog.md")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), arch.join("01-bee").join("stack.md")).unwrap();
        let status = archive_status(&Roots::only(&[&arch], &[]), &arch, None, true).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(!status.to_string().contains("secret"), "{status}");
        assert_eq!(status["folders"][0]["stack_md"], false);
    }

    /// A copy leaves none of its pages in macOS's cache, so its read back came from the drive.
    #[cfg(target_os = "macos")]
    #[test]
    fn copies_are_read_back_from_the_drive() {
        use std::os::fd::AsRawFd;
        let dir = std::env::temp_dir().join(format!("stackrr-nocache-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dst) = (dir.join("src.bin"), dir.join("dst.bin"));
        std::fs::write(&src, vec![7u8; 8 << 20]).unwrap();
        copy_verified(&src, &dst).unwrap();
        let f = std::fs::File::open(&dst).unwrap();
        let len = 8 << 20;
        // SAFETY: a read-only mapping of an open file, asked which of its pages are in memory, then unmapped
        let resident = unsafe {
            let addr = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, f.as_raw_fd(), 0);
            assert_ne!(addr, libc::MAP_FAILED);
            let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let mut pages = vec![0 as libc::c_char; len.div_ceil(page)];
            libc::mincore(addr, len, pages.as_mut_ptr());
            libc::munmap(addr, len);
            pages.iter().filter(|p| **p & 1 != 0).count()
        };
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(resident, 0);
    }

    /// Read backs past the cache see every byte, also of files that do not end on a sector.
    #[test]
    fn uncached_reads_hash_like_cached_ones() {
        let dir = std::env::temp_dir().join(format!("stackrr-hash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sizes = [0, 5, 4096, 4097, CHUNK, CHUNK + 1234];
        let same: Vec<bool> = sizes
            .iter()
            .map(|&n| {
                let p = dir.join(format!("{n}.bin"));
                std::fs::write(&p, (0..n).map(|i| (i * 7 % 251) as u8).collect::<Vec<u8>>()).unwrap();
                let (a, b) = (content_hash(&p, false).unwrap(), content_hash(&p, true).unwrap());
                a == b && b.1 == n as u64
            })
            .collect();
        let src = dir.join(format!("{}.bin", CHUNK + 1234));
        let copied = copy_verified(&src, &dir.join("copy.bin")).unwrap();
        // the drive itself answers: Windows refuses reads of part of a sector without its cache
        #[cfg(windows)]
        let unbuffered = {
            use std::io::Read;
            open_uncached(&src).unwrap().read(&mut [0u8; 100]).is_err()
        };
        #[cfg(not(windows))]
        let unbuffered = true;
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(same, [true; 6]);
        assert_eq!(copied, (CHUNK + 1234) as u64);
        assert!(unbuffered);
    }
}
