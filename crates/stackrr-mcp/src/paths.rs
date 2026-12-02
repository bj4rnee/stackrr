//! Where the server may read and write. Camera cards are sources only: they are often full and get
//! formatted in the camera, so nothing is ever written to them.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub struct Roots {
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
}

impl Roots {
    /// Reads under the home folder and mounted volumes, writes under the home folder. `allow` adds
    /// folders to both, for example a NAS share. With `only_write`, writes go to those folders
    /// and nowhere else, not even home.
    pub fn new(allow: &[PathBuf], only_write: &[PathBuf]) -> Result<Self> {
        let home = std::env::home_dir().and_then(|h| std::fs::canonicalize(h).ok());
        let mut read: Vec<PathBuf> = home.iter().cloned().collect();
        read.extend(volume_roots());
        let mut write: Vec<PathBuf> = if only_write.is_empty() { home.into_iter().collect() } else { Vec::new() };
        for a in allow.iter().chain(only_write) {
            let c = std::fs::canonicalize(a).with_context(|| format!("{} does not exist", a.display()))?;
            read.push(c.clone());
            if only_write.is_empty() || only_write.contains(a) {
                write.push(c);
            }
        }
        Ok(Self { read, write })
    }

    /// The folders writes may go to.
    pub fn write_roots(&self) -> &[PathBuf] {
        &self.write
    }

    #[cfg(test)]
    pub fn only(dirs: &[&Path]) -> Self {
        let dirs: Vec<PathBuf> = dirs.iter().map(|d| std::fs::canonicalize(d).unwrap()).collect();
        Self { read: dirs.clone(), write: dirs }
    }

    /// The canonical form of an existing `path` the server may read.
    pub fn readable(&self, path: &Path) -> Result<PathBuf> {
        let c = std::fs::canonicalize(path).with_context(|| format!("{} not found", path.display()))?;
        if !self.read.iter().any(|r| c.starts_with(r)) {
            bail!("{} is outside the folders stackrr may read (home, mounted volumes, --allow)", c.display());
        }
        Ok(c)
    }

    /// The canonical form of `path`, which need not exist yet, if the server may write there.
    pub fn writable(&self, path: &Path) -> Result<PathBuf> {
        let existing = path.ancestors().find(|a| a.exists()).with_context(|| format!("{} has no existing folder", path.display()))?;
        let rest = path.strip_prefix(existing).unwrap_or(Path::new(""));
        let base = std::fs::canonicalize(existing)?;
        // joining an empty rest would add a trailing separator
        let c = if rest.as_os_str().is_empty() { base } else { base.join(rest) };
        if let Some(card) = card_root(&c) {
            bail!("{} is on a camera card ({}). stackrr only reads from cards", c.display(), card.display());
        }
        if !self.write.iter().any(|r| c.starts_with(r)) {
            bail!("{} is outside the folders stackrr may write (home, --allow)", c.display());
        }
        Ok(c)
    }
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
        let roots = Roots::only(&[&root]);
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
}
