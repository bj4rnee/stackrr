use crate::display::DisplayTransform;
use crate::icons::{self, Icon};
use crate::jobs::{Cancel, Rendered};
use crate::retouch::Edits;
use crate::settings::StackSettings;
use crate::theme;
use crate::viewer::{FULL_UV, Layer};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, Ui, pos2, vec2};
use stackrr_core::{Stage, Warning};
use std::path::PathBuf;
use std::time::Duration;

pub struct Done {
    pub result: Rendered,
    pub layer: Layer,
    pub depth_layer: Option<Layer>,
    pub thumb: TextureHandle,
    pub elapsed: Duration,
    pub edits: Edits,
    pub stroke_last: Option<egui::Pos2>,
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
    pub frames: Vec<usize>,
    pub state: OutputState,
    pub saved: bool,
    pub cancel: Cancel,
}

impl Done {
    /// Re-display a rectangle of the edited image and depth map.
    pub fn refresh(&mut self, display: &DisplayTransform, r: (usize, usize, usize, usize)) {
        crate::retouch::refresh(&mut self.layer, &self.edits.current, display, r);
        if let (Some(layer), Some(depth)) = (self.depth_layer.as_mut(), self.edits.depth.as_ref())
            && (layer.size[0], layer.size[1]) == (depth.w, depth.h)
        {
            crate::retouch::refresh_depth(layer, depth, r);
        }
    }

    pub fn refresh_all(&mut self, display: &DisplayTransform) {
        let (w, h) = (self.edits.current.w, self.edits.current.h);
        self.refresh(display, (0, 0, w, h));
    }
}

pub fn stage_label(stage: Stage) -> &'static str {
    match stage {
        Stage::Analyse => "Analysing",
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

    /// Position of a source of `session` among this output's frames.
    pub fn frame_index(&self, session: u64, source: usize) -> Option<usize> {
        if self.session != session {
            return None;
        }
        self.frames.iter().position(|&f| f == source)
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, OutputState::Queued | OutputState::Running { .. })
    }

    pub fn title(&self) -> String {
        format!("{}{}", self.id, if self.saved || self.done().is_none() { "" } else { "*" })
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

pub fn warning_text(w: &Warning) -> String {
    match w {
        Warning::BrightnessDeviation(d) => format!("Brightness varies by {:.0} % across the stack", d * 100.0),
        Warning::AbnormalMagnification => "Magnification is not monotonic, check the frame order".into(),
        Warning::WrappedWeights(n) => format!("{n} Method C weights wrapped"),
    }
}

const CARD: egui::Vec2 = vec2(124.0, 96.0);

fn card(ui: &mut Ui, selected: bool) -> (Rect, Response) {
    let (rect, response) = ui.allocate_exact_size(CARD, Sense::click());
    let fill = if response.hovered() { theme::SURFACE_HOVER } else { theme::SURFACE };
    ui.painter().rect_filled(rect, 8.0, fill);
    if selected {
        ui.painter().rect_stroke(rect, 8.0, Stroke::new(2.0, theme::ACCENT), StrokeKind::Inside);
    }
    (rect, response)
}

fn paint_thumb(ui: &Ui, rect: Rect, tex: &TextureHandle) {
    let area = Rect::from_min_max(rect.min + vec2(6.0, 6.0), pos2(rect.max.x - 6.0, rect.max.y - 24.0));
    let size = tex.size_vec2();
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
                let mut tooltip = String::from("Live preview at reduced size, follows the parameters");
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
                let mut tooltip = format!("Output {} | {}", o.id, o.settings.label());
                match &o.state {
                    OutputState::Done(d) => {
                        paint_thumb(ui, rect, &d.thumb);
                        tooltip += &format!("\nRendered in {:.1} s", d.elapsed.as_secs_f64());
                        if !d.result.warnings.is_empty() {
                            warning_badge(ui, rect);
                            for w in &d.result.warnings {
                                tooltip += &format!("\n{}", warning_text(w));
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
                        ui.painter().rect_filled(fill, 3.0, theme::ACCENT);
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
                            "Cancelled",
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
                    if ui.button("Remove all outputs").clicked() {
                        action = Some(Action::RemoveAll);
                    }
                });
            }
        });
    });
    action
}
