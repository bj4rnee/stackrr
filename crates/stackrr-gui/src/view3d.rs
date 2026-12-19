//! 3D tab: stack's relief as a textured surface to turn with mouse. Option to display as red-cyan
//! anaglyph. The relief is rendered from preview frames (`stackrr_core::relief`), the texture from
//! the shown result. Can be saved as PNG, drawn offscreen for larger size. Relief as GLB model.

use crate::app::App;
use crate::dialogs::{Purpose, Request};
use crate::icons::{self, Icon};
use crate::jobs::Cancel;
use crate::outputs::{Output, Shown};
use crate::theme;
use crate::viewer::{self, Layer};
use eframe::egui::{self, ColorImage, PointerButton, Rect, RichText, Sense, Ui, Vec2, vec2};
use eframe::egui_wgpu::{self, CallbackResources, CallbackTrait, ScreenDescriptor};
use eframe::wgpu::{self, util::DeviceExt};
use stackrr_core::relief::Relief;
use stackrr_core::{Limits, Rect as Area};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Longer side of the texture: the largest level of the shown result that fits.
const TEXTURE_SIDE: usize = 4096;
const FOV_Y: f32 = 30.0;
const MSAA: u32 = 4;
const MIN_ZOOM: f32 = 0.3;
const MAX_ZOOM: f32 = 12.0;
/// Degrees per point dragged or scrolled.
const TURN: f32 = 0.2;
/// Angle between the two eyes of the anaglyph as seen from the middle of the relief, degrees.
const EYES: f32 = 2.4;
/// Longer side of a saved view, pixels.
const SAVE_SIDE: u32 = 3000;
/// Longer side of the grid in a saved model. Relief is smooth, the texture carries the detail.
const GLB_SIDE: usize = 640;

/// What a relief was measured from.
#[derive(Clone, PartialEq)]
pub struct Key {
    session: u64,
    keys: Vec<usize>,
    align: Option<Limits>,
    /// Width of the preview frames, which change with preview size.
    width: usize,
}

/// The relief as a grid mesh: per vertex the grid position in `0..=1`, the depth in `0..=1`
/// (0 at the first frame) and its slope along both grid axes.
pub struct Mesh {
    id: u64,
    vertices: Vec<[f32; 5]>,
    /// Grid size.
    w: usize,
    h: usize,
    indices: Vec<u32>,
    pub frames: usize,
    /// Height over width of the covered area.
    aspect: f32,
    /// Covered area in preview pixels, and the preview width.
    area: Area,
    preview_w: usize,
    pub near_first: bool,
}

impl Mesh {
    pub fn new(id: u64, r: &Relief, preview_w: usize) -> Self {
        let (w, h) = (r.w, r.h);
        let last = (r.frames.max(2) - 1) as f32;
        let d = |x: usize, y: usize| r.depth[y.min(h - 1) * w + x.min(w - 1)] / last;
        let vertices = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let sx = (d(x + 1, y) - d(x.saturating_sub(1), y)) / ((x + 1).min(w - 1) - x.saturating_sub(1)).max(1) as f32 * (w - 1) as f32;
                let sy = (d(x, y + 1) - d(x, y.saturating_sub(1))) / ((y + 1).min(h - 1) - y.saturating_sub(1)).max(1) as f32 * (h - 1) as f32;
                [x as f32 / (w - 1).max(1) as f32, y as f32 / (h - 1).max(1) as f32, d(x, y), sx, sy]
            })
            .collect();
        let mut indices = Vec::with_capacity((w - 1) * (h - 1) * 6);
        for y in 0..h.saturating_sub(1) {
            for x in 0..w.saturating_sub(1) {
                let i = (y * w + x) as u32;
                let (r, b) = (i + 1, i + w as u32);
                indices.extend_from_slice(&[i, b, r, r, b, b + 1]);
            }
        }
        let aspect = (r.area.y2 - r.area.y1) as f32 / (r.area.x2 - r.area.x1).max(1) as f32;
        Self { id, vertices, w, h, indices, frames: r.frames, aspect, area: r.area, preview_w, near_first: r.near_first }
    }
}

/// The shown result's levels from the largest that fits [`TEXTURE_SIDE`] down, as mip levels.
pub struct Texture {
    id: u64,
    levels: Vec<ColorImage>,
}

impl Texture {
    fn new(id: u64, levels: &[ColorImage]) -> Option<Self> {
        let first = levels.iter().position(|l| l.resolution()[0].max(l.resolution()[1]) <= TEXTURE_SIDE)?;
        let [w, h] = levels[first].resolution();
        let levels = levels[first..]
            .iter()
            .enumerate()
            .take_while(|(i, l)| l.resolution() == [(w >> i).max(1), (h >> i).max(1)])
            .map(|(_, l)| l.clone())
            .collect();
        Some(Self { id, levels })
    }
}

