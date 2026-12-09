//! Frames of an image stack. Linear DNGs have no mosaic for the raw pipeline: they develop into
//! images and stack like them.

use crate::decode::{decode, guarded};
use crate::develop::develop;
use crate::look::Look;
use anyhow::Result;
use stackrr_core::{Error, Frame, FrameSource};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One development at a time: it uses all cores alone, and a 50 MP one holds gigabytes.
static DEVELOP: Mutex<()> = Mutex::new(());

/// Frame `path` of an image stack: a raw developed with `look` in display orientation, any other
/// image as decoded.
pub fn load_frame(path: &Path, look: &Look) -> Result<Frame> {
    if !stackrr_io::is_raw_path(path) {
        return stackrr_io::load_frame(path);
    }
    let raw = decode(path)?;
    let _one = DEVELOP.lock().unwrap_or_else(|e| e.into_inner());
    let img = guarded(path, || develop(&raw.image, look, None))?;
    Ok(Frame::new(img.oriented(raw.orientation()), 16))
}

/// The files of an image stack, read with [`load_frame`].
pub struct FileSource {
    pub files: Vec<PathBuf>,
    pub look: Look,
}

impl FrameSource for FileSource {
    fn len(&self) -> usize {
        self.files.len()
    }

    fn load(&self, index: usize) -> stackrr_core::Result<Frame> {
        load_frame(&self.files[index], &self.look).map_err(Error::source)
    }
}
