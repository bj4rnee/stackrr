use crate::align::Rect;
use rayon::prelude::*;

/// Interleaved `f32` image. Colour values are nominally in `[0, 1]`; Laplacian levels are signed.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub c: usize,
    pub data: Vec<f32>,
}

impl Image {
    pub fn new(w: usize, h: usize, c: usize) -> Self {
        Self { w, h, c, data: vec![0.0; w * h * c] }
    }

    #[inline]
    pub fn row(&self, y: usize) -> &[f32] {
        let s = self.w * self.c;
        &self.data[y * s..(y + 1) * s]
    }

    #[inline]
    pub fn row_mut(&mut self, y: usize) -> &mut [f32] {
        let s = self.w * self.c;
        &mut self.data[y * s..(y + 1) * s]
    }

    #[inline]
    pub fn px(&self, x: usize, y: usize) -> &[f32] {
        let i = (y * self.w + x) * self.c;
        &self.data[i..i + self.c]
    }

    /// One channel as a single-channel image.
    pub fn channel(&self, ch: usize) -> Image {
        Image { w: self.w, h: self.h, c: 1, data: self.data.iter().skip(ch).step_by(self.c).copied().collect() }
    }

    pub fn cropped(&self, r: Rect) -> Image {
        let Some((x1, y1, x2, y2)) = r.clip(self.w, self.h) else {
            return self.clone();
        };
        let mut out = Image::new(x2 - x1, y2 - y1, self.c);
        for y in y1..y2 {
            out.row_mut(y - y1).copy_from_slice(&self.row(y)[x1 * self.c..x2 * self.c]);
        }
        out
    }

    pub fn oriented(&self, o: Orientation) -> Image {
        if o == Orientation::Normal {
            return self.clone();
        }
        let (dw, dh) = o.display_size(self.w, self.h);
        let c = self.c;
        let mut out = Image::new(dw, dh, c);
        for y in 0..dh {
            for x in 0..dw {
                let (sx, sy) = o.source(x, y, self.w, self.h);
                let s = (sy * self.w + sx) * c;
                let d = (y * dw + x) * c;
                out.data[d..d + c].copy_from_slice(&self.data[s..s + c]);
            }
        }
        out
    }
}

/// Single-channel 16-bit image: grey frames, contrast maps, weights and depth maps.
#[derive(Clone, Debug, PartialEq)]
pub struct Plane16 {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u16>,
}

impl Plane16 {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, data: vec![0; w * h] }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> u16 {
        self.data[y * self.w + x]
    }

    #[inline]
    pub fn row(&self, y: usize) -> &[u16] {
        &self.data[y * self.w..(y + 1) * self.w]
    }

    #[inline]
    pub fn row_mut(&mut self, y: usize) -> &mut [u16] {
        &mut self.data[y * self.w..(y + 1) * self.w]
    }

    pub fn transposed(&self) -> Plane16 {
        let (w, h) = (self.w, self.h);
        let mut t = Plane16::new(h, w);
        if w == 0 || h == 0 {
            return t;
        }
        // Bands of 32 output rows: each source row is read once per band, contiguously.
        const BAND: usize = 32;
        t.data.par_chunks_mut(h * BAND).enumerate().for_each(|(b, band)| {
            let x0 = b * BAND;
            let n = band.len() / h;
            for y in 0..h {
                for (dx, &v) in self.data[y * w + x0..y * w + x0 + n].iter().enumerate() {
                    band[dx * h + y] = v;
                }
            }
        });
        t
    }

    /// Values as `f32` in `0..=65535`, not normalised.
    pub fn to_f32(&self) -> Image {
        Image { w: self.w, h: self.h, c: 1, data: self.data.par_iter().map(|&v| v as f32).collect() }
    }

    /// Inverse of [`Plane16::to_f32`]: round half up and clamp.
    pub fn from_f32_round(img: &Image) -> Plane16 {
        assert_eq!(img.c, 1);
        Plane16 { w: img.w, h: img.h, data: img.data.par_iter().map(|&v| (v + 0.5).clamp(0.0, 65535.0) as u16).collect() }
    }

    pub fn crop_top_left(&self, w: usize, h: usize) -> Plane16 {
        let mut out = Plane16::new(w, h);
        for y in 0..h {
            out.row_mut(y).copy_from_slice(&self.row(y)[..w]);
        }
        out
    }

    pub fn cropped(&self, r: Rect) -> Plane16 {
        let Some((x1, y1, x2, y2)) = r.clip(self.w, self.h) else {
            return self.clone();
        };
        let mut out = Plane16::new(x2 - x1, y2 - y1);
        for y in y1..y2 {
            out.row_mut(y - y1).copy_from_slice(&self.row(y)[x1..x2]);
        }
        out
    }

    pub fn oriented(&self, o: Orientation) -> Plane16 {
        if o == Orientation::Normal {
            return self.clone();
        }
        let (dw, dh) = o.display_size(self.w, self.h);
        let mut out = Plane16::new(dw, dh);
        for y in 0..dh {
            for x in 0..dw {
                let (sx, sy) = o.source(x, y, self.w, self.h);
                out.data[y * dw + x] = self.data[sy * self.w + sx];
            }
        }
        out
    }
}