pub struct View3d {
    key: Option<Key>,
    running: Option<Cancel>,
    pub mesh: Option<Arc<Mesh>>,
    pub error: Option<String>,
    pub elapsed: Option<Duration>,
    texture: Option<(Shown, u64, Arc<Texture>)>,
    /// Relief jobs started, and textures made.
    jobs: u64,
    textures: u64,
    pub depth: f64,
    pub shading: f64,
    pub swap: bool,
    pub anaglyph: bool,
    pub rock: bool,
    yaw: f32,
    pitch: f32,
    zoom: f32,
    pan: Vec2,
    /// Output format of the wgpu renderer, `None` without one.
    pub target: Option<wgpu::TextureFormat>,
    /// wgpu renderer for saving a view.
    render: Option<egui_wgpu::RenderState>,
    /// Width over height of a view when last shown.
    aspect: f32,
}

impl Default for View3d {
    fn default() -> Self {
        Self {
            key: None,
            running: None,
            mesh: None,
            error: None,
            elapsed: None,
            texture: None,
            jobs: 0,
            textures: 0,
            depth: 30.0,
            shading: 35.0,
            swap: false,
            anaglyph: false,
            rock: false,
            yaw: 0.0,
            pitch: 0.0,
            zoom: 1.0,
            pan: Vec2::ZERO,
            target: None,
            render: None,
            aspect: 1.5,
        }
    }
}

impl View3d {
    pub fn new(render: Option<egui_wgpu::RenderState>) -> Self {
        Self { target: render.as_ref().map(|r| r.target_format), render, ..Default::default() }
    }

    pub fn reset_view(&mut self) {
        (self.yaw, self.pitch, self.zoom, self.pan) = (0.0, 0.0, 1.0, Vec2::ZERO);
    }

    pub fn zoom_by(&mut self, f: f32) {
        self.zoom = (self.zoom * f).clamp(MIN_ZOOM, MAX_ZOOM);
    }

    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// A relief arrived for job `id`.
    pub fn finish(&mut self, id: u64, result: Result<Box<Mesh>, String>, elapsed: Duration) {
        if id != self.jobs {
            return;
        }
        self.running = None;
        match result {
            Ok(m) => {
                self.mesh = Some(Arc::from(m));
                self.error = None;
                self.elapsed = Some(elapsed);
            }
            Err(e) => {
                self.mesh = None;
                self.error = Some(e);
            }
        }
    }

    /// Leave the tab: stop measuring and free the texture. A finished relief stays.
    pub fn leave(&mut self) {
        if let Some(c) = self.running.take() {
            c.cancel();
            self.key = None;
        }
        self.texture = None;
    }

    pub fn is_idle(&self) -> bool {
        self.running.is_none() && self.texture.is_none()
    }

    /// Shader values for both eyes of the current view of `mesh`, turned `rock` degrees more.
    fn uniforms(&self, mesh: &Mesh, uv: [f32; 4], aspect_view: f32, rock: f32) -> [Uniforms; 2] {
        let swap = mesh.near_first == self.swap;
        let camera = Camera { pitch: self.pitch, zoom: self.zoom, pan: self.pan, relief: self.depth as f32 / 100.0 };
        let eyes = if self.anaglyph { [1.0, -1.0] } else { [0.0, 0.0] };
        eyes.map(|e| {
            let (mvp, light) = camera.uniforms(self.yaw + rock, e, mesh.aspect, aspect_view);
            Uniforms {
                mvp,
                light,
                shape: [mesh.aspect, camera.relief, if swap { 1.0 } else { 0.0 }, self.shading as f32 / 100.0],
                uv,
                mode: [if self.anaglyph && e > 0.0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
            }
        })
    }
}

fn background() -> [f64; 4] {
    theme::CANVAS.to_normalized_gamma_f32().map(|c| c as f64)
}

/// Sources, alignment and preview frames of what is shown, or why it cannot be measured.
fn wanted(app: &App) -> Result<(Key, Vec<Arc<stackrr_core::Frame>>), &'static str> {
    let s = app.session.as_ref().ok_or("Open a stack to see it in 3D.")?;
    let keys = match app.shown {
        Shown::Live => s.enabled_keys(),
        Shown::Output(id) => {
            let o = app.outputs.iter().find(|o| o.id == id).ok_or("Select an output below.")?;
            if o.session != s.id {
                return Err("This output belongs to a stack that is no longer open.");
            }
            o.frames.clone()
        }
    };
    if s.is_loading() {
        return Err("Loading the sources");
    }
    let frames: Vec<_> = keys.iter().filter_map(|&k| s.position(k)).filter_map(|i| s.sources[i].ready().map(|r| r.preview.clone())).collect();
    if frames.len() != keys.len() || frames.len() < 2 {
        return Err("Select at least two input frames.");
    }
    let st = match app.shown_output() {
        Some(o) => &o.settings,
        None => &app.prefs.stack,
    };
    let width = frames[0].image.w;
    Ok((Key { session: s.id, keys, align: st.align.then_some(st.limits), width }, frames))
}

