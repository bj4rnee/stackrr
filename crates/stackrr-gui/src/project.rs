use crate::retouch::StrokeRecord;
use crate::settings::{SortOrder, StackSettings};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use stackrr_core::Transform;
use std::path::{Component, Path, PathBuf};

pub const EXTENSION: &str = "stackrr";

/// A session as a file: sources, parameters and every output with its alignment and strokes.
/// Outputs are rendered again when the project is opened.
#[derive(Serialize, Deserialize)]
pub struct Project {
    pub version: u32,
    /// In list order; paths relative to the project file where possible.
    pub sources: Vec<ProjectSource>,
    pub order: SortOrder,
    pub reversed: bool,
    pub selected: usize,
    pub settings: StackSettings,
    pub outputs: Vec<ProjectOutput>,
}

#[derive(Serialize, Deserialize)]
pub struct ProjectSource {
    pub path: PathBuf,
    pub enabled: bool,
}

#[derive(Serialize, Deserialize)]
pub struct ProjectOutput {
    pub settings: StackSettings,
    /// Positions in `sources`, in stack order.
    pub frames: Vec<usize>,
    pub transforms: Vec<Transform>,
    pub strokes: Vec<StrokeRecord>,
}

/// An output of an opened project, waiting for its sources: the source keys it stacks, its
/// transforms and strokes.
pub struct PendingOutput {
    pub settings: StackSettings,
    pub keys: Vec<usize>,
    pub transforms: Option<Vec<Transform>>,
    pub strokes: Vec<StrokeRecord>,
}

/// `path` relative to the directory `base` if it is at most two levels above `base`.
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    let (p, b): (Vec<Component>, Vec<Component>) = (path.components().collect(), base.components().collect());
    let common = p.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if common == 0 || !path.is_absolute() || b.len() - common > 2 {
        return None;
    }
    let mut out: PathBuf = std::iter::repeat_n(Component::ParentDir, b.len() - common).collect();
    out.extend(&p[common..]);
    Some(out)
}

impl Project {
    pub fn save(mut self, path: &Path) -> Result<()> {
        let dir = std::fs::canonicalize(path.parent().unwrap_or(Path::new("."))).unwrap_or_default();
        for s in &mut self.sources {
            let abs = std::fs::canonicalize(&s.path).unwrap_or_else(|_| s.path.clone());
            s.path = relative_to(&abs, &dir).unwrap_or(abs);
        }
        let text = serde_json::to_string_pretty(&self)?;
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// Read a project; source paths come back absolute.
    pub fn load(path: &Path) -> Result<Project> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut p: Project = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        for s in &mut p.sources {
            if s.path.is_relative() {
                s.path = dir.join(&s.path);
            }
        }
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_climb_to_the_common_folder() {
        let r = relative_to(Path::new("/a/b/stack/1.tif"), Path::new("/a/b/projects"));
        assert_eq!(r, Some(PathBuf::from("../stack/1.tif")));
        assert_eq!(relative_to(Path::new("/a/1.tif"), Path::new("/a")), Some(PathBuf::from("1.tif")));
        assert_eq!(relative_to(Path::new("/a/1.tif"), Path::new("/a/b/c/d")), None);
    }
}
