//! Writing outputs: the result in every format with its edits, and the aligned frames as layers, an
//! animation or a 3D model. The data is taken from an output first, writing can run in the background.

use crate::edits::Edits;
use crate::raw_edit::RawEdit;
use crate::render::Rendered;
use crate::settings::{ExportFormat, StackSettings};
use anyhow::{Result, bail};
use stackrr_core::depth::LayerAlpha;
use stackrr_core::resample::{Kernel, resize_to_u16};
use stackrr_core::{Image, Image16, Method, Plane16, Rect, Transform};
use stackrr_raw::{Decoder, Defects, Look, RawFile};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

type Rects = Vec<(usize, usize, usize, usize)>;

pub fn software() -> String {
    format!("stackrr {}", env!("CARGO_PKG_VERSION"))
}

/// `<first frame>_<settings>[suffix].<ext>`, the name the GUI suggests.
pub fn default_name(files: &[PathBuf], settings: &StackSettings, ext: &str, suffix: &str) -> String {
    let stem = files.first().and_then(|f| f.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "stack".into());
    format!("{stem}_{}{suffix}.{ext}", settings.label().replace(' ', "-"))
}

/// The depth map as shown with the result: for raws cropped and in display orientation.
pub fn shown_depth(edits: &Edits, raw: Option<&RawEdit>) -> Option<Plane16> {
    let depth = edits.depth.as_ref()?;
    Some(match raw {
        Some(raw) => raw.display_depth(depth),
        None => depth.clone(),
    })
}

struct RawData {
    stacked: rawler::RawImage,
    first: Arc<RawFile>,
    look: Look,
    edit: Arc<RawEdit>,
    linear: Option<Arc<rawler::RawImage>>,
    planes: Image16,
}

/// An output's result, ready to be written in any format.
pub struct Export {
    format: ExportFormat,
    icc: Option<Vec<u8>>,
    metadata: Option<stackrr_io::Metadata>,
    description: String,
    /// The edited image or planes and the edited rectangles, when there are strokes.
    edited: Option<(Image16, Rects)>,
    /// The image to write as TIFF, PNG or JPEG, `None` for edited raws (developed when written).
    image: Option<Image>,
    raw: Option<RawData>,
}

impl Export {
    /// `icc` is the profile of the color sources, ignored for raws.
    pub fn new(
        format: ExportFormat,
        files: &[PathBuf],
        settings: &StackSettings,
        result: &Rendered,
        edits: &Edits,
        raw: Option<&Arc<RawEdit>>,
        icc: Option<Vec<u8>>,
    ) -> Self {
        let is_raw = result.raw.is_some();
        let metadata = match &result.raw {
            Some(r) => stackrr_raw::metadata(&r.first),
            None => files.first().and_then(|f| stackrr_io::read_metadata(f)),
        };
        let edited = edits.is_edited().then(|| (edits.current.clone(), edits.edited_rects()));
        let image = match (raw, &edited) {
            (Some(_), Some(_)) => None,
            (Some(_), None) => Some(result.image.to_unit()),
            (None, _) => Some(edits.current.to_unit()),
        };
        let raw = result.raw.as_ref().zip(raw.cloned()).map(|(r, edit)| RawData {
            stacked: r.stacked.clone(),
            first: r.first.clone(),
            look: r.look,
            edit,
            linear: r.linear.clone(),
            planes: r.planes.clone(),
        });
        Self {
            format,
            icc: icc.filter(|_| !is_raw),
            metadata,
            description: format!("Stacked from {} images, method {}", files.len(), settings.label()),
            edited,
            image,
            raw,
        }
    }

