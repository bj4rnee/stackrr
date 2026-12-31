use crate::cfa::{CfaCodec, Defects, aligned_planes, cfa_mosaic, mosaic_scale};
use crate::decode::Decoder;
use crate::develop::develop;
use crate::look::Look;
use anyhow::Result;
use rawler::{RawImage, RawImageData};
use stackrr_core::resample::Kernel;
use stackrr_core::{Image, Orientation, Rect, Transform};
use std::path::Path;

/// How source frames appear in a stacked result.
pub enum FrameView<'a> {
    /// Color images, warped and cropped like the result. Raws among them develop with `look`.
    Images { crop: Option<Rect>, look: Look },
    /// Raws, merged into the mosaic of the stacked raw and developed like it.
    Raw { codec: &'a CfaCodec, defects: &'a Defects, stacked: &'a RawImage, look: Look, orientation: Orientation },
}

impl FrameView<'_> {
    /// Source frame `path` warped by `t` onto the result: sRGB in the result's geometry.
    pub fn frame(&self, path: &Path, t: &Transform, decoder: &Decoder) -> Result<Image> {
        match self {
            FrameView::Images { crop, look } => {
                let f = crate::source::load_frame(path, look, decoder)?;
                let warped = stackrr_core::align::warp(&f.image, t, Kernel::Cubic);
                Ok(match crop {
                    Some(r) => warped.cropped(*r),
                    None => warped,
                })
            }
            FrameView::Raw { codec, defects, stacked, look, orientation } => {
                let mut file = decoder.decode(path)?;
                defects.fix(&mut file.image)?;
                let planes = aligned_planes(&file.image, codec, t)?;
                let mut raw = (*stacked).clone();
                raw.data = RawImageData::Integer(cfa_mosaic(&planes, codec, stacked, mosaic_scale(codec.white))?);
                Ok(develop(&raw, look, None)?.oriented(*orientation))
            }
        }
    }
}
