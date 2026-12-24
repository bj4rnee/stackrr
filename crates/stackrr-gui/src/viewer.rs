use crate::display::{average4, resample};
use crate::theme;
use eframe::egui::{
    self, Color32, ColorImage, Context, CursorIcon, MouseWheelSource, MouseWheelUnit, Painter, PointerButton, Pos2, Rect, Response, Sense,
    TextureFilter, TextureHandle, TextureOptions, TextureWrapMode, Ui, Vec2, pos2, vec2,
};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const TILE: usize = 2048;
const MIN_ZOOM: f32 = 0.01;
const MAX_ZOOM: f32 = 32.0;

/// Texture coordinates of a whole texture.
pub const FULL_UV: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

fn tile_options(level: usize) -> TextureOptions {
    TextureOptions {
        magnification: if level == 0 { TextureFilter::Nearest } else { TextureFilter::Linear },
        minification: TextureFilter::Linear,
        wrap_mode: TextureWrapMode::ClampToEdge,
        mipmap_mode: None,
    }
}

/// An image on the shared canvas: mip levels, uploaded as tiles when first painted. A view that
/// shrinks the image is redrawn at screen resolution once it has been still for a moment.
pub struct Layer {
    name: String,
    /// Canvas pixels per pixel of level 0.
    pub scale: f32,
    /// Canvas position of the image origin.
    pub offset: Vec2,
    pub size: [usize; 2],
    levels: Vec<Level>,
    fitted: Option<Fitted>,
    still_since: Option<(FitKey, Instant)>,
}

/// Everything that decides how a layer maps to screen pixels.
#[derive(Clone, Copy, PartialEq)]
struct FitKey {
    zoom: f32,
    center: Pos2,
    pane: Rect,
    ppp: f32,
    offset: Vec2,
}

/// The visible part of a layer resampled to screen pixels: output pixel `i` is centered at
/// `origin + (i + 0.5) / scale` in pixels of `level`.
struct Fitted {
    key: FitKey,
    level: usize,
    scale: f32,
    origin: [f32; 2],
    size: [usize; 2],
    rect: Rect,
    texture: Option<TextureHandle>,
    pending: Option<Receiver<ColorImage>>,
}

const SETTLE: Duration = Duration::from_millis(120);

fn fitted_options() -> TextureOptions {
    TextureOptions { magnification: TextureFilter::Nearest, minification: TextureFilter::Nearest, ..TextureOptions::LINEAR }
}

struct Level {
    image: Arc<ColorImage>,
    tiles: Option<Vec<(Rect, TextureHandle)>>,
}

impl Layer {
    pub fn new(name: impl Into<String>, levels: Vec<ColorImage>, scale: f32, offset: Vec2) -> Self {
        let size = levels[0].resolution();
        Self {
            name: name.into(),
            scale,
            offset,
            size,
            levels: levels.into_iter().map(|image| Level { image: Arc::new(image), tiles: None }).collect(),
            fitted: None,
            still_since: None,
        }
    }

    pub fn canvas_rect(&self) -> Rect {
        Rect::from_min_size(self.offset.to_pos2(), vec2(self.size[0] as f32, self.size[1] as f32) * self.scale)
    }

    /// Level-0 pixel under a canvas position.
    pub fn pixel_at(&self, p: Pos2) -> Option<(usize, usize)> {
        let q = (p - self.offset.to_pos2()) / self.scale;
        (q.x >= 0.0 && q.y >= 0.0 && (q.x as usize) < self.size[0] && (q.y as usize) < self.size[1]).then_some((q.x as usize, q.y as usize))
    }

