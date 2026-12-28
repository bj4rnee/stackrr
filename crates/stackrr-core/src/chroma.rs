//! Color limit of Method C. The levels of a pyramid are from different frames and do not add up
//! near edges, which tints detail in the complement of its surroundings. The result keeps its
//! brightness and its color is limited to the range the aligned frames have at the same place.

use crate::image::Image;
use rayon::prelude::*;

/// Pixels per side of the cells that share a range.
const CELL: usize = 2;
/// Steps per unit of brightness and color. Relative colors reach 4.7, which stays within `i16`.
const STEPS: f32 = 6500.0;
/// Added to the brightness that relative colors are divided by.
const OFFSET: f32 = 0.1;
/// Keeps the ratio of two brightnesses near 1 in black areas.
const DARK: f32 = 0.02;
/// Rec. 601 luma weights.
const LUMA: [f32; 3] = [0.299, 0.587, 0.114];

/// Lowest and highest `R - G` and `B - G` of aligned frames + their highest brightness per cell.
pub struct ColorRange {
    /// Image width in pixels and in cells.
    w: usize,
    cells_w: usize,
    /// Colors are divided by the brightness. Suits raw samples, whose contrast curve comes later.
    relative: bool,
    cells: Vec<Cell>,
}

/// In steps, rounded outward.
#[derive(Clone, Copy)]
struct Cell {
    u: [i16; 2],
    v: [i16; 2],
    top: i16,
}

impl ColorRange {
    pub fn new(w: usize, h: usize, relative: bool) -> Self {
        let (cells_w, cells_h) = Self::dims(w, h);
        let empty = Cell { u: [i16::MAX, i16::MIN], v: [i16::MAX, i16::MIN], top: 0 };
        Self { w, cells_w, relative, cells: vec![empty; cells_w * cells_h] }
    }

    /// Cells of an image of `w` by `h` pixels.
    pub fn dims(w: usize, h: usize) -> (usize, usize) {
        (w.div_ceil(CELL), h.div_ceil(CELL))
    }

    /// Brightness, steps per unit of `R - G` and `B - G`, and both in steps.
    #[inline]
    fn split(&self, p: &[f32]) -> (f32, f32, f32, f32) {
        let y = LUMA[0] * p[0] + LUMA[1] * p[1] + LUMA[2] * p[2];
        let s = if self.relative { STEPS / (y + OFFSET) } else { STEPS };
        (y, s, (p[0] - p[1]) * s, (p[2] - p[1]) * s)
    }

    /// Extends the range by the RGB frame `img` with values in `[0, 1]`, where `covered` (one
    /// value per cell) is not 0.
    pub fn add(&mut self, img: &Image, covered: &[f32]) {
        let (w, cells_w) = (self.w, self.cells_w);
        let mut cells = std::mem::take(&mut self.cells);
        let rows = cells.par_chunks_mut(cells_w).zip(covered.par_chunks(cells_w)).zip(img.data.par_chunks(CELL * w * 3));
        rows.for_each(|((cells, covered), px)| {
            for row in px.chunks(w * 3) {
                for ((c, &m), block) in cells.iter_mut().zip(covered).zip(row.chunks(CELL * 3)) {
                    if m == 0.0 {
                        continue;
                    }
                    for p in block.chunks(3) {
                        let (y, _, u, v) = self.split(p);
                        c.u = [c.u[0].min(u.floor() as i16), c.u[1].max(u.ceil() as i16)];
                        c.v = [c.v[0].min(v.floor() as i16), c.v[1].max(v.ceil() as i16)];
                        c.top = c.top.max((y * STEPS).ceil() as i16);
                    }
                }
            }
        });
        self.cells = cells;
    }

