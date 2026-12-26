//! Keyboard shortcuts window

use crate::keys::KeyText;
use crate::menu::Command;
use crate::theme;
use eframe::egui::{self, Frame, Key, Modifiers, RichText, Ui, Vec2, ViewportBuilder, ViewportId, vec2};

const MARGIN: i8 = 20;

#[derive(Default)]
pub struct Shortcuts {
    pub open: bool,
    /// Window size that fits the list. Fonts and key names differ per platform, so window
    /// stays hidden until the list was laid out once.
    size: Option<Vec2>,
}

impl Shortcuts {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let window = ViewportBuilder::default()
            .with_title(Command::Shortcuts.label())
            .with_inner_size(self.size.unwrap_or(vec2(900.0, 700.0)))
            .with_visible(self.size.is_some())
            .with_resizable(false)
            .with_minimize_button(false)
            .with_maximize_button(false);
        let (close, size) = ctx.show_viewport_immediate(ViewportId::from_hash_of("shortcuts"), window, |ui, _| {
            let frame = Frame::new().fill(theme::panel()).inner_margin(MARGIN);
            let shown = egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                ui.scope(list).response.rect.size()
            });
            // native menu on macOS takes the shortcut before it gets here
            let toggle = Command::Shortcuts.shortcut();
            let close = ui.input_mut(|i| {
                i.viewport().close_requested() || i.consume_key(Modifiers::NONE, Key::Escape) || toggle.is_some_and(|sc| i.consume_shortcut(&sc))
            });
            (close, shown.inner + Vec2::splat(2.0 * f32::from(MARGIN)))
        });
        if self.size != Some(size) {
            self.size = Some(size);
            ctx.request_repaint();
        }
        if close {
            self.open = false;
        }
    }
}

fn list(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let keys = || KeyText::new(&ctx, 13.5, theme::text());
    let text = |t: &str| keys().text(t);
    let key = |c: Command| keys().command(c);
    let pair = |a: Command, b: Command| key(a).text("  ").command(b);
    let left = vec![
        (
            "Files",
            vec![
                (key(Command::OpenFolder), "Open folder"),
                (key(Command::OpenImages), "Open images"),
                (pair(Command::OpenProject, Command::SaveProject), "Open, save project"),
                (key(Command::Render), "Render"),
                (key(Command::CancelRender), "Cancel render"),
                (key(Command::Save), "Save output"),
            ],
        ),
        (
            "Sources",
            vec![
                (pair(Command::CheckAll, Command::UncheckAll), "Check, uncheck all"),
                (pair(Command::PreviousSource, Command::NextSource), "Previous, next source"),
            ],
        ),
        (
            "View",
            vec![
                (key(Command::Stack).text(" to ").command(Command::View3d), "Stack, Retouch, Export, 3D"),
                (key(Command::DepthMap), "Depth map"),
                (pair(Command::ZoomIn, Command::ZoomOut), "Zoom in, out"),
                (key(Command::Fit), "Fit to window"),
                (key(Command::ActualPixels), "Actual pixels"),
                (text("Double-click"), "Fit or actual pixels"),
                (text("Pinch, wheel"), "Zoom at the pointer"),
                (text("Scroll, right-drag"), "Pan"),
            ],
        ),
    ];
    let right = vec![
        (
            "Retouch",
            vec![
                (keys().key("[").text("  ").key("]"), "Brush size"),
                (keys().key("Space").text("-drag"), "Pan"),
                (keys().alt().text("-click"), "Set the clone source"),
                (keys().key("F9"), "Select the sharpest frame here"),
                (pair(Command::Undo, Command::Redo), "Undo, redo stroke"),
            ],
        ),
        (
            "3D",
            vec![
                (text("Drag, scroll"), "Turn"),
                (text("Pinch, wheel"), "Zoom"),
                (text("Right-drag"), "Move"),
                (text("Double-click, ").command(Command::Fit), "Reset the view"),
            ],
        ),
        ("stackrr", vec![(key(Command::Settings), "Settings"), (key(Command::Shortcuts), "This list")]),
    ];
    // One grid per column, the descriptions line up across its sections.
    let column = |ui: &mut Ui, id: &str, groups: Vec<(&str, Vec<(KeyText, &str)>)>| {
        egui::Grid::new(id).num_columns(2).spacing(vec2(14.0, 5.0)).show(ui, |ui| {
            for (i, (title, rows)) in groups.into_iter().enumerate() {
                let top = if i == 0 { 0.0 } else { 10.0 };
                ui.vertical(|ui| {
                    ui.add_space(top);
                    ui.label(RichText::new(title.to_uppercase()).size(11.0).strong().color(theme::text_dim()));
                });
                ui.end_row();
                for (keys, what) in rows {
                    ui.label(keys);
                    ui.label(RichText::new(what).color(theme::text_dim()));
                    ui.end_row();
                }
            }
        });
    };
    ui.horizontal_top(|ui| {
        column(ui, "left", left);
        ui.add_space(20.0);
        column(ui, "right", right);
    });
}
