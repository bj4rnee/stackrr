//! Where the server may read and write. Camera cards are sources only: they are often full and get
//! formatted in the camera, so nothing is ever written to them.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub struct Roots {
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
}

impl Roots {
    /// Reads under the home folder, mounted volumes (on Windows every drive but the system drive)
    /// and `read`. Writes only under `out` and
    /// `write`: whoever starts the server names every folder it may change.
    pub fn new(read: &[PathBuf], write: &[PathBuf], out: &Path) -> Result<Self> {
        let home = std::env::home_dir().and_then(|h| std::fs::canonicalize(h).ok());
        let mut r: Vec<PathBuf> = home.into_iter().collect();
        r.extend(volume_roots());
        for a in read {
            r.push(std::fs::canonicalize(a).with_context(|| format!("{} does not exist", a.display()))?);
        }
        let mut w = vec![resolve(out)?];
        for d in write {
            w.push(std::fs::canonicalize(d).with_context(|| format!("{} does not exist", d.display()))?);
        }
        r.extend(w.iter().cloned());
        Ok(Self { read: r, write: w })
    }

    #[cfg(test)]
    pub fn only(read: &[&Path], write: &[&Path]) -> Self {
        let canon = |d: &&Path| std::fs::canonicalize(d).unwrap();
        let write: Vec<PathBuf> = write.iter().map(canon).collect();
        let read = read.iter().map(canon).chain(write.iter().cloned()).collect();
        Self { read, write }
    }

    /// The canonical form of an existing `path` the server may read. Checked in the form
    /// `std::fs::canonicalize` gives, like the roots, and answered plain (no `\\?\` on Windows).
    pub fn readable(&self, path: &Path) -> Result<PathBuf> {
        let c = match std::fs::canonicalize(path) {
            Ok(c) => c,
            // a path outside the roots is refused the same whether it exists or not, so answers
            // tell nothing about files there
            Err(_) if !self.read.iter().any(|r| below_by_name(&lexical(path), &plain(r.clone()))) => {
                bail!("{} is outside the folders stackrr may read (home, mounted volumes, --allow)", path.display())
            }
            Err(e) => return Err(e).with_context(|| format!("{} not found", path.display())),
        };
        if !self.read.iter().any(|r| c.starts_with(r)) {
            bail!("{} is outside the folders stackrr may read (home, mounted volumes, --allow)", shown(&c));
        }
        Ok(plain(c))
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

/// Where removable media and network shares show up. On Windows every drive but the system's: on
/// that one the home folder is readable, like on the other systems, but not the rest of it.
fn volume_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let v: Vec<PathBuf> = vec!["/Volumes".into()];
    #[cfg(all(unix, not(target_os = "macos")))]
    let v: Vec<PathBuf> = vec!["/media".into(), "/run/media".into(), "/mnt".into()];
    #[cfg(windows)]
    let v: Vec<PathBuf> =
        (b'A'..=b'Z').filter(|&d| d != system_drive()).map(|d| PathBuf::from(format!("{}:\\", d as char))).filter(|p| p.exists()).collect();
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
