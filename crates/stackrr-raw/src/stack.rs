use crate::cfa::{CfaCodec, CfaSource, Defects, RawMerge, cfa_mosaic, full_to_plane, mosaic_scale, plane_to_full, rgb_planes};
use crate::decode::{Decoder, RawFile, crop_rect};
use crate::dng::stacked_raw;
use crate::linear::linear_raw;
use anyhow::Result;
use rawler::RawImage;
use stackrr_core::{Image, Params, Plane16, Prefetch, Progress, Rect, Transform, Warning, align_frames, stack};
use std::path::PathBuf;

/// The first frame's raw with the stacked mosaic in place of its data.
pub struct RawStack {
    pub first: RawFile,
    pub raw: RawImage,
    /// The merged CFA planes the mosaic of `raw` was made from (half resolution, encoded).
    pub planes: Image,
    /// The merged full-resolution RGB as LinearRaw with the geometry of `raw`. `None` for the
    /// planes merge.
    pub linear: Option<RawImage>,
    pub codec: CfaCodec,
    /// Half resolution, display orientation, cropped like `raw`.
    pub depth: Option<Plane16>,
    /// The depth map of `planes`.
    pub plane_depth: Option<Plane16>,
    /// In plane coordinates.
    pub transforms: Vec<Transform>,
    /// Area covered by all frames in half-resolution plane coordinates.
    pub crop: Option<Rect>,
    pub warnings: Vec<Warning>,
    /// Hot and dead pixels fixed in every frame.
    pub defects: Defects,
}

/// Stack raw files in the CFA domain. With `params.auto_crop` the crop area of the raw shrinks to
/// the area covered by all frames. Known transforms in `params` are in plane coordinates. With
/// `hot_pixels` the stack's hot and dead pixels are fixed.
pub fn stack_raw(
    files: Vec<PathBuf>,
    params: &Params,
    hot_pixels: bool,
    merge: RawMerge,
    decoder: &Decoder,
    progress: &dyn Progress,
) -> Result<RawStack> {
    let first = decoder.decode(&files[0])?;
    let src = Prefetch::new(CfaSource::new(files, &first, hot_pixels, merge, decoder)?, 3);
    let mut p = Params { auto_crop: false, ..params.clone() };
    let full = merge == RawMerge::Demosaiced;
    if full {
        p.transforms = p.transforms.map(|t| t.iter().map(plane_to_full).collect());
    }
    let out = stack(&src, &p, progress)?;
    let src = src.inner();
    let (planes, rgb, plane_depth, transforms, crop) = if full {
        let crop = out.crop.map(|r| Rect { x1: (r.x1 + 1) / 2, y1: (r.y1 + 1) / 2, x2: r.x2 / 2, y2: r.y2 / 2 });
        let planes = rgb_planes(&out.image, &src.codec);
        (planes, Some(out.image), out.depth.as_ref().map(half), out.transforms.iter().map(full_to_plane).collect(), crop)
    } else {
        (out.image, None, out.depth, out.transforms, out.crop)
    };
    let template = src.decode_frame(0)?;
    let scale = mosaic_scale(src.codec.white);
    let mosaic = cfa_mosaic(&planes, &src.codec, &template, scale)?;
    let mosaic_crop = crop.filter(|_| params.auto_crop).map(|r| Rect { x1: 2 * r.x1, y1: 2 * r.y1, x2: 2 * r.x2, y2: 2 * r.y2 });
    let raw = stacked_raw(&template, mosaic, scale, mosaic_crop);
    let linear = rgb.map(|rgb| linear_raw(&raw, &rgb, &src.codec));
    let area = crop_rect(&raw);
    let depth = plane_depth
        .as_ref()
        .map(|d| d.cropped(Rect { x1: area.x1 / 2, y1: area.y1 / 2, x2: area.x2 / 2, y2: area.y2 / 2 }).oriented(first.orientation()));
    let (codec, defects) = (src.codec.clone(), src.defects.clone());
    Ok(RawStack { first, raw, planes, linear, codec, depth, plane_depth, transforms, crop, warnings: out.warnings, defects })
}

/// Align raw files like [`stack_raw`] without merging them: transforms in plane coordinates and
/// the alignment warnings.
pub fn align_raw(
    files: Vec<PathBuf>,
    params: &Params,
    hot_pixels: bool,
    merge: RawMerge,
    decoder: &Decoder,
    progress: &dyn Progress,
) -> Result<(Vec<Transform>, Vec<Warning>)> {
    let first = decoder.decode(&files[0])?;
    let src = Prefetch::new(CfaSource::new(files, &first, hot_pixels, merge, decoder)?, 3);
    let mut p = Params { auto_crop: false, ..params.clone() };
    let full = merge == RawMerge::Demosaiced;
    if full {
        p.transforms = p.transforms.map(|t| t.iter().map(plane_to_full).collect());
    }
    let a = align_frames(&src, &p, progress)?;
    let transforms = if full { a.transforms.iter().map(full_to_plane).collect() } else { a.transforms };
    Ok((transforms, a.warnings))
}

/// 2x2 mean.
fn half(d: &Plane16) -> Plane16 {
    let mut out = Plane16::new(d.w / 2, d.h / 2);
    for y in 0..out.h {
        for x in 0..out.w {
            let s: u32 = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().map(|&(dx, dy)| d.data[(2 * y + dy) * d.w + 2 * x + dx] as u32).sum();
            out.data[y * out.w + x] = ((s + 2) / 4) as u16;
        }
    }
    out
}
