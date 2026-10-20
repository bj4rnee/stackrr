use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke, TextStyle, Visuals, vec2};
use std::sync::Arc;

pub const ACCENT: Color32 = Color32::from_rgb(82, 139, 255);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(40, 58, 96);
pub const CANVAS: Color32 = Color32::from_rgb(22, 22, 25);
pub const PANEL: Color32 = Color32::from_rgb(31, 31, 35);
pub const SURFACE: Color32 = Color32::from_rgb(41, 41, 46);
pub const SURFACE_HOVER: Color32 = Color32::from_rgb(52, 52, 58);
pub const SURFACE_ACTIVE: Color32 = Color32::from_rgb(62, 62, 70);
pub const BORDER: Color32 = Color32::from_rgb(48, 48, 54);
pub const TEXT: Color32 = Color32::from_rgb(228, 228, 232);
pub const TEXT_DIM: Color32 = Color32::from_rgb(146, 146, 156);
pub const WARN: Color32 = Color32::from_rgb(242, 178, 64);
pub const ERROR: Color32 = Color32::from_rgb(238, 92, 86);
pub const SUCCESS: Color32 = Color32::from_rgb(92, 196, 120);

pub const RADIUS: u8 = 6;

const UI_FONTS: &[&str] = &[
    "/System/Library/Fonts/SFNS.ttf",
    "C:\\Windows\\Fonts\\segoeui.ttf",
    "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
    "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
    "/usr/share/fonts/cantarell/Cantarell-VF.otf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    if let Some(bytes) = UI_FONTS.iter().find_map(|p| std::fs::read(p).ok()) {
        fonts.font_data.insert("ui".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "ui".into());
    }
    fonts.font_data.insert("lucide".into(), Arc::new(FontData::from_static(lucide_icons::LUCIDE_FONT_BYTES)));
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push("lucide".into());
    }
    ctx.set_fonts(fonts);

    let mut v = Visuals::dark();
    let r = CornerRadius::same(RADIUS);
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = CANVAS;
    v.faint_bg_color = SURFACE;
    v.override_text_color = None;
    v.selection.bg_fill = ACCENT_SOFT;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = WARN;
    v.error_fg_color = ERROR;
    v.slider_trailing_fill = true;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = PANEL;
    w.noninteractive.weak_bg_fill = PANEL;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_DIM);
    w.noninteractive.corner_radius = r;
    for (wv, fill) in [(&mut w.inactive, SURFACE), (&mut w.hovered, SURFACE_HOVER), (&mut w.active, SURFACE_ACTIVE), (&mut w.open, SURFACE_HOVER)] {
        wv.bg_fill = fill;
        wv.weak_bg_fill = fill;
        wv.bg_stroke = Stroke::NONE;
        wv.fg_stroke = Stroke::new(1.0, TEXT);
        wv.corner_radius = r;
        wv.expansion = 0.0;
    }
    w.inactive.fg_stroke = Stroke::new(1.0, Color32::from_rgb(208, 208, 214));
    ctx.set_visuals(v);

    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(10.0, 5.0);
        s.spacing.interact_size = vec2(24.0, 26.0);
        s.spacing.slider_width = 150.0;
        s.spacing.window_margin = Margin::same(12);
        s.spacing.menu_margin = Margin::same(6);
        s.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(13.5));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(11.5));
        s.text_styles.insert(TextStyle::Heading, FontId::proportional(17.0));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.5));
    });
}
