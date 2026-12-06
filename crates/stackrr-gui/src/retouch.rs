use crate::display::{self, DisplayTransform};
use crate::viewer::Layer;
pub use stackrr_app::edits::{Brush, Edits, StrokeRecord, Tool};
use stackrr_core::image::{Image16, Plane16};

pub fn refresh(layer: &mut Layer, img: &Image16, transform: &DisplayTransform, (x0, y0, x1, y1): (usize, usize, usize, usize)) {
    let mut patch = Image16::new(x1 - x0, y1 - y0, 3);
    let row = patch.w * 3;
    for y in y0..y1 {
        patch.data[(y - y0) * row..(y - y0 + 1) * row].copy_from_slice(&img.data[(y * img.w + x0) * 3..(y * img.w + x1) * 3]);
    }
    layer.update_region(x0, y0, &display::color_image16(&patch, transform));
}

pub fn refresh_depth(layer: &mut Layer, depth: &Plane16, (x0, y0, x1, y1): (usize, usize, usize, usize)) {
    let mut patch = Plane16::new(x1 - x0, y1 - y0);
    for y in y0..y1 {
        patch.row_mut(y - y0).copy_from_slice(&depth.row(y)[x0..x1]);
    }
    layer.update_region(x0, y0, &display::depth_image(&patch));
}
