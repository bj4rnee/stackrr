use crate::assembly::Assembly;
use crate::dialogs::{Dialogs, Purpose, Request};
use crate::icons::{self, Icon};
use crate::jobs::{Cancel, Jobs, Msg, PreviewResult, RenderJob, SaveProgress, Saving};
use crate::keys::KeyText;
use crate::menu::{Command, Entry, MENUS};
use crate::outputs::{self, Action, Done, Output, OutputState, Shown, StackCard};
use crate::raw_edit::RawEdit;
use crate::retouch::{Brush, Edits, StrokeRecord};
use crate::session::{Session, Source, SourceState};
use crate::settings::{Layout, Prefs, SortOrder, StackSettings};
use crate::theme;
use crate::update::Update;
use crate::view3d::View3d;
use crate::viewer::{Layer, View};
use eframe::egui::{self, Align, Frame, Key, KeyboardShortcut, Margin, RichText, TextureHandle, TextureOptions, Ui, vec2};
use stackrr_app::project::{Project, ProjectOutput, ProjectSource};
use stackrr_core::depth::frame_code;
use stackrr_core::{Stage, Transform};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Stack,
    Retouch,
    Export,
    View3d,
}

pub struct Live {
    pub generation: u64,
    requested: Option<(StackSettings, Vec<usize>, usize)>,
    due: Option<Instant>,
    running: Option<(u64, Cancel)>,
    pub result: Option<LiveResult>,
    /// Why preview of current request failed
    pub error: Option<String>,
}

impl LiveResult {
    pub fn keys(&self) -> &[usize] {
        &self.keys
    }
}

impl Live {
    /// The render animation for the sources `keys`, from the live preview of the same sources.
    /// Its settings may differ, the animation only needs the order and detail of the frames.
    fn assembly(&self, keys: &[usize]) -> Option<Assembly> {
        let l = self.result.as_ref().filter(|l| l.keys == keys)?;
        Assembly::new(Arc::new(l.result.levels[0].clone()), l.result.depth.as_ref()?, keys.len(), l.layer.scale, l.layer.offset)
    }
}

pub struct LiveResult {
    /// Generation of the request this result answers.
    pub generation: u64,
    /// Sources the preview was stacked from.
    keys: Vec<usize>,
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
    pub dialogs: Dialogs,
    pub mode: Mode,
    /// Active stack, the one with its previews loaded.
    pub session: Option<Session>,
    /// Other open stacks.
    pub parked: Vec<Session>,
    sessions: u64,
    pub outputs: Vec<Output>,
    next_output: usize,
    pub shown: Shown,
    pub view: View,
    pub live: Live,
    pub brush: Brush,
    pub show_depth: bool,
    pub show_source_map: bool,
    shortcut_list: crate::shortcuts::Shortcuts,
    /// A text field has the keyboard: shortcuts it also uses (like modifier + Z or A) go to the field.
    text_editing: bool,
    pub view3d: View3d,
    #[cfg(not(target_os = "macos"))]
    about: crate::about::About,
    pub status: Option<Status>,
    update: Option<Update>,
    pub hover: Option<egui::Pos2>,
    saving: Vec<Saving>,
    saves: usize,
    /// Quitting asked for while saves were running or retouching unsaved: `Some(true)` once
    /// confirmed.
    quit: Option<bool>,
    /// Outputs to remove once confirmed (unsaved changes), with the stack to close.
    removing: Option<(Vec<usize>, Option<u64>)>,
    /// Output whose strokes are removed once confirmed.
    pub reverting: Option<usize>,
    /// A message that stays until it is dismissed: title and text.
    pub alert: Option<(String, String)>,
    title: Option<String>,
    #[cfg(target_os = "macos")]
    native_menu: Option<crate::menubar::NativeMenu>,
}

fn window_title(s: &Session) -> Option<String> {
    let first = s.sources.first()?.path.parent()?;
    Some(format!("stackrr  |  {}", first.file_name()?.to_string_lossy()))
}

impl App {
    pub fn new(cc: &eframe::CreationContext, open: Vec<PathBuf>) -> Self {
        theme::install(&cc.egui_ctx);
        #[cfg(windows)]
        crate::windows_events::listen(cc);
        // Cmd+Plus, Cmd+Minus and Cmd+0 zoom the image. egui would also scale the interface.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let prefs: Prefs = cc.storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)).unwrap_or_default();
        let jobs = Jobs::new(cc.egui_ctx.clone(), prefs.decoder());
        let mut app = Self {
            prefs,
            jobs,
            dialogs: Dialogs::default(),
            mode: Mode::Stack,
            session: None,
            parked: Vec::new(),
            sessions: 0,
            outputs: Vec::new(),
            next_output: 1,
            shown: Shown::Live,
            view: View::default(),
            live: Live { generation: 0, requested: None, due: None, running: None, result: None, error: None },
            brush: Brush::default(),
            show_depth: false,
            show_source_map: false,
            shortcut_list: Default::default(),
            text_editing: false,
            view3d: View3d::new(cc.wgpu_render_state.clone()),
            #[cfg(not(target_os = "macos"))]
            about: Default::default(),
            status: None,
            update: None,
            hover: None,
            saving: Vec::new(),
            saves: 0,
            quit: None,
            removing: None,
            reverting: None,
            alert: None,
            title: None,
            #[cfg(target_os = "macos")]
            native_menu: None,
        };
        if !open.is_empty() {
            app.open(open);
        }
        app
    }

