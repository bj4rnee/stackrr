use crate::display::{self, DisplayTransform};
use eframe::egui::{ColorImage, Pos2, Vec2, pos2, vec2};
use rawler::{RawImage, RawImageData};
use stackrr_core::{Image16, Orientation, Plane16, Rect};
use stackrr_raw::{CfaCodec, DEVELOP_MARGIN, Look, cfa_mosaic_region, mosaic_scale};

/// A raw output for retouching: edits happen on its CFA planes (half resolution, sensor
/// orientation), the canvas shows the developed default crop in display orientation.
pub struct RawEdit {
    pub codec: CfaCodec,
    pub look: Look,
    pub orientation: Orientation,
    /// Default crop in mosaic pixels.
    pub crop: Rect,
    /// Canvas position of the crop's top-left corner. The canvas is the sources' default crop,
    /// an auto-cropped output covers less of it.
    pub origin: Vec2,
    /// The stacked raw without its pixels.
    header: RawImage,
    /// The stacked mosaic, for samples the planes do not cover.
    template: RawImage,
}

impl RawEdit {
    /// `source` is the default crop of the sources, in mosaic pixels.
    pub fn new(stacked: &RawImage, codec: CfaCodec, look: Look, orientation: Orientation, source: Rect) -> Self {
        let mut header = stacked.clone();
        header.data = RawImageData::Integer(Vec::new());
        let crop = stackrr_raw::crop_rect(stacked);
        let (w, h) = (source.width() as f32, source.height() as f32);
        let corner = |x: i32, y: i32| orientation.display_point((x - source.x1) as f32, (y - source.y1) as f32, w, h);
        let ((ax, ay), (bx, by)) = (corner(crop.x1, crop.y1), corner(crop.x2, crop.y2));
        let origin = vec2(ax.min(bx), ay.min(by));
        Self { codec, look, orientation, crop, origin, header, template: stacked.clone() }
    }

    fn stored_size(&self) -> (f32, f32) {
        (self.crop.width() as f32, self.crop.height() as f32)
    }

    /// Plane position of a canvas position.
    pub fn to_plane(&self, p: Pos2) -> (f32, f32) {
        let p = p - self.origin;
        let (w, h) = self.stored_size();
        let (sx, sy) = self.orientation.stored_point(p.x, p.y, w, h);
        ((sx + self.crop.x1 as f32) / 2.0, (sy + self.crop.y1 as f32) / 2.0)
    }

    /// Canvas position of a plane position.
    pub fn to_canvas(&self, x: f32, y: f32) -> Pos2 {
        let (w, h) = self.stored_size();
        let (dx, dy) = self.orientation.display_point(2.0 * x - self.crop.x1 as f32, 2.0 * y - self.crop.y1 as f32, w, h);
        pos2(dx, dy) + self.origin
    }

    /// Display rectangle `(x0, y0, x1, y1)` of stored rectangle `r` in an image of stored size
    /// `w` by `h`, clipped to it.
    fn display_rect(&self, r: [f32; 4], w: f32, h: f32) -> (usize, usize, usize, usize) {
        let (ax, ay) = self.orientation.display_point(r[0], r[1], w, h);
        let (bx, by) = self.orientation.display_point(r[2], r[3], w, h);
        let (dw, dh) = if self.orientation.swaps_axes() { (h, w) } else { (w, h) };
        let c = |v: f32, max: f32| v.clamp(0.0, max) as usize;
        (c(ax.min(bx).floor(), dw), c(ay.min(by).floor(), dh), c(ax.max(bx).ceil(), dw), c(ay.max(by).ceil(), dh))
    }

