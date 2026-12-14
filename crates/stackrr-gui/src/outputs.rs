use crate::display::DisplayTransform;
use crate::icons::{self, Icon};
use crate::jobs::Cancel;
use crate::raw_edit::RawEdit;
use crate::retouch::Edits;
use crate::settings::StackSettings;
use crate::theme;
use crate::viewer::{FULL_UV, Layer};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, Ui, pos2, vec2};
use stackrr_app::render::Rendered;
use stackrr_core::{Plane16, Stage, Transform, Warning};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub struct Done {
    pub result: Rendered,
    /// Display levels of the rendered image, before any edits.
    pub levels: Vec<egui::ColorImage>,
    pub layer: Layer,
    pub depth_layer: Option<Layer>,
    pub thumb: TextureHandle,
    pub elapsed: Duration,
    /// Edits of the image, or of the CFA planes of a raw output.
    pub edits: Edits,
    pub raw: Option<Arc<RawEdit>>,
    pub stroke_last: Option<egui::Pos2>,
    /// Aligned sources as shown, by frame index.
    pub source_layers: HashMap<usize, Layer>,
    /// Frames whose aligned source was asked for.
    pub requested: HashSet<usize>,
    /// Clone source picked with Option-click, in image pixels.
    pub clone_source: Option<(i32, i32)>,
    /// Offset fixed by the first clone stroke after picking the source.
    pub clone_offset: Option<(i32, i32)>,
    /// Source map overlay with the depth code and edit version it shows.
    pub source_map: Option<(u16, u64, Layer)>,
}

pub enum OutputState {
    Queued,
    Running { stage: Stage, fraction: f32 },
    Done(Box<Done>),
    Failed(String),
    Cancelled,
}

pub struct Output {
    pub id: usize,
    /// Session whose sources `frames` index.
    pub session: u64,
    pub settings: StackSettings,
    pub files: Vec<PathBuf>,
    /// Keys of the sources, in stack order.
    pub frames: Vec<usize>,
    pub state: OutputState,
    pub saved: bool,
    pub cancel: Cancel,
    /// Shown while the render runs.
    pub assembly: Option<crate::assembly::Assembly>,
    /// Strokes from a project, painted once the render and its sources are ready.
    pub restore: Option<Vec<crate::retouch::StrokeRecord>>,
    /// Transforms from a project, used by the render instead of aligning.
    pub transforms: Option<Vec<Transform>>,
}

impl Done {
    /// Re-display a rectangle of the edited image and depth map.
    pub fn refresh(&mut self, display: &DisplayTransform, r: (usize, usize, usize, usize)) {
        if let Some(raw) = &self.raw {
            if let Some(((x, y), patch)) = crate::raw_edit::develop(raw, &self.edits.current, r) {
                self.layer.update_region(x, y, &patch);
            }
            if let (Some(layer), Some(depth)) = (self.depth_layer.as_mut(), self.edits.depth.as_ref())
                && let Some(((x, y), patch)) = crate::raw_edit::depth(raw, depth, r)
            {
                layer.update_region(x, y, &patch);
            }
            return;
        }
        crate::retouch::refresh(&mut self.layer, &self.edits.current, display, r);
        if let (Some(layer), Some(depth)) = (self.depth_layer.as_mut(), self.edits.depth.as_ref())
            && (layer.size[0], layer.size[1]) == (depth.w, depth.h)
        {
            crate::retouch::refresh_depth(layer, depth, r);
        }
    }

    /// Image pixel (CFA plane pixel for raws) under a canvas position.
    pub fn pixel_at(&self, p: egui::Pos2) -> Option<(i32, i32)> {
        let (x, y) = match &self.raw {
            Some(raw) => raw.to_plane((p.x, p.y)),
            None => {
                let q = (p - self.layer.offset.to_pos2()) / self.layer.scale;
                (q.x, q.y)
            }
        };
        Some((x.round() as i32, y.round() as i32))
    }

    /// Canvas position of an image pixel.
    pub fn canvas_at(&self, x: f32, y: f32) -> egui::Pos2 {
        match &self.raw {
            Some(raw) => {
                let (cx, cy) = raw.to_canvas(x, y);
                egui::pos2(cx, cy)
            }
            None => self.layer.offset.to_pos2() + egui::vec2(x, y) * self.layer.scale,
        }
    }

    /// Canvas pixels per image pixel.
    pub fn image_scale(&self) -> f32 {
        if self.raw.is_some() { 2.0 } else { self.layer.scale }
    }

