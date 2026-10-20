use crate::cfa::{CfaCodec, HotPixels, cfa_frame, cfa_mosaic, fix_hot_pixels, mosaic_scale};
use crate::decode::decode;
use crate::develop::develop;
use crate::look::Look;
use anyhow::Result;
use rawler::{RawImage, RawImageData};
use stackrr_core::resample::Kernel;
use stackrr_core::{Image, Orientation, Rect, Transform};
use std::path::Path;

/// How source frames appear in a stacked result.
pub enum FrameView<'a> {
    /// Colour images, warped and cropped like the result.
    Images { crop: Option<Rect> },
    /// Raws, merged into the mosaic of the stacked raw and developed like it.
    Raw { codec: &'a CfaCodec, hot_pixels: Option<HotPixels>, stacked: &'a RawImage, look: Look, orientation: Orientation },
}

impl FrameView<'_> {
    /// Source frame `path` warped by `t` onto the result: sRGB in the result's geometry.
    pub fn frame(&self, path: &Path, t: &Transform) -> Result<Image> {
        match self {
            FrameView::Images { crop } => {
                let f = stackrr_io::load_frame(path)?;
                let warped = stackrr_core::align::warp(&f.image, t, Kernel::Cubic);
                Ok(match crop {
                    Some(r) => warped.cropped(*r),
                    None => warped,
                })
            }
            FrameView::Raw { codec, hot_pixels, stacked, look, orientation } => {
                let mut file = decode(path)?;
                if let Some(h) = hot_pixels {
                    fix_hot_pixels(&mut file.image, *h)?;
                }
                let planes = stackrr_core::stack::aligned(&cfa_frame(&file.image, codec)?, t, Kernel::Lanczos3);
                let mut raw = (*stacked).clone();
                raw.data = RawImageData::Integer(cfa_mosaic(&planes, codec, stacked, mosaic_scale(codec.white))?);
                Ok(develop(&raw, look, None)?.oriented(*orientation))
            }
        }
    }
}
