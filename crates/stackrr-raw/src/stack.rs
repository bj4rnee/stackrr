use crate::cfa::{CfaCodec, CfaSource, HotPixels, cfa_mosaic, mosaic_scale};
use crate::decode::{RawFile, crop_rect, decode};
use crate::dng::stacked_raw;
use anyhow::Result;
use rawler::RawImage;
use stackrr_core::{Image, Params, Plane16, Prefetch, Progress, Rect, Transform, Warning, stack};
use std::path::PathBuf;

/// The first frame's raw with the stacked mosaic in place of its data.
pub struct RawStack {
    pub first: RawFile,
    pub raw: RawImage,
    /// The merged CFA planes the mosaic of `raw` was made from (half resolution, encoded).
    pub planes: Image,
    pub codec: CfaCodec,
    /// Half resolution, display orientation, cropped like `raw`.
    pub depth: Option<Plane16>,
    /// The depth map of `planes`.
    pub plane_depth: Option<Plane16>,
    pub transforms: Vec<Transform>,
    /// Area covered by all frames in half-resolution plane coordinates.
    pub crop: Option<Rect>,
    pub warnings: Vec<Warning>,
}

/// Stack raw files in the CFA domain. With `params.auto_crop` the crop area of the raw shrinks to
/// the area covered by all frames.
pub fn stack_raw(files: Vec<PathBuf>, params: &Params, hot_pixels: Option<HotPixels>, progress: &dyn Progress) -> Result<RawStack> {
    let first = decode(&files[0])?;
    let src = Prefetch::new(CfaSource::new(files, &first, hot_pixels)?, 3);
    let out = stack(&src, &Params { auto_crop: false, ..params.clone() }, progress)?;
    let src = src.inner();
    let template = src.decode_frame(0)?;
    let scale = mosaic_scale(src.codec.white);
    let mosaic = cfa_mosaic(&out.image, &src.codec, &template, scale)?;
    let crop = out.crop.filter(|_| params.auto_crop).map(|r| Rect { x1: 2 * r.x1, y1: 2 * r.y1, x2: 2 * r.x2, y2: 2 * r.y2 });
    let raw = stacked_raw(&template, mosaic, scale, crop);
    let area = crop_rect(&raw);
    let depth = out
        .depth
        .as_ref()
        .map(|d| d.cropped(Rect { x1: area.x1 / 2, y1: area.y1 / 2, x2: area.x2 / 2, y2: area.y2 / 2 }).oriented(first.orientation()));
    let codec = src.codec.clone();
    Ok(RawStack {
        first,
        raw,
        planes: out.image,
        codec,
        depth,
        plane_depth: out.depth,
        transforms: out.transforms,
        crop: out.crop,
        warnings: out.warnings,
    })
}
