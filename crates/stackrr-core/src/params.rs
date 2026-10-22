use crate::align::{Limits, Transform};
use crate::resample::Kernel;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Method {
    /// Pyramid with the per-pixel contrast as weight.
    A,
    /// Depth map, merged level by level in a pyramid.
    B,
    /// Depth map, merged at full resolution.
    BLegacy,
    /// Pyramid with the Laplacian magnitude as weight.
    C,
    /// Pyramid with the local Laplacian energy as weight. Smoothing above 1
    /// blends frames of similar sharpness instead of picking one.
    D,
}

impl Method {
    pub const ALL: [Method; 5] = [Method::A, Method::B, Method::C, Method::D, Method::BLegacy];

    pub fn short(self) -> &'static str {
        match self {
            Method::A => "A",
            Method::B => "B",
            Method::BLegacy => "BL",
            Method::C => "C",
            Method::D => "D",
        }
    }

    pub fn uses_radius(self) -> bool {
        !matches!(self, Method::C | Method::D)
    }

    pub fn uses_smoothing(self) -> bool {
        self != Method::A
    }

    pub fn has_depth_map(self) -> bool {
        matches!(self, Method::B | Method::BLegacy)
    }
}

/// Deviations from the reference behaviour, all off in the default preset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fixes {
    /// Method A: weighted average per level with weights `w^(11 - smoothing)` instead of
    /// maximum selection.
    pub a_weighted_average: bool,
    /// Method A: contrast not scaled by the frame's brightness factor.
    pub a_contrast_unscaled: bool,
    /// Method C: coarsest level is the mean of all frames instead of the first frame.
    pub c_base_average: bool,
    /// Method C: clamp weights instead of letting them wrap at 65536.
    pub c_weights_clamp: bool,
    /// Rec. 709 luma instead of `(R + G + B)/3` for the focus measure.
    pub luma_grey: bool,
    /// Method B depth codes span `0..=65535` like A and C.
    pub depth_full_range: bool,
    /// A/C depth map smoothed with a guide of matching resolution.
    pub depth_guide_registered: bool,
    /// Round instead of truncate when writing 8-bit output.
    pub round_8bit: bool,
    /// Methods A/C: expand 8-bit sources by 257 instead of shifting by 8.
    pub exact_8bit: bool,
}

impl Fixes {
    pub fn all() -> Self {
        Self {
            a_weighted_average: true,
            a_contrast_unscaled: true,
            c_base_average: true,
            c_weights_clamp: true,
            luma_grey: true,
            depth_full_range: true,
            depth_guide_registered: true,
            round_8bit: true,
            exact_8bit: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Params {
    pub method: Method,
    /// 1 to 50.
    pub radius: f64,
    /// 1 to 10.
    pub smoothing: f64,
    /// Depth-map feathering, 0 to 10.
    pub feathering: f64,
    pub fixes: Fixes,
    /// Also produce the depth map for methods A and C.
    pub depth_map: bool,
    /// `None`: frames are already registered.
    pub align: Option<Limits>,
    /// Crop the result to the area covered by all frames.
    pub auto_crop: bool,
    pub warp_kernel: Kernel,
    /// Known full-resolution transforms per frame, used instead of detecting them.
    pub transforms: Option<Vec<Transform>>,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            method: Method::B,
            radius: 8.0,
            smoothing: 4.0,
            feathering: 3.0,
            fixes: Fixes::default(),
            depth_map: false,
            align: Some(Limits::gui_default()),
            auto_crop: true,
            warp_kernel: Kernel::Cubic,
            transforms: None,
        }
    }
}