/// Start measuring the relief of what is shown unless it is measured already. Returns whether
/// the relief of what is shown is ready.
fn ensure_relief(app: &mut App) -> bool {
    let Ok((key, frames)) = wanted(app) else { return false };
    if app.view3d.key.as_ref() == Some(&key) {
        return !app.view3d.busy() && app.view3d.mesh.is_some();
    }
    // The current live preview's transforms are the ones the relief would find.
    let transforms = app
        .live
        .result
        .as_ref()
        .filter(|l| app.shown == Shown::Live && l.generation == app.live.generation && !app.live_busy() && l.keys() == key.keys)
        .map(|l| l.result.transforms.clone())
        .filter(|t| !t.is_empty() && key.align.is_some());
    let mut params = app.prefs.stack.params();
    params.align = key.align;
    params.transforms = transforms;
    let v = &mut app.view3d;
    if let Some(c) = v.running.take() {
        c.cancel();
    }
    v.jobs += 1;
    let id = v.jobs;
    let cancel = Cancel::default();
    v.running = Some(cancel.clone());
    v.key = Some(key);
    v.error = None;
    app.jobs.relief(id, frames, params, cancel);
    false
}

/// The shown result's layer and levels.
fn shown_layer(app: &App) -> Option<(&Layer, &[ColorImage])> {
    match app.shown {
        Shown::Live => app.live.result.as_ref().map(|l| (&l.layer, l.result.levels.as_slice())),
        Shown::Output(_) => app.shown_output().and_then(Output::done).map(|d| (&d.layer, d.levels.as_slice())),
    }
}

fn ensure_texture(app: &mut App) -> Option<Arc<Texture>> {
    let generation = match app.shown {
        Shown::Live => app.live.result.as_ref()?.generation,
        Shown::Output(_) => 0,
    };
    if let Some((shown, g, t)) = &app.view3d.texture
        && *shown == app.shown
        && *g == generation
    {
        return Some(t.clone());
    }
    let (_, levels) = shown_layer(app)?;
    let id = app.view3d.textures + 1;
    let t = Arc::new(Texture::new(id, levels)?);
    app.view3d.textures = id;
    app.view3d.texture = Some((app.shown, generation, t.clone()));
    Some(t)
}

/// Column-major 4×4 matrices.
type Mat4 = [[f32; 4]; 4];

fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut o = [[0.0; 4]; 4];
    for (c, col) in o.iter_mut().enumerate() {
        for (r, v) in col.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    o
}

