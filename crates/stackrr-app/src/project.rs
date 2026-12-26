//! A session as a file: the `.stackrr` project format.

use crate::edits::StrokeRecord;
use crate::settings::{SortOrder, StackSettings};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use stackrr_core::Transform;
use std::path::{Component, Path, PathBuf};

pub const EXTENSION: &str = "stackrr";

/// Project file format this stackrr writes and the newest it opens. Raise when an older stackrr
/// can't read a new file.
pub const VERSION: u32 = 1;

/// A session as a file: sources, parameters and every output with its alignment and strokes.
/// Outputs are rendered again when the project is opened.
#[derive(Serialize, Deserialize)]
pub struct Project {
    /// Project file format version.
    pub version: u32,
    /// stackrr version that saved the project, set by [`Project::save`].
    #[serde(default)]
    pub stackrr_version: String,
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
        Self { version: VERSION, stackrr_version: String::new(), sources, order: SortOrder::Name, reversed: false, selected: 0, settings, outputs }
    }

    pub fn save(mut self, path: &Path) -> Result<()> {
        self.stackrr_version = env!("CARGO_PKG_VERSION").into();
        let dir = crate::paths::canonicalize(path.parent().unwrap_or(Path::new("."))).unwrap_or_default();
        for s in &mut self.sources {
            let abs = crate::paths::canonicalize(&s.path).unwrap_or_else(|_| s.path.clone());
            s.path = relative_to(&abs, &dir).unwrap_or(abs);
        }
        let text = serde_json::to_string_pretty(&self)?;
        stackrr_io::write_atomic(path, |w| std::io::Write::write_all(w, text.as_bytes()).with_context(|| format!("writing {}", path.display())))
    }

    /// Read a project; source paths come back absolute, or as written when they are absolute on
    /// another system.
    pub fn load(path: &Path) -> Result<Project> {
        let size = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?.len();
        if size > MAX_BYTES {
            bail!("{} is {} MB, too large for a stackrr project", path.display(), size >> 20);
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        refuse_newer(&text, path)?;
        let mut p: Project = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if p.outputs.iter().flat_map(|o| &o.transforms).any(|t| !t.is_usable()) {
            bail!("{} holds a frame transform with numbers that are not finite or a scale that is not positive", path.display());
        }
        let dir = path.parent().unwrap_or(Path::new("."));
        for s in &mut p.sources {
            if s.path.is_relative() && !absolute_elsewhere(&s.path) {
                s.path = dir.join(&s.path);
            } else {
                // projects saved on Windows before paths were written plain
                s.path = crate::paths::plain(std::mem::take(&mut s.path));
            }
        }
        Ok(p)
    }

    /// Refuses a project whose source images are not where it says.
    pub fn check_sources(&self) -> Result<()> {
        let missing: Vec<&Path> = self.sources.iter().map(|s| s.path.as_path()).filter(|p| !p.is_file()).collect();
        match missing.first() {
            Some(first) => bail!(missing_message(first, missing.len(), self.sources.len())),
            None => Ok(()),
        }
    }
}

/// Refuse a project of a newer format. Reads only the version fields, the others may have changed.
fn refuse_newer(text: &str, path: &Path) -> Result<()> {
    #[derive(Deserialize)]
    struct Header {
        version: u32,
        #[serde(default)]
        stackrr_version: String,
    }
    // a file without a readable version fails in the full parse, with its reason
    let Ok(h) = serde_json::from_str::<Header>(text) else { return Ok(()) };
    if h.version > VERSION {
        let by = if h.stackrr_version.is_empty() { "a newer stackrr".into() } else { format!("the newer stackrr {}", h.stackrr_version) };
        bail!("{} was saved by {by}. Update stackrr to open it, this is {}", path.display(), env!("CARGO_PKG_VERSION"));
    }
    Ok(())
}

/// Projects are settings, alignment and strokes: a few MB at most.
const MAX_BYTES: u64 = 256 << 20;

/// The message for `missing` of a project's `total` source images not found, `first` of them.
/// Most often the images were moved or deleted; a project from another computer looks the same.
pub fn missing_message(first: &Path, missing: usize, total: usize) -> String {
    let which = if missing == total {
        format!("None of the {total} source images of this project were found")
    } else {
        format!("{missing} of the {total} source images of this project were not found")
    };
    // `..` of a relative path resolved by name, for reading only. Other paths as written
    let mut shown = PathBuf::new();
    let dots = first.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    for c in first.components().filter(|_| dots) {
        match c {
            Component::ParentDir if matches!(shown.components().next_back(), Some(Component::Normal(_))) => {
                shown.pop();
            }
            Component::CurDir => {}
            c => shown.push(c),
        }
    }
    format!(
        "{which}, for example {}. They were moved, renamed or deleted since the project was saved, or the project was saved on another computer",
        if dots { shown.display() } else { first.display() }
    )
}

