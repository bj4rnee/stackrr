//! Where the server may read and write. Camera cards are sources only: they are often full and get
//! formatted in the camera, so nothing is ever written to them.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub struct Roots {
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
}

impl Roots {
    /// Reads under the home folder, mounted volumes and `read`. Writes only under `out` and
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

    /// The canonical form of an existing `path` the server may read.
    pub fn readable(&self, path: &Path) -> Result<PathBuf> {
        let c = std::fs::canonicalize(path).with_context(|| format!("{} not found", path.display()))?;
        if !self.read.iter().any(|r| c.starts_with(r)) {
            bail!("{} is outside the folders stackrr may read (home, mounted volumes, --allow)", c.display());
        }
        Ok(c)
    }

    /// The canonical form of `path`, which need not exist yet, if the server may write there: below
    /// a write root, not on a camera card and not in a hidden folder or file.
    pub fn writable(&self, path: &Path) -> Result<PathBuf> {
        let c = resolve(path)?;
        if let Some(card) = card_root(&c) {
            bail!("{} is on a camera card ({}). stackrr only reads from cards", c.display(), card.display());
        }
        let Some(root) = self.write.iter().find(|r| c.starts_with(r)) else {
            let roots: Vec<String> = self.write.iter().map(|r| r.display().to_string()).collect();
            bail!("{} is outside the folders stackrr may write ({}). The server's --write option adds folders", c.display(), roots.join(", "));
        };
        let below = c.strip_prefix(root).unwrap_or(Path::new(""));
        if below.components().any(|x| x.as_os_str().as_encoded_bytes().starts_with(b".")) {
            bail!("{} is hidden or in a hidden folder, stackrr does not write there", c.display());
        }
        Ok(c)
    }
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
    (mount.parent().is_some() && mount.join("DCIM").is_dir()).then_some(mount)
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

/// Where removable media and network shares show up.
fn volume_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let v: Vec<PathBuf> = vec!["/Volumes".into()];
    #[cfg(all(unix, not(target_os = "macos")))]
    let v: Vec<PathBuf> = vec!["/media".into(), "/run/media".into(), "/mnt".into()];
    #[cfg(windows)]
    let v: Vec<PathBuf> = (b'A'..=b'Z').map(|d| PathBuf::from(format!("{}:\\", d as char))).filter(|p| p.exists()).collect();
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
        std::fs::remove_dir_all(&root).unwrap();
        assert!(ok && readable);
        assert_eq!(refused, [true; 5]);
    }
}
