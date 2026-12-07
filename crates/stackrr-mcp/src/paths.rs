//! Where the server may read and write. Camera cards are sources only: they are often full and get
//! formatted in the camera, so nothing is ever written to them.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub struct Roots {
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    /// The Library folder of the home folder on macOS: app data, mail and message attachments.
    library: Option<PathBuf>,
}

const OUTSIDE: &str = "is outside the folders stackrr may read (camera cards and the server's --allow, --out and --write folders)";

impl Roots {
    /// Reads under `read`, `out`, `write` and camera cards. Writes only under `out` and `write`:
    /// whoever starts the server names every folder it may read or change.
    pub fn new(read: &[PathBuf], write: &[PathBuf], out: &Path) -> Result<Self> {
        let mut r = Vec::new();
        for a in read {
            r.push(std::fs::canonicalize(a).with_context(|| format!("{} does not exist", a.display()))?);
        }
        let mut w = vec![resolve(out)?];
        for d in write {
            w.push(std::fs::canonicalize(d).with_context(|| format!("{} does not exist", d.display()))?);
        }
        r.extend(w.iter().cloned());
        let library = if cfg!(target_os = "macos") { std::env::home_dir().and_then(|h| std::fs::canonicalize(h.join("Library")).ok()) } else { None };
        Ok(Self { read: r, write: w, library })
    }

    #[cfg(test)]
    pub fn only(read: &[&Path], write: &[&Path]) -> Self {
        let canon = |d: &&Path| std::fs::canonicalize(d).unwrap();
        let write: Vec<PathBuf> = write.iter().map(canon).collect();
        let read = read.iter().map(canon).chain(write.iter().cloned()).collect();
        Self { read, write, library: None }
    }

    /// The canonical form of an existing `path` the server may read: below a read root or on a
    /// camera card, not hidden and not in the home folder's Library unless its root is. Checked in
    /// the form `std::fs::canonicalize` gives, like the roots, and answered plain (no `\\?\` on
    /// Windows).
    pub fn readable(&self, path: &Path) -> Result<PathBuf> {
        // checked by name first, so a refused path gets the same answer whether it exists or not
        let named = lexical_through_links(path);
        let Some(root) = self.read_root(&named) else { bail!("{} {OUTSIDE}", path.display()) };
        self.check_below(&named, &root)?;
        let c = std::fs::canonicalize(path).with_context(|| format!("{} not found", path.display()))?;
        // again for where links lead
        let Some(root) = self.read_root(&plain(c.clone())) else { bail!("{} {OUTSIDE}", shown(&c)) };
        self.check_below(&plain(c.clone()), &root)?;
        // reading a pipe, socket or device waits for a writer or never ends
        let kind = std::fs::metadata(&c).with_context(|| format!("{} not found", shown(&c)))?.file_type();
        if !kind.is_file() && !kind.is_dir() {
            bail!("{} is not a file or folder", shown(&c));
        }
        Ok(plain(c))
    }

    /// The deepest read root that holds the plain `path`, or the camera card it is on.
    fn read_root(&self, path: &Path) -> Option<PathBuf> {
        let roots = self.read.iter().map(|r| plain(r.clone()));
        roots.filter(|r| below_by_name(path, r)).max_by_key(|r| r.components().count()).or_else(|| card_volume(path))
    }

    /// Refuses hidden files and folders below `root`, and the home folder's Library unless `root`
    /// is in it (iCloud Drive is).
    fn check_below(&self, path: &Path, root: &Path) -> Result<()> {
        if path.components().skip(root.components().count()).any(|x| x.as_os_str().as_encoded_bytes().starts_with(b".")) {
            bail!("{} is hidden or in a hidden folder, stackrr does not read there", shown(path));
        }
        if let Some(lib) = &self.library
            && below_by_name(path, &plain(lib.clone()))
            && !below_by_name(root, &plain(lib.clone()))
        {
            bail!("{} is in the Library folder, stackrr reads there only below a folder the server's --allow option names", shown(path));
        }
        Ok(())
    }

