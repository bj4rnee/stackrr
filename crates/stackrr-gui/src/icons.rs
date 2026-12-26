use crate::theme;
use eframe::egui::{Button, Response, RichText, Ui, WidgetText, vec2};
pub use lucide_icons::Icon;

pub fn glyph(icon: Icon) -> String {
    icon.unicode().to_string()
}

pub fn with_label(icon: Icon, label: &str) -> String {
    format!("{}  {label}", icon.unicode())
}

pub fn rich(icon: Icon, size: f32) -> RichText {
    RichText::new(glyph(icon)).size(size)
}

/// Square toolbar button, framed only on hover.
pub fn button(ui: &mut Ui, icon: Icon, tooltip: impl Into<WidgetText>) -> Response {
    ui.add(Button::new(rich(icon, 16.0)).frame_when_inactive(false).min_size(vec2(30.0, 28.0))).on_hover_text(tooltip)
}

pub fn small_button(ui: &mut Ui, icon: Icon, tooltip: impl Into<WidgetText>) -> Response {
    ui.add(Button::new(rich(icon, 14.0)).frame_when_inactive(false).min_size(vec2(24.0, 22.0))).on_hover_text(tooltip)
}

pub fn toggle(ui: &mut Ui, selected: bool, icon: Icon, tooltip: impl Into<WidgetText>) -> Response {
    let text = rich(icon, 16.0).color(theme::choice_text(selected));
    ui.add(Button::selectable(selected, text).min_size(vec2(30.0, 28.0))).on_hover_text(tooltip)
}
