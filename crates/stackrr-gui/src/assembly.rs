use crate::viewer::{Layer, View};
use eframe::egui::{Color32, ColorImage, Painter, Rect, Ui, Vec2};
use rayon::prelude::*;
use stackrr_core::Plane16;
use std::f32::consts::PI;
use std::sync::Arc;

/// Seconds the finished render takes to fill in.
const FILL: f32 = 0.6;

/// A render in progress shown as the sharp detail of the live preview lighting up on a black
/// canvas, in the order of the frame it is taken from. Once the render is done the detail fills
/// in to the result.
pub struct Assembly {
    image: Arc<ColorImage>,
    /// Depth of every pixel, `0..=1`.
    order: Vec<f32>,
    /// Local contrast of every pixel, `0..=1`.
    sharp: Vec<f32>,
    frames: f32,
    scale: f32,
    offset: Vec2,
    target: f32,
    shown: f32,
    finished: bool,
    /// Seconds of filling in so far.
    fill: Option<f32>,
    layer: Option<(f32, Layer)>,
}

impl Assembly {
    pub fn new(image: Arc<ColorImage>, depth: &Plane16, frames: usize, scale: f32, offset: Vec2) -> Option<Self> {
        if (depth.w, depth.h) != (image.resolution()[0], image.resolution()[1]) {
            return None;
        }
        let order = depth.data.iter().map(|&d| d as f32 / 65535.0).collect();
        let sharp = sharpness(&image);
        Some(Self {
            image,
            order,
            sharp,
            frames: frames.max(2) as f32,
            scale,
            offset,
            target: 0.0,
            shown: 0.0,
            finished: false,
            fill: None,
            layer: None,
        })
    }

    /// Progress of the render, `0..=1`.
    pub fn set_progress(&mut self, fraction: f32) {
        self.target = (fraction / 0.95).clamp(0.0, 1.0);
    }

    /// The render is done: show the detail of the result, given as its display levels with the
    /// full-size layer's width and offset, then fill in.
    pub fn finish(&mut self, levels: &[ColorImage], width: usize, offset: Vec2) {
        let side = self.image.resolution()[0];
        if let Some(level) = levels.iter().find(|l| l.resolution()[0] <= side).or(levels.last()) {
            self.image = Arc::new(level.clone());
            self.sharp = sharpness(&self.image);
            self.order = vec![0.0; self.sharp.len()];
            self.scale = width as f32 / level.resolution()[0] as f32;
            self.offset = offset;
            self.layer = None;
        }
        self.finished = true;
        self.target = 1.0;
    }

    fn frame(&self, shown: f32) -> ColorImage {
        let front = shown * (self.frames + 1.0);
        let span = self.frames - 1.0;
        let pixels = self
            .image
            .pixels()
            .par_iter()
            .zip(&self.order)
            .zip(&self.sharp)
            .map(|((&c, &o), &m)| {
                let t = (front - o * span).clamp(0.0, 1.0);
                if t <= 0.0 {
                    return Color32::BLACK;
                }
                let g = m * t * t * (3.0 - 2.0 * t) * (1.0 + 1.5 * (PI * t).sin());
                let v = |x: u8| (x as f32 * g).min(255.0) as u8;
                Color32::from_rgb(v(c.r()), v(c.g()), v(c.b()))
            })
            .collect();
        ColorImage::new(self.image.resolution(), pixels)
    }

    /// Advance and paint. Returns how far the result has filled in, `0..=1`; the caller paints the
    /// result over this with that opacity.
    pub fn paint(&mut self, ui: &Ui, painter: &Painter, view: &View, pane: Rect) -> f32 {
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        let rate = if self.finished { 10.0 } else { 6.0 };
        self.shown += (self.target - self.shown) * (1.0 - (-dt * rate).exp());
        if self.finished && self.target - self.shown < 0.005 {
            *self.fill.get_or_insert(0.0) += dt;
        }
        if self.layer.as_ref().is_none_or(|(s, _)| (s - self.shown).abs() > 0.002) {
            let name = format!("assembly:{}", (self.shown * 1000.0) as i32);
            self.layer = Some((self.shown, Layer::new(name, vec![self.frame(self.shown)], self.scale, self.offset)));
        }
        if let Some((_, layer)) = &mut self.layer {
            layer.paint(ui, painter, view, pane, Color32::WHITE);
        }
        self.fill.map_or(0.0, |f| (f / FILL).min(1.0))
    }
}

/// Sobel gradient magnitude of the luma, `1` at the 99th percentile, mid tones lifted.
fn sharpness(img: &ColorImage) -> Vec<f32> {
    let [w, h] = img.resolution();
    let luma: Vec<f32> = img.pixels().iter().map(|c| 0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32).collect();
    let at = |x: usize, y: usize| luma[y.min(h - 1) * w + x.min(w - 1)];
    let mut s = vec![0f32; w * h];
    s.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let (ym, yp) = (y.saturating_sub(1), y + 1);
        for (x, o) in row.iter_mut().enumerate() {
            let (xm, xp) = (x.saturating_sub(1), x + 1);
            let gx = at(xp, ym) + 2.0 * at(xp, y) + at(xp, yp) - at(xm, ym) - 2.0 * at(xm, y) - at(xm, yp);
            let gy = at(xm, yp) + 2.0 * at(x, yp) + at(xp, yp) - at(xm, ym) - 2.0 * at(x, ym) - at(xp, ym);
            *o = (gx * gx + gy * gy).sqrt();
        }
    });
    let mut sorted = s.clone();
    let k = sorted.len() * 99 / 100;
    let top = sorted.select_nth_unstable_by(k, f32::total_cmp).1.max(1.0);
    s.par_iter_mut().for_each(|v| *v = (*v / top).min(1.0).powf(0.7));
    s
}