    /// The canonical form of `path`, which need not exist yet, if the server may write there: below
    /// a write root, not on a camera card and not in a hidden folder or file.
    pub fn writable(&self, path: &Path) -> Result<PathBuf> {
        let c = resolve(path)?;
        if let Some(card) = card_root(&c) {
            bail!("{} is on a camera card ({}). stackrr only reads from cards", shown(&c), shown(&card));
        }
        let Some(root) = self.write.iter().find(|r| c.starts_with(r)) else {
            let roots: Vec<String> = self.write.iter().map(|r| shown(r)).collect();
            bail!("{} is outside the folders stackrr may write ({}). The server's --write option adds folders", shown(&c), roots.join(", "));
        };
        let below = c.strip_prefix(root).unwrap_or(Path::new(""));
        if below.components().any(|x| x.as_os_str().as_encoded_bytes().starts_with(b".")) {
            bail!("{} is hidden or in a hidden folder, stackrr does not write there", shown(&c));
        }
        // Rust writes through `\\?\` paths, which make such names as given: folders and files
        // Explorer and most programs cannot open
        #[cfg(windows)]
        for x in below.components() {
            let name = x.as_os_str().to_string_lossy();
            if let Some(why) = stackrr_app::paths::win32_name_problem(&name) {
                bail!("\"{name}\" {why}, stackrr does not write it");
            }
        }
        Ok(plain(c))
    }
}

fn plain(path: PathBuf) -> PathBuf {
    stackrr_app::paths::plain(path)
}

/// `path` made absolute without touching the file system, `.` and `..` resolved by name. Only to
/// word an error for a path that does not exist.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let abs = plain(std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// `lexical(path)` with its longest existing part in canonical form, so it compares with the
/// canonical roots also through links such as macOS's `/tmp` and `/var`. Only to word an error.
fn lexical_through_links(path: &Path) -> PathBuf {
    let abs = lexical(path);
    let Some((existing, base)) = abs.ancestors().find_map(|a| std::fs::canonicalize(a).ok().map(|c| (a, c))) else {
        return abs;
    };
    let rest = abs.strip_prefix(existing).unwrap_or(Path::new(""));
    plain(if rest.as_os_str().is_empty() { base } else { base.join(rest) })
}

/// Whether `path` is `root` or below it by name, ignoring case where the file system usually does.
fn below_by_name(path: &Path, root: &Path) -> bool {
    let key = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| {
                let s = c.as_os_str().to_string_lossy();
                if cfg!(any(windows, target_os = "macos")) { s.to_lowercase() } else { s.into_owned() }
            })
            .collect()
    };
    let (p, r) = (key(path), key(root));
    p.len() >= r.len() && p[..r.len()] == r[..]
}

/// `path` for messages: plain where possible.
fn shown(path: &Path) -> String {
    plain(path.to_path_buf()).display().to_string()
}

/// `path` with its existing part canonical, the rest as given. Refuses `..` and `.`: the rest does
/// not exist yet, so they would only resolve once folders are made, past the root check.
fn resolve(path: &Path) -> Result<PathBuf> {
    use std::path::Component;
    if path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        bail!("{} has . or .. in it, give the folder itself", path.display());
    }
    let existing = path.ancestors().find(|a| a.exists()).with_context(|| format!("{} has no existing folder", path.display()))?;
    let rest = path.strip_prefix(existing).unwrap_or(Path::new(""));
    let base = std::fs::canonicalize(existing)?;
    // joining an empty rest would add a trailing separator
    Ok(if rest.as_os_str().is_empty() { base } else { base.join(rest) })
}

/// The root of the camera card `path` is on: the parent of a `DCIM` folder above it, or a mounted
/// volume with a `DCIM` folder at its root.
pub fn card_root(path: &Path) -> Option<PathBuf> {
    if let Some(dcim) = path.ancestors().find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("dcim"))) {
        return dcim.parent().map(Path::to_path_buf);
    }
    let mount = mount_point(path)?;
    (may_be_card(&mount) && mount.join("DCIM").is_dir()).then_some(mount)
}