fn rotation_y(deg: f32) -> Mat4 {
    let (s, c) = deg.to_radians().sin_cos();
    [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

fn rotation_x(deg: f32) -> Mat4 {
    let (s, c) = deg.to_radians().sin_cos();
    [[1.0, 0.0, 0.0, 0.0], [0.0, c, s, 0.0], [0.0, -s, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

fn translation(x: f32, y: f32, z: f32) -> Mat4 {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, y, z, 1.0]]
}

/// Perspective projection to wgpu's clip space (depth 0 to 1).
fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let f = 1.0 / (fov_y.to_radians() / 2.0).tan();
    [[f / aspect, 0.0, 0.0, 0.0], [0.0, f, 0.0, 0.0], [0.0, 0.0, far / (near - far), -1.0], [0.0, 0.0, near * far / (near - far), 0.0]]
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    mvp: Mat4,
    /// Light direction in model space.
    light: [f32; 4],
    /// Height over width, depth range, near and far swapped, shading.
    shape: [f32; 4],
    /// Texture coordinates: scale and offset of the grid position.
    uv: [f32; 4],
    /// 1: gray for the red channel of an anaglyph.
    mode: [f32; 4],
}

struct Camera {
    pitch: f32,
    zoom: f32,
    pan: Vec2,
    relief: f32,
}

/// Distance at which the model fills the view.
fn fit_distance(aspect_model: f32, aspect_view: f32) -> f32 {
    let t = (FOV_Y.to_radians() / 2.0).tan();
    (0.5 / (t * aspect_view)).max(0.5 * aspect_model / t) * 1.08
}

impl Camera {
    fn distance(&self, aspect_model: f32, aspect_view: f32) -> f32 {
        fit_distance(aspect_model, aspect_view) / self.zoom + self.relief * 0.5
    }

    /// Matrix and light for an eye `eye` of -1 (right), 0 or 1 (left). The two eyes look in
    /// parallel and their frusta are shifted so the middle of the relief lands in the same place:
    /// turning the model per eye would bend flat areas into a bowl.
    fn uniforms(&self, yaw: f32, eye: f32, aspect_model: f32, aspect_view: f32) -> (Mat4, [f32; 4]) {
        let rot = mul(&rotation_x(self.pitch), &rotation_y(yaw));
        let dist = self.distance(aspect_model, aspect_view);
        let half_base = eye * 0.5 * dist * EYES.to_radians();
        let view = translation(self.pan.x + half_base, self.pan.y, -dist);
        let near = (dist - 2.0).max(0.02);
        let mut proj = perspective(FOV_Y, aspect_view, near, dist + 4.0);
        // Clip x += s * w moves the convergence plane back to the middle of the relief.
        let s = -half_base * proj[0][0] / dist;
        let mut shift = translation(0.0, 0.0, 0.0);
        shift[3][0] = s;
        proj = mul(&shift, &proj);
        // A light from the upper left behind the viewer, turned into model space.
        let l = [-0.35f32, 0.45, 0.82];
        let n = (l[0] * l[0] + l[1] * l[1] + l[2] * l[2]).sqrt();
        let light = [0, 1, 2].map(|i| (rot[i][0] * l[0] + rot[i][1] * l[1] + rot[i][2] * l[2]) / n);
        (mul(&proj, &mul(&view, &rot)), [light[0], light[1], light[2], 0.0])
    }
}

/// Texture coordinates of the grid: grid position `g` in `0..=1` maps to `g * scale + offset`.
fn uv_transform(mesh: &Mesh, layer: &Layer, full_w: usize) -> [f32; 4] {
    let s = full_w as f32 / mesh.preview_w as f32;
    let a = &mesh.area;
    let (aw, ah) = ((a.x2 - a.x1) as f32, (a.y2 - a.y1) as f32);
    let (tw, th) = (layer.scale * layer.size[0] as f32, layer.scale * layer.size[1] as f32);
    [aw * s / tw, ah * s / th, (a.x1 as f32 * s - layer.offset.x) / tw, (a.y1 as f32 * s - layer.offset.y) / th]
}

pub fn show(app: &mut App, ui: &mut Ui, rect: Rect) {
    let Some(target) = app.view3d.target else {
        return crate::canvas::centered_note(ui, rect, "The 3D view needs the wgpu renderer.", false);
    };
    let ready = ensure_relief(app);
    let mesh = app.view3d.mesh.clone().filter(|_| ready);
    let Some(mesh) = mesh else {
        let (text, spin) = match (wanted(app), &app.view3d.error) {
            (Err(why), _) => (why.to_string(), why.starts_with("Loading")),
            (Ok(_), Some(e)) => (format!("Measuring the depth failed: {e}"), false),
            (Ok(_), None) => ("Measuring depth…".to_string(), true),
        };
        return crate::canvas::centered_note(ui, rect, &text, spin);
    };
    let Some(texture) = ensure_texture(app) else {
        let what = if app.shown == Shown::Live { "Waiting for the preview…" } else { "Waiting for the output…" };
        return crate::canvas::centered_note(ui, rect, what, true);
    };
    let full_w = app.session.as_ref().and_then(|s| s.full_size()).map_or(mesh.preview_w, |s| s.0);
    let Some(uv) = shown_layer(app).map(|(l, _)| uv_transform(&mesh, l, full_w)) else { return };

    let v = &mut app.view3d;
    let response = ui.interact(rect, egui::Id::unique("view3d"), Sense::click_and_drag());
    if response.hovered() {
        let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
        if zoom != 1.0 {
            v.zoom_by(zoom);
        } else if scroll != Vec2::ZERO {
            if viewer::wheel_scroll(ui) {
                v.zoom_by((scroll.y / 200.0).exp());
            } else {
                v.yaw -= scroll.x * TURN;
                v.pitch -= scroll.y * TURN;
            }
        }
    }
    if response.dragged_by(PointerButton::Primary) {
        let d = response.drag_delta();
        v.yaw += d.x * TURN;
        v.pitch += d.y * TURN;
        ui.set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if response.dragged_by(PointerButton::Secondary) || response.dragged_by(PointerButton::Middle) {
        let units = 2.0 * (FOV_Y.to_radians() / 2.0).tan() * fit_distance(mesh.aspect, rect.width() / rect.height()) / v.zoom / rect.height();
        v.pan += vec2(response.drag_delta().x, -response.drag_delta().y) * units;
        ui.set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if response.hovered() {
        ui.set_cursor_icon(egui::CursorIcon::Grab);
    }
    if response.double_clicked() {
        v.reset_view();
    }
    v.yaw = v.yaw.clamp(-80.0, 80.0);
    v.pitch = v.pitch.clamp(-80.0, 80.0);

    let rock = if v.rock {
        ui.ctx().request_repaint();
        12.0 * (ui.input(|i| i.time) as f32 * std::f32::consts::TAU / 4.0).sin()
    } else {
        0.0
    };
    v.aspect = rect.width() / rect.height().max(1.0);
    let uniforms = v.uniforms(&mesh, uv, v.aspect, rock);
    let paint = Paint { mesh, texture, uniforms, anaglyph: v.anaglyph, rect, target, background: background() };
    ui.painter().add(egui_wgpu::Callback::new_paint_callback(rect, paint));

    let caption = if v.anaglyph { "3D  |  red-cyan" } else { "3D" };
    viewer::caption(ui.painter(), rect, caption, false);
}

pub fn panel(app: &mut App, ui: &mut Ui) {
    crate::panels::section(ui, "3D view");
    let why = wanted(app).err();
    let v = &mut app.view3d;
    let status = match (why, v.busy(), &v.error, &v.mesh) {
        (Some(why), ..) => why.to_string(),
        (_, true, ..) => "Measuring depth…".to_string(),
        (_, _, Some(e), _) => format!("Failed: {e}"),
        (_, _, _, Some(m)) => {
            let t = v.elapsed.map(|e| format!("  |  {:.1} s", e.as_secs_f64())).unwrap_or_default();
            format!("Depth from {} frames{t}", m.frames)
        }
        _ => String::new(),
    };
    ui.label(RichText::new(status).size(12.0).color(theme::TEXT_DIM));
    ui.add_space(8.0);
    crate::panels::slider_row(ui, "Depth", &mut v.depth, 0.0..=100.0, 1.0, "Height of the relief in % of the image width");
    crate::panels::slider_row(ui, "Shading", &mut v.shading, 0.0..=100.0, 1.0, "Light strength from the upper left");
    ui.add_space(4.0);
    crate::panels::check_row(ui, &mut v.swap, "Swap near and far")
        .on_hover_text("For a relief that looks inside out. stackrr guesses the near end from the magnification change along the stack.");
    crate::panels::check_row(ui, &mut v.anaglyph, "Anaglyph").on_hover_text("Red-cyan 3D for glasses with the red filter on the left eye");
    crate::panels::check_row(ui, &mut v.rock, "Rock the view").on_hover_text("Turns the view slowly back and forth");
    ui.add_space(8.0);
    let reset = crate::menu::Command::Fit.shortcut_text(ui.ctx()).map(|k| format!("Reset view ({k})")).unwrap_or_default();
    if ui.button("Reset view").on_hover_text(reset).clicked() {
        v.reset_view();
    }
    let ready = why.is_none() && !v.busy() && v.error.is_none() && v.mesh.is_some() && v.render.is_some();
    if ready {
        ui.add_space(10.0);
        crate::panels::section(ui, "Save");
        let full = vec2(ui.available_width(), 30.0);
        let mut purpose = None;
        if ui
            .add(egui::Button::new(icons::with_label(Icon::Image, "Save PNG…")).min_size(full))
            .on_hover_text(format!("The view as shown, {SAVE_SIDE} px on the longer side. Red-cyan with Anaglyph on."))
            .clicked()
        {
            purpose = Some((Purpose::SaveView, "png", "PNG"));
        }
        if ui
            .add(egui::Button::new(icons::with_label(Icon::Box, "Save GLB…")).min_size(full))
            .on_hover_text("Relief including image as a 3D model. Opens in Blender and web viewers.")
            .clicked()
        {
            purpose = Some((Purpose::SaveModel, "glb", "GLB model"));
        }
        if let Some((purpose, ext, label)) = purpose {
            app.dialogs.request(Request::save(purpose, file_name(app, ext), (label, &[ext])));
        }
    }
    ui.add_space(10.0);
    crate::panels::notes(ui, &["Drag or scroll to turn", "Pinch or wheel to zoom", "Right-drag to move", "Double-click to reset"]);
    ui.add_space(6.0);
    // crate::panels::notes(ui, &["Depth comes from the preview frames", "Areas that are never in focus get a guessed depth"]);
}

/// `<first frame>_<settings>_3d.<ext>`.
fn file_name(app: &App, ext: &str) -> String {
    let (files, settings) = match app.shown_output() {
        Some(o) => (o.files.clone(), &o.settings),
        None => {
            let first = app.session.as_ref().and_then(|s| s.enabled_keys().first().and_then(|&k| s.position(k)).map(|i| s.sources[i].path.clone()));
            (first.into_iter().collect(), &app.prefs.stack)
        }
    };
    stackrr_app::export::default_name(&files, settings, ext, "_3d")
}

/// The relief, texture and texture coordinates of what the tab shows, if it is ready.
struct Snapshot {
    mesh: Arc<Mesh>,
    texture: Arc<Texture>,
    uv: [f32; 4],
}

fn snapshot(app: &mut App) -> Option<Snapshot> {
    if !ensure_relief(app) {
        return None;
    }
    let mesh = app.view3d.mesh.clone()?;
    let texture = ensure_texture(app)?;
    let full_w = app.session.as_ref().and_then(|s| s.full_size()).map_or(mesh.preview_w, |s| s.0);
    let uv = shown_layer(app).map(|(l, _)| uv_transform(&mesh, l, full_w))?;
    Some(Snapshot { mesh, texture, uv })
}

/// Size of a saved view with `aspect` (width over height).
fn save_size(aspect: f32, max_side: u32) -> [u32; 2] {
    let side = SAVE_SIDE.min(max_side) as f32;
    let (w, h) = if aspect >= 1.0 { (side, side / aspect) } else { (side * aspect, side) };
    [(w.round() as u32).max(16), (h.round() as u32).max(16)]
}

/// Save the view as shown, without the rocking, as a PNG.
pub fn save_png(app: &mut App, path: PathBuf) {
    let Some(snap) = snapshot(app) else { return app.notify("The 3D view is not ready", true) };
    let v = &app.view3d;
    let Some(render) = &v.render else { return };
    let (device, queue, format) = (render.device.clone(), render.queue.clone(), render.target_format);
    let size = save_size(v.aspect, device.limits().max_texture_dimension_2d);
    let uniforms = v.uniforms(&snap.mesh, snap.uv, size[0] as f32 / size[1] as f32, 0.0);
    let anaglyph = v.anaglyph;
    app.save(None, &path.clone(), move |_| {
        let rgb = capture(&device, &queue, format, &snap, &uniforms, anaglyph, size)?;
        stackrr_io::write_atomic(&path, |f| {
            use image::ImageEncoder;
            image::codecs::png::PngEncoder::new(f).write_image(&rgb, size[0], size[1], image::ExtendedColorType::Rgb8)?;
            Ok(())
        })?;
        Ok(path)
    });
}

/// Draw the view offscreen at `size` and read it back as 8-bit RGB.
fn capture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    format: wgpu::TextureFormat,
    snap: &Snapshot,
    uniforms: &[Uniforms; 2],
    anaglyph: bool,
    [w, h]: [u32; 2],
) -> anyhow::Result<Vec<u8>> {
    let mut gpu = Gpu::new(device, format);
    gpu.upload(device, queue, &snap.mesh, &snap.texture);
    for (buf, u) in gpu.uniforms.iter().zip(uniforms) {
        queue.write_buffer(buf, 0, bytemuck::bytes_of(u));
    }
    gpu.target(device, [w, h]);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("view3d save") });
    gpu.draw(&mut encoder, anaglyph, background());
    let Some(t) = &gpu.target else { anyhow::bail!("no render target") };
    let row = (4 * w).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("view3d save"),
        size: row as u64 * h as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: &t.resolved_texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    let index = queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None })?;
    rx.recv()??;
    let data = buffer.slice(..).get_mapped_range()?;
    Ok(data.chunks(row as usize).flat_map(|r| r[..4 * w as usize].chunks(4).flat_map(|p| [p[0], p[1], p[2]])).collect())
}