    fn upload(&mut self, ctx: &Context, k: usize) {
        let level = &mut self.levels[k];
        if level.tiles.is_some() {
            return;
        }
        let opts = tile_options(k);
        let [w, h] = level.image.resolution();
        let mut tiles = Vec::new();
        for ty in (0..h).step_by(TILE) {
            for tx in (0..w).step_by(TILE) {
                let (tw, th) = (TILE.min(w - tx), TILE.min(h - ty));
                let mut pixels = Vec::with_capacity(tw * th);
                for y in ty..ty + th {
                    pixels.extend_from_slice(&level.image.pixels()[y * w + tx..y * w + tx + tw]);
                }
                let tex = ctx.load_texture(format!("{}:{k}:{tx}:{ty}", self.name), ColorImage::new([tw, th], pixels), opts);
                tiles.push((Rect::from_min_size(pos2(tx as f32, ty as f32), vec2(tw as f32, th as f32)), tex));
            }
        }
        level.tiles = Some(tiles);
    }

    /// Replace a region of level 0 (and the matching parts of coarser levels).
    pub fn update_region(&mut self, x0: usize, y0: usize, patch: &ColorImage) {
        self.update_levels(x0, y0, patch);
        self.update_fitted(x0, y0, patch.resolution());
    }

    /// Redraw the part of the screen-resolution image that shows level-0 pixels `x0, y0` and
    /// `size` onward.
    fn update_fitted(&mut self, x0: usize, y0: usize, size: [usize; 2]) {
        let Some(f) = &mut self.fitted else { return };
        let Some(tex) = &mut f.texture else { return };
        let src = &self.levels[f.level].image;
        let ratio = self.levels[0].image.resolution()[0] as f32 / src.resolution()[0] as f32;
        let support = 3.0 / f.scale.min(1.0);
        let range = |a: usize, len: usize, axis: usize| {
            let lo = ((a as f32 / ratio - support - f.origin[axis]) * f.scale - 1.0).floor().max(0.0) as usize;
            let hi = (((a + len) as f32 / ratio + support - f.origin[axis]) * f.scale + 1.0).ceil().max(0.0) as usize;
            lo.min(f.size[axis])..hi.min(f.size[axis])
        };
        let (xs, ys) = (range(x0, size[0], 0), range(y0, size[1], 1));
        if xs.is_empty() || ys.is_empty() {
            return;
        }
        let (px, py) = (xs.start, ys.start);
        let img = resample(src, f.scale, f.origin, xs, ys);
        tex.set_partial([px, py], img, fitted_options());
    }

    fn update_levels(&mut self, x0: usize, y0: usize, patch: &ColorImage) {
        let mut patch = patch.clone();
        let (mut px, mut py) = (x0, y0);
        for k in 0..self.levels.len() {
            if k > 0 {
                let (nx, ny) = (px.div_ceil(2), py.div_ceil(2));
                let prev = &self.levels[k - 1].image;
                let [pw, ph] = prev.resolution();
                let (ex, ey) = ((px + patch.resolution()[0]).min(pw) / 2, (py + patch.resolution()[1]).min(ph) / 2);
                let [lw, lh] = self.levels[k].image.resolution();
                let (ex, ey) = (ex.min(lw), ey.min(lh));
                if ex <= nx || ey <= ny {
                    break;
                }
                let mut pixels = Vec::with_capacity((ex - nx) * (ey - ny));
                for y in ny..ey {
                    for x in nx..ex {
                        let p = |dx: usize, dy: usize| prev.pixels()[(2 * y + dy).min(ph - 1) * pw + (2 * x + dx).min(pw - 1)];
                        pixels.push(average4([p(0, 0), p(1, 0), p(0, 1), p(1, 1)]));
                    }
                }
                patch = ColorImage::new([ex - nx, ey - ny], pixels);
                px = nx;
                py = ny;
            }
            let level = &mut self.levels[k];
            let img = Arc::make_mut(&mut level.image);
            let [w, _] = img.resolution();
            for y in 0..patch.resolution()[1] {
                let row = &patch.pixels()[y * patch.resolution()[0]..(y + 1) * patch.resolution()[0]];
                img.pixels_mut()[(py + y) * w + px..(py + y) * w + px + patch.resolution()[0]].copy_from_slice(row);
            }
            if let Some(tiles) = &mut level.tiles {
                let region = Rect::from_min_size(pos2(px as f32, py as f32), vec2(patch.resolution()[0] as f32, patch.resolution()[1] as f32));
                for (r, tex) in tiles.iter_mut() {
                    let i = r.intersect(region);
                    if i.width() <= 0.0 || i.height() <= 0.0 {
                        continue;
                    }
                    let (ix, iy, iw, ih) = (i.min.x as usize, i.min.y as usize, i.width() as usize, i.height() as usize);
                    let mut pixels = Vec::with_capacity(iw * ih);
                    for y in iy..iy + ih {
                        pixels.extend_from_slice(&img.pixels()[y * w + ix..y * w + ix + iw]);
                    }
                    tex.set_partial([ix - r.min.x as usize, iy - r.min.y as usize], ColorImage::new([iw, ih], pixels), tile_options(k));
                }
            }
        }
    }

