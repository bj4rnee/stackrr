use crate::display::average4;
use crate::theme;
use eframe::egui::{
    self, Color32, ColorImage, Context, CursorIcon, MouseWheelSource, Painter, PointerButton, Pos2, Rect, Response, Sense, TextureFilter,
    TextureHandle, TextureOptions, TextureWrapMode, Ui, Vec2, pos2, vec2,
};
use std::sync::Arc;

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

/// An image on the shared canvas: mip levels, uploaded as tiles when first painted.
pub struct Layer {
    name: String,
    /// Canvas pixels per pixel of level 0.
    pub scale: f32,
    /// Canvas position of the image origin.
    pub offset: Vec2,
    pub size: [usize; 2],
    levels: Vec<Level>,
}

struct Level {
    image: Arc<ColorImage>,
    tiles: Option<Vec<(Rect, TextureHandle)>>,
}

impl Layer {
    pub fn new(name: impl Into<String>, levels: Vec<ColorImage>, scale: f32, offset: Vec2) -> Self {
        let size = levels[0].size;
        Self {
            name: name.into(),
            scale,
            offset,
            size,
            levels: levels.into_iter().map(|image| Level { image: Arc::new(image), tiles: None }).collect(),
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
        let [w, h] = level.image.size;
        let mut tiles = Vec::new();
        for ty in (0..h).step_by(TILE) {
            for tx in (0..w).step_by(TILE) {
                let (tw, th) = (TILE.min(w - tx), TILE.min(h - ty));
                let mut pixels = Vec::with_capacity(tw * th);
                for y in ty..ty + th {
                    pixels.extend_from_slice(&level.image.pixels[y * w + tx..y * w + tx + tw]);
                }
                let tex = ctx.load_texture(format!("{}:{k}:{tx}:{ty}", self.name), ColorImage::new([tw, th], pixels), opts);
                tiles.push((Rect::from_min_size(pos2(tx as f32, ty as f32), vec2(tw as f32, th as f32)), tex));
            }
        }
        level.tiles = Some(tiles);
    }

    /// Replace a region of level 0 (and the matching parts of coarser levels).
    pub fn update_region(&mut self, x0: usize, y0: usize, patch: &ColorImage) {
        let mut patch = patch.clone();
        let (mut px, mut py) = (x0, y0);
        for k in 0..self.levels.len() {
            if k > 0 {
                let (nx, ny) = (px.div_ceil(2), py.div_ceil(2));
                let prev = &self.levels[k - 1].image;
                let [pw, ph] = prev.size;
                let (ex, ey) = ((px + patch.size[0]).min(pw) / 2, (py + patch.size[1]).min(ph) / 2);
                let [lw, lh] = self.levels[k].image.size;
                let (ex, ey) = (ex.min(lw), ey.min(lh));
                if ex <= nx || ey <= ny {
                    break;
                }
                let mut pixels = Vec::with_capacity((ex - nx) * (ey - ny));
                for y in ny..ey {
                    for x in nx..ex {
                        let p = |dx: usize, dy: usize| prev.pixels[(2 * y + dy).min(ph - 1) * pw + (2 * x + dx).min(pw - 1)];
                        pixels.push(average4([p(0, 0), p(1, 0), p(0, 1), p(1, 1)]));
                    }
                }
                patch = ColorImage::new([ex - nx, ey - ny], pixels);
                px = nx;
                py = ny;
            }
            let level = &mut self.levels[k];
            let img = Arc::make_mut(&mut level.image);
            let [w, _] = img.size;
            for y in 0..patch.size[1] {
                let row = &patch.pixels[y * patch.size[0]..(y + 1) * patch.size[0]];
                img.pixels[(py + y) * w + px..(py + y) * w + px + patch.size[0]].copy_from_slice(row);
            }
            if let Some(tiles) = &mut level.tiles {
                let region = Rect::from_min_size(pos2(px as f32, py as f32), vec2(patch.size[0] as f32, patch.size[1] as f32));
                for (r, tex) in tiles.iter_mut() {
                    let i = r.intersect(region);
                    if i.width() <= 0.0 || i.height() <= 0.0 {
                        continue;
                    }
                    let (ix, iy, iw, ih) = (i.min.x as usize, i.min.y as usize, i.width() as usize, i.height() as usize);
                    let mut pixels = Vec::with_capacity(iw * ih);
                    for y in iy..iy + ih {
                        pixels.extend_from_slice(&img.pixels[y * w + ix..y * w + ix + iw]);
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
        self.upload(ui.ctx(), k);
        let level_scale = self.levels[0].image.size[0] as f32 / self.levels[k].image.size[0] as f32;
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
        let (scroll, zoom, source) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.scroll_source()));
        if zoom != 1.0 {
            view.zoom_at(pane, pos, zoom);
        } else if scroll != Vec2::ZERO {
            if source == Some(MouseWheelSource::Wheel) {
                view.zoom_at(pane, pos, (scroll.y / 200.0).exp());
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

/// Small caption in the corner of a pane.
pub fn caption(painter: &Painter, pane: Rect, text: &str, right: bool) {
    let font = egui::FontId::proportional(12.0);
    let galley = painter.layout_no_wrap(text.to_owned(), font, theme::TEXT);
    let pad = vec2(8.0, 4.0);
    let size = galley.size() + pad * 2.0;
    let min = if right { pos2(pane.max.x - size.x - 8.0, pane.min.y + 8.0) } else { pane.min + vec2(8.0, 8.0) };
    let r = Rect::from_min_size(min, size);
    painter.rect_filled(r, 5.0, Color32::from_black_alpha(150));
    painter.galley(r.min + pad, galley, theme::TEXT);
}
