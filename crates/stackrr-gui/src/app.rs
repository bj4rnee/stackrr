use crate::icons::{self, Icon};
use crate::jobs::{Cancel, Jobs, Msg, PreviewResult, RenderJob};
use crate::outputs::{self, Action, Done, LiveCard, Output, OutputState, Shown};
use crate::retouch::{Brush, Edits};
use crate::session::Session;
use crate::settings::{Layout, Prefs, StackSettings};
use crate::theme;
use crate::viewer::{Layer, View};
use eframe::egui::{self, Align, Color32, Frame, Key, KeyboardShortcut, Margin, Modifiers, RichText, TextureHandle, TextureOptions, Ui, vec2};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Stack,
    Retouch,
    Export,
}

pub struct Live {
    pub generation: u64,
    requested: Option<(StackSettings, Vec<usize>, usize)>,
    due: Option<Instant>,
    running: Option<(u64, Cancel)>,
    pub result: Option<LiveResult>,
}

pub struct LiveResult {
    pub result: PreviewResult,
    pub layer: Layer,
    pub depth_layer: Option<Layer>,
    pub thumb: TextureHandle,
}

pub struct Status {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

pub struct App {
    pub prefs: Prefs,
    pub jobs: Jobs,
    pub mode: Mode,
    pub session: Option<Session>,
    sessions: u64,
    pub outputs: Vec<Output>,
    next_output: usize,
    pub shown: Shown,
    pub view: View,
    pub live: Live,
    pub brush: Brush,
    pub show_depth: bool,
    pub show_source_map: bool,
    pub status: Option<Status>,
    pub hover: Option<egui::Pos2>,
    title: Option<String>,
}

fn window_title(s: &Session) -> Option<String> {
    let first = s.sources.first()?.path.parent()?;
    Some(format!("stackrr | {}", first.file_name()?.to_string_lossy()))
}

impl App {
    pub fn new(cc: &eframe::CreationContext, open: Vec<PathBuf>) -> Self {
        theme::install(&cc.egui_ctx);
        let prefs: Prefs = cc.storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)).unwrap_or_default();
        let mut app = Self {
            prefs,
            jobs: Jobs::new(cc.egui_ctx.clone()),
            mode: Mode::Stack,
            session: None,
            sessions: 0,
            outputs: Vec::new(),
            next_output: 1,
            shown: Shown::Live,
            view: View::default(),
            live: Live { generation: 0, requested: None, due: None, running: None, result: None },
            brush: Brush::default(),
            show_depth: false,
            show_source_map: false,
            status: None,
            hover: None,
            title: None,
        };
        if !open.is_empty() {
            app.open(open);
        }
        app
    }

    pub fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some(Status { text: text.into(), error, at: Instant::now() });
    }

    pub fn open(&mut self, paths: Vec<PathBuf>) {
        let files = match stackrr_io::collect_inputs(&paths) {
            Ok(f) => f,
            Err(e) => return self.notify(format!("{e:#}"), true),
        };
        let raw = files.iter().filter(|f| stackrr_io::is_raw_path(f)).count();
        if raw > 0 && raw != files.len() {
            return self.notify("Mixed raw and non-raw files cannot be stacked together", true);
        }
        if let Some(old) = &self.session {
            old.cancel.cancel();
        }
        if let Some(dir) = files[0].parent() {
            self.prefs.last_dir = Some(dir.to_path_buf());
        }
        self.sessions += 1;
        let session = Session::new(self.sessions, files);
        self.jobs.load(session.id, session.files(), self.prefs.preview_side, session.cancel.clone());
        self.title = window_title(&session);
        self.session = Some(session);
        self.live.result = None;
        self.live.requested = None;
        self.shown = Shown::Live;
        self.view.fit = true;
        self.mode = Mode::Stack;
    }

    pub fn open_dialog(&mut self, folder: bool) {
        let mut d = rfd::FileDialog::new();
        if let Some(dir) = &self.prefs.last_dir {
            d = d.set_directory(dir);
        }
        let picked = if folder {
            d.pick_folder().map(|p| vec![p])
        } else {
            let mut exts: Vec<&str> = stackrr_io::load::IMAGE_EXTENSIONS.to_vec();
            exts.extend_from_slice(stackrr_io::load::RAW_EXTENSIONS);
            d.add_filter("Images and raws", &exts).pick_files()
        };
        if let Some(p) = picked.filter(|p| !p.is_empty()) {
            self.open(p);
        }
    }

    pub fn render(&mut self) {
        let Some(s) = &self.session else { return };
        let frames = s.enabled();
        if frames.len() < 2 {
            return self.notify("Select at least two sources", true);
        }
        let settings = self.prefs.stack.clone();
        let files: Vec<PathBuf> = frames.iter().map(|&i| s.sources[i].path.clone()).collect();
        let id = self.next_output;
        self.next_output += 1;
        let cancel = Cancel::default();
        self.jobs.render(RenderJob {
            id,
            files: files.clone(),
            raw: s.raw,
            params: settings.params(),
            hot_pixels: settings.hot_pixels().filter(|_| s.raw),
            icc: s.icc.clone(),
            cancel: cancel.clone(),
        });
        self.outputs.push(Output { id, session: s.id, settings, files, frames, state: OutputState::Queued, saved: false, cancel });
        self.shown = Shown::Output(id);
    }

    pub fn shown_output(&self) -> Option<&Output> {
        match self.shown {
            Shown::Output(id) => self.outputs.iter().find(|o| o.id == id),
            Shown::Live => None,
        }
    }

    fn handle(&mut self, ctx: &egui::Context, msg: Msg) {
        match msg {
            Msg::Loaded { session, index, result } => {
                if let Some(s) = self.session.as_mut().filter(|s| s.id == session) {
                    if let Err(e) = &result {
                        self.status = Some(Status { text: format!("{}: {e}", s.sources[index].name), error: true, at: Instant::now() });
                    }
                    s.install(ctx, index, result);
                    if !s.is_loading() {
                        self.view.fit = true;
                    }
                }
            }
            Msg::Preview { generation, result } => {
                if self.live.running.as_ref().is_some_and(|(g, _)| *g == generation) {
                    self.live.running = None;
                }
                if generation != self.live.generation {
                    return;
                }
                match result {
                    Ok(r) => self.install_preview(ctx, *r),
                    Err(e) => self.notify(format!("Preview failed: {e}"), true),
                }
            }
            Msg::Progress { id, stage, fraction } => {
                if let Some(o) = self.outputs.iter_mut().find(|o| o.id == id)
                    && o.is_active()
                {
                    o.state = OutputState::Running { stage, fraction };
                }
            }
            Msg::Rendered { id, result, elapsed } => {
                let Some(o) = self.outputs.iter_mut().find(|o| o.id == id) else { return };
                o.state = match result {
                    Ok(r) => {
                        let r = *r;
                        let offset = output_offset(&r);
                        let layer = Layer::new(format!("out:{id}"), r.levels.clone(), 1.0, offset);
                        let depth_layer = r.depth_levels.clone().map(|l| {
                            let scale = r.image.w as f32 / l[0].size[0] as f32;
                            Layer::new(format!("depth:{id}"), l, scale, offset)
                        });
                        let thumb = ctx.load_texture(format!("othumb:{id}"), r.thumb.clone(), TextureOptions::LINEAR);
                        let edits = Edits::new(r.image.clone(), r.depth.clone().filter(|d| (d.w, d.h) == (r.image.w, r.image.h)));
                        OutputState::Done(Box::new(Done { result: r, layer, depth_layer, thumb, elapsed, edits, stroke_last: None }))
                    }
                    Err(_) if o.cancel.is_cancelled() => OutputState::Cancelled,
                    Err(e) => OutputState::Failed(e),
                };
            }
            Msg::Aligned { output, frame, result } => {
                let Some(o) = self.outputs.iter_mut().find(|o| o.id == output) else { return };
                let Some(d) = o.done_mut() else { return };
                match result {
                    Ok(a) => {
                        let offset = d.layer.offset;
                        d.edits.source_layers.insert(frame, Layer::new(format!("aligned:{output}:{frame}"), a.levels, 1.0, offset));
                        d.edits.sources.insert(frame, std::sync::Arc::new(a.image));
                    }
                    Err(e) => self.notify(format!("Aligning the source failed: {e}"), true),
                }
            }
            Msg::Full { session, index, result } => {
                if let Some(s) = self.session.as_mut().filter(|s| s.id == session) {
                    match result {
                        Ok(levels) if index == s.selected => s.install_full(index, levels),
                        Ok(_) => s.forget_full(index),
                        Err(e) => self.status = Some(Status { text: format!("{}: {e}", s.sources[index].name), error: true, at: Instant::now() }),
                    }
                }
            }
            Msg::Saved { output, result } => match result {
                Ok(p) => {
                    if let Some(o) = self.outputs.iter_mut().find(|o| Some(o.id) == output) {
                        o.saved = true;
                    }
                    self.notify(format!("Saved {}", p.display()), false);
                }
                Err(e) => self.notify(format!("Saving failed: {e}"), true),
            },
        }
    }

    fn install_preview(&mut self, ctx: &egui::Context, r: PreviewResult) {
        let Some(s) = &self.session else { return };
        let Some(full) = s.full_size() else { return };
        let scale = full.0 as f32 / s.preview_frames().first().map(|f| f.image.w).unwrap_or(full.0) as f32;
        let offset = r.crop.filter(|_| self.prefs.stack.auto_crop).map(|c| vec2(c.x1 as f32, c.y1 as f32) * scale).unwrap_or(egui::Vec2::ZERO);
        let layer = Layer::new(format!("live:{}", self.live.generation), r.levels.clone(), scale, offset);
        let depth_layer = r.depth_levels.clone().map(|l| {
            let ds = scale * r.image.w as f32 / l[0].size[0] as f32;
            Layer::new(format!("livedepth:{}", self.live.generation), l, ds, offset)
        });
        let thumb = ctx.load_texture("live-thumb", crate::display::level_at_most(&r.levels, 320).clone(), TextureOptions::LINEAR);
        self.live.result = Some(LiveResult { result: r, layer, depth_layer, thumb });
    }

    fn schedule_live(&mut self, ctx: &egui::Context) {
        let Some(s) = &self.session else { return };
        if !self.prefs.live || s.is_loading() {
            return;
        }
        let key = (self.prefs.stack.clone(), s.enabled(), self.prefs.preview_side);
        if self.live.requested.as_ref() != Some(&key) {
            if self.live.requested.is_some() && self.mode == Mode::Stack {
                self.shown = Shown::Live;
            }
            self.live.requested = Some(key);
            self.live.generation += 1;
            self.live.due = Some(Instant::now() + Duration::from_millis(90));
        }
        let Some(due) = self.live.due else { return };
        let now = Instant::now();
        if now < due {
            ctx.request_repaint_after(due - now);
            return;
        }
        self.live.due = None;
        let frames = s.preview_frames();
        if frames.len() < 2 {
            self.live.result = None;
            return;
        }
        if let Some((_, c)) = self.live.running.take() {
            c.cancel();
        }
        let cancel = Cancel::default();
        let mut params = self.prefs.stack.params();
        params.depth_map = true;
        self.jobs.preview(self.live.generation, frames, params, s.display.clone(), cancel.clone());
        self.live.running = Some((self.live.generation, cancel));
    }

    pub fn live_busy(&self) -> bool {
        self.live.running.is_some() || self.live.due.is_some()
    }

    fn shortcuts(&mut self, ui: &mut Ui) {
        let cmd = |k| KeyboardShortcut::new(Modifiers::COMMAND, k);
        let shift_cmd = |k| KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, k);
        if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::O))) {
            self.open_dialog(true);
        }
        if ui.input_mut(|i| i.consume_shortcut(&shift_cmd(Key::O))) {
            self.open_dialog(false);
        }
        if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::R)) || i.consume_shortcut(&cmd(Key::Enter))) {
            self.render();
        }
        if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::S)))
            && let Shown::Output(id) = self.shown
        {
            crate::panels::save_dialog(self, id);
        }
        if ui.memory(|m| m.focused().is_some()) {
            return;
        }
        let (prev, next, depth) = ui.input(|i| {
            (
                i.key_pressed(Key::PageUp) || i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::PageDown) || i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::D),
            )
        });
        if let Some(s) = &mut self.session {
            if prev {
                s.step(-1);
            }
            if next {
                s.step(1);
            }
        }
        if depth {
            self.show_depth = !self.show_depth;
        }
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.add_space(4.0);
            ui.label(RichText::new("stackrr").strong().size(15.0).color(theme::TEXT));
            ui.add_space(10.0);
            if icons::button(ui, Icon::FolderOpen, "Open a folder (⌘O)").clicked() {
                self.open_dialog(true);
            }
            if icons::button(ui, Icon::ImagePlus, "Open images (⇧⌘O)").clicked() {
                self.open_dialog(false);
            }
            ui.add_space(6.0);
            let can_render = self.session.as_ref().is_some_and(|s| s.enabled().len() >= 2 && !s.is_loading());
            let render = egui::Button::new(RichText::new(icons::with_label(Icon::Play, "Render")).color(Color32::WHITE))
                .fill(theme::ACCENT)
                .min_size(vec2(84.0, 28.0));
            if ui.add_enabled(can_render, render).on_hover_text("Stack at full resolution (⌘R)").clicked() {
                self.render();
            }

            let width = 300.0;
            let x = ui.max_rect().center().x - width / 2.0;
            if ui.cursor().min.x < x {
                ui.add_space(x - ui.cursor().min.x);
            }
            Frame::new().fill(theme::CANVAS).corner_radius(8.0).inner_margin(Margin::same(3)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (mode, icon, label) in
                    [(Mode::Stack, Icon::Layers, "Stack"), (Mode::Retouch, Icon::Brush, "Retouch"), (Mode::Export, Icon::Download, "Export")]
                {
                    let selected = self.mode == mode;
                    let text = RichText::new(icons::with_label(icon, label)).color(if selected { theme::TEXT } else { theme::TEXT_DIM });
                    let b = egui::Button::selectable(selected, text).min_size(vec2(94.0, 26.0)).corner_radius(6.0);
                    if ui.add(b).clicked() {
                        self.mode = mode;
                    }
                }
            });

            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(4.0);
                let help = icons::button(ui, Icon::Keyboard, "Keyboard shortcuts");
                egui::Popup::menu(&help).show(shortcut_help);
                let prefs = icons::button(ui, Icon::Settings, "Preferences");
                egui::Popup::menu(&prefs).show(|ui| {
                    ui.set_min_width(220.0);
                    crate::panels::check_row(ui, &mut self.prefs.live, "Live preview");
                    crate::panels::check_row(ui, &mut self.prefs.show_legacy, "Show Method B legacy");
                    ui.separator();
                    ui.label(RichText::new(format!("stackrr {}", env!("CARGO_PKG_VERSION"))).size(12.0).color(theme::TEXT_DIM));
                });
                ui.add_space(6.0);
                for (layout, icon, tip) in [
                    (Layout::Stacked, Icon::Rows2, "Source above result"),
                    (Layout::SideBySide, Icon::Columns2, "Source beside result"),
                    (Layout::Single, Icon::Square, "Result only"),
                ] {
                    if icons::toggle(ui, self.prefs.layout == layout, icon, tip).clicked() {
                        self.prefs.layout = layout;
                        self.view.fit = true;
                    }
                }
                ui.add_space(6.0);
                if icons::toggle(ui, self.show_depth, Icon::Mountain, "Show the depth map (D)").clicked() {
                    self.show_depth = !self.show_depth;
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.add_space(4.0);
            let info = self.status_text();
            ui.label(RichText::new(info).size(12.0).color(theme::TEXT_DIM));
            if let Some(st) = &self.status
                && st.at.elapsed() < Duration::from_secs(8)
            {
                ui.add_space(12.0);
                let color = if st.error { theme::ERROR } else { theme::SUCCESS };
                ui.label(RichText::new(&st.text).size(12.0).color(color));
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(4.0);
                if icons::small_button(ui, Icon::Scan, "Actual pixels (double-click)").clicked() {
                    self.view.fit = false;
                    self.view.zoom = 1.0 / ui.pixels_per_point();
                }
                if icons::small_button(ui, Icon::Maximize, "Fit to window").clicked() {
                    self.view.fit = true;
                }
                if icons::small_button(ui, Icon::ZoomIn, "Zoom in").clicked() {
                    self.view.zoom = (self.view.zoom * 1.25).min(32.0);
                    self.view.fit = false;
                }
                let pct = self.view.zoom * ui.pixels_per_point() * 100.0;
                ui.label(RichText::new(format!("{pct:.0} %")).size(12.0).monospace().color(theme::TEXT));
                if icons::small_button(ui, Icon::ZoomOut, "Zoom out").clicked() {
                    self.view.zoom = (self.view.zoom / 1.25).max(0.01);
                    self.view.fit = false;
                }
            });
        });
    }

    fn status_text(&self) -> String {
        let Some(s) = &self.session else { return "Open a folder of focus-bracketed images or raws to begin".into() };
        let mut parts = Vec::new();
        if s.is_loading() {
            parts.push(format!("Loading {} of {}", s.loaded(), s.sources.len()));
        } else {
            parts.push(format!("{} sources, {} enabled", s.sources.len(), s.enabled().len()));
        }
        if let Some((w, h)) = s.full_size() {
            parts.push(format!("{w} × {h}"));
        }
        if s.raw {
            parts.push("raw (CFA)".into());
        }
        match self.shown {
            Shown::Live => {
                if let Some(l) = &self.live.result {
                    parts.push(format!("preview {} in {:.2} s", self.prefs.stack.label(), l.result.elapsed.as_secs_f64()));
                }
            }
            Shown::Output(_) => {
                if let Some(d) = self.shown_output().and_then(Output::done) {
                    parts.push(format!("output {} × {} in {:.1} s", d.result.image.w, d.result.image.h, d.elapsed.as_secs_f64()));
                }
            }
        }
        if let Some(p) = self.hover {
            parts.push(format!("{:.0}, {:.0}", p.x, p.y));
        }
        parts.join("  |  ")
    }

    fn outputs_strip(&mut self, ui: &mut Ui) {
        if self.session.is_none() && self.outputs.is_empty() {
            return;
        }
        let live = self.session.as_ref().map(|_| LiveCard {
            thumb: self.live.result.as_ref().map(|l| &l.thumb),
            busy: self.live_busy(),
            label: self.prefs.stack.label(),
            warnings: self.live.result.as_ref().map(|r| r.result.warnings.iter().map(outputs::warning_text).collect()).unwrap_or_default(),
        });
        match outputs::strip(ui, &self.outputs, self.shown, live) {
            Some(Action::Show(s)) => {
                self.shown = s;
            }
            Some(Action::Save(id)) => crate::panels::save_dialog(self, id),
            Some(Action::Remove(id)) => {
                if let Some(o) = self.outputs.iter().find(|o| o.id == id) {
                    o.cancel.cancel();
                }
                self.outputs.retain(|o| o.id != id);
                if self.shown == Shown::Output(id) {
                    self.shown = Shown::Live;
                }
            }
            Some(Action::Cancel(id)) => {
                if let Some(o) = self.outputs.iter().find(|o| o.id == id) {
                    o.cancel.cancel();
                }
            }
            Some(Action::RemoveAll) => {
                for o in &self.outputs {
                    o.cancel.cancel();
                }
                self.outputs.clear();
                self.shown = Shown::Live;
            }
            None => {}
        }
    }

    fn dropped_files(&mut self, ui: &Ui) {
        let dropped: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            self.open(dropped);
        }
    }
}