/// The relief as the view draws it, on a grid of at most [`GLB_SIDE`] points a side.
struct Model {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

/// Positions and normals as in the vertex shader `vs`, `relief` the height over the width.
fn model(mesh: &Mesh, uv: [f32; 4], relief: f32, swap: bool) -> Model {
    let step = mesh.w.max(mesh.h).div_ceil(GLB_SIDE).max(1);
    let axis = |n: usize| {
        let mut v: Vec<usize> = (0..n).step_by(step).collect();
        if v.last() != Some(&(n - 1)) {
            v.push(n - 1);
        }
        v
    };
    let (xs, ys) = (axis(mesh.w), axis(mesh.h));
    let (sign, a) = (if swap { -1.0 } else { 1.0 }, mesh.aspect);
    let count = xs.len() * ys.len();
    let mut m =
        Model { positions: Vec::with_capacity(count), normals: Vec::with_capacity(count), uvs: Vec::with_capacity(count), indices: Vec::new() };
    for &y in &ys {
        for &x in &xs {
            let [gx, gy, d, sx, sy] = mesh.vertices[y * mesh.w + x];
            let near = if swap { 1.0 - d } else { d };
            m.positions.push([gx - 0.5, (0.5 - gy) * a, (0.5 - near) * relief]);
            let n = [relief * sign * sx, -relief * sign * sy / a, 1.0];
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            m.normals.push(n.map(|c| c / len));
            m.uvs.push([gx * uv[0] + uv[2], gy * uv[1] + uv[3]]);
        }
    }
    let nx = xs.len() as u32;
    for j in 0..ys.len().saturating_sub(1) as u32 {
        for i in 0..nx.saturating_sub(1) {
            let k = j * nx + i;
            let (r, b) = (k + 1, k + nx);
            m.indices.extend_from_slice(&[k, b, r, r, b, b + 1]);
        }
    }
    m
}

/// Save the relief with the shown image as a GLB model, at the depth and orientation shown.
pub fn save_glb(app: &mut App, path: PathBuf) {
    let Some(snap) = snapshot(app) else { return app.notify("The 3D view is not ready", true) };
    let v = &app.view3d;
    let (relief, swap) = (v.depth as f32 / 100.0, snap.mesh.near_first == v.swap);
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    app.save(None, &path.clone(), move |_| {
        let m = model(&snap.mesh, snap.uv, relief, swap);
        let level = &snap.texture.levels[0];
        let [w, h] = level.resolution();
        let rgb: Vec<u8> = level.pixels().iter().flat_map(|c| [c.r(), c.g(), c.b()]).collect();
        let mesh = stackrr_io::glb::TexturedMesh {
            positions: &m.positions,
            normals: &m.normals,
            uvs: &m.uvs,
            indices: &m.indices,
            rgb: &rgb,
            w,
            h,
            name: &name,
        };
        stackrr_io::glb::save_glb(&mesh, &path)?;
        Ok(path)
    });
}

/// One frame of the 3D view, drawn offscreen with multisampling and copied into egui's pass.
struct Paint {
    mesh: Arc<Mesh>,
    texture: Arc<Texture>,
    uniforms: [Uniforms; 2],
    anaglyph: bool,
    rect: Rect,
    target: wgpu::TextureFormat,
    background: [f64; 4],
}

struct Target {
    size: [u32; 2],
    msaa: wgpu::TextureView,
    resolved_texture: wgpu::Texture,
    resolved: wgpu::TextureView,
    depth: wgpu::TextureView,
    blit: wgpu::BindGroup,
}

struct Gpu {
    layout: wgpu::BindGroupLayout,
    /// Writing all channels, red only, green and blue only.
    surface: [wgpu::RenderPipeline; 3],
    blit_layout: wgpu::BindGroupLayout,
    blit: wgpu::RenderPipeline,
    uniforms: [wgpu::Buffer; 2],
    sampler: wgpu::Sampler,
    blit_sampler: wgpu::Sampler,
    mesh: Option<(u64, wgpu::Buffer, wgpu::Buffer, u32)>,
    texture: Option<(u64, [wgpu::BindGroup; 2])>,
    target: Option<Target>,
}

const SURFACE_WGSL: &str = r#"
struct U {
    mvp: mat4x4<f32>,
    light: vec4<f32>,
    shape: vec4<f32>,
    uv: vec4<f32>,
    mode: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) normal: vec3<f32>,
};