    /// The depth map as shown on the canvas and its canvas pixels per depth pixel.
    pub fn shown_depth(&self) -> Option<(Plane16, f32)> {
        let depth = self.edits.depth.as_ref()?;
        Some(match &self.raw {
            Some(raw) => {
                let d = raw.display_depth(depth);
                let scale = self.layer.size[0] as f32 * self.layer.scale / d.w as f32;
                (d, scale)
            }
            None => (depth.clone(), self.layer.scale),
        })
    }

    pub fn refresh_all(&mut self, display: &DisplayTransform) {
        let (w, h) = (self.edits.current.w, self.edits.current.h);
        self.refresh(display, (0, 0, w, h));
    }
}

pub fn stage_label(stage: Stage) -> &'static str {
    match stage {
        Stage::Analyse => "Analyzing",
        Stage::Merge => "Merging",
        Stage::Finish => "Finishing",
    }
}

impl Output {
    pub fn done(&self) -> Option<&Done> {
        match &self.state {
            OutputState::Done(d) => Some(d),
            _ => None,
        }
    }

    pub fn done_mut(&mut self) -> Option<&mut Done> {
        match &mut self.state {
            OutputState::Done(d) => Some(d),
            _ => None,
        }
    }

    /// Position of the source with `key` of `session` among this output's frames.
    pub fn frame_index(&self, session: u64, key: usize) -> Option<usize> {
        if self.session != session {
            return None;
        }
        self.frames.iter().position(|&f| f == key)
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, OutputState::Queued | OutputState::Running { .. })
    }

    pub fn title(&self) -> String {
        format!("{}{}", self.id, if self.saved || self.done().is_none() { "" } else { "*" })
    }

    /// Retouching without project file: not exported or saved since the last stroke.
    pub fn unsaved_retouch(&self) -> bool {
        !self.saved && self.done().is_some_and(|d| d.edits.is_edited())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Live,
    Output(usize),
}

pub enum Action {
    Show(Shown),
    Save(usize),
    Remove(usize),
    Cancel(usize),
    RemoveAll,
}

/// Text of a warning; `files` are the stacked frames.
pub fn warning_text(w: &Warning, files: &[PathBuf]) -> String {
    match w {
        Warning::BrightnessDeviation(d) => format!("Brightness varies by {:.0} % across the stack", d * 100.0),
        Warning::AbnormalMagnification(k) => {
            let name =
                files.get(*k).and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| format!("frame {}", k + 1));
            format!("Magnification jumps at {name}. The frames may be out of order")
        }
        Warning::WrappedWeights(n) => format!("{n} Method C weights wrapped"),
    }
}

const CARD: egui::Vec2 = vec2(124.0, 96.0);

fn card(ui: &mut Ui, selected: bool) -> (Rect, Response) {
    let (rect, response) = ui.allocate_exact_size(CARD, Sense::click());
    let fill = if response.hovered() { theme::SURFACE_HOVER } else { theme::SURFACE };
    ui.painter().rect_filled(rect, 8.0, fill);
    if selected {
        ui.painter().rect_stroke(rect, 8.0, Stroke::new(2.0, theme::accent()), StrokeKind::Inside);
    }
    (rect, response)
}

fn paint_thumb(ui: &Ui, rect: Rect, tex: &TextureHandle) {
    let area = Rect::from_min_max(rect.min + vec2(6.0, 6.0), pos2(rect.max.x - 6.0, rect.max.y - 24.0));
    let size = tex.resolution_vec2();
    let s = (area.width() / size.x).min(area.height() / size.y);
    let r = Rect::from_center_size(area.center(), size * s);
    ui.painter().image(tex.id(), r, FULL_UV, Color32::WHITE);
}

fn warning_badge(ui: &Ui, rect: Rect) {
    ui.painter().text(
        pos2(rect.max.x - 10.0, rect.min.y + 10.0),
        Align2::CENTER_CENTER,
        icons::glyph(Icon::TriangleAlert),
        FontId::proportional(14.0),
        theme::WARN,
    );
}

fn paint_caption(ui: &Ui, rect: Rect, left: &str, right: &str, color: Color32) {
    let y = rect.max.y - 13.0;
    let font = FontId::proportional(12.0);
    ui.painter().text(pos2(rect.min.x + 9.0, y), Align2::LEFT_CENTER, left, font.clone(), color);
    ui.painter().text(pos2(rect.max.x - 9.0, y), Align2::RIGHT_CENTER, right, font, theme::TEXT_DIM);
}

pub struct LiveCard<'a> {
    pub thumb: Option<&'a TextureHandle>,
    pub busy: bool,
    pub label: String,
    pub warnings: Vec<String>,
}