/// The top folder of the camera card `path` is on: a mounted volume with a `DCIM` folder at its
/// top. Readable without `--allow`.
fn card_volume(path: &Path) -> Option<PathBuf> {
    let mount = mount_point(path)?;
    (removable(&mount) && mount.join("DCIM").is_dir()).then(|| plain(mount))
}

/// Whether the file system with top folder `mount` shows up where removable media do.
#[cfg(unix)]
fn removable(mount: &Path) -> bool {
    volume_roots().iter().any(|v| mount.starts_with(v) && mount != v.as_path())
}

#[cfg(windows)]
fn removable(mount: &Path) -> bool {
    may_be_card(mount)
}

/// Whether the volume whose top folder is `mount` may be a camera card: not the system's own.
#[cfg(unix)]
fn may_be_card(mount: &Path) -> bool {
    mount.parent().is_some()
}

/// On Windows every volume is a drive root without a parent: all but the system drive.
#[cfg(windows)]
fn may_be_card(mount: &Path) -> bool {
    drive_letter(mount) != Some(system_drive())
}

/// The drive letter of `path`, upper case, if it has one.
#[cfg(windows)]
fn drive_letter(path: &Path) -> Option<u8> {
    use std::path::{Component, Prefix};
    match path.components().next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some(d.to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    }
}

/// The drive Windows runs from, `C` unless the system says otherwise.
#[cfg(windows)]
fn system_drive() -> u8 {
    std::env::var("SystemDrive").ok().and_then(|d| d.bytes().next()).unwrap_or(b'C').to_ascii_uppercase()
}

/// The top folder of the file system `path` is on.
#[cfg(unix)]
fn mount_point(path: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let start = path.ancestors().find(|a| a.exists())?;
    let dev = std::fs::metadata(start).ok()?.dev();
    let mut top = start;
    for a in start.ancestors().skip(1) {
        if std::fs::metadata(a).ok()?.dev() != dev {
            break;
        }
        top = a;
    }
    Some(top.to_path_buf())
}

#[cfg(windows)]
fn mount_point(path: &Path) -> Option<PathBuf> {
    path.ancestors().last().map(Path::to_path_buf)
}