/// A path that is absolute on another system: `/Volumes/...` from macOS read on Windows, which has
/// no drive there, or `C:\...` and `\\server\...` from Windows read elsewhere. Never below the project.
fn absolute_elsewhere(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    p.has_root() || s.starts_with(r"\\") || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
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
            version: VERSION,
            stackrr_version: String::new(),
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

    #[test]
    fn paths_from_other_systems_stay_as_written() {
        let root = std::env::temp_dir().join(format!("stackrr-project-foreign-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("p.stackrr");
        let written = ["/Volumes/SD/DCIM/100OMSYS/P1.ORF", r"C:\Users\me\P2.ORF", r"\\nas\photos\P3.ORF", "near/P4.ORF"];
        let sources = written.iter().map(|p| ProjectSource { path: PathBuf::from(p), enabled: true }).collect();
        // written as is: save would make the paths relative or canonical
        std::fs::write(&file, serde_json::to_string(&Project::of(sources, StackSettings::default(), Vec::new())).unwrap()).unwrap();
        let p = Project::load(&file).unwrap();
        let err = p.check_sources().unwrap_err().to_string();
        std::fs::remove_dir_all(&root).unwrap();
        let paths: Vec<String> = p.sources.iter().map(|s| s.path.to_string_lossy().into_owned()).collect();
        assert_eq!(paths[..3], written[..3]);
        assert!(p.sources[3].path.starts_with(&root), "{}", paths[3]);
        assert!(err.starts_with("None of the 4 source images of this project were found, for example /Volumes/SD/DCIM/100OMSYS/P1.ORF."), "{err}");
        assert!(err.contains("moved, renamed or deleted") && err.contains("another computer"), "{err}");
    }

    /// Saved projects name the version that wrote them. Projects without the field still open.
    #[test]
    fn projects_name_their_stackrr() {
        let file = std::env::temp_dir().join(format!("stackrr-project-version-{}.stackrr", std::process::id()));
        Project::of(Vec::new(), StackSettings::default(), Vec::new()).save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let saved = Project::load(&file).unwrap().stackrr_version;
        let mut json: serde_json::Value = serde_json::from_str(&text).unwrap();
        json.as_object_mut().unwrap().remove("stackrr_version");
        std::fs::write(&file, json.to_string()).unwrap();
        let old = Project::load(&file).unwrap().stackrr_version;
        json.as_object_mut().unwrap().insert("from_the_future".into(), serde_json::json!({"a": 1}));
        std::fs::write(&file, json.to_string()).unwrap();
        let newer = Project::load(&file).map(|_| ());
        std::fs::remove_file(&file).unwrap();
        let expected = format!("{{\n  \"version\": 1,\n  \"stackrr_version\": \"{}\",\n  \"sources\"", env!("CARGO_PKG_VERSION"));
        assert!(text.starts_with(&expected), "{text}");
        assert_eq!(saved, env!("CARGO_PKG_VERSION"));
        assert_eq!(old, "");
        assert!(newer.is_ok(), "{newer:?}");
    }

    /// A newer format is refused by name, also when its fields no longer parse.
    #[test]
    fn newer_formats_are_refused() {
        let file = std::env::temp_dir().join(format!("stackrr-project-newer-{}.stackrr", std::process::id()));
        let open = |text: &str| {
            std::fs::write(&file, text).unwrap();
            Project::load(&file).err().map(|e| e.to_string()).unwrap_or_default()
        };
        let named = open(&format!(r#"{{"version": {}, "stackrr_version": "9.1.0", "sources": "changed"}}"#, VERSION + 1));
        let unnamed = open(&format!(r#"{{"version": {}}}"#, VERSION + 1));
        let current = open(&serde_json::to_string(&Project::of(Vec::new(), StackSettings::default(), Vec::new())).unwrap());
        std::fs::remove_file(&file).unwrap();
        assert!(named.contains("saved by the newer stackrr 9.1.0. Update stackrr"), "{named}");
        assert!(unnamed.contains("saved by a newer stackrr. Update stackrr"), "{unnamed}");
        assert_eq!(current, "");
    }

    /// A transform alignment never makes, such as a negative scale, is refused before anything warps by it.
    #[test]
    fn unusable_transforms_are_refused() {
        let file = std::env::temp_dir().join(format!("stackrr-project-transform-{}.stackrr", std::process::id()));
        let mut t = Transform::zero();
        t.mag = [-1.0, -1.0];
        let output =
            ProjectOutput { settings: StackSettings::default(), frames: vec![0, 1], transforms: vec![Transform::zero(), t], strokes: Vec::new() };
        std::fs::write(&file, serde_json::to_string(&Project::of(Vec::new(), StackSettings::default(), vec![output])).unwrap()).unwrap();
        let err = Project::load(&file).err().map(|e| e.to_string()).unwrap_or_default();
        std::fs::remove_file(&file).unwrap();
        assert!(err.contains("scale that is not positive"), "{err}");
    }

    #[test]
    fn huge_files_are_not_read_as_projects() {
        let file = std::env::temp_dir().join(format!("stackrr-project-huge-{}.stackrr", std::process::id()));
        let f = std::fs::File::create(&file).unwrap();
        f.set_len(MAX_BYTES + 1).unwrap();
        drop(f);
        let err = Project::load(&file).err().map(|e| e.to_string()).unwrap_or_default();
        std::fs::remove_file(&file).unwrap();
        assert!(err.contains("too large"), "{err}");
    }
}