pub fn strip(ui: &mut Ui, outputs: &[Output], shown: Shown, live: Option<LiveCard>) -> Option<Action> {
    let mut action = None;
    egui::ScrollArea::horizontal().auto_shrink([false, true]).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if let Some(live) = live {
                let (rect, response) = card(ui, shown == Shown::Live);
                if let Some(t) = live.thumb {
                    paint_thumb(ui, rect, t);
                }
                let dot = if live.busy { theme::WARN } else { theme::SUCCESS };
                ui.painter().circle_filled(pos2(rect.min.x + 12.0, rect.max.y - 13.0), 3.5, dot);
                let y = rect.max.y - 13.0;
                ui.painter().text(pos2(rect.min.x + 20.0, y), Align2::LEFT_CENTER, "Live", FontId::proportional(12.0), theme::TEXT);
                ui.painter().text(pos2(rect.max.x - 9.0, y), Align2::RIGHT_CENTER, &live.label, FontId::proportional(12.0), theme::TEXT_DIM);
                let mut tooltip = String::from("Live preview at reduced size. Follows every change of the settings.");
                for w in &live.warnings {
                    tooltip += &format!("\n{w}");
                }
                if !live.warnings.is_empty() {
                    warning_badge(ui, rect);
                }
                if response.on_hover_text(tooltip).clicked() {
                    action = Some(Action::Show(Shown::Live));
                }
            }
            for o in outputs {
                let (rect, response) = card(ui, shown == Shown::Output(o.id));
                let mut tooltip = format!("Output {}  |  {}", o.id, o.settings.label());
                match &o.state {
                    OutputState::Done(d) => {
                        paint_thumb(ui, rect, &d.thumb);
                        tooltip += &format!("\nRendered in {:.1} s", d.elapsed.as_secs_f64());
                        if !d.result.warnings.is_empty() {
                            warning_badge(ui, rect);
                            for w in &d.result.warnings {
                                tooltip += &format!("\n{}", warning_text(w, &o.files));
                            }
                        }
                    }
                    OutputState::Queued | OutputState::Running { .. } => {
                        let f = match o.state {
                            OutputState::Running { fraction, .. } => fraction,
                            _ => 0.0,
                        };
                        let bar = Rect::from_min_max(pos2(rect.min.x + 10.0, rect.center().y - 4.0), pos2(rect.max.x - 10.0, rect.center().y + 2.0));
                        ui.painter().rect_filled(bar, 3.0, theme::CANVAS);
                        let fill = Rect::from_min_max(bar.min, pos2(bar.min.x + bar.width() * f, bar.max.y));
                        ui.painter().rect_filled(fill, 3.0, theme::accent());
                        let text = if matches!(o.state, OutputState::Queued) { "Queued".to_string() } else { format!("{:.0} %", f * 100.0) };
                        ui.painter().text(
                            pos2(rect.center().x, rect.center().y - 18.0),
                            Align2::CENTER_CENTER,
                            text,
                            FontId::proportional(12.0),
                            theme::TEXT_DIM,
                        );
                        ui.ctx().request_repaint();
                    }
                    OutputState::Failed(e) => {
                        ui.painter().text(
                            rect.center() - vec2(0.0, 10.0),
                            Align2::CENTER_CENTER,
                            icons::glyph(Icon::TriangleAlert),
                            FontId::proportional(20.0),
                            theme::ERROR,
                        );
                        tooltip += &format!("\nFailed: {e}");
                    }
                    OutputState::Cancelled => {
                        ui.painter().text(
                            rect.center() - vec2(0.0, 10.0),
                            Align2::CENTER_CENTER,
                            "Canceled",
                            FontId::proportional(12.0),
                            theme::TEXT_DIM,
                        );
                    }
                }
                paint_caption(ui, rect, &o.title(), &o.settings.label(), theme::TEXT);
                let response = response.on_hover_text(tooltip);
                if response.clicked() {
                    action = Some(Action::Show(Shown::Output(o.id)));
                }
                response.context_menu(|ui| {
                    if o.is_active() && ui.button(icons::with_label(Icon::CircleStop, "Cancel")).clicked() {
                        action = Some(Action::Cancel(o.id));
                    }
                    if o.done().is_some() && ui.button(icons::with_label(Icon::Save, "Save…")).clicked() {
                        action = Some(Action::Save(o.id));
                    }
                    if ui.button(icons::with_label(Icon::Trash2, "Remove")).clicked() {
                        action = Some(Action::Remove(o.id));
                    }
                    ui.separator();
                    if ui.button("Remove All Outputs").clicked() {
                        action = Some(Action::RemoveAll);
                    }
                });
            }
        });
    });
    action
}