    pub fn write(self, path: &Path) -> Result<PathBuf> {
        let software = software();
        let opts = stackrr_io::SaveOptions {
            bits: self.format.bits(),
            round8: true,
            icc: self.icc.as_deref(),
            metadata: self.metadata.as_ref(),
            software: Some(&software),
        };
        if let Some(RawData { stacked, first, look, edit, linear, planes }) = self.raw {
            if self.format == ExportFormat::DngLinear {
                let lin = match (linear, &self.edited) {
                    (Some(l), None) => (*l).clone(),
                    (Some(l), Some((edited, rects))) => {
                        let mut l = (*l).clone();
                        stackrr_raw::patch_linear(&mut l, edited, &planes, &edit.codec, rects);
                        l
                    }
                    (None, e) => stackrr_raw::linear_from_planes(&stacked, e.as_ref().map_or(&planes, |(p, _)| p), &edit.codec),
                };
                let out = stackrr_raw::DngOut {
                    source: &first,
                    look,
                    software: software.clone(),
                    copy_raw_tags: false,
                    description: Some(self.description),
                };
                stackrr_raw::write_cfa_dng(path, &lin, &out)?;
                return Ok(path.to_path_buf());
            }
            let stacked = match self.edited {
                Some((planes, rects)) => edit.raw(&planes, &rects)?,
                None => stacked,
            };
            if self.format == ExportFormat::Dng {
                let out = stackrr_raw::DngOut {
                    source: &first,
                    look,
                    software: software.clone(),
                    copy_raw_tags: true,
                    description: Some(self.description),
                };
                stackrr_raw::write_cfa_dng(path, &stacked, &out)?;
                return Ok(path.to_path_buf());
            }
            let rgb = match self.image {
                Some(i) => i,
                None => stackrr_raw::develop(&stacked, &look, None)?.oriented(first.orientation()),
            };
            stackrr_io::save_image(&rgb, path, &opts)?;
        } else if let Some(image) = self.image {
            stackrr_io::save_image(&image, path, &opts)?;
        }
        Ok(path.to_path_buf())
    }
}

struct FramesRaw {
    stacked: rawler::RawImage,
    orientation: stackrr_core::Orientation,
    defects: Defects,
    edit: Arc<RawEdit>,
}

