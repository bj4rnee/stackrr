//! Camera raw input (rawler), stacking in the CFA domain and CFA DNG output.

pub mod cfa;
pub mod decode;
pub mod develop;
pub mod dng;
pub mod look;
pub mod metadata;
mod rcd;
pub mod stack;
pub mod view;

pub use cfa::{CfaCodec, CfaSource, HotPixels, RawMerge, aligned_planes, cfa_frame, cfa_mosaic, cfa_mosaic_region, mosaic_scale, rgb_frame};
pub use decode::{RawFile, crop_rect, decode};
pub use develop::{camera_look, develop, develop_binned, develop_binned_linear, develop_linear};
pub use dng::{DngOut, stacked_raw, write_cfa_dng};
pub use look::Look;
pub use metadata::metadata;
pub use stack::{RawStack, stack_raw};
pub use view::FrameView;
