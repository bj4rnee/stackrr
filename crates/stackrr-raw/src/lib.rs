//! Camera raw input (rawler), stacking in the CFA domain and CFA DNG output.

pub mod cfa;
pub mod decode;
pub mod develop;
pub mod dng;
pub mod metadata;
pub mod stack;

pub use cfa::{CfaCodec, CfaSource, HotPixels};
pub use decode::{RawFile, decode};
pub use develop::{develop, develop_binned};
pub use dng::{DngOut, stacked_raw, write_cfa_dng};
pub use metadata::metadata;
pub use stack::{RawStack, stack_raw};