    pub fn paint(&mut self, ui: &Ui, painter: &Painter, view: &View, pane: Rect, tint: Color32) {
        let ppp = ui.pixels_per_point();
        let density = view.zoom * self.scale * ppp;
        let mut k = 0;
        while k + 1 < self.levels.len() && density <= 0.5f32.powi(k as i32 + 1) {
            k += 1;
        }
        if density < 0.99 {
            if self.paint_fitted(ui, painter, view, pane, tint, k.saturating_sub(1)) {
                return;
            }
        } else {
            self.fitted = None;
        }
        self.upload(ui.ctx(), k);
        let level_scale = self.levels[0].image.resolution()[0] as f32 / self.levels[k].image.resolution()[0] as f32;
        for (r, tex) in self.levels[k].tiles.as_ref().unwrap() {
            let min = self.offset.to_pos2() + r.min.to_vec2() * level_scale * self.scale;
            let max = self.offset.to_pos2() + r.max.to_vec2() * level_scale * self.scale;
            let screen = Rect::from_min_max(view.to_screen(pane, min), view.to_screen(pane, max));
            if screen.intersects(pane) {
                painter.image(tex.id(), screen, FULL_UV, tint);
            }
        }
    }
}

impl Layer {
    /// Paint the screen-resolution image if it is ready for this view, else prepare it once the view
    /// has settled. `level` is the level it is resampled from.
    fn paint_fitted(&mut self, ui: &Ui, painter: &Painter, view: &View, pane: Rect, tint: Color32, level: usize) -> bool {
        let ppp = ui.pixels_per_point();
        let key = FitKey { zoom: view.zoom, center: view.center, pane, ppp, offset: self.offset };
        if self.fitted.as_ref().is_some_and(|f| f.key != key || f.level != level) {
            self.fitted = None;
        }
        if self.fitted.is_none() {
            match self.still_since {
                Some((k, t)) if k == key && t.elapsed() >= SETTLE => self.start_fit(ui.ctx(), view, key, level),
                Some((k, t)) if k == key => ui.ctx().request_repaint_after(SETTLE.saturating_sub(t.elapsed())),
                _ => {
                    self.still_since = Some((key, Instant::now()));
                    ui.ctx().request_repaint_after(SETTLE);
                }
            }
        }
        let Some(f) = &mut self.fitted else { return false };
        if let Some(img) = f.pending.as_ref().and_then(|rx| rx.try_recv().ok()) {
            f.texture = Some(ui.ctx().load_texture(format!("{}:fit", self.name), img, fitted_options()));
            f.pending = None;
        }
        match &f.texture {
            Some(t) => {
                painter.image(t.id(), f.rect, FULL_UV, tint);
                true
            }
            None => false,
        }
    }