    pub fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some(Status { text: text.into(), error, at: Instant::now() });
    }

    /// The animation of output `id` written to `path` as if chosen in the save dialog, for UI tests.
    #[doc(hidden)]
    pub fn save_animation(&mut self, id: usize, path: PathBuf) {
        crate::panels::save_frames(self, id, None, Some(path));
    }

    /// 3D view written to `path` as if chosen in the save dialog: a model for `.glb`, else PNG.
    /// For UI tests.
    #[doc(hidden)]
    pub fn save_view3d(&mut self, path: PathBuf) {
        if path.extension().is_some_and(|e| e == "glb") {
            crate::view3d::save_glb(self, path);
        } else {
            crate::view3d::save_png(self, path);
        }
    }

    /// Write `target` in the background, shown in the status bar until done. `output` is marked
    /// saved when it succeeds.
    pub fn save(&mut self, output: Option<usize>, target: &Path, f: impl FnOnce(&SaveProgress) -> anyhow::Result<PathBuf> + Send + 'static) {
        self.saves += 1;
        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let saving = self.jobs.save(self.saves, name, output, f);
        self.saving.push(saving);
    }

    pub fn open(&mut self, paths: Vec<PathBuf>) {
        if let [p] = paths.as_slice()
            && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(stackrr_app::project::EXTENSION))
        {
            return self.open_project(p.clone());
        }
        let Some(files) = self.stack_files(&paths) else { return };
        self.mode = Mode::Stack;
        // a stack opened again comes back as it was left
        match self.session.iter().chain(&self.parked).find(|s| s.has_files(&files)) {
            Some(s) => self.show_stack(s.id),
            None => self.add_stack(files),
        }
    }

    /// The files of a stack from opened `paths`, or `None` after saying why they can't be stacked.
    fn stack_files(&mut self, paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
        let files = match stackrr_io::collect_inputs(paths) {
            Ok(f) => f,
            Err(e) => {
                self.notify(format!("{e:#}"), true);
                return None;
            }
        };
        let raw = files.iter().filter(|f| stackrr_io::is_raw_path(f)).count();
        if raw > 0 && raw != files.len() {
            self.notify("Raws and other images can't be mixed in one stack", true);
            return None;
        }
        if raw > 0 && stackrr_raw::linear_dngs(&files).is_err() {
            self.notify("Linear DNGs and other raws can't be mixed in one stack", true);
            return None;
        }
        Some(files)
    }

    /// Add a stack of `files` with the current settings and make it the active one.
    fn add_stack(&mut self, files: Vec<PathBuf>) {
        if let Some(dir) = files[0].parent() {
            self.prefs.last_dir = Some(dir.to_path_buf());
        }
        self.sessions += 1;
        let session = Session::new(self.sessions, files, self.prefs.sort, self.prefs.stack.clone());
        self.enter(session);
        self.mode = Mode::Stack;
    }

    /// Make `s` the active stack: load its previews and use its settings.
    fn enter(&mut self, mut s: Session) {
        self.park();
        s.reload();
        let look = s.loaded_once.then_some(s.look);
        self.jobs.load(s.id, s.load, s.files_by_key(), self.prefs.preview_side, look, s.cancel.clone());
        self.prefs.stack = s.settings.clone();
        self.title = window_title(&s);
        self.session = Some(s);
        self.reset_live();
        self.shown = Shown::Live;
        self.view.fit = true;
    }

    /// Move the active stack to the parked ones. Previews and finished renders are freed,
    /// settings, transforms and strokes stay.
    fn park(&mut self) {
        let Some(mut s) = self.session.take() else { return };
        s.settings = self.prefs.stack.clone();
        let previews = s.unload();
        let renders: Vec<OutputState> = self.outputs.iter_mut().filter(|o| o.session == s.id).filter_map(Output::unload).collect();
        crate::jobs::free_later((previews, renders));
        self.parked.push(s);
        self.reset_live();
    }

    /// Forget the live preview. Cancels a running one and drops its late result.
    fn reset_live(&mut self) {
        if let Some((_, c)) = self.live.running.take() {
            c.cancel();
        }
        self.live.generation += 1;
        self.live.due = None;
        self.live.requested = None;
        if let Some(r) = self.live.result.take() {
            crate::jobs::free_later(r);
        }
        self.live.error = None;
    }

    /// Make the stack `id` active and show its live preview.
    pub fn show_stack(&mut self, id: u64) {
        if self.session.as_ref().is_none_or(|s| s.id != id)
            && let Some(i) = self.parked.iter().position(|s| s.id == id)
        {
            let s = self.parked.remove(i);
            self.enter(s);
        }
        self.shown = Shown::Live;
    }

    /// Show live preview or output, making the output's stack active. Unloaded outputs render again.
    pub fn show(&mut self, shown: Shown) {
        if let Shown::Output(id) = shown {
            let Some(o) = self.outputs.iter_mut().find(|o| o.id == id) else { return };
            if matches!(o.state, OutputState::Unloaded) {
                o.state = OutputState::Waiting;
            }
            let stack = o.session;
            self.show_stack(stack);
        }
        self.shown = shown;
        self.submit_waiting();
    }

    /// Load the previews again after the preview size changed. Outputs keep their sources.
    pub fn reload_previews(&mut self) {
        let Some(s) = &mut self.session else { return };
        s.reload();
        let look = s.loaded_once.then_some(s.look);
        self.jobs.load(s.id, s.load, s.files_by_key(), self.prefs.preview_side, look, s.cancel.clone());
    }

    /// Read raws as the preferences say and try the sources again that couldn't be read.
    pub fn update_decoder(&mut self) {
        self.jobs.decoder.close();
        self.jobs.decoder = self.prefs.decoder();
        for o in self.outputs.iter_mut().filter(|o| o.reproducible() && matches!(o.state, OutputState::Failed(_))) {
            o.state = OutputState::Unloaded;
        }
        // the look is the first source, which may not have been read
        self.parked.iter_mut().for_each(|s| s.loaded_once = false);
        let Some(s) = self.session.as_mut().filter(|s| s.sources.iter().any(|x| x.ready().is_none())) else { return };
        s.loaded_once = false;
        self.reset_live();
        self.reload_previews();
        self.show(self.shown);
    }

    pub fn open_dialog(&mut self, folder: bool) {
        self.dialogs.request(Request::open(if folder { Purpose::OpenFolder } else { Purpose::OpenImages }));
    }

    fn dialog_done(&mut self, purpose: Purpose, paths: Vec<PathBuf>) {
        match purpose {
            Purpose::OpenFolder | Purpose::OpenImages => self.open(paths),
            Purpose::OpenProject => self.open_project(paths[0].clone()),
            Purpose::SaveProject => self.save_project(paths[0].clone()),
            Purpose::SaveOutput(id) => crate::panels::save_output(self, id, paths[0].clone()),
            Purpose::SaveDepth(id) => crate::panels::save_depth(self, id, paths[0].clone()),
            Purpose::SaveTransforms(id) => crate::panels::save_transforms(self, id, paths[0].clone()),
            Purpose::SaveLayers(id) => crate::panels::save_frames(self, id, Some(paths[0].clone()), None),
            Purpose::SaveAnimation(id) => crate::panels::save_frames(self, id, None, Some(paths[0].clone())),
            Purpose::SaveView => crate::view3d::save_png(self, paths[0].clone()),
            Purpose::SaveModel => crate::view3d::save_glb(self, paths[0].clone()),
            Purpose::LocateConverter => {
                self.prefs.adobe_path = Some(paths[0].clone());
                self.update_decoder();
            }
        }
    }

    pub fn render(&mut self) {
        let Some(s) = &self.session else { return };
        if s.enabled().len() < 2 {
            return self.notify("Select at least two input frames", true);
        }
        let keys = s.enabled_keys();
        if let Some(id) = self.add_output(self.prefs.stack.clone(), keys, None, Vec::new()) {
            self.shown = Shown::Output(id);
            self.submit_waiting();
        }
    }

    /// Add an output of the active stack's sources `keys`, rendered once the sources are known.
    /// Transforms and strokes of an earlier render reproduce it.
    fn add_output(
        &mut self,
        settings: StackSettings,
        keys: Vec<usize>,
        transforms: Option<Vec<Transform>>,
        strokes: Vec<StrokeRecord>,
    ) -> Option<usize> {
        let s = self.session.as_mut()?;
        let files: Vec<PathBuf> = keys.iter().filter_map(|&k| s.position(k)).map(|i| s.sources[i].path.clone()).collect();
        if files.len() != keys.len() || files.len() < 2 {
            return None;
        }
        let id = self.next_output;
        self.next_output += 1;
        s.outputs += 1;
        self.outputs.push(Output {
            id,
            session: s.id,
            number: s.outputs,
            settings,
            files,
            frames: keys,
            state: OutputState::Waiting,
            saved: false,
            cancel: Cancel::default(),
            assembly: None,
            restore: Some(strokes).filter(|s| !s.is_empty()),
            transforms,
            thumb: None,
        });
        Some(id)
    }

    /// Queue renders of active stack's waiting outputs once its sources are known.
    /// Outputs of checked frames also wait for the live preview, which the render animation needs.
    fn submit_waiting(&mut self) {
        let Some(s) = self.session.as_ref().filter(|s| s.loaded_once) else { return };
        let live = self.prefs.live && self.live.error.is_none();
        let preview = self.live.result.as_ref().map(|l| l.keys.as_slice());
        let checked: Vec<usize> = s.sources.iter().filter(|x| x.checked()).map(|x| x.key).collect();
        for o in self.outputs.iter_mut().filter(|o| o.session == s.id && matches!(o.state, OutputState::Waiting)) {
            if live && checked == o.frames && preview != Some(o.frames.as_slice()) {
                continue;
            }
            o.cancel = Cancel::default();
            o.assembly = self.live.assembly(&o.frames);
            let mut params = o.settings.params();
            params.transforms = o.transforms.clone().filter(|t| !t.is_empty());
            self.jobs.render(RenderJob {
                id: o.id,
                files: o.files.clone(),
                raw: s.raw,
                look: s.look,
                params,
                hot_pixels: o.settings.hot_pixels && s.raw,
                raw_merge: o.settings.raw_merge(),
                icc: s.icc.clone(),
                decoder: self.jobs.decoder.clone(),
                cancel: o.cancel.clone(),
            });
            o.state = OutputState::Queued;
        }
    }

    /// Save the active stack as a project: sources, settings and every output that renders again.
    pub fn save_project(&mut self, path: PathBuf) {
        let Some(s) = &self.session else { return };
        let mut outputs = Vec::new();
        let mut saved = Vec::new();
        for o in self.outputs.iter().filter(|o| o.session == s.id) {
            // a first render that has not finished yet
            let Some(transforms) = o.transforms.clone() else { continue };
            let frames = o.frames.iter().filter_map(|&k| s.position(k)).collect();
            outputs.push(ProjectOutput { settings: o.settings.clone(), frames, transforms, strokes: o.strokes() });
            saved.push(o.id);
        }
        let project = Project {
            version: stackrr_app::project::VERSION,
            stackrr_version: String::new(),
            sources: s.sources.iter().map(|x| ProjectSource { path: x.path.clone(), enabled: x.enabled }).collect(),
            order: s.order,
            reversed: s.reversed,
            selected: s.selected,
            settings: self.prefs.stack.clone(),
            outputs,
        };
        match project.save(&path) {
            Ok(()) => {
                for o in self.outputs.iter_mut().filter(|o| saved.contains(&o.id)) {
                    o.saved = true;
                }
                self.notify(format!("Saved {}", path.display()), false);
            }
            Err(e) => self.notify(format!("Saving the project failed: {e:#}"), true),
        }
    }

    /// Open a project as a new stack and render its outputs once the sources are loaded.
    pub fn open_project(&mut self, path: PathBuf) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let project = match Project::load(&path).and_then(|p| p.check_sources().map(|_| p)) {
            Ok(p) => p,
            Err(e) => return self.alert = Some((format!("{name} can't be opened"), format!("{e:#}"))),
        };
        let paths: Vec<PathBuf> = project.sources.iter().map(|x| x.path.clone()).collect();
        let Some(files) = self.stack_files(&paths) else { return };
        self.add_stack(files);
        let Some(s) = &mut self.session else { return };
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let position: HashMap<PathBuf, usize> = project.sources.iter().enumerate().map(|(i, x)| (canonical(&x.path), i)).collect();
        let mut ranked: Vec<(usize, Source)> =
            s.sources.drain(..).map(|src| (position.get(&canonical(&src.path)).copied().unwrap_or(usize::MAX), src)).collect();
        ranked.sort_by_key(|(i, _)| *i);
        s.sources = ranked.into_iter().map(|(_, src)| src).collect();
        for (src, saved) in s.sources.iter_mut().zip(&project.sources) {
            src.enabled = saved.enabled;
        }
        s.order = project.order;
        s.reversed = project.reversed;
        s.selected = project.selected.min(s.sources.len().saturating_sub(1));
        let keys: Vec<usize> = s.sources.iter().map(|x| x.key).collect();
        self.prefs.stack = project.settings;
        for o in project.outputs {
            let frames = o.frames.iter().filter_map(|&i| keys.get(i).copied()).collect();
            if let Some(id) = self.add_output(o.settings, frames, Some(o.transforms), o.strokes)
                && let Some(out) = self.outputs.iter_mut().find(|x| x.id == id)
            {
                // as the project file has it
                out.saved = true;
                self.shown = Shown::Output(id);
            }
        }
    }

    /// Paint the strokes of a project output once the sources they copy from are aligned.
    fn restore_strokes(&mut self, id: usize) {
        let display = self.session.as_ref().map(|s| s.display.clone()).unwrap_or_default();
        let Some(o) = self.outputs.iter_mut().find(|o| o.id == id) else { return };
        let Some(records) = o.restore.clone() else { return };
        let (method, n, files) = (o.settings.method, o.frames.len(), o.files.clone());
        let Some(d) = o.done_mut() else { return };
        let needed: BTreeSet<usize> = records.iter().filter(|r| r.tool.uses_source()).filter_map(|r| r.frame).collect();
        let missing: Vec<usize> = needed.into_iter().filter(|k| !d.edits.sources.contains_key(k)).collect();
        if missing.is_empty() {
            let raw = d.raw.clone();
            d.edits.replay(&records, |k| frame_code(method, k, n), |img| raw.as_ref().map(|r| r.rgb(img)));
            d.refresh_all(&display);
            o.restore = None;
            return;
        }
        for k in missing {
            if !d.requested.insert(k) {
                continue;
            }
            let (Some(path), Some(t)) = (files.get(k).cloned(), d.result.transforms.get(k).copied()) else { continue };
            let raw = d.raw.clone().map(|r| (r, d.result.raw.as_ref().map(|x| x.defects.clone()).unwrap_or_default()));
            self.jobs.align_source(id, k, path, t, d.result.crop, display.clone(), raw, d.result.look);
        }
    }

    pub fn shown_output(&self) -> Option<&Output> {
        match self.shown {
            Shown::Output(id) => self.outputs.iter().find(|o| o.id == id),
            Shown::Live => None,
        }
    }

    fn handle(&mut self, ctx: &egui::Context, msg: Msg) {
        match msg {
            Msg::Loaded { session, load, key, result } => {
                if let Some(s) = self.session.as_mut().filter(|s| s.id == session && s.load == load) {
                    s.install(ctx, key, result);
                    if !s.is_loading() {
                        self.view.fit = true;
                    }
                }
            }
            Msg::Converting { session, load, fraction } => {
                if let Some(s) = self.session.as_mut().filter(|s| s.id == session && s.load == load) {
                    s.converting = (fraction < 1.0).then_some(fraction);
                }
            }
            Msg::Look { session, look } => {
                if let Some(s) = self.session.as_mut().filter(|s| s.id == session) {
                    s.look = look;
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
                    Err(e) => {
                        self.live.error = Some(e.to_string());
                        self.notify(format!("Preview failed: {e}"), true);
                    }
                }
            }
            Msg::Progress { id, stage, fraction } => {
                if let Some(o) = self.outputs.iter_mut().find(|o| o.id == id)
                    && o.is_active()
                {
                    o.state = OutputState::Running { stage, fraction };
                    if let Some(a) = o.assembly.as_mut().filter(|_| stage != Stage::Convert) {
                        a.set_progress(fraction);
                    }
                }
            }
            Msg::Rendered { id, result, elapsed } => {
                let active = self.session.as_ref().map(|s| s.id);
                let Some(o) = self.outputs.iter_mut().find(|o| o.id == id) else { return };
                // stack was left while it rendered
                let parked = active != Some(o.session);
                if result.is_err() || parked {
                    o.assembly = None;
                }
                if let Ok(r) = &result {
                    o.thumb = Some(ctx.load_texture(format!("othumb:{id}"), r.thumb.clone(), TextureOptions::LINEAR));
                    o.transforms = Some(r.result.transforms.clone());
                }
                o.state = match result {
                    Ok(r) if parked => {
                        crate::jobs::free_later(r);
                        OutputState::Unloaded
                    }
                    Ok(r) => {
                        let crate::jobs::Rendered { result: r, levels, depth_levels, .. } = *r;
                        let edit = r.raw.as_ref().map(|raw| Arc::new(RawEdit::of(raw)));
                        // Raw outputs are developed from their own crop, which lies `origin` into the sources.
                        let offset = edit.as_ref().map_or_else(|| output_offset(&r), |e| egui::vec2(e.origin.0, e.origin.1));
                        if let Some(a) = &mut o.assembly {
                            a.finish(&levels, r.image.w, offset);
                        }
                        let layer = Layer::new(format!("out:{id}"), levels.clone(), 1.0, offset);
                        let depth_layer = depth_levels.map(|l| {
                            let scale = r.image.w as f32 / l[0].resolution()[0] as f32;
                            Layer::new(format!("depth:{id}"), l, scale, offset)
                        });
                        let edits = Edits::of(&r);
                        OutputState::Done(Box::new(Done {
                            result: r,
                            levels,
                            layer,
                            depth_layer,
                            elapsed,
                            edits,
                            raw: edit,
                            stroke_last: None,
                            source_layers: HashMap::new(),
                            requested: HashSet::new(),
                            clone_source: None,
                            clone_offset: None,
                            source_map: None,
                        }))
                    }
                    Err(_) if o.cancel.is_canceled() && o.reproducible() => OutputState::Unloaded,
                    Err(_) if o.cancel.is_canceled() => OutputState::Canceled,
                    Err(e) => OutputState::Failed(e),
                };
                self.restore_strokes(id);
            }
            Msg::Aligned { output, frame, result } => {
                let Some(o) = self.outputs.iter_mut().find(|o| o.id == output) else { return };
                let Some(d) = o.done_mut() else { return };
                match result {
                    Ok(a) => {
                        let offset = d.layer.offset;
                        d.source_layers.insert(frame, Layer::new(format!("aligned:{output}:{frame}"), a.levels, 1.0, offset));
                        d.edits.sources.insert(frame, std::sync::Arc::new(a.image));
                        self.restore_strokes(output);
                    }
                    Err(e) => self.notify(format!("Aligning the source failed: {e}"), true),
                }
            }
            Msg::Full { session, key, result } => {
                if let Some(s) = self.session.as_mut().filter(|s| s.id == session) {
                    match result {
                        Ok(levels) if s.selected_key() == Some(key) => s.install_full(key, levels),
                        Ok(_) => s.forget_full(key),
                        Err(e) => {
                            let name = s.position(key).map(|i| s.sources[i].name.clone()).unwrap_or_default();
                            self.status = Some(Status { text: format!("{name}: {e}"), error: true, at: Instant::now() });
                        }
                    }
                }
            }
            Msg::Saved { id, output, result } => {
                self.saving.retain(|s| s.id != id);
                match result {
                    Ok(p) => {
                        if let Some(o) = self.outputs.iter_mut().find(|o| Some(o.id) == output) {
                            o.saved = true;
                        }
                        self.notify(format!("Saved {}", p.display()), false);
                    }
                    Err(e) => self.notify(format!("Saving failed: {e}"), true),
                }
            }
            Msg::Relief { id, result, elapsed } => self.view3d.finish(id, result, elapsed),
            Msg::Update(result) => {
                // else canceled
                if matches!(self.update, Some(Update::Checking)) {
                    self.update = Some(match result {
                        Ok(Some(r)) => Update::Available(r),
                        Ok(None) => Update::UpToDate,
                        Err(e) => Update::Failed(e),
                    });
                }
            }
        }
    }

    fn install_preview(&mut self, ctx: &egui::Context, r: PreviewResult) {
        let Some(s) = &mut self.session else { return };
        let Some(full) = s.full_size() else { return };
        let session = s.id;
        let scale = full.0 as f32 / s.preview_frames().first().map(|f| f.image.w).unwrap_or(full.0) as f32;
        let offset = r.crop.filter(|_| self.prefs.stack.auto_crop).map(|c| vec2(c.x1 as f32, c.y1 as f32) * scale).unwrap_or(egui::Vec2::ZERO);
        let layer = Layer::new(format!("live:{}", self.live.generation), r.levels.clone(), scale, offset);
        let depth_layer = r.depth_levels.clone().map(|l| {
            let ds = scale * r.image.w as f32 / l[0].resolution()[0] as f32;
            Layer::new(format!("livedepth:{}", self.live.generation), l, ds, offset)
        });
        let thumb = ctx.load_texture(format!("live-thumb:{session}"), crate::display::level_at_most(&r.levels, 320).clone(), TextureOptions::LINEAR);
        s.thumb = Some(thumb.clone());
        let keys = self.live.requested.as_ref().map(|r| r.1.clone()).unwrap_or_default();
        self.live.result = Some(LiveResult { generation: self.live.generation, keys, result: r, layer, depth_layer, thumb });
        // Renders started before the preview was ready animate from here on.
        for o in self.outputs.iter_mut().filter(|o| o.session == session && o.is_active() && o.assembly.is_none()) {
            o.assembly = self.live.assembly(&o.frames);
            if let (Some(a), OutputState::Running { fraction, .. }) = (&mut o.assembly, &o.state) {
                a.set_progress(*fraction);
            }
        }
    }

    fn schedule_live(&mut self, ctx: &egui::Context) {
        let Some(s) = &self.session else { return };
        if !self.prefs.live || s.is_loading() {
            return;
        }
        let key = (self.prefs.stack.clone(), s.enabled_keys(), self.prefs.preview_side);
        if self.live.requested.as_ref() != Some(&key) {
            if self.live.requested.is_some() && self.mode == Mode::Stack {
                self.shown = Shown::Live;
            }
            self.live.requested = Some(key);
            self.live.error = None;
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
        let files = s.enabled().into_iter().map(|i| s.sources[i].path.clone()).collect();
        self.jobs.preview(self.live.generation, frames, files, params, s.display.clone(), cancel.clone());
        self.live.running = Some((self.live.generation, cancel));
    }

    pub fn live_busy(&self) -> bool {
        self.live.running.is_some() || self.live.due.is_some()
    }

    /// Use the native menu bar instead of the menu row in the top bar.
    #[cfg(target_os = "macos")]
    pub fn install_menu(&mut self, ctx: &egui::Context) {
        self.native_menu = Some(crate::menubar::NativeMenu::install(ctx));
    }

    fn has_menu_row(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.native_menu.is_none();
        #[cfg(not(target_os = "macos"))]
        return true;
    }

    pub fn can_render(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.enabled().len() >= 2 && !s.is_loading())
    }

    /// Whether a command is enabled, and whether it shows a check mark.
    pub fn command_state(&self, c: Command) -> (bool, bool) {
        let session = self.session.as_ref();
        let sources = session.is_some_and(|s| !s.sources.is_empty());
        let order = session.map(|s| s.order).unwrap_or(self.prefs.sort);
        let done = self.shown_output().and_then(Output::done);
        let shown = self.session.is_some() || !self.outputs.is_empty();
        match c {
            Command::OpenFolder | Command::OpenImages | Command::OpenProject => (!self.dialogs.is_open(), false),
            Command::SaveProject => (self.session.is_some() && !self.dialogs.is_open(), false),
            Command::Render => (self.can_render(), false),
            Command::CancelRender => (self.outputs.iter().any(Output::is_active), false),
            Command::Save | Command::SaveDepth => (done.is_some(), false),
            Command::SaveTransforms => (done.is_some_and(|d| !d.result.transforms.is_empty()), false),
            Command::Undo => (!self.text_editing && done.is_some_and(|d| d.edits.can_undo()), false),
            Command::Redo => (!self.text_editing && done.is_some_and(|d| d.edits.can_redo()), false),
            Command::Settings => (true, false),
            Command::CheckAll => (sources && !self.text_editing, false),
            Command::CheckEverySecond | Command::CheckEveryThird | Command::UncheckAll => (sources, false),
            Command::PreviousSource | Command::NextSource => (sources, false),
            Command::SortByName => (true, order == SortOrder::Name),
            Command::SortByCaptureTime => (true, order == SortOrder::CaptureTime),
            Command::ReverseOrder => (sources, session.is_some_and(|s| s.reversed)),
            Command::Stack => (true, self.mode == Mode::Stack),
            Command::Retouch => (true, self.mode == Mode::Retouch),
            Command::Export => (true, self.mode == Mode::Export),
            Command::View3d => (true, self.mode == Mode::View3d),
            Command::SideBySide => (true, self.prefs.layout == Layout::SideBySide),
            Command::Stacked => (true, self.prefs.layout == Layout::Stacked),
            Command::ResultOnly => (true, self.prefs.layout == Layout::Single),
            Command::DepthMap => (true, self.show_depth),
            Command::SourceMap => (true, self.show_source_map),
            Command::LivePreview => (true, self.prefs.live),
            Command::ZoomIn | Command::ZoomOut | Command::Fit => (shown, false),
            // The 3D view has no pixels to show 1:1.
            Command::ActualPixels => (shown && self.mode != Mode::View3d, false),
            Command::Shortcuts => (true, self.shortcut_list.open),
            Command::CheckForUpdates => (self.update.is_none(), false),
            Command::About | Command::Quit => (true, false),
        }
    }

    pub fn run(&mut self, ctx: &egui::Context, c: Command) {
        if !self.command_state(c).0 {
            return;
        }
        let shown = self.shown;
        match c {
            Command::OpenFolder => self.open_dialog(true),
            Command::OpenImages => self.open_dialog(false),
            Command::OpenProject => self.dialogs.request(Request::open(Purpose::OpenProject)),
            Command::SaveProject => {
                let folder =
                    self.session.as_ref().and_then(|s| s.sources.first()?.path.parent()?.file_name().map(|n| n.to_string_lossy().into_owned()));
                let file = format!("{}.{}", folder.unwrap_or_else(|| "stack".into()), stackrr_app::project::EXTENSION);
                self.dialogs.request(Request::save(Purpose::SaveProject, file, ("stackrr project", &[stackrr_app::project::EXTENSION])));
            }
            Command::Render => self.render(),
            Command::CancelRender => {
                for o in self.outputs.iter_mut().filter(|o| o.is_active()) {
                    o.cancel_render();
                }
            }
            Command::Save | Command::SaveDepth | Command::SaveTransforms => {
                let Shown::Output(id) = shown else { return };
                match c {
                    Command::Save => crate::panels::save_dialog(self, id),
                    Command::SaveDepth => crate::panels::save_depth_dialog(self, id),
                    _ => crate::panels::save_transforms_dialog(self, id),
                }
            }
            Command::Undo | Command::Redo => self.undo(c == Command::Redo),
            Command::Settings => egui::Popup::open_id(ctx, settings_popup()),
            Command::CheckAll | Command::CheckEverySecond | Command::CheckEveryThird | Command::UncheckAll => {
                if let Some(s) = &mut self.session {
                    match c {
                        Command::CheckAll => s.check_every(1),
                        Command::CheckEverySecond => s.check_every(2),
                        Command::CheckEveryThird => s.check_every(3),
                        _ => s.uncheck_all(),
                    }
                }
            }
            Command::SortByName | Command::SortByCaptureTime => {
                let order = if c == Command::SortByName { SortOrder::Name } else { SortOrder::CaptureTime };
                self.prefs.sort = order;
                if let Some(s) = &mut self.session {
                    s.order = order;
                    s.apply_order();
                }
            }
            Command::ReverseOrder => {
                if let Some(s) = &mut self.session {
                    s.reversed = !s.reversed;
                    s.apply_order();
                }
            }
            Command::PreviousSource | Command::NextSource => {
                if let Some(s) = &mut self.session {
                    s.step(if c == Command::NextSource { 1 } else { -1 });
                }
            }
            Command::Stack => self.mode = Mode::Stack,
            Command::Retouch => self.mode = Mode::Retouch,
            Command::Export => self.mode = Mode::Export,
            Command::View3d => self.mode = Mode::View3d,
            Command::SideBySide | Command::Stacked | Command::ResultOnly => {
                self.prefs.layout = match c {
                    Command::SideBySide => Layout::SideBySide,
                    Command::Stacked => Layout::Stacked,
                    _ => Layout::Single,
                };
                self.view.fit = true;
            }
            Command::DepthMap => self.show_depth = !self.show_depth,
            Command::SourceMap => self.show_source_map = !self.show_source_map,
            Command::LivePreview => self.prefs.live = !self.prefs.live,
            Command::ZoomIn | Command::ZoomOut | Command::Fit if self.mode == Mode::View3d => match c {
                Command::ZoomIn => self.view3d.zoom_by(1.25),
                Command::ZoomOut => self.view3d.zoom_by(0.8),
                _ => self.view3d.reset_view(),
            },
            Command::ZoomIn => {
                self.view.zoom = (self.view.zoom * 1.25).min(32.0);
                self.view.fit = false;
            }
            Command::ZoomOut => {
                self.view.zoom = (self.view.zoom / 1.25).max(0.01);
                self.view.fit = false;
            }
            Command::Fit => self.view.fit = true,
            Command::ActualPixels => {
                self.view.fit = false;
                self.view.zoom = 1.0 / ctx.pixels_per_point();
            }
            Command::Shortcuts => self.shortcut_list.open = !self.shortcut_list.open,
            Command::CheckForUpdates => {
                self.update = Some(Update::Checking);
                self.jobs.check_for_updates();
            }
            Command::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            #[cfg(not(target_os = "macos"))]
            Command::About => self.about.open = true,
            // The app menu opens the standard About panel itself.
            #[cfg(target_os = "macos")]
            Command::About => {}
        }
    }

    fn undo(&mut self, redo: bool) {
        let display = self.session.as_ref().map(|s| s.display.clone()).unwrap_or_default();
        let Shown::Output(id) = self.shown else { return };
        let Some(d) = self.outputs.iter_mut().find(|o| o.id == id).and_then(Output::done_mut) else { return };
        if let Some(r) = if redo { d.edits.redo() } else { d.edits.undo() } {
            d.refresh(&display, r);
        }
    }

    fn shortcuts(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        // The native menu on macOS takes its shortcuts before they get here. egui ignores extra
        // Shift and Alt when matching, so the shortcuts with the most modifiers go first: Cmd+O
        // would also take Shift+Cmd+O.
        let mut bound: Vec<(KeyboardShortcut, Command)> = MENUS
            .iter()
            .flat_map(|(_, entries)| entries.iter())
            .filter_map(|e| if let Entry::Item(c) = e { Some(*c) } else { None })
            .flat_map(|c| [c.shortcut(), c.alternate_shortcut()].into_iter().flatten().map(move |sc| (sc, c)))
            .collect();
        bound.sort_by_key(|(sc, _)| std::cmp::Reverse(sc.modifiers.shift as u8 + sc.modifiers.alt as u8));
        for (sc, c) in bound {
            // Keys of disabled commands stay with the focused widget, Cmd+Z and Cmd+A with a text field.
            if self.command_state(c).0 && ui.input_mut(|i| i.consume_shortcut(&sc)) {
                self.run(&ctx, c);
            }
        }
        if ui.memory(|m| m.focused().is_some()) {
            return;
        }
        let (prev, next, depth) = ui.input_mut(|i| {
            // Without Cmd or Ctrl: Cmd+D is not D.
            let mut plain = |k| i.consume_key(egui::Modifiers::NONE, k);
            (plain(Key::PageUp) | plain(Key::ArrowUp), plain(Key::PageDown) | plain(Key::ArrowDown), plain(Key::D))
        });
        for (pressed, c) in [(prev, Command::PreviousSource), (next, Command::NextSource), (depth, Command::DepthMap)] {
            if pressed {
                self.run(&ctx, c);
            }
        }
    }

    fn menu_row(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut chosen = None;
        egui::containers::menu::menu_style(ui.style_mut());
        ui.spacing_mut().button_padding = vec2(8.0, 4.0);
        for (title, entries) in MENUS {
            ui.menu_button(*title, |ui| {
                ui.set_min_width(250.0);
                // popup gets menu_style's 2 px padding
                ui.spacing_mut().button_padding.x = 8.0;
                let font = egui::TextStyle::Button.resolve(ui.style());
                let keys = |c: Command| c.shortcut_text(&ctx).or(c.hint()).unwrap_or_default();
                for e in entries.iter() {
                    let Entry::Item(c) = e else {
                        ui.separator();
                        continue;
                    };
                    let (enabled, checked) = self.command_state(*c);
                    let mut label = egui::text::LayoutJob::default();
                    let mark = if checked { theme::text() } else { egui::Color32::TRANSPARENT };
                    label.append(&icons::glyph(Icon::Check), 0.0, egui::TextFormat::simple(font.clone(), mark));
                    label.append(c.label(), 8.0, egui::TextFormat::simple(font.clone(), theme::text()));
                    if ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(keys(*c))).clicked() {
                        chosen = Some(*c);
                    }
                }
            });
        }
        if let Some(c) = chosen {
            self.run(&ctx, c);
        }
    }

    /// Tooltip text with the keys of `c`.
    pub fn tip(ctx: &egui::Context, text: &str, c: Command) -> KeyText {
        KeyText::new(ctx, 13.5, theme::text_dim()).text(text).text("  ").command(c)
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal_centered(|ui| {
            ui.add_space(4.0);
            if self.has_menu_row() {
                ui.scope(|ui| self.menu_row(ui));
                ui.add_space(10.0);
            }
            if icons::button(ui, Icon::FolderOpen, Self::tip(&ctx, "Open folder", Command::OpenFolder)).clicked() {
                self.run(&ctx, Command::OpenFolder);
            }
            if icons::button(ui, Icon::ImagePlus, Self::tip(&ctx, "Open images", Command::OpenImages)).clicked() {
                self.run(&ctx, Command::OpenImages);
            }
            ui.add_space(6.0);
            let render = theme::accent_button(ui, self.can_render(), icons::with_label(Icon::Play, "Render"), vec2(84.0, 28.0));
            if render.on_hover_text(Self::tip(&ctx, "Stack at full resolution", Command::Render)).clicked() {
                self.run(&ctx, Command::Render);
            }

            let width = 396.0;
            let x = ui.max_rect().center().x - width / 2.0;
            if ui.cursor().min.x < x {
                ui.add_space(x - ui.cursor().min.x);
            }
            Frame::new().fill(theme::canvas()).corner_radius(8.0).inner_margin(Margin::same(3)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (c, icon) in [
                    (Command::Stack, Icon::Layers),
                    (Command::Retouch, Icon::Brush),
                    (Command::Export, Icon::Download),
                    (Command::View3d, Icon::Rotate3d),
                ] {
                    let selected = self.command_state(c).1;
                    let text = RichText::new(icons::with_label(icon, c.label())).color(theme::choice_text(selected));
                    let b = egui::Button::selectable(selected, text).min_size(vec2(94.0, 26.0)).corner_radius(6.0);
                    if ui.add(b).on_hover_text(Self::tip(&ctx, c.label(), c)).clicked() {
                        self.run(&ctx, c);
                    }
                }
            });

            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(4.0);
                if icons::toggle(ui, self.shortcut_list.open, Icon::Keyboard, Self::tip(&ctx, "Keyboard shortcuts", Command::Shortcuts)).clicked() {
                    self.run(&ctx, Command::Shortcuts);
                }
                let settings = icons::button(ui, Icon::Settings, Self::tip(&ctx, "Settings", Command::Settings));
                let mut toggled = false;
                egui::Popup::menu(&settings).id(settings_popup()).show(|ui| {
                    ui.set_min_width(220.0);
                    crate::panels::check_row(ui, &mut self.prefs.live, "Live preview");
                    crate::panels::check_row(ui, &mut self.prefs.show_legacy, "Show Method B legacy");
                    if crate::settings::HAS_CONVERTER {
                        toggled = self.converter_setting(ui);
                    }
                    ui.separator();
                    ui.label(RichText::new(format!("stackrr {}", env!("CARGO_PKG_VERSION"))).size(12.0).color(theme::text_dim()));
                });
                // stays open to show whether the converter was found
                if toggled {
                    egui::Popup::open_id(&ctx, settings_popup());
                }
                // Panes and the depth map have no effect on the 3D view.
                if self.mode == Mode::View3d {
                    return;
                }
                ui.add_space(6.0);
                for (c, icon) in [(Command::Stacked, Icon::Rows2), (Command::SideBySide, Icon::Columns2), (Command::ResultOnly, Icon::Square)] {
                    if icons::toggle(ui, self.command_state(c).1, icon, c.label()).clicked() {
                        self.run(&ctx, c);
                    }
                }
                ui.add_space(6.0);
                if icons::toggle(ui, self.show_depth, Icon::Mountain, Self::tip(&ctx, "Depth map", Command::DepthMap)).clicked() {
                    self.run(&ctx, Command::DepthMap);
                }
            });
        });
    }

    /// Setting for Adobe DNG Converter, and whether it was found while it is on. Returns whether it
    /// was toggled.
    fn converter_setting(&mut self, ui: &mut Ui) -> bool {
        let tip = "May allow reading raws that are otherwise unsupported. Needs the free app from Adobe.";
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let toggled = crate::panels::check_row(ui, &mut self.prefs.adobe_converter, "Use Adobe DNG Converter").on_hover_text(tip).changed();
            if toggled {
                self.update_decoder();
            }
            if self.prefs.adobe_converter {
                ui.horizontal(|ui| {
                    // under the check box, the arrow's line level with the text: it is at 15 of the icon's 24 units
                    let (rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), egui::Sense::hover());
                    let at = rect.center() - vec2(0.0, 14.0 * 3.0 / 24.0);
                    let font = egui::FontId::proportional(14.0);
                    ui.painter().text(at, egui::Align2::CENTER_CENTER, icons::glyph(Icon::CornerDownRight), font, theme::text_dim());
                    if let Some(p) = self.prefs.converter() {
                        ui.label(RichText::new("Found").size(12.0).color(theme::success())).on_hover_text(p.display().to_string());
                        return;
                    }
                    ui.label(RichText::new("Not found").size(12.0).color(theme::warn()));
                    // menus have no button padding
                    ui.spacing_mut().button_padding.x = 7.0;
                    let locate =
                        egui::Button::new(RichText::new("Locate\u{2026}").size(12.0)).fill(theme::surface()).small().min_size(vec2(0.0, 20.0));
                    if ui.add(locate).clicked() {
                        self.dialogs.request(Request::open(Purpose::LocateConverter));
                    }
                });
            }
            toggled
        })
        .inner
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        // the controls first, the texts get the width they leave
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            if (self.session.is_some() || !self.outputs.is_empty()) && self.mode != Mode::View3d {
                self.zoom_controls(ui);
            }
            ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| self.status_texts(ui));
        });
    }

    fn zoom_controls(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.add_space(4.0);
        let one = egui::Button::new(RichText::new("1:1").size(12.0)).frame_when_inactive(false).min_size(vec2(28.0, 22.0));
        if ui.add(one).on_hover_text(Self::tip(&ctx, "Actual pixels", Command::ActualPixels)).clicked() {
            self.run(&ctx, Command::ActualPixels);
        }
        if icons::small_button(ui, Icon::Maximize, Self::tip(&ctx, "Fit to window", Command::Fit)).clicked() {
            self.run(&ctx, Command::Fit);
        }
        if icons::small_button(ui, Icon::ZoomIn, Self::tip(&ctx, "Zoom in", Command::ZoomIn)).clicked() {
            self.run(&ctx, Command::ZoomIn);
        }
        // Fixed widths, so nothing moves while the numbers change.
        let pct = self.view.zoom * ui.pixels_per_point() * 100.0;
        ui.label(RichText::new(format!("{pct:>4.0} %")).size(12.0).monospace().color(theme::text()));
        if icons::small_button(ui, Icon::ZoomOut, Self::tip(&ctx, "Zoom out", Command::ZoomOut)).clicked() {
            self.run(&ctx, Command::ZoomOut);
        }
        ui.add_space(12.0);
        let size = self.session.as_ref().and_then(Session::full_size).map_or(9999, |(w, h)| w.max(h));
        let n = size.to_string().len();
        let at = match self.hover {
            Some(p) => format!("{:>n$.0}, {:>n$.0}", p.x, p.y),
            None => " ".repeat(2 * n + 2),
        };
        ui.label(RichText::new(at).size(12.0).monospace().color(theme::text_dim()));
        ui.add_space(12.0);
    }

    fn status_texts(&self, ui: &mut Ui) {
        ui.add_space(4.0);
        let mut info = egui::text::LayoutJob::default();
        let mut add = |text: &str, color| {
            RichText::new(text).size(12.0).color(color).append_to(&mut info, ui.style(), egui::FontSelection::Default, Align::Center);
        };
        for (i, (text, color)) in self.status_info().into_iter().enumerate() {
            if i > 0 {
                add("  |  ", theme::text_dim());
            }
            add(&text, color);
        }
        ui.add(egui::Label::new(info).truncate());
        if let Some(s) = self.saving.first() {
            ui.add_space(12.0);
            ui.add(egui::Spinner::new().size(12.0).color(theme::text()));
            let more = if self.saving.len() > 1 { format!(" and {} more", self.saving.len() - 1) } else { String::new() };
            ui.label(RichText::new(format!("Saving {}{more}", s.name)).size(12.0).color(theme::text()));
            if let Some(f) = s.progress() {
                ui.label(RichText::new(format!("{:>3.0} %", f * 100.0)).size(12.0).monospace().color(theme::text()));
            }
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        if let Some(st) = &self.status
            && st.at.elapsed() < Duration::from_secs(8)
        {
            ui.add_space(12.0);
            let color = if st.error { theme::error() } else { theme::success() };
            ui.add(egui::Label::new(RichText::new(&st.text).size(12.0).color(color)).truncate());
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
    }

    /// Texts about the stack and what is shown with their colors.
    fn status_info(&self) -> Vec<(String, egui::Color32)> {
        let dim = theme::text_dim();
        let Some(s) = &self.session else {
            let text = if crate::canvas::drops_work() {
                "Open a folder or drop a focus bracket on the window"
            } else {
                "Open a folder with a focus bracket"
            };
            return vec![(text.into(), dim)];
        };
        let mut parts = Vec::new();
        if let Some(f) = s.converting {
            parts.push((format!("Converting raws {:.0} %", f * 100.0), dim));
        } else if s.is_loading() {
            parts.push((format!("Loading {} of {}", s.loaded(), s.sources.len()), dim));
        } else {
            let n = s.sources.len();
            parts.push((format!("{}/{n} {}", s.enabled().len(), if n == 1 { "source" } else { "sources" }), dim));
        }
        let failed = s.sources.iter().filter(|x| matches!(x.state, SourceState::Failed(_))).count();
        if failed > 0 {
            parts.push((format!("{failed} unreadable"), theme::error()));
        }
        if let Some((w, h)) = s.full_size() {
            parts.push((format!("{w} \u{d7} {h}"), dim));
        }
        if s.raw {
            parts.push(("raw".into(), dim));
        }
        match self.shown {
            Shown::Live => {
                if let Some(l) = &self.live.result {
                    parts.push((format!("preview {} in {:.2} s", self.prefs.stack.label(), l.result.elapsed.as_secs_f64()), dim));
                }
            }
            Shown::Output(_) => {
                if let Some(d) = self.shown_output().and_then(Output::done) {
                    parts.push((format!("output {} \u{d7} {} in {:.1} s", d.result.image.w, d.result.image.h, d.elapsed.as_secs_f64()), dim));
                }
            }
        }
        parts
    }

    fn outputs_strip(&mut self, ui: &mut Ui) {
        if self.session.is_none() && self.outputs.is_empty() {
            return;
        }
        let about = |s: &Session| {
            let n = s.sources.len();
            let checked = s.sources.iter().filter(|x| x.checked()).count();
            format!("{}\n{checked}/{n} {}", s.folder(), if n == 1 { "source" } else { "sources" })
        };
        let mut stacks: Vec<StackCard> = self
            .parked
            .iter()
            .map(|s| StackCard {
                id: s.id,
                active: false,
                thumb: s.thumb.as_ref(),
                busy: false,
                label: s.settings.label(),
                about: about(s),
                warnings: Vec::new(),
            })
            .collect();
        if let Some(s) = &self.session {
            let busy = self.live_busy();
            stacks.push(StackCard {
                id: s.id,
                active: true,
                // last preview until the new one is ready
                thumb: self.live.result.as_ref().map(|l| &l.thumb).or(s.thumb.as_ref().filter(|_| busy || s.is_loading())),
                busy,
                label: self.prefs.stack.label(),
                about: about(s),
                warnings: self
                    .live
                    .result
                    .as_ref()
                    .map(|r| r.result.warnings.iter().map(|w| outputs::warning_text(w, &r.result.files)).collect())
                    .unwrap_or_default(),
            });
        }
        stacks.sort_by_key(|c| c.id);
        let action = outputs::strip(ui, &stacks, &self.outputs, self.shown);
        match action {
            Some(Action::Show(s)) => self.show(s),
            Some(Action::ShowStack(id)) => self.show_stack(id),
            Some(Action::Save(id)) => crate::panels::save_dialog(self, id),
            Some(Action::Remove(id)) => self.ask_remove(vec![id], None),
            Some(Action::Cancel(id)) => {
                if let Some(o) = self.outputs.iter_mut().find(|o| o.id == id) {
                    o.cancel_render();
                }
            }
            Some(Action::RemoveAll(stack)) => self.ask_remove(self.outputs.iter().filter(|o| o.session == stack).map(|o| o.id).collect(), None),
            Some(Action::CloseStack(stack)) => {
                self.ask_remove(self.outputs.iter().filter(|o| o.session == stack).map(|o| o.id).collect(), Some(stack))
            }
            None => {}
        }
    }

    /// The alert, if there is one, until OK.
    fn show_alert(&mut self, ctx: &egui::Context) {
        let Some((title, text)) = &self.alert else { return };
        let (ok, closed) = popup(ctx, "alert", 380.0, title, |ui| dim(ui, text), |ui| strong_button(ui, "OK"));
        if ok || closed {
            self.alert = None;
        }
    }

    /// Update check chosen in the menu: spinner, then result.
    fn show_update(&mut self, ctx: &egui::Context) {
        let Some(update) = &self.update else { return };
        let current = env!("CARGO_PKG_VERSION");
        let (title, text, dismiss) = match update {
            Update::Checking => ("Checking for updates".into(), "Asking GitHub for the latest release.".into(), "Cancel"),
            Update::Available(r) => {
                (format!("stackrr {} is available", r.version), format!("You have {current}. Click download to open the release page."), "Not Now")
            }
            Update::UpToDate => ("stackrr is up to date".into(), format!("There is no newer release than {current}."), "OK"),
            Update::Failed(e) => ("Checking for updates failed".into(), e.clone(), "OK"),
        };
        let body = |ui: &mut Ui| {
            if !matches!(update, Update::Checking) {
                return dim(ui, &text);
            }
            // as tall as the text alone, so the popup keeps its size when the answer comes
            ui.scope(|ui| {
                ui.spacing_mut().interact_size.y = 0.0;
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0).color(theme::text()));
                    dim(ui, &text);
                });
            });
        };
        let (done, closed) = popup(ctx, "update", 340.0, &title, body, |ui| {
            let Update::Available(r) = update else { return strong_button(ui, dismiss) };
            let download = theme::accent_button(ui, true, "Download".into(), egui::Vec2::ZERO).clicked();
            if download {
                ctx.open_url(egui::OpenUrl::new_tab(&r.url));
            }
            ui.button(dismiss).clicked() || download
        });
        if done || closed {
            self.update = None;
        }
    }

    /// Remove outputs `ids` and close `stack`, after asking for unsaved retouching.
    fn ask_remove(&mut self, ids: Vec<usize>, stack: Option<u64>) {
        if self.outputs.iter().any(|o| ids.contains(&o.id) && o.unsaved_retouch()) {
            self.removing = Some((ids, stack));
        } else {
            self.remove(&ids, stack);
        }
    }

    fn remove(&mut self, ids: &[usize], stack: Option<u64>) {
        match stack {
            Some(s) => self.close_stack(s),
            None => self.remove_outputs(ids),
        }
    }

    fn remove_outputs(&mut self, ids: &[usize]) {
        let (removed, kept): (Vec<Output>, Vec<Output>) = std::mem::take(&mut self.outputs).into_iter().partition(|o| ids.contains(&o.id));
        for o in &removed {
            o.cancel.cancel();
        }
        self.outputs = kept;
        crate::jobs::free_later(removed);
        if matches!(self.shown, Shown::Output(id) if ids.contains(&id)) {
            self.shown = Shown::Live;
        }
    }

    /// Close stack `id` and its outputs. If it was active, the stack opened before it takes over,
    /// else the next one.
    fn close_stack(&mut self, id: u64) {
        let ids: Vec<usize> = self.outputs.iter().filter(|o| o.session == id).map(|o| o.id).collect();
        self.remove_outputs(&ids);
        self.parked.retain(|s| s.id != id);
        if self.session.as_ref().is_none_or(|s| s.id != id) {
            return;
        }
        if let Some(s) = self.session.take() {
            s.cancel.cancel();
            crate::jobs::free_later(s);
        }
        self.reset_live();
        let ids = self.parked.iter().map(|s| s.id);
        match ids.clone().filter(|&x| x < id).max().or(ids.min()) {
            Some(next) => self.show_stack(next),
            None => {
                self.shown = Shown::Live;
                self.title = Some("stackrr".into());
            }
        }
    }

    /// Asks before removing outputs with unsaved retouching.
    fn confirm_remove(&mut self, ctx: &egui::Context) {
        let Some((ids, stack)) = &self.removing else { return };
        let retouched: Vec<String> = self.outputs.iter().filter(|o| ids.contains(&o.id) && o.unsaved_retouch()).map(Output::label).collect();
        let (what, act) = match (stack, ids.len()) {
            (Some(_), _) => ("Closing the stack", "Close Anyway"),
            (None, 1) => ("Removing the output", "Remove Anyway"),
            (None, _) => ("Removing all outputs", "Remove Anyway"),
        };
        let text = format!("{} retouching that is not saved. {what} loses it.", outputs_have(&retouched));
        match ask(ctx, "remove", "Unsaved retouching", &text, act, "Cancel") {
            Some(true) => {
                if let Some((ids, stack)) = self.removing.take() {
                    self.remove(&ids, stack);
                }
            }
            Some(false) => self.removing = None,
            None => {}
        }
    }

    /// Asks before removing all strokes of an output.
    fn confirm_revert(&mut self, ctx: &egui::Context) {
        let Some(id) = self.reverting else { return };
        let n = self.outputs.iter().find(|o| o.id == id).and_then(Output::done).map_or(0, |d| d.edits.strokes.len());
        let what = if n == 1 { "the stroke".to_string() } else { format!("all {n} strokes") };
        let label = self.outputs.iter().find(|o| o.id == id).map(Output::label).unwrap_or_default();
        let text = format!("Removes {what} from output {label}. This can't be undone.");
        match ask(ctx, "revert", "Revert retouching?", &text, "Revert", "Cancel") {
            Some(true) => {
                self.reverting = None;
                let display = self.session.as_ref().map(|s| s.display.clone()).unwrap_or_default();
                if let Some(d) = self.outputs.iter_mut().find(|o| o.id == id).and_then(Output::done_mut) {
                    d.edits.revert_all();
                    d.refresh_all(&display);
                }
            }
            Some(false) => self.reverting = None,
            None => {}
        }
    }

    /// What quitting now would lose.
    fn unsaved(&self) -> Option<&'static str> {
        if !self.saving.is_empty() {
            Some("Still saving")
        } else if self.outputs.iter().any(Output::unsaved_retouch) {
            Some("Unsaved retouching")
        } else {
            None
        }
    }

    /// Asks before quitting while files are being saved or outputs have unsaved retouching.
    fn confirm_quit(&mut self, ctx: &egui::Context) {
        let asked = ctx.input(|i| i.viewport().close_requested()) && self.quit != Some(true);
        if !asked && self.quit != Some(false) {
            return;
        }
        let retouched: Vec<String> = self.outputs.iter().filter(|o| o.unsaved_retouch()).map(Output::label).collect();
        if self.saving.is_empty() && retouched.is_empty() {
            self.quit = None;
            return;
        }
        if asked {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quit = Some(false);
        }
        let mut lines = Vec::new();
        match self.saving.as_slice() {
            [] => {}
            [one] => lines.push(format!("{} is not written yet. Quitting now leaves it incomplete.", one.name)),
            many => lines.push(format!("{} files are not written yet. Quitting now leaves them incomplete.", many.len())),
        }
        if !retouched.is_empty() {
            lines.push(format!("{} unsaved retouching. Quitting now discards it.", outputs_have(&retouched)));
        }
        let (title, keep) = if self.saving.is_empty() { ("Unsaved retouching", "Cancel") } else { ("Still saving", "Keep Saving") };
        match ask(ctx, "quit", title, &lines.join("\n\n"), "Quit Anyway", keep) {
            Some(true) => {
                self.quit = Some(true);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Some(false) => self.quit = None,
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

/// "Output 1.2 has" or "Outputs 1.1, 1.2 and 2.1 have" strings from output labels.
fn outputs_have(labels: &[String]) -> String {
    match labels {
        [] => String::new(),
        [one] => format!("Output {one} has"),
        [rest @ .., last] => format!("Outputs {} and {last} have", rest.join(", ")),
    }
}

/// A dialog that asks before something that loses work: `Some(true)` for `act`, `Some(false)` for
/// `keep` or a dismissed dialog, `None` while it waits.
fn ask(ctx: &egui::Context, id: &str, title: &str, text: &str, act: &str, keep: &str) -> Option<bool> {
    // The safe choice on the right (macOS usually puts a default button)
    let buttons = |ui: &mut Ui| {
        let keep = strong_button(ui, keep);
        (theme::danger_button(ui, act).clicked(), keep)
    };
    let ((act, keep), closed) = popup(ctx, id, 340.0, title, |ui| dim(ui, text), buttons);
    if act {
        Some(true)
    } else if keep || closed {
        Some(false)
    } else {
        None
    }
}

/// Popup in the middle of the window: title, `body` and a row of `buttons` from the right. Returns
/// what `buttons` returns, and whether Escape or a click outside closed it.
fn popup<R>(ctx: &egui::Context, id: &str, width: f32, title: &str, body: impl FnOnce(&mut Ui), buttons: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    let modal = egui::Modal::new(egui::Id::unique(id)).show(ctx, |ui| {
        ui.set_width(width);
        ui.label(RichText::new(title).size(15.0).strong().color(theme::text()));
        ui.add_space(6.0);
        body(ui);
        ui.add_space(12.0);
        ui.with_layout(egui::Layout::right_to_left(Align::Center), buttons).inner
    });
    let closed = modal.should_close();
    (modal.inner, closed)
}

/// Text of a popup.
fn dim(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(theme::text_dim()));
}

/// Button for the default choice of a popup. Whether it was clicked.
fn strong_button(ui: &mut Ui, text: &str) -> bool {
    ui.add(egui::Button::new(RichText::new(text).strong())).clicked()
}

/// Id of the settings popover, opened by its button and by Cmd+,
fn settings_popup() -> egui::Id {
    egui::Id::unique("settings")
}

/// Canvas offset of a rendered output.
fn output_offset(r: &stackrr_app::render::Rendered) -> egui::Vec2 {
    r.crop.map(|c| vec2(c.x1 as f32, c.y1 as f32)).unwrap_or(egui::Vec2::ZERO)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        theme::sync(&ctx);
        #[cfg(windows)]
        {
            if crate::windows_events::take_settings_changed() {
                theme::settings_changed(&ctx);
            }
            // avoids flicker while resizing
            theme::set_window_background(frame);
        }
        self.text_editing = ctx.text_edit_focused();
        for msg in self.jobs.poll() {
            self.handle(&ctx, msg);
        }
        if let Some((purpose, paths)) = self.dialogs.poll() {
            self.dialog_done(purpose, paths);
        }
        self.submit_waiting();
        #[cfg(target_os = "macos")]
        if let Some(m) = &self.native_menu {
            for c in m.poll() {
                self.run(&ctx, c);
            }
        }
        self.dropped_files(ui);
        #[cfg(target_os = "macos")]
        {
            let opened = crate::apple_events::take_opened(&ctx);
            if !opened.is_empty() {
                self.open(opened);
            }
            if crate::apple_events::take_quit() {
                // From the Dock or a logout, maybe while another app is in front.
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if let Some(t) = self.title.take() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(t));
        }
        self.shortcuts(ui);
        self.schedule_live(&ctx);
        if self.mode != Mode::View3d && !self.view3d.is_idle() {
            self.view3d.leave();
        }
        self.confirm_remove(&ctx);
        self.confirm_revert(&ctx);
        self.confirm_quit(&ctx);
        self.show_alert(&ctx);
        self.show_update(&ctx);

        let bar = Frame::new().fill(theme::panel()).inner_margin(Margin::symmetric(8, 6));
        egui::Panel::top("top").frame(bar).exact_size(44.0).show(ui, |ui| self.top_bar(ui));
        let status = Frame::new().fill(theme::panel()).inner_margin(Margin::symmetric(8, 2));
        egui::Panel::bottom("status").frame(status).exact_size(32.0).show(ui, |ui| self.status_bar(ui));
        if self.session.is_some() || !self.outputs.is_empty() {
            let strip = Frame::new().fill(theme::panel()).inner_margin(Margin::symmetric(10, 8));
            egui::Panel::bottom("outputs").frame(strip).exact_size(118.0).show(ui, |ui| self.outputs_strip(ui));
        }
        let side = Frame::new().fill(theme::panel()).inner_margin(Margin::symmetric(12, 10));
        egui::Panel::right("side")
            .frame(side)
            .resizable(true)
            .default_size(280.0)
            .size_range(280.0..=480.0)
            .show(ui, |ui| crate::panels::side(self, ui));
        egui::CentralPanel::no_frame().show(ui, |ui| crate::canvas::show(self, ui));
        self.shortcut_list.show(&ctx);
        #[cfg(not(target_os = "macos"))]
        self.about.show(&ctx);
        self.dialogs.show(&ctx, frame, self.prefs.last_dir.as_deref());
        #[cfg(target_os = "macos")]
        if self.native_menu.is_some() {
            let states: Vec<(Command, (bool, bool))> = MENUS
                .iter()
                .flat_map(|(_, e)| e.iter())
                .filter_map(|e| if let Entry::Item(c) = e { Some((*c, self.command_state(*c))) } else { None })
                .collect();
            if let Some(m) = &mut self.native_menu {
                m.sync(|c| states.iter().find(|(x, _)| *x == c).map(|(_, s)| *s).unwrap_or((true, false)));
            }
        }
        #[cfg(target_os = "macos")]
        crate::apple_events::set_unsaved(self.unsaved().is_some());
        #[cfg(windows)]
        crate::windows_events::set_unsaved(self.unsaved());
    }

    /// Also runs while the window is minimized, when `ui` doesn't. A close then has to bring the
    /// window back for the quit question or eframe closes without asking.
    #[cfg(not(target_os = "macos"))]
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        let session_end = crate::windows_events::take_quit();
        #[cfg(not(windows))]
        let session_end = false;
        let close = ctx.input(|i| i.viewport().close_requested()) && self.quit != Some(true);
        if (close || session_end) && self.unsaved().is_some() {
            if close {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            self.quit = Some(false);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    fn on_exit(&mut self) {
        self.jobs.decoder.close();
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.prefs);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::canvas().to_normalized_gamma_f32()
    }
}