@vertex
fn vs(@location(0) g: vec2<f32>, @location(1) d: f32, @location(2) s: vec2<f32>) -> VOut {
    let aspect = u.shape.x;
    let relief = u.shape.y;
    let swapped = u.shape.z > 0.5;
    let near = select(d, 1.0 - d, swapped);
    let sign = select(1.0, -1.0, swapped);
    var o: VOut;
    o.pos = u.mvp * vec4<f32>(g.x - 0.5, (0.5 - g.y) * aspect, (0.5 - near) * relief, 1.0);
    o.uv = g * u.uv.xy + u.uv.zw;
    o.normal = vec3<f32>(relief * sign * s.x, -relief * sign * s.y / aspect, 1.0);
    return o;
}

@fragment
fn fs(v: VOut) -> @location(0) vec4<f32> {
    var c = textureSample(tex, smp, v.uv).rgb;
    let lit = 0.5 + 0.7 * max(dot(normalize(v.normal), u.light.xyz), 0.0);
    c = c * mix(1.0, lit, u.shape.w);
    if (u.mode.x > 0.5) {
        let l = dot(c, vec3<f32>(0.299, 0.587, 0.114));
        return vec4<f32>(l, l, l, 1.0);
    }
    return vec4<f32>(c, 1.0);
}
"#;

