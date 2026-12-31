//! Full-resolution renders of a stack.

use stackrr_core::resample::Kernel;
use stackrr_core::{Image16, Params, Plane16, Prefetch, Progress, Rect, Transform, Warning, stack};
use stackrr_raw::{CfaCodec, Decoder, Defects, FileSource, Look, RawFile, RawMerge};
use std::path::PathBuf;
use std::sync::Arc;

pub struct RenderJob {
    pub files: Vec<PathBuf>,
    pub raw: bool,
    /// Rendering of raws, fitted to the first raw's camera JPEG.
    pub look: Look,
    pub params: Params,
    pub hot_pixels: bool,
    pub raw_merge: RawMerge,
    pub decoder: Decoder,
}

/// What retouching and exporting a raw stack need beyond the developed image.
pub struct RawRender {
    pub stacked: rawler::RawImage,
    pub first: Arc<RawFile>,
    pub look: Look,
    pub codec: CfaCodec,
    /// The merged CFA planes.
    pub planes: Image16,
    /// The merged RGB as LinearRaw, `None` for the planes merge.
    pub linear: Option<Arc<rawler::RawImage>>,
    pub plane_depth: Option<Plane16>,
    /// Hot and dead pixels fixed in the sources.
    pub defects: Defects,
}

pub struct Rendered {
    pub image: Image16,
    pub depth: Option<Plane16>,
    pub transforms: Vec<Transform>,
    /// Area of the sources the image was cropped to, `None` for raw stacks.
    pub crop: Option<Rect>,
    pub warnings: Vec<Warning>,
    /// Rendering of raws, also of linear DNGs stacked as images.
    pub look: Look,
    pub raw: Option<RawRender>,
}

/// Stack `job` at full resolution, with its depth map.
pub fn render(job: &RenderJob, progress: &dyn Progress) -> anyhow::Result<Rendered> {
    job.decoder.prepare(&job.files, progress)?;
    if job.raw { render_raw(job, progress) } else { render_images(job, progress) }
}

fn render_images(job: &RenderJob, progress: &dyn Progress) -> anyhow::Result<Rendered> {
    let mut params = job.params.clone();
    params.depth_map = true;
    let out = stack(&Prefetch::new(FileSource::new(job.files.clone(), job.look, job.decoder.clone()), 3), &params, progress)?;
    let crop = out.crop.filter(|_| params.auto_crop);
    Ok(Rendered {
        image: Image16::from_unit(&out.image),
        depth: out.depth,
        transforms: out.transforms,
        crop,
        warnings: out.warnings,
        look: job.look,
        raw: None,
    })
}

fn render_raw(job: &RenderJob, progress: &dyn Progress) -> anyhow::Result<Rendered> {
    let params = Params { depth_map: true, warp_kernel: Kernel::Lanczos3, ..job.params.clone() };
    let s = stackrr_raw::stack_raw(job.files.clone(), &params, job.hot_pixels, job.raw_merge, &job.decoder, progress)?;
    let rgb = stackrr_raw::develop(&s.raw, &job.look, None)?.oriented(s.first.orientation());
    let raw = RawRender {
        stacked: s.raw,
        first: Arc::new(s.first),
        look: job.look,
        codec: s.codec,
        planes: Image16::from_unit(&s.planes),
        linear: s.linear.map(Arc::new),
        plane_depth: s.plane_depth,
        defects: s.defects,
    };
    Ok(Rendered {
        image: Image16::from_unit(&rgb),
        depth: s.depth,
        transforms: s.transforms,
        crop: None,
        warnings: s.warnings,
        look: job.look,
        raw: Some(raw),
    })
}
