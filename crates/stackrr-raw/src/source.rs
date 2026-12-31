//! Frames of an image stack. Linear DNGs have no mosaic for the CFA pipeline: they develop into
//! images and stack like them.

use crate::decode::{Decoder, guarded};
use crate::develop::develop;
use crate::look::Look;
use anyhow::Result;
use stackrr_core::{Error, Frame, FrameSource};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Frame `path` of an image stack in display orientation: a raw developed with `look`, any other
/// image as decoded.
pub fn load_frame(path: &Path, look: &Look, decoder: &Decoder) -> Result<Frame> {
    load(path, look, decoder, None)
}

fn load(path: &Path, look: &Look, decoder: &Decoder, develop_lock: Option<&Mutex<()>>) -> Result<Frame> {
    if !stackrr_io::is_raw_path(path) {
        return stackrr_io::load_frame(path);
    }
    let raw = decoder.decode(path)?;
    let _turn = develop_lock.map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
    let img = guarded(path, || develop(&raw.image, look, None))?;
    Ok(Frame::new(img.oriented(raw.orientation()), 16))
}

/// The files of an image stack, read with [`load_frame`].
pub struct FileSource {
    files: Vec<PathBuf>,
    look: Look,
    decoder: Decoder,
    /// One development at a time: it uses all cores alone, and prefetched frames developing in
    /// parallel only add memory.
    develop: Mutex<()>,
}

impl FileSource {
    pub fn new(files: Vec<PathBuf>, look: Look, decoder: Decoder) -> Self {
        Self { files, look, decoder, develop: Mutex::new(()) }
    }
}

impl FrameSource for FileSource {
    fn len(&self) -> usize {
        self.files.len()
    }

    fn load(&self, index: usize) -> stackrr_core::Result<Frame> {
        load(&self.files[index], &self.look, &self.decoder, Some(&self.develop)).map_err(Error::source)
    }
}