const BLIT_WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VOut;
    o.pos = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    return o;
}

@fragment
fn fs(v: VOut) -> @location(0) vec4<f32> {
    return textureSample(src, smp, v.uv);
}
"#;

impl Gpu {
    fn new(device: &wgpu::Device, target: wgpu::TextureFormat) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view3d"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                texture_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let module = device
            .create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("view3d"), source: wgpu::ShaderSource::Wgsl(SURFACE_WGSL.into()) });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("view3d"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let surface = [wgpu::ColorWrites::ALL, wgpu::ColorWrites::RED, wgpu::ColorWrites::GREEN | wgpu::ColorWrites::BLUE].map(|mask| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("view3d"),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: 5 * 4,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32, 2 => Float32x2],
                    })],
                    compilation_options: Default::default(),
                },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, cull_mode: None, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: MSAA, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask: mask })],
                    compilation_options: Default::default(),
                }),
                multiview_mask: None,
                cache: None,
            })
        });
        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view3d blit"),
            entries: &[
                texture_entry(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let blit_module = device
            .create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("view3d blit"), source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()) });
        let blit_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("view3d blit"),
            bind_group_layouts: &[Some(&blit_layout)],
            immediate_size: 0,
        });
        let blit = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("view3d blit"),
            layout: Some(&blit_pl),
            vertex: wgpu::VertexState { module: &blit_module, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &blit_module,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState { format: target, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniforms = [0, 1].map(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("view3d uniforms"),
                size: std::mem::size_of::<Uniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("view3d"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("view3d blit"), ..Default::default() });
        Self { layout, surface, blit_layout, blit, uniforms, sampler, blit_sampler, mesh: None, texture: None, target: None }
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, mesh: &Mesh, texture: &Texture) {
        if self.mesh.as_ref().is_none_or(|m| m.0 != mesh.id) {
            let v = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("view3d vertices"),
                contents: bytemuck::cast_slice(&mesh.vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let i = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("view3d indices"),
                contents: bytemuck::cast_slice(&mesh.indices),
                usage: wgpu::BufferUsages::INDEX,
            });
            self.mesh = Some((mesh.id, v, i, mesh.indices.len() as u32));
        }
        if self.texture.as_ref().is_none_or(|t| t.0 != texture.id) {
            let [w, h] = texture.levels[0].resolution();
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("view3d texture"),
                size: wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
                mip_level_count: texture.levels.len() as u32,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            for (k, level) in texture.levels.iter().enumerate() {
                let [lw, lh] = level.resolution();
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: k as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    bytemuck::cast_slice(level.pixels()),
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * lw as u32), rows_per_image: Some(lh as u32) },
                    wgpu::Extent3d { width: lw as u32, height: lh as u32, depth_or_array_layers: 1 },
                );
            }
            let view = tex.create_view(&Default::default());
            let groups = [0, 1].map(|e| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("view3d"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: self.uniforms[e].as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    ],
                })
            });
            self.texture = Some((texture.id, groups));
        }
    }

    /// Draw the uploaded mesh into the target, both eyes for an anaglyph.
    fn draw(&self, encoder: &mut wgpu::CommandEncoder, anaglyph: bool, background: [f64; 4]) {
        let (Some(t), Some((_, vb, ib, count)), Some((_, groups))) = (&self.target, &self.mesh, &self.texture) else { return };
        let [r, g, b, a] = background;
        let passes: &[(usize, usize)] = if anaglyph { &[(1, 0), (2, 1)] } else { &[(0, 0)] };
        for (k, &(pipeline, eye)) in passes.iter().enumerate() {
            let first = k == 0;
            let last = k + 1 == passes.len();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("view3d"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.msaa,
                    depth_slice: None,
                    resolve_target: last.then_some(&t.resolved),
                    ops: wgpu::Operations {
                        load: if first { wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }) } else { wgpu::LoadOp::Load },
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.surface[pipeline]);
            pass.set_bind_group(0, &groups[eye], &[]);
            pass.set_vertex_buffer(0, vb.slice(..));
            pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..*count, 0, 0..1);
        }
    }

    fn target(&mut self, device: &wgpu::Device, size: [u32; 2]) -> &Target {
        if self.target.as_ref().is_none_or(|t| t.size != size) {
            let texture = |label, format, samples, usage| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
            };
            let make = |label, format, samples, usage| texture(label, format, samples, usage).create_view(&Default::default());
            let msaa = make("view3d msaa", wgpu::TextureFormat::Rgba8Unorm, MSAA, wgpu::TextureUsages::RENDER_ATTACHMENT);
            let resolved_texture = texture(
                "view3d resolved",
                wgpu::TextureFormat::Rgba8Unorm,
                1,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            );
            let resolved = resolved_texture.create_view(&Default::default());
            let depth = make("view3d depth", wgpu::TextureFormat::Depth32Float, MSAA, wgpu::TextureUsages::RENDER_ATTACHMENT);
            let blit = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("view3d blit"),
                layout: &self.blit_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&resolved) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_sampler) },
                ],
            });
            self.target = Some(Target { size, msaa, resolved_texture, resolved, depth, blit });
        }
        self.target.as_ref().unwrap()
    }
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