    /// The developed display pixels showing planes `(x0, y0, x1, y1)`: their top-left corner on
    /// the canvas and the patch.
    pub fn develop(&self, planes: &Image16, r: (usize, usize, usize, usize)) -> Option<((usize, usize), ColorImage)> {
        let (w, h) = self.stored_size();
        let stored = [
            2.0 * r.0 as f32 - self.crop.x1 as f32,
            2.0 * r.1 as f32 - self.crop.y1 as f32,
            2.0 * r.2 as f32 - self.crop.x1 as f32,
            2.0 * r.3 as f32 - self.crop.y1 as f32,
        ];
        let (dx0, dy0, dx1, dy1) = self.display_rect(stored, w, h);
        if dx1 <= dx0 || dy1 <= dy0 {
            return None;
        }
        let (ax, ay) = self.orientation.stored_point(dx0 as f32, dy0 as f32, w, h);
        let (bx, by) = self.orientation.stored_point(dx1 as f32, dy1 as f32, w, h);
        let (sx0, sy0) = (ax.min(bx).round() as usize + self.crop.x1 as usize, ay.min(by).round() as usize + self.crop.y1 as usize);
        let (sx1, sy1) = (ax.max(bx).round() as usize + self.crop.x1 as usize, ay.max(by).round() as usize + self.crop.y1 as usize);
        let mx0 = sx0.saturating_sub(DEVELOP_MARGIN) & !1;
        let my0 = sy0.saturating_sub(DEVELOP_MARGIN) & !1;
        let mx1 = ((sx1 + DEVELOP_MARGIN + 1) & !1).min(self.header.width);
        let my1 = ((sy1 + DEVELOP_MARGIN + 1) & !1).min(self.header.height);
        let scale = mosaic_scale(self.codec.white);
        let mosaic = cfa_mosaic_region(planes, &self.codec, &self.template, scale, mx0..mx1, my0..my1).ok()?;
        let mut sub = self.header.clone();
        sub.width = mx1 - mx0;
        sub.height = my1 - my0;
        sub.data = RawImageData::Integer(mosaic);
        sub.crop_area = None;
        sub.active_area = None;
        let rgb = stackrr_raw::develop(&sub, &self.look, None).ok()?;
        let inner = rgb.cropped(Rect { x1: (sx0 - mx0) as i32, y1: (sy0 - my0) as i32, x2: (sx1 - mx0) as i32, y2: (sy1 - my0) as i32 });
        let shown = inner.oriented(self.orientation);
        Some(((dx0, dy0), display::color_image(&shown, &DisplayTransform::default())))
    }

    /// The display depth patch for plane depth rectangle `(x0, y0, x1, y1)`: its corner in the
    /// half-resolution display depth map and the patch.
    pub fn depth(&self, depth: &Plane16, r: (usize, usize, usize, usize)) -> Option<((usize, usize), ColorImage)> {
        let half = Rect { x1: self.crop.x1 / 2, y1: self.crop.y1 / 2, x2: self.crop.x2 / 2, y2: self.crop.y2 / 2 };
        let x0 = r.0.max(half.x1 as usize);
        let y0 = r.1.max(half.y1 as usize);
        let x1 = r.2.min(half.x2 as usize);
        let y1 = r.3.min(half.y2 as usize);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let patch = depth.cropped(Rect { x1: x0 as i32, y1: y0 as i32, x2: x1 as i32, y2: y1 as i32 }).oriented(self.orientation);
        let (w, h) = (half.width() as f32, half.height() as f32);
        let stored = [(x0 as i32 - half.x1) as f32, (y0 as i32 - half.y1) as f32, (x1 as i32 - half.x1) as f32, (y1 as i32 - half.y1) as f32];
        let (dx0, dy0, ..) = self.display_rect(stored, w, h);
        Some(((dx0, dy0), display::depth_image(&patch)))
    }

    /// The plane depth map as shown: cropped and in display orientation, half resolution.
    pub fn display_depth(&self, depth: &Plane16) -> Plane16 {
        let half = Rect { x1: self.crop.x1 / 2, y1: self.crop.y1 / 2, x2: self.crop.x2 / 2, y2: self.crop.y2 / 2 };
        depth.cropped(half).oriented(self.orientation)
    }

    /// Rough RGB of the planes for the colour tolerance.
    pub fn rgb(&self, planes: &Image16) -> Image16 {
        let mut out = Image16::new(planes.w, planes.h, 3);
        let (mut idx, mut n) = ([0usize; 3], [0u32; 3]);
        for pos in 0..4 {
            let c = self.codec.color[pos];
            idx[c] = pos;
            n[c] += 1;
        }
        let green: Vec<usize> = (0..4).filter(|&p| self.codec.color[p] == 1).collect();
        for (o, p) in out.data.chunks_mut(3).zip(planes.data.chunks(4)) {
            o[0] = p[idx[0]];
            o[1] = (green.iter().map(|&g| p[g] as u32).sum::<u32>() / n[1].max(1)) as u16;
            o[2] = p[idx[2]];
        }
        out
    }

    /// The stacked raw with the plane rectangles `rects` taken from `planes`.
    pub fn raw(&self, planes: &Image16, rects: &[(usize, usize, usize, usize)]) -> anyhow::Result<RawImage> {
        let scale = mosaic_scale(self.codec.white);
        let mut raw = self.template.clone();
        let (w, h) = (raw.width, raw.height);
        let RawImageData::Integer(data) = &mut raw.data else { anyhow::bail!("float raw data is not supported") };
        for &(x0, y0, x1, y1) in rects {
            let (xs, ys) = (2 * x0..(2 * x1).min(w), 2 * y0..(2 * y1).min(h));
            if xs.is_empty() || ys.is_empty() {
                continue;
            }
            let m = cfa_mosaic_region(planes, &self.codec, &self.template, scale, xs.clone(), ys.clone())?;
            for (row, y) in m.chunks(xs.len()).zip(ys) {
                data[y * w + xs.start..y * w + xs.end].copy_from_slice(row);
            }
        }
        Ok(raw)
    }
}
