//! A session as a file: the `.stackrr` project format.

use crate::edits::StrokeRecord;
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

/// `path` relative to the directory `base` if it is at most two levels above `base`. Written with
/// `/`, which Windows reads too (yaay, cross-platform saves)
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    let (p, b): (Vec<Component>, Vec<Component>) = (path.components().collect(), base.components().collect());
    let common = p.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if common == 0 || !path.is_absolute() || b.len() - common > 2 {
        return None;
    }
    let up = std::iter::repeat_n(Some(".."), b.len() - common);
    let parts: Option<Vec<&str>> = up.chain(p[common..].iter().map(|c| c.as_os_str().to_str())).collect();
    Some(PathBuf::from(parts?.join("/")))
}

impl Project {
    /// A project of `sources` in the order given, with `settings` for new outputs.
    pub fn of(sources: Vec<ProjectSource>, settings: StackSettings, outputs: Vec<ProjectOutput>) -> Self {
        Self { version: 1, sources, order: SortOrder::Name, reversed: false, selected: 0, settings, outputs }
    }

    pub fn save(mut self, path: &Path) -> Result<()> {
        let dir = crate::paths::canonicalize(path.parent().unwrap_or(Path::new("."))).unwrap_or_default();
        for s in &mut self.sources {
            let abs = crate::paths::canonicalize(&s.path).unwrap_or_else(|_| s.path.clone());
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
            } else {
                // projects saved on Windows before paths were written plain
                s.path = crate::paths::plain(std::mem::take(&mut s.path));
            }
        }
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absolute path on this system: Windows needs a drive letter.
    fn abs(p: &str) -> PathBuf {
        if cfg!(windows) { PathBuf::from(format!("C:{p}")) } else { PathBuf::from(p) }
    }

    #[test]
    fn relative_paths_climb_to_the_common_folder() {
        let r = relative_to(&abs("/a/b/stack/1.tif"), &abs("/a/b/projects"));
        assert_eq!(r.as_deref().and_then(Path::to_str), Some("../stack/1.tif"));
        assert_eq!(relative_to(&abs("/a/1.tif"), &abs("/a")), Some(PathBuf::from("1.tif")));
        assert_eq!(relative_to(&abs("/a/1.tif"), &abs("/a/b/c/d")), None);
    }

    #[test]
    fn saved_projects_find_their_sources_again() {
        let root = std::env::temp_dir().join(format!("stackrr-project-test-{}", std::process::id()));
        let (stack, far, projects) = (root.join("Fotos März").join("stack"), root.join("x"), root.join("Fotos März").join("projects"));
        for d in [&stack, &far, &projects] {
            std::fs::create_dir_all(d).unwrap();
        }
        let (near, away) = (stack.join("frame 1.tif"), far.join("1.tif"));
        std::fs::write(&near, b"").unwrap();
        std::fs::write(&away, b"").unwrap();
        // two levels deeper, so `away` is three levels above the project and stays absolute
        let deep = projects.join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();
        let file = projects.join("p.stackrr");
        let deep_file = deep.join("p.stackrr");
        let project = |paths: &[&PathBuf]| Project {
            version: 1,
            sources: paths.iter().map(|p| ProjectSource { path: p.to_path_buf(), enabled: true }).collect(),
            order: SortOrder::Name,
            reversed: false,
            selected: 0,
            settings: StackSettings::default(),
            outputs: Vec::new(),
        };
        project(&[&near]).save(&file).unwrap();
        project(&[&away]).save(&deep_file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let deep_text = std::fs::read_to_string(&deep_file).unwrap();
        let loaded = [Project::load(&file).unwrap(), Project::load(&deep_file).unwrap()];
        let same = |a: &Path, b: &Path| std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap();
        let found = [same(&loaded[0].sources[0].path, &near), same(&loaded[1].sources[0].path, &away)];
        std::fs::remove_dir_all(&root).unwrap();
        assert!(text.contains("\"../stack/frame 1.tif\""), "{text}");
        // an absolute path other systems and programs can read: no `\\?\` from Windows
        assert!(!deep_text.contains('?'), "{deep_text}");
        assert_eq!(found, [true, true]);
    }
}
