use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use stackrr_core::Transform;
use std::path::{Path, PathBuf};

/// Per-frame alignment as a file: full-resolution canvas-to-frame transforms. `f32` values
/// round-trip exactly through JSON.
#[derive(Serialize, Deserialize)]
pub struct TransformsFile {
    pub version: u32,
    pub frames: Vec<FrameTransform>,
}

#[derive(Serialize, Deserialize)]
pub struct FrameTransform {
    pub file: String,
    #[serde(flatten)]
    pub transform: Transform,
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn save_transforms(path: &Path, files: &[PathBuf], transforms: &[Transform]) -> Result<()> {
    let frames = files.iter().zip(transforms).map(|(f, t)| FrameTransform { file: file_name(f), transform: *t }).collect();
    let text = serde_json::to_string_pretty(&TransformsFile { version: 1, frames })?;
    crate::save::write_atomic(path, |w| std::io::Write::write_all(w, text.as_bytes()).with_context(|| format!("writing {}", path.display())))
}

pub fn load_transforms(path: &Path) -> Result<TransformsFile> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: TransformsFile = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    if let Some(bad) = file.frames.iter().find(|f| !f.transform.is_usable()) {
        anyhow::bail!("{}: the transform of {} needs finite numbers and a positive scale", path.display(), bad.file);
    }
    Ok(file)
}

impl TransformsFile {
    /// Names of `files` whose stem differs from the stored one at the same position.
    pub fn mismatches(&self, files: &[PathBuf]) -> Vec<(String, String)> {
        files
            .iter()
            .zip(&self.frames)
            .filter_map(|(f, t)| {
                let name = file_name(f);
                (Path::new(&name).file_stem() != Path::new(&t.file).file_stem()).then(|| (name, t.file.clone()))
            })
            .collect()
    }

    pub fn transforms(&self) -> Vec<Transform> {
        self.frames.iter().map(|f| f.transform).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transforms file with a scale alignment never makes is refused before anything warps by it.
    #[test]
    fn unusable_transforms_are_refused() {
        let path = std::env::temp_dir().join(format!("stackrr-transforms-test-{}.json", std::process::id()));
        let mut t = Transform::zero();
        t.mag = [0.0, 1.0];
        save_transforms(&path, &[PathBuf::from("a.tif"), PathBuf::from("b.tif")], &[Transform::zero(), t]).unwrap();
        let err = load_transforms(&path).err().map(|e| e.to_string()).unwrap_or_default();
        std::fs::remove_file(&path).unwrap();
        assert!(err.contains("b.tif") && err.contains("positive scale"), "{err}");
    }
}
