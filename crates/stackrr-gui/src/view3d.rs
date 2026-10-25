//! 3D tab: stack's relief as a textured surface to turn with mouse. Option to display as red-cyan
//! anaglyph. The relief is rendered from preview frames (`stackrr_core::relief`), the texture from
//! the shown result.

use crate::app::App;
use crate::jobs::Cancel;
use crate::outputs::{Output, Shown};
use crate::theme;
use crate::viewer::{self, Layer};
use eframe::egui::{self, ColorImage, MouseWheelSource, PointerButton, Rect, RichText, Sense, Ui, Vec2, vec2};
use eframe::egui_wgpu::{self, CallbackResources, CallbackTrait, ScreenDescriptor};
use eframe::wgpu::{self, util::DeviceExt};
use stackrr_core::relief::Relief;
use stackrr_core::{Limits, Rect as Area};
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
        Self { id, vertices, indices, frames: r.frames, aspect, area: r.area, preview_w, near_first: r.near_first }
    }
}

/// The shown result's levels from the largest that fits [`TEXTURE_SIDE`] down, as mip levels.
pub struct Texture {
    id: u64,
    levels: Vec<ColorImage>,
}

impl Texture {
    fn new(id: u64, levels: &[ColorImage]) -> Option<Self> {
        let first = levels.iter().position(|l| l.size[0].max(l.size[1]) <= TEXTURE_SIDE)?;
        let [w, h] = levels[first].size;
        let levels =
            levels[first..].iter().enumerate().take_while(|(i, l)| l.size == [(w >> i).max(1), (h >> i).max(1)]).map(|(_, l)| l.clone()).collect();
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
        }
    }
}

impl View3d {
    pub fn new(target: Option<wgpu::TextureFormat>) -> Self {
        Self { target, ..Default::default() }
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
        Shown::Output(_) => app.shown_output().and_then(Output::done).map(|d| (&d.layer, d.result.levels.as_slice())),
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
        let (scroll, zoom, source) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.scroll_source()));
        if zoom != 1.0 {
            v.zoom_by(zoom);
        } else if scroll != Vec2::ZERO {
            if source == Some(MouseWheelSource::Wheel) {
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
    let swap = mesh.near_first == v.swap;
    let camera = Camera { pitch: v.pitch, zoom: v.zoom, pan: v.pan, relief: v.depth as f32 / 100.0 };
    let aspect_view = rect.width() / rect.height().max(1.0);
    let eyes = if v.anaglyph { [1.0, -1.0] } else { [0.0, 0.0] };
    let uniforms = eyes.map(|e| {
        let (mvp, light) = camera.uniforms(v.yaw + rock, e, mesh.aspect, aspect_view);
        Uniforms {
            mvp,
            light,
            shape: [mesh.aspect, camera.relief, if swap { 1.0 } else { 0.0 }, v.shading as f32 / 100.0],
            uv,
            mode: [if v.anaglyph && e > 0.0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
        }
    });
    let bg = theme::CANVAS.to_normalized_gamma_f32();
    let paint = Paint { mesh, texture, uniforms, anaglyph: v.anaglyph, rect, target, background: bg.map(|c| c as f64) };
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
            let near = if m.near_first == v.swap { "last" } else { "first" };
            let t = v.elapsed.map(|e| format!("  |  {:.1} s", e.as_secs_f64())).unwrap_or_default();
            format!("Depth from {} frames  |  {near} frame nearest{t}", m.frames)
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
    ui.add_space(10.0);
    crate::panels::notes(ui, &["Drag or scroll to turn", "Pinch or wheel to zoom", "Right-drag to move", "Double-click to reset"]);
    ui.add_space(6.0);
    // crate::panels::notes(ui, &["Depth comes from the preview frames", "Areas that are never in focus get a guessed depth"]);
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

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, p: &Paint) {
        if self.mesh.as_ref().is_none_or(|m| m.0 != p.mesh.id) {
            let v = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("view3d vertices"),
                contents: bytemuck::cast_slice(&p.mesh.vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let i = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("view3d indices"),
                contents: bytemuck::cast_slice(&p.mesh.indices),
                usage: wgpu::BufferUsages::INDEX,
            });
            self.mesh = Some((p.mesh.id, v, i, p.mesh.indices.len() as u32));
        }
        if self.texture.as_ref().is_none_or(|t| t.0 != p.texture.id) {
            let [w, h] = p.texture.levels[0].size;
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("view3d texture"),
                size: wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
                mip_level_count: p.texture.levels.len() as u32,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            for (k, level) in p.texture.levels.iter().enumerate() {
                let [lw, lh] = level.size;
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: k as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    bytemuck::cast_slice(&level.pixels),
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
            self.texture = Some((p.texture.id, groups));
        }
    }

    fn target(&mut self, device: &wgpu::Device, size: [u32; 2]) -> &Target {
        if self.target.as_ref().is_none_or(|t| t.size != size) {
            let make = |label, format, samples, usage| {
                device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: samples,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            };
            let msaa = make("view3d msaa", wgpu::TextureFormat::Rgba8Unorm, MSAA, wgpu::TextureUsages::RENDER_ATTACHMENT);
            let resolved = make(
                "view3d resolved",
                wgpu::TextureFormat::Rgba8Unorm,
                1,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            );
            let depth = make("view3d depth", wgpu::TextureFormat::Depth32Float, MSAA, wgpu::TextureUsages::RENDER_ATTACHMENT);
            let blit = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("view3d blit"),
                layout: &self.blit_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&resolved) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_sampler) },
                ],
            });
            self.target = Some(Target { size, msaa, resolved, depth, blit });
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
        gpu.upload(device, queue, self);
        for (buf, u) in gpu.uniforms.iter().zip(&self.uniforms) {
            queue.write_buffer(buf, 0, bytemuck::bytes_of(u));
        }
        let ppp = screen.pixels_per_point;
        let px = |a: f32, b: f32| ((b * ppp).round() - (a * ppp).round()).max(1.0) as u32;
        let size = [px(self.rect.min.x, self.rect.max.x), px(self.rect.min.y, self.rect.max.y)];
        gpu.target(device, size);
        let (Some(t), Some((_, vb, ib, count)), Some((_, groups))) = (&gpu.target, &gpu.mesh, &gpu.texture) else { return Vec::new() };
        let [r, g, b, a] = self.background;
        let passes: &[(usize, usize)] = if self.anaglyph { &[(1, 0), (2, 1)] } else { &[(0, 0)] };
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
            pass.set_pipeline(&gpu.surface[pipeline]);
            pass.set_bind_group(0, &groups[eye], &[]);
            pass.set_vertex_buffer(0, vb.slice(..));
            pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..*count, 0, 0..1);
        }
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