/// What [`FramesExport`] writes.
enum Target<'a> {
    Layers(&'a Path),
    /// An animation, with the frames aligned or as shot.
    Animation(&'a Path, bool),
    /// A 3D model: the relief's height over the width, the first frame in front or not.
    Model(&'a Path, f32, Option<bool>),
}

/// The frames of an output as layers, an animation or a 3D model, aligned like output.
pub struct FramesExport {
    files: Vec<PathBuf>,
    transforms: Vec<Transform>,
    crop: Option<Rect>,
    look: Look,
    method: Method,
    mode: LayerAlpha,
    raw: Option<FramesRaw>,
    edited: Option<(Image16, Rects)>,
    shown: Option<Image>,
    depth: Option<Plane16>,
    icc: Option<Vec<u8>>,
    stem: String,
    decoder: Decoder,
}

impl FramesExport {
    /// `mode` sets the transparency of layers. `icc` is the profile of the color sources.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        files: &[PathBuf],
        settings: &StackSettings,
        result: &Rendered,
        edits: &Edits,
        raw: Option<&Arc<RawEdit>>,
        mode: LayerAlpha,
        icc: Option<Vec<u8>>,
        decoder: &Decoder,
    ) -> Self {
        let frames_raw = result.raw.as_ref().zip(raw.cloned()).map(|(r, edit)| FramesRaw {
            stacked: r.stacked.clone(),
            orientation: r.first.orientation(),
            defects: r.defects.clone(),
            edit,
        });
        let edited = edits.is_edited().then(|| (edits.current.clone(), edits.edited_rects()));
        let shown = match (raw, &edited) {
            (Some(_), Some(_)) => None,
            (Some(_), None) => Some(result.image.to_unit()),
            (None, _) => Some(edits.current.to_unit()),
        };
        let stem = default_name(files, settings, "tif", "").trim_end_matches(".tif").to_string();
        Self {
            files: files.to_vec(),
            transforms: result.transforms.clone(),
            crop: result.crop,
            look: result.look,
            method: settings.method,
            mode,
            icc: icc.filter(|_| frames_raw.is_none()),
            raw: frames_raw,
            edited,
            shown,
            depth: shown_depth(edits, raw.map(|r| &**r)),
            stem,
            decoder: decoder.clone(),
        }
    }

    /// Write layers into `dir`, `progress` gets the fraction of frames done.
    pub fn write_layers(self, dir: &Path, progress: impl Fn(f32) + Sync) -> Result<PathBuf> {
        self.write(Target::Layers(dir), progress)
    }

    /// Write an animation (.webp, .mp4 or .gif), `progress` gets the fraction of frames done.
    /// `aligned` toggles whether the frames are aligned like the output.
    pub fn write_animation(self, path: &Path, aligned: bool, progress: impl Fn(f32) + Sync) -> Result<PathBuf> {
        self.write(Target::Animation(path, aligned), progress)
    }

    /// Write the relief with the result on it as a GLB model, `progress` gets the fraction of
    /// frames done. `depth` is the relief's height over the width. `near_first` puts the first
    /// frame in front, `None` goes by the focus distance in the files, else by alignment.
    pub fn write_model(self, path: &Path, depth: f32, near_first: Option<bool>, progress: impl Fn(f32) + Sync) -> Result<PathBuf> {
        self.write(Target::Model(path, depth, near_first), progress)
    }

    fn write(self, target: Target, progress: impl Fn(f32) + Sync) -> Result<PathBuf> {
        let view = match &self.raw {
            Some(r) => stackrr_raw::FrameView::Raw {
                codec: &r.edit.codec,
                defects: &r.defects,
                stacked: &r.stacked,
                look: r.edit.look,
                orientation: r.orientation,
            },
            None => stackrr_raw::FrameView::Images { crop: self.crop, look: self.look },
        };
        let result = match (self.shown, &self.raw, self.edited) {
            (Some(img), ..) => img,
            (None, Some(r), Some((planes, rects))) => {
                stackrr_raw::develop(&r.edit.raw(&planes, &rects)?, &r.edit.look, None)?.oriented(r.orientation)
            }
            _ => bail!("no image to export"),
        };
        let n = self.files.len();
        let done = AtomicUsize::new(0);
        let aligned = !matches!(target, Target::Animation(_, false));
        let frame = |k: usize| {
            let t = self.transforms.get(k).copied().filter(|_| aligned).unwrap_or_else(Transform::zero);
            let f = view.frame(&self.files[k], &t, &self.decoder);
            progress((done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / (n + 1) as f32);
            f
        };
        match target {
            Target::Layers(dir) => {
                let depth = self
                    .depth
                    .map(|dm| if (dm.w, dm.h) == (result.w, result.h) { dm } else { resize_to_u16(&dm, result.w, result.h, Kernel::Triangle) });
                let alpha = |k: usize| depth.as_ref().and_then(|dm| stackrr_core::depth::layer_alpha(dm, self.method, k, n, self.mode));
                let opts = stackrr_io::SaveOptions { bits: 16, icc: self.icc.as_deref(), ..Default::default() };
                stackrr_io::export::write_layers(dir, &self.stem, "tif", n, frame, alpha, &opts)?;
                Ok(dir.to_path_buf())
            }
            Target::Animation(path, _) => {
                stackrr_io::export::write_animation(path, n, frame, &result, 1080)?;
                Ok(path.to_path_buf())
            }
            Target::Model(path, depth, near_first) => {
                let near_first = near_first
                    .or_else(|| crate::card::meta::near_first(&self.files))
                    .unwrap_or_else(|| stackrr_core::relief::near_first(&self.transforms));
                stackrr_io::export::write_model(path, n, frame, &result, depth, near_first)?;
                Ok(path.to_path_buf())
            }
        }
    }
}