fn shortcut_help(ui: &mut Ui) {
    ui.set_min_width(300.0);
    let rows = [
        ("⌘O", "Open a folder"),
        ("⇧⌘O", "Open images"),
        ("⌘R", "Render"),
        ("⌘S", "Save the selected output"),
        ("↑ ↓ | Page Up/Down", "Previous or next source"),
        ("D", "Depth map"),
        ("Double-click", "Fit or actual pixels"),
        ("Wheel | pinch", "Zoom"),
        ("Trackpad | right drag", "Pan"),
        ("[ ]", "Brush size"),
        ("F9", "Pick the sharpest frame under the cursor"),
        ("⌥-click", "Clone source"),
        ("⌘Z | ⇧⌘Z", "Undo or redo a stroke"),
    ];
    egui::Grid::new("shortcuts").num_columns(2).spacing(vec2(16.0, 6.0)).show(ui, |ui| {
        for (keys, what) in rows {
            ui.label(RichText::new(keys).monospace().color(theme::TEXT));
            ui.label(RichText::new(what).color(theme::TEXT_DIM));
            ui.end_row();
        }
    });
}

/// Canvas offset of a rendered output.
fn output_offset(r: &crate::jobs::Rendered) -> egui::Vec2 {
    r.crop.map(|c| vec2(c.x1 as f32, c.y1 as f32)).unwrap_or(egui::Vec2::ZERO)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        for msg in self.jobs.poll() {
            self.handle(&ctx, msg);
        }
        self.dropped_files(ui);
        if let Some(t) = self.title.take() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(t));
        }
        self.shortcuts(ui);
        self.schedule_live(&ctx);

        let bar = Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(8, 6));
        egui::Panel::top("top").frame(bar).exact_size(44.0).show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("status").frame(bar).exact_size(30.0).show(ui, |ui| self.status_bar(ui));
        if self.session.is_some() || !self.outputs.is_empty() {
            let strip = Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(10, 8));
            egui::Panel::bottom("outputs").frame(strip).exact_size(118.0).show(ui, |ui| self.outputs_strip(ui));
        }
        let side = Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(12, 10));
        egui::Panel::right("side")
            .frame(side)
            .resizable(true)
            .default_size(320.0)
            .size_range(280.0..=480.0)
            .show(ui, |ui| crate::panels::side(self, ui));
        egui::CentralPanel::no_frame().show(ui, |ui| crate::canvas::show(self, ui));
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.prefs);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::CANVAS.to_normalized_gamma_f32()
    }
}