    /// Moves the colors of `img` outside the range to its nearest end. Pixels inside it and pixels
    /// no frame covers keep their values. Where `img` is brighter than every frame the range grows
    /// with the brightness, else saturated colors turn pale there. Relative ranges do so anyway.
    pub fn limit(&self, img: &mut Image) {
        img.data.par_chunks_mut(self.w * 3).enumerate().for_each(|(row_y, row)| {
            let cells = &self.cells[row_y / CELL * self.cells_w..][..self.cells_w];
            for (block, c) in row.chunks_mut(CELL * 3).zip(cells) {
                if c.u[0] > c.u[1] {
                    continue;
                }
                let ([u0, u1], [v0, v1], top) = (c.u.map(f32::from), c.v.map(f32::from), f32::from(c.top) / STEPS);
                for p in block.chunks_mut(3) {
                    let (y, s, u, v) = self.split(p);
                    let k = if self.relative { 1.0 } else { ((y + DARK) / (top + DARK)).max(1.0) };
                    let (lu, lv) = (u.clamp(u0.min(u0 * k), u1.max(u1 * k)), v.clamp(v0.min(v0 * k), v1.max(v1 * k)));
                    if (lu, lv) == (u, v) {
                        continue;
                    }
                    let (u, v) = (lu / s, lv / s);
                    let g = y - LUMA[0] * u - LUMA[2] * v;
                    p.copy_from_slice(&[g + u, g, g + v].map(|z| z.clamp(0.0, 1.0)));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize, p: [f32; 3]) -> Image {
        Image { w, h, c: 3, data: p.repeat(w * h) }
    }

    fn range(w: usize, h: usize, relative: bool, frames: &[[f32; 3]]) -> ColorRange {
        let (cw, ch) = ColorRange::dims(w, h);
        let mut r = ColorRange::new(w, h, relative);
        frames.iter().for_each(|&p| r.add(&image(w, h, p), &vec![1.0; cw * ch]));
        r
    }

    fn limited(r: &ColorRange, p: [f32; 3]) -> [f32; 3] {
        // odd sizes, the last cells hold fewer pixels
        let mut img = image(7, 5, p);
        r.limit(&mut img);
        [0, 1, 2].map(|c| img.px(6, 4)[c])
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)
    }

    /// A tint no frame has goes and the brightness stays.
    #[test]
    fn colors_outside_the_frames_are_limited() {
        for relative in [false, true] {
            let r = range(7, 5, relative, &[[0.5, 0.5, 0.5], [0.2, 0.4, 0.1]]);
            let y = 0.299 * 0.45 + 0.587 * 0.35 + 0.114 * 0.47;
            assert!(close(limited(&r, [0.45, 0.35, 0.47]), [y, y, y]));
            for inside in [[0.5, 0.5, 0.5], [0.2, 0.4, 0.1], [0.36, 0.45, 0.31]] {
                assert_eq!(limited(&r, inside), inside);
            }
        }
    }

    /// A place brighter than every frame keeps its saturation.
    #[test]
    fn brighter_places_keep_their_saturation() {
        for relative in [false, true] {
            let r = range(7, 5, relative, &[[0.4, 0.4, 0.1], [0.4, 0.4, 0.4]]);
            for inside in [[0.8, 0.8, 0.27], [0.8, 0.8, 0.5]] {
                assert_eq!(limited(&r, inside), inside);
            }
            // more saturated than the frame at twice its brightness
            assert!(limited(&r, [0.8, 0.8, 0.0])[2] > 0.15);
        }
    }

    /// Black picture counts, black outside a frame does not.
    #[test]
    fn only_covered_cells_count() {
        let mut r = ColorRange::new(4, 2, false);
        r.add(&image(4, 2, [0.4, 0.2, 0.2]), &[1.0, 1.0]);
        r.add(&image(4, 2, [0.0; 3]), &[1.0, 0.0]);
        let mut img = image(4, 2, [0.2; 3]);
        r.limit(&mut img);
        assert_eq!(img.px(0, 0), [0.2; 3]);
        assert!((img.px(3, 1)[0] - img.px(3, 1)[1] - 0.2).abs() < 1e-3, "{:?}", img.px(3, 1));
        // no frame at all
        assert_eq!(limited(&ColorRange::new(7, 5, true), [0.9, 0.1, 0.3]), [0.9, 0.1, 0.3]);
    }

    #[test]
    fn frames_stay_exact() {
        for p in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 1.0], [0.123, 0.456, 0.789], [0.0; 3], [1.0; 3]] {
            for relative in [false, true] {
                assert_eq!(limited(&range(7, 5, relative, &[p]), p), p);
            }
        }
    }
}
