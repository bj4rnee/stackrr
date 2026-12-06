//! Display of raw outputs, which are edited on their CFA planes (`stackrr_app::raw_edit`).

use crate::display::{self, DisplayTransform};
use eframe::egui::ColorImage;
pub use stackrr_app::raw_edit::RawEdit;
use stackrr_core::{Image16, Plane16};

/// The developed display pixels showing planes `(x0, y0, x1, y1)`: their top-left corner on the
/// canvas and the patch.
pub fn develop(raw: &RawEdit, planes: &Image16, r: (usize, usize, usize, usize)) -> Option<((usize, usize), ColorImage)> {
    raw.develop(planes, r).map(|(at, img)| (at, display::color_image(&img, &DisplayTransform::default())))
}

/// The display depth patch for plane depth rectangle `(x0, y0, x1, y1)`.
pub fn depth(raw: &RawEdit, depth: &Plane16, r: (usize, usize, usize, usize)) -> Option<((usize, usize), ColorImage)> {
    raw.depth(depth, r).map(|(at, patch)| (at, display::depth_image(&patch)))
}