/// Interleaved 16-bit image.
#[derive(Clone, Debug, PartialEq)]
pub struct Image16 {
    pub w: usize,
    pub h: usize,
    pub c: usize,
    pub data: Vec<u16>,
}

impl Image16 {
    pub fn new(w: usize, h: usize, c: usize) -> Self {
        Self { w, h, c, data: vec![0; w * h * c] }
    }

    /// `[0, 1]` to `0..=65535`, rounded.
    pub fn from_unit(img: &Image) -> Self {
        Self::from_unit_max(img, 65535.0)
    }

    pub fn to_unit(&self) -> Image {
        self.to_unit_max(65535.0)
    }

    /// `[0, 1]` to `0..=max`, rounded. `max = 255` models an 8-bit working copy.
    pub fn from_unit_max(img: &Image, max: f32) -> Self {
        let data = img.data.par_iter().map(|&v| (v * max + 0.5).clamp(0.0, max) as u16).collect();
        Self { w: img.w, h: img.h, c: img.c, data }
    }

    pub fn to_unit_max(&self, max: f32) -> Image {
        Image { w: self.w, h: self.h, c: self.c, data: self.data.par_iter().map(|&v| v as f32 / max).collect() }
    }

    /// Values as `f32`, not normalised.
    pub fn to_f32(&self) -> Image {
        Image { w: self.w, h: self.h, c: self.c, data: self.data.par_iter().map(|&v| v as f32).collect() }
    }

    /// Round half up and clamp.
    pub fn from_f32_round(img: &Image) -> Self {
        let data = img.data.par_iter().map(|&v| (v + 0.5).clamp(0.0, 65535.0) as u16).collect();
        Self { w: img.w, h: img.h, c: img.c, data }
    }
}

/// EXIF orientation (tag 0x0112): how a stored image is transformed for display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Normal = 1,
    FlipH = 2,
    Rot180 = 3,
    FlipV = 4,
    Transpose = 5,
    Rot90Cw = 6,
    Transverse = 7,
    Rot270Cw = 8,
}

impl Orientation {
    pub fn from_exif(v: u16) -> Self {
        match v {
            2 => Self::FlipH,
            3 => Self::Rot180,
            4 => Self::FlipV,
            5 => Self::Transpose,
            6 => Self::Rot90Cw,
            7 => Self::Transverse,
            8 => Self::Rot270Cw,
            _ => Self::Normal,
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Transpose | Self::Rot90Cw | Self::Transverse | Self::Rot270Cw)
    }

