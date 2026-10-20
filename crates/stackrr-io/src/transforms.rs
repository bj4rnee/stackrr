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
    std::fs::write(path, serde_json::to_string_pretty(&TransformsFile { version: 1, frames })?).with_context(|| format!("writing {}", path.display()))
}

pub fn load_transforms(path: &Path) -> Result<TransformsFile> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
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