/// Where removable media and network shares show up. Not `/mnt` on Linux: fixed disks, backups
/// and NAS shares are mounted there (a phone backup with `DCIM` on top is no card), `--allow` adds them.
#[cfg(unix)]
fn volume_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let v: Vec<PathBuf> = vec!["/Volumes".into()];
    #[cfg(not(target_os = "macos"))]
    let v: Vec<PathBuf> = vec!["/media".into(), "/run/media".into()];
    v.into_iter().filter_map(|p| std::fs::canonicalize(p).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_are_never_written() {
        let root = std::env::temp_dir().join(format!("stackrr-roots-test-{}", std::process::id()));
        let card = root.join("CARD");
        std::fs::create_dir_all(card.join("DCIM").join("100OMSYS")).unwrap();
        std::fs::create_dir_all(root.join("Pictures")).unwrap();
        let roots = Roots::only(&[], &[&root]);
        let refused = [
            roots.writable(&card.join("DCIM").join("100OMSYS").join("out.dng")).is_err(),
            roots.writable(&card.join("DCIM").join("new").join("out.dng")).is_err(),
        ];
        let allowed = roots.writable(&root.join("Pictures").join("stackrr").join("a.dng")).is_ok();
        let readable = roots.readable(&card.join("DCIM").join("100OMSYS")).is_ok();
        let outside = roots.readable(&std::env::temp_dir()).is_err();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(refused, [true, true]);
        assert!(allowed && readable && outside);
    }

    #[test]
    fn writes_stay_below_the_write_roots() {
        let root = std::env::temp_dir().join(format!("stackrr-roots-write-{}", std::process::id()));
        let (out, other) = (root.join("out"), root.join("other"));
        std::fs::create_dir_all(&out).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let roots = Roots::only(&[&other], &[&out]);
        let ok = roots.writable(&out.join("2026-12-02").join("bee").join("a.dng")).is_ok();
        let refused = [
            // read only
            roots.writable(&other.join("a.md")).is_err(),
            // hidden folders and files below a root
            roots.writable(&out.join(".claude").join("CLAUDE.md")).is_err(),
            roots.writable(&out.join("bee").join(".a.md")).is_err(),
            // .. in a part that does not exist yet would leave the root once folders are made
            roots.writable(&out.join("new").join("..").join("..").join("other").join("a.md")).is_err(),
            roots.writable(&out.join("..").join("other").join("a.md")).is_err(),
        ];
        let readable = roots.readable(&other).is_ok();
        // names Windows reads back as other names, or as devices
        #[cfg(windows)]
        let windows = ["bee.", "bee ", "CON", "nul.md"].map(|n| roots.writable(&out.join(n).join("a.md")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
        assert!(ok && readable);
        assert_eq!(refused, [true; 5]);
        #[cfg(windows)]
        assert_eq!(windows, [true; 4]);
    }

    #[test]
    fn answers_tell_nothing_about_files_outside() {
        let root = std::env::temp_dir().join(format!("stackrr-roots-probe-{}", std::process::id()));
        let (inside, outside) = (root.join("in"), root.join("out"));
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("exists.txt"), b"x").unwrap();
        let roots = Roots::only(&[&inside], &[]);
        let err = |p: PathBuf| roots.readable(&p).unwrap_err().to_string();
        let answers = [
            err(outside.join("exists.txt")),
            err(outside.join("missing.txt")),
            err(inside.join("..").join("out").join("missing.txt")),
            err(inside.join("missing.txt")),
        ];
        std::fs::remove_dir_all(&root).unwrap();
        for a in &answers[..3] {
            assert!(a.contains("outside the folders"), "{a}");
        }
        assert!(answers[3].contains("not found"), "{}", answers[3]);
    }

    /// Hidden files and the home folder's Library are refused below a root, whether they exist or
    /// not. A root inside the Library, like iCloud Drive, is read.
    #[test]
    fn hidden_files_and_the_library_are_not_read() {
        let root = std::env::temp_dir().join(format!("stackrr-roots-hidden-{}", std::process::id()));
        let (home, library, icloud) =
            (root.join("home"), root.join("home").join("Library"), root.join("home").join("Library").join("Mobile Documents"));
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join("Pictures")).unwrap();
        std::fs::create_dir_all(library.join("Messages")).unwrap();
        std::fs::create_dir_all(&icloud).unwrap();
        for f in [home.join(".ssh").join("id"), home.join("Pictures").join("a.tif"), library.join("Messages").join("b.jpg"), icloud.join("c.tif")] {
            std::fs::write(f, b"x").unwrap();
        }
        let mut roots = Roots::only(&[&home, &icloud], &[]);
        roots.library = Some(std::fs::canonicalize(&library).unwrap());
        let err = |p: PathBuf| roots.readable(&p).map(|_| String::new()).unwrap_or_else(|e| e.to_string());
        let answers = [
            err(home.join(".ssh").join("id")),
            err(home.join(".ssh").join("missing")),
            err(library.join("Messages").join("b.jpg")),
            err(library.join("Messages").join("missing.jpg")),
            err(home.join("Pictures").join("a.tif")),
            err(icloud.join("c.tif")),
        ];
        std::fs::remove_dir_all(&root).unwrap();
        assert!(answers[0].contains("hidden") && answers[1].contains("hidden"), "{answers:?}");
        assert!(answers[2].contains("Library") && answers[3].contains("Library"), "{answers:?}");
        assert_eq!(answers[4..], [String::new(), String::new()]);
    }

    /// A root reached through a link, as macOS's `/tmp` is `/private/tmp`: a missing file below it
    /// is missing, not outside.
    #[cfg(unix)]
    #[test]
    fn missing_files_below_a_linked_root_are_not_found() {
        let root = std::env::temp_dir().join(format!("stackrr-roots-link-{}", std::process::id()));
        let real = root.join("real");
        std::fs::create_dir_all(real.join("in")).unwrap();
        std::os::unix::fs::symlink(&real, root.join("alias")).unwrap();
        let roots = Roots::only(&[&real.join("in")], &[]);
        let err = |p: PathBuf| roots.readable(&p).unwrap_err().to_string();
        let answers = [err(root.join("alias").join("in").join("missing.txt")), err(root.join("alias").join("missing.txt"))];
        std::fs::remove_file(root.join("alias")).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(answers[0].contains("not found"), "{}", answers[0]);
        assert!(answers[1].contains("outside the folders"), "{}", answers[1]);
    }

    /// Random paths of `..`, `.`, hidden names, a link out of the root, a dangling link and a card
    /// folder: what `writable` and `readable` accept lies below their roots, never hidden or on a card.
    #[cfg(unix)]
    #[test]
    fn accepted_paths_never_leave_their_roots() {
        let root = std::env::temp_dir().join(format!("stackrr-roots-random-{}", std::process::id()));
        let (w, outside) = (root.join("w"), root.join("outside"));
        std::fs::create_dir_all(w.join("a").join("b")).unwrap();
        std::fs::create_dir_all(outside.join("a")).unwrap();
        std::os::unix::fs::symlink(&outside, w.join("out")).unwrap();
        std::os::unix::fs::symlink(root.join("missing"), w.join("dangling")).unwrap();
        let (writes, reads) = (Roots::only(&[], &[&w]), Roots::only(&[&w], &[]));
        let canon = std::fs::canonicalize(&w).unwrap();
        let parts = ["..", ".", "a", "b", "out", "dangling", ".hidden", "x y", "DCIM", "c"];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut accepted = 0;
        for _ in 0..20_000 {
            let mut p = w.clone();
            for _ in 0..1 + next() % 6 {
                p.push(parts[(next() % parts.len() as u64) as usize]);
            }
            for c in [writes.writable(&p), reads.readable(&p)].into_iter().flatten() {
                accepted += 1;
                assert!(c.starts_with(&canon), "{} -> {}", p.display(), c.display());
            }
            let below = |c: &Path| -> Vec<String> {
                c.strip_prefix(&canon).unwrap().components().map(|x| x.as_os_str().to_string_lossy().into_owned()).collect()
            };
            if let Ok(c) = writes.writable(&p) {
                assert!(!below(&c).iter().any(|x| x.starts_with('.') || x.eq_ignore_ascii_case("dcim")), "{}", c.display());
            }
            if let Ok(c) = reads.readable(&p) {
                assert!(!below(&c).iter().any(|x| x.starts_with('.')), "{}", c.display());
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
        assert!(accepted > 1000, "{accepted}");
    }

    #[test]
    fn paths_come_back_plain() {
        let root = std::env::temp_dir().join(format!("stackrr-roots-plain-{}", std::process::id()));
        std::fs::create_dir_all(root.join("out")).unwrap();
        let roots = Roots::only(&[], &[&root]);
        let read = roots.readable(&root.join("out")).unwrap();
        let write = roots.writable(&root.join("out").join("new").join("a.dng")).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        for p in [read, write] {
            assert!(!p.to_string_lossy().starts_with(r"\\?\"), "{}", p.display());
        }
    }

    #[cfg(windows)]
    #[test]
    fn drives_but_the_system_one_may_be_cards() {
        let sys = system_drive() as char;
        let other = if sys == 'Z' { 'Y' } else { 'Z' };
        assert!(!may_be_card(Path::new(&format!(r"{sys}:\"))));
        assert!(!may_be_card(Path::new(&format!(r"\\?\{}:\", sys.to_ascii_lowercase()))));
        assert!(may_be_card(Path::new(&format!(r"{other}:\"))));
        assert!(may_be_card(Path::new(&format!(r"\\?\{other}:\"))));
    }
}
