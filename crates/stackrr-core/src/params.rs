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

/// Corrections of the reference stacker behavior, all on by default. [`Fixes::reference`]
/// turns them off to reproduce the reference stacker exactly, for regression checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fixes {
    /// Method C: coarsest level is the mean of all frames instead of the first frame.
    pub c_base_average: bool,
    /// Method C: clamp weights instead of letting them wrap at 65536.
    pub c_weights_clamp: bool,
    /// Method C: colors of RGB results stay in the range the aligned frames have at each place.
    pub c_color_limit: bool,
    /// A/C depth map smoothed with a guide of matching resolution.
    pub depth_guide_registered: bool,
    /// Round instead of truncate when writing 8-bit output.
    pub round_8bit: bool,
    /// Methods A, C and D: expand 8-bit sources by 257 instead of shifting by 8.
    pub exact_8bit: bool,
    /// Alignment: refine each frame's transform continuously at full detection resolution
    /// instead of on the search grid.
    pub align_refine: bool,
}

impl Default for Fixes {
    fn default() -> Self {
        Self {
            c_base_average: true,
            c_weights_clamp: true,
            c_color_limit: true,
            depth_guide_registered: true,
            round_8bit: true,
            exact_8bit: true,
            align_refine: true,
        }
    }
}

impl Fixes {
    pub fn reference() -> Self {
        Self {
            c_base_average: false,
            c_weights_clamp: false,
            c_color_limit: false,
            depth_guide_registered: false,
            round_8bit: false,
            exact_8bit: false,
            align_refine: false,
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
    /// Methods C and D: take the coarse levels and the base from the frame with the most fine
    /// detail nearby (the frame where a nearby edge is sharp) instead of the strongest one, which
    /// keeps blurred outlines of other frames out of soft backgrounds.
    pub halo_reduction: bool,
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
            halo_reduction: false,
        }
    }
}