impl CallbackTrait for Paint {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen: &ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if resources.get::<Gpu>().is_none() {
            resources.insert(Gpu::new(device, self.target));
        }
        let gpu: &mut Gpu = resources.get_mut().unwrap();
        gpu.upload(device, queue, &self.mesh, &self.texture);
        for (buf, u) in gpu.uniforms.iter().zip(&self.uniforms) {
            queue.write_buffer(buf, 0, bytemuck::bytes_of(u));
        }
        let ppp = screen.pixels_per_point;
        let px = |a: f32, b: f32| ((b * ppp).round() - (a * ppp).round()).max(1.0) as u32;
        let size = [px(self.rect.min.x, self.rect.max.x), px(self.rect.min.y, self.rect.max.y)];
        gpu.target(device, size);
        gpu.draw(encoder, self.anaglyph, self.background);
        Vec::new()
    }

    fn paint(&self, _info: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, resources: &CallbackResources) {
        let Some(gpu) = resources.get::<Gpu>() else { return };
        let Some(t) = &gpu.target else { return };
        pass.set_pipeline(&gpu.blit);
        pass.set_bind_group(0, &t.blit, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ramp from near on the left to far on the right, `w × h` grid points.
    fn ramp(w: usize, h: usize) -> Mesh {
        let depth = (0..w * h).map(|i| (i % w) as f32 / (w - 1) as f32 * 4.0).collect();
        let r = Relief { depth, w, h, frames: 5, area: Area { x1: 0, y1: 0, x2: 2 * w as i32, y2: 2 * h as i32 }, near_first: true };
        Mesh::new(1, &r, 2 * w)
    }

    #[test]
    fn model_follows_the_shader() {
        let m = model(&ramp(5, 3), [1.0, 1.0, 0.0, 0.0], 0.3, false);
        assert_eq!((m.positions.len(), m.indices.len()), (15, 4 * 2 * 6));
        // corners: left edge nearest, right edge farthest, y up, height over width 0.6
        assert_eq!(m.positions[0], [-0.5, 0.3, 0.15]);
        let last = m.positions[14];
        assert!((last[0] - 0.5).abs() < 1e-6 && (last[1] + 0.3).abs() < 1e-6 && (last[2] + 0.15).abs() < 1e-6, "{last:?}");
        // the surface falls away to the right, so normals lean right, and triangles face them
        for (t, n) in m.indices.chunks(3).zip(m.indices.chunks(3).map(|t| m.normals[t[0] as usize])) {
            let [a, b, c] = [0, 1, 2].map(|k| m.positions[t[k] as usize]);
            let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
            let face = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
            assert!(face[0] * n[0] + face[1] * n[1] + face[2] * n[2] > 0.0);
            assert!(n[0] > 0.0);
        }
        assert_eq!((m.uvs[0], m.uvs[14]), ([0.0, 0.0], [1.0, 1.0]));
    }

    #[test]
    fn model_grid_keeps_the_edges() {
        let m = model(&ramp(GLB_SIDE + 3, 4), [1.0; 4], 0.3, true);
        // every second column and the last one
        let cols = GLB_SIDE.div_ceil(2) + 2;
        assert_eq!(m.positions.len(), cols * 3);
        assert_eq!(m.positions[cols - 1][0], 0.5);
        // swapped: the left edge is now the far one
        assert!(m.positions[0][2] < 0.0);
    }

    #[test]
    fn saved_view_keeps_the_aspect() {
        assert_eq!(save_size(1.5, 8192), [3000, 2000]);
        assert_eq!(save_size(0.5, 8192), [1500, 3000]);
        assert_eq!(save_size(2.0, 2048), [2048, 1024]);
    }
}