    fn start_fit(&mut self, ctx: &Context, view: &View, key: FitKey, level: usize) {
        let ppp = key.ppp;
        let src = self.levels[level].image.clone();
        let ratio = self.levels[0].image.resolution()[0] as f32 / src.resolution()[0] as f32;
        let canvas = self.canvas_rect();
        let shown = Rect::from_min_max(view.to_screen(key.pane, canvas.min), view.to_screen(key.pane, canvas.max)).intersect(key.pane);
        let (x0, y0) = ((shown.min.x * ppp).floor(), (shown.min.y * ppp).floor());
        let (x1, y1) = ((shown.max.x * ppp).ceil(), (shown.max.y * ppp).ceil());
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let size = [(x1 - x0) as usize, (y1 - y0) as usize];
        let scale = view.zoom * self.scale * ratio * ppp;
        let corner = view.to_canvas(key.pane, pos2(x0 / ppp, y0 / ppp));
        let origin = [(corner.x - self.offset.x) / (self.scale * ratio), (corner.y - self.offset.y) / (self.scale * ratio)];
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(resample(&src, scale, origin, 0..size[0], 0..size[1]));
            ctx.request_repaint();
        });
        let rect = Rect::from_min_max(pos2(x0 / ppp, y0 / ppp), pos2(x1 / ppp, y1 / ppp));
        self.fitted = Some(Fitted { key, level, scale, origin, size, rect, texture: None, pending: Some(rx) });
    }
}

/// Zoom and position shared by the panes, in canvas coordinates.
#[derive(Clone, Copy, Debug)]
pub struct View {
    /// Screen points per canvas pixel.
    pub zoom: f32,
    pub center: Pos2,
    pub fit: bool,
}

impl Default for View {
    fn default() -> Self {
        Self { zoom: 1.0, center: Pos2::ZERO, fit: true }
    }
}

impl View {
    pub fn to_screen(self, pane: Rect, p: Pos2) -> Pos2 {
        pane.center() + (p - self.center) * self.zoom
    }

    pub fn to_canvas(self, pane: Rect, s: Pos2) -> Pos2 {
        self.center + (s - pane.center()) / self.zoom
    }

    pub fn fit_to(&mut self, pane: Rect, content: Rect) {
        if content.width() <= 0.0 || pane.width() <= 0.0 {
            return;
        }
        self.zoom = ((pane.width() - 16.0) / content.width()).min((pane.height() - 16.0) / content.height()).clamp(MIN_ZOOM, MAX_ZOOM);
        self.center = content.center();
    }

    pub fn zoom_at(&mut self, pane: Rect, screen: Pos2, factor: f32) {
        let c = self.to_canvas(pane, screen);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.center = c - (screen - pane.center()) / self.zoom;
        self.fit = false;
    }

    /// Set the zoom so one image pixel covers one physical pixel.
    pub fn actual_pixels(&mut self, ui: &Ui, pane: Rect, at: Option<Pos2>) {
        let factor = (1.0 / ui.pixels_per_point()) / self.zoom;
        self.zoom_at(pane, at.unwrap_or(pane.center()), factor);
    }
}

pub struct PaneInput {
    pub response: Response,
    pub hover: Option<Pos2>,
}

/// Interaction shared by all panes: wheel or pinch zooms at the pointer, trackpad scroll and
/// middle or right drag pan, primary drag pans when `primary_pans`, double-click toggles fit.
pub fn interact(ui: &mut Ui, pane: Rect, id: egui::Id, view: &mut View, content: Rect, primary_pans: bool) -> PaneInput {
    let response = ui.interact(pane, id, Sense::click_and_drag());
    let hover = response.hover_pos();
    if let Some(pos) = hover {
        let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
        if zoom != 1.0 {
            view.zoom_at(pane, pos, zoom);
        } else if scroll != Vec2::ZERO {
            if wheel_scroll(ui) {
                view.zoom_at(pane, pos, (scroll.y / 200.0).exp());
                // tilt wheel or shift-wheel
                view.center.x -= scroll.x / view.zoom;
            } else {
                view.center -= scroll / view.zoom;
                view.fit = false;
            }
        }
    }
    let pan = response.dragged_by(PointerButton::Middle)
        || response.dragged_by(PointerButton::Secondary)
        || (primary_pans && response.dragged_by(PointerButton::Primary));
    if pan {
        view.center -= response.drag_delta() / view.zoom;
        view.fit = false;
        ui.set_cursor_icon(CursorIcon::Grabbing);
    } else if primary_pans && response.hovered() {
        ui.set_cursor_icon(CursorIcon::Grab);
    }
    if response.double_clicked() {
        if view.fit {
            view.actual_pixels(ui, pane, hover);
        } else {
            view.fit = true;
        }
    }
    if view.fit {
        view.fit_to(pane, content);
    }
    PaneInput { hover: hover.map(|h| view.to_canvas(pane, h)), response }
}

