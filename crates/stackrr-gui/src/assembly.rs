use crate::theme;
use crate::viewer::{Layer, View};
use eframe::egui::{Color32, ColorImage, Painter, Rect, Ui, Vec2};
use stackrr_core::Plane16;
use std::sync::Arc;

/// A render in progress shown as the live preview being put together: pixels appear in the order
/// of the frame they are taken from.
pub struct Assembly {
    image: Arc<ColorImage>,
    /// Depth of every pixel, `0..=1`.
    order: Vec<f32>,
    frames: f32,
    scale: f32,
    offset: Vec2,
    target: f32,
    shown: f32,
    layer: Option<(f32, Layer)>,
}

impl Assembly {
    pub fn new(image: Arc<ColorImage>, depth: &Plane16, frames: usize, scale: f32, offset: Vec2) -> Option<Self> {
        if (depth.w, depth.h) != (image.size[0], image.size[1]) {
            return None;
        }
        let order = depth.data.iter().map(|&d| d as f32 / 65535.0).collect();
        Some(Self { image, order, frames: frames.max(2) as f32, scale, offset, target: 0.0, shown: 0.0, layer: None })
    }

    /// Progress of the render, `0..=1`.
    pub fn set_progress(&mut self, fraction: f32) {
        self.target = (fraction / 0.95).clamp(0.0, 1.0);
    }

    fn frame(&self, shown: f32) -> ColorImage {
        let front = shown * (self.frames + 1.0);
        let pixels = self
            .image
            .pixels
            .iter()
            .zip(&self.order)
            .map(|(&c, &o)| {
                let t = (front - o * (self.frames - 1.0)).clamp(0.0, 1.0);
                if t >= 1.0 {
                    return c;
                }
                let glow = 1.0 + 0.6 * (1.0 - (2.0 * t - 1.0).abs());
                let lit = Color32::from_rgb(
                    (c.r() as f32 * glow).min(255.0) as u8,
                    (c.g() as f32 * glow).min(255.0) as u8,
                    (c.b() as f32 * glow).min(255.0) as u8,
                );
                theme::CANVAS.lerp_to_gamma(lit, t)
            })
            .collect();
        ColorImage::new(self.image.size, pixels)
    }

    /// Advance toward the render's progress and paint; `true` while still moving.
    pub fn paint(&mut self, ui: &Ui, painter: &Painter, view: &View, pane: Rect) -> bool {
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        self.shown += (self.target - self.shown) * (1.0 - (-dt * 6.0).exp());
        let moving = (self.target - self.shown).abs() > 0.002;
        if self.layer.as_ref().is_none_or(|(s, _)| (s - self.shown).abs() > 0.002) {
            let name = format!("assembly:{}", (self.shown * 1000.0) as i32);
            self.layer = Some((self.shown, Layer::new(name, vec![self.frame(self.shown)], self.scale, self.offset)));
        }
        if let Some((_, layer)) = &mut self.layer {
            layer.paint(ui, painter, view, pane, Color32::WHITE);
        }
        moving
    }
}
