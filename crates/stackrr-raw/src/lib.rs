//! Camera raw input (rawler), stacking in the CFA domain and CFA DNG output.

pub mod adobe;
pub mod cfa;
pub mod decode;
pub mod develop;
pub mod dng;
pub mod kind;
pub mod linear;
pub mod look;
pub mod metadata;
mod opcodes;
mod rcd;
pub mod source;
pub mod stack;
#[cfg(any(test, feature = "testraw"))]
pub mod testraw;
pub mod view;

pub use cfa::{
    CfaCodec, CfaSource, Defects, RawMerge, aligned_planes, aligned_planes_region, cfa_frame, cfa_mosaic, cfa_mosaic_region, mosaic_scale, rgb_frame,
};
pub use decode::{Decoder, RawFile, Unsupported, crop_rect, decode};
pub use develop::{DEVELOP_MARGIN, camera_look, develop, develop_binned, develop_binned_linear, develop_linear};
pub use dng::{DngOut, stacked_raw, write_cfa_dng};
pub use kind::{is_linear_dng, is_mosaic_raw, linear_dngs};
pub use linear::{linear_from_planes, linear_raw, patch_linear};
pub use look::Look;
pub use metadata::metadata;
pub use source::{FileSource, load_frame};
pub use stack::{RawStack, align_raw, stack_raw};
pub use view::FrameView;