/// Whether the scrolling in progress is from mouse wheel (zooms), rather than
/// touchpad (pans). Only macOS reports the source. Elsewhere vertical steps
/// count as wheel, unless trackpad scrolled just before.
pub fn wheel_scroll(ui: &Ui) -> bool {
    let (source, time, events) = ui.input(|i| {
        let events: Vec<(MouseWheelUnit, Vec2)> = i
            .events
            .iter()
            .filter_map(|e| match e {
                egui::Event::MouseWheel { unit, delta, .. } => Some((*unit, *delta)),
                _ => None,
            })
            .collect();
        (i.scroll_source(), i.time, events)
    });
    match source {
        Some(MouseWheelSource::Wheel) => true,
        Some(MouseWheelSource::Unknown) => ui.ctx().data_mut(|d| {
            let guess = d.get_temp_mut_or_default::<WheelGuess>(egui::Id::unique("wheel-guess"));
            guess.update(time, &events);
            guess.wheel
        }),
        _ => false,
    }
}

#[derive(Clone, Copy)]
struct WheelGuess {
    wheel: bool,
    trackpad_at: f64,
}

impl Default for WheelGuess {
    fn default() -> Self {
        Self { wheel: false, trackpad_at: f64::NEG_INFINITY }
    }
}

impl WheelGuess {
    /// Seconds after a trackpad event in which whole-line steps still belong to its gesture
    const LATCH: f64 = 0.3;

    fn update(&mut self, time: f64, events: &[(MouseWheelUnit, Vec2)]) {
        for &(unit, d) in events {
            if d == Vec2::ZERO {
                continue;
            }
            let whole_lines = unit != MouseWheelUnit::Point && d.x == 0.0 && d.y.fract() == 0.0;
            if !whole_lines {
                self.trackpad_at = time;
            }
            self.wheel = whole_lines && time - self.trackpad_at > Self::LATCH;
        }
    }
}

/// Small caption in the corner of a pane.
pub fn caption(painter: &Painter, pane: Rect, text: &str, right: bool) {
    let font = egui::FontId::proportional(12.0);
    let (fill, color) = theme::caption();
    let galley = painter.layout_no_wrap(text.to_owned(), font, color);
    let pad = vec2(8.0, 4.0);
    let size = galley.size() + pad * 2.0;
    let min = if right { pos2(pane.max.x - size.x - 8.0, pane.min.y + 8.0) } else { pane.min + vec2(8.0, 8.0) };
    let r = Rect::from_min_size(min, size);
    painter.rect_filled(r, 5.0, fill);
    painter.galley(r.min + pad, galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_steps_zoom_and_trackpad_gestures_pan() {
        let line = MouseWheelUnit::Line;
        let mut g = WheelGuess::default();
        g.update(1.0, &[(line, vec2(0.0, -1.0))]);
        assert!(g.wheel, "a notch of a mouse wheel");
        g.update(1.1, &[(line, vec2(0.0, 0.1))]);
        assert!(!g.wheel, "a fraction of a line from a Windows or X11 touchpad");
        g.update(1.2, &[(line, vec2(0.0, 2.0))]);
        assert!(!g.wheel, "a whole-line step in the middle of a trackpad gesture");
        g.update(2.0, &[(line, vec2(0.0, 1.0))]);
        assert!(g.wheel, "the wheel again, once the gesture is over");
        g.update(2.1, &[(line, vec2(1.0, 0.0))]);
        assert!(!g.wheel, "sideways steps pan");
        g.update(3.0, &[(MouseWheelUnit::Point, vec2(0.0, 3.0))]);
        assert!(!g.wheel, "a Wayland touchpad scrolls in points");
        g.update(5.0, &[(line, vec2(0.0, 1.0))]);
        g.update(5.0, &[(line, Vec2::ZERO)]);
        assert!(g.wheel, "empty events change nothing");
    }
}