    pub fn inverse(self) -> Self {
        match self {
            Self::Rot90Cw => Self::Rot270Cw,
            Self::Rot270Cw => Self::Rot90Cw,
            o => o,
        }
    }

    pub fn display_size(self, w: usize, h: usize) -> (usize, usize) {
        if self.swaps_axes() { (h, w) } else { (w, h) }
    }

    /// Stored position of display position `(x, y)` in continuous coordinates; `w`, `h` =
    /// stored size.
    pub fn stored_point(self, x: f32, y: f32, w: f32, h: f32) -> (f32, f32) {
        match self {
            Self::Normal => (x, y),
            Self::FlipH => (w - x, y),
            Self::Rot180 => (w - x, h - y),
            Self::FlipV => (x, h - y),
            Self::Transpose => (y, x),
            Self::Rot90Cw => (y, h - x),
            Self::Transverse => (w - y, h - x),
            Self::Rot270Cw => (w - y, x),
        }
    }

    /// Display position of stored position `(x, y)`; `w`, `h` = stored size.
    pub fn display_point(self, x: f32, y: f32, w: f32, h: f32) -> (f32, f32) {
        let (dw, dh) = if self.swaps_axes() { (h, w) } else { (w, h) };
        self.inverse().stored_point(x, y, dw, dh)
    }

    /// Stored pixel shown at display position `(x, y)`; `w`, `h` = stored size.
    #[inline]
    pub fn source(self, x: usize, y: usize, w: usize, h: usize) -> (usize, usize) {
        match self {
            Self::Normal => (x, y),
            Self::FlipH => (w - 1 - x, y),
            Self::Rot180 => (w - 1 - x, h - 1 - y),
            Self::FlipV => (x, h - 1 - y),
            Self::Transpose => (y, x),
            Self::Rot90Cw => (y, h - 1 - x),
            Self::Transverse => (w - 1 - y, h - 1 - x),
            Self::Rot270Cw => (w - 1 - y, x),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientations_round_trip_and_rotate_clockwise() {
        let img = Image { w: 3, h: 2, c: 1, data: vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0] };
        for v in 1..=8 {
            let o = Orientation::from_exif(v);
            assert_eq!(img.oriented(o).oriented(o.inverse()), img, "orientation {v}");
        }
        let r = img.oriented(Orientation::Rot90Cw);
        assert_eq!((r.w, r.h), (2, 3));
        assert_eq!(&r.data[0..2], &[3.0, 0.0]);
        let r = img.oriented(Orientation::Rot270Cw);
        assert_eq!(&r.data[0..2], &[2.0, 5.0]);
    }

    #[test]
    fn continuous_mapping_matches_pixel_mapping() {
        let (w, h) = (5usize, 3usize);
        for v in 1..=8 {
            let o = Orientation::from_exif(v);
            let (dw, dh) = o.display_size(w, h);
            for y in 0..dh {
                for x in 0..dw {
                    let (sx, sy) = o.source(x, y, w, h);
                    let (cx, cy) = o.stored_point(x as f32 + 0.5, y as f32 + 0.5, w as f32, h as f32);
                    assert_eq!(((cx - 0.5) as usize, (cy - 0.5) as usize), (sx, sy), "orientation {v} at {x},{y}");
                    let (bx, by) = o.display_point(cx, cy, w as f32, h as f32);
                    assert!((bx - x as f32 - 0.5).abs() < 1e-5 && (by - y as f32 - 0.5).abs() < 1e-5, "orientation {v}");
                }
            }
        }
    }

    #[test]
    fn crop_clips_to_the_image() {
        let img = Image { w: 4, h: 3, c: 1, data: (0..12).map(|v| v as f32).collect() };
        let c = img.cropped(Rect { x1: 1, y1: 1, x2: 9, y2: 3 });
        assert_eq!((c.w, c.h), (3, 2));
        assert_eq!(c.data, vec![5.0, 6.0, 7.0, 9.0, 10.0, 11.0]);
    }
}
