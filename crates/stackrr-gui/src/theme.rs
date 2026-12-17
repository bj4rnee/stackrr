use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke, TextStyle, Visuals, vec2};
use std::sync::{Arc, OnceLock};

pub const CANVAS: Color32 = Color32::from_rgb(22, 22, 25);
pub const PANEL: Color32 = Color32::from_rgb(31, 31, 35);
pub const SURFACE: Color32 = Color32::from_rgb(41, 41, 46);
pub const SURFACE_HOVER: Color32 = Color32::from_rgb(52, 52, 58);
pub const SURFACE_ACTIVE: Color32 = Color32::from_rgb(62, 62, 70);
pub const BORDER: Color32 = Color32::from_rgb(48, 48, 54);
pub const DIVIDER: Color32 = Color32::from_rgb(72, 72, 80);
pub const TEXT: Color32 = Color32::from_rgb(228, 228, 232);
pub const TEXT_DIM: Color32 = Color32::from_rgb(146, 146, 156);
pub const WARN: Color32 = Color32::from_rgb(242, 178, 64);
pub const ERROR: Color32 = Color32::from_rgb(238, 92, 86);
pub const SUCCESS: Color32 = Color32::from_rgb(92, 196, 120);

pub const RADIUS: u8 = 6;

static ACCENT: OnceLock<Color32> = OnceLock::new();

/// The system accent colour on macOS and Windows, blue elsewhere.
pub fn accent() -> Color32 {
    *ACCENT.get_or_init(|| system_accent().unwrap_or(Color32::from_rgb(82, 139, 255)))
}

/// The accent blended into the canvas, for selected items.
pub fn accent_soft() -> Color32 {
    CANVAS.lerp_to_gamma(accent(), 0.3)
}

/// Text and marks drawn on the accent colour.
pub fn on_accent() -> Color32 {
    let [r, g, b, _] = accent().to_array();
    let luma = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    if luma > 170.0 { Color32::from_rgb(24, 24, 28) } else { Color32::WHITE }
}

#[cfg(target_os = "macos")]
fn system_accent() -> Option<Color32> {
    use objc2_app_kit::{NSColor, NSColorSpace};
    let c = NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let channel = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(Color32::from_rgb(channel(c.redComponent()), channel(c.greenComponent()), channel(c.blueComponent())))
}

#[cfg(windows)]
fn system_accent() -> Option<Color32> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name) = (wide("Software\\Microsoft\\Windows\\DWM"), wide("AccentColor"));
    let (mut abgr, mut size) = (0u32, 4u32);
    // SAFETY: valid NUL-terminated strings and a 4-byte buffer for a REG_DWORD.
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&raw mut abgr).cast(), &mut size)
    };
    (status == 0).then(|| Color32::from_rgb(abgr as u8, (abgr >> 8) as u8, (abgr >> 16) as u8))
}

/// painted in growing window before next frame. This function helps with black strips on resize.
#[cfg(windows)]
pub fn set_window_background(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Graphics::Gdi::CreateSolidBrush;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GCLP_HBRBACKGROUND, SetClassLongPtrW};
    let Ok(RawWindowHandle::Win32(h)) = window.window_handle().map(|h| h.as_raw()) else { return };
    let rgb = PANEL.r() as u32 | (PANEL.g() as u32) << 8 | (PANEL.b() as u32) << 16;
    // SAFETY: live window of this process. The brush is set for process lifetime
    unsafe {
        let brush = CreateSolidBrush(rgb);
        if !brush.is_null() {
            SetClassLongPtrW(h.hwnd.get() as _, GCLP_HBRBACKGROUND, brush as isize);
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn system_accent() -> Option<Color32> {
    None
}

const UI_FONTS: &[&str] = &[
    "/System/Library/Fonts/SFNS.ttf",
    "C:\\Windows\\Fonts\\segoeui.ttf",
    "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
    "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
    "/usr/share/fonts/cantarell/Cantarell-VF.otf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

/// Downward shifts in em that center the capitals of `font` and a full-em icon in its line box.
fn centering(font: &FontData) -> (f32, f32) {
    use skrifa::MetadataProvider;
    use skrifa::instance::{LocationRef, Size};
    let Ok(face) = skrifa::FontRef::from_index((*font.font).as_ref(), font.index) else { return (0.0, 0.0) };
    let m = face.metrics(Size::unscaled(), LocationRef::default());
    let em = m.units_per_em as f32;
    // line box center above the baseline (descent is negative, the line gap goes below)
    let mid = (m.ascent + m.descent - m.leading) / (2.0 * em);
    let text = m.cap_height.map_or(0.0, |cap| cap / (2.0 * em) - mid);
    (text, 0.5 - mid)
}

fn font_definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    if let Some(bytes) = UI_FONTS.iter().find_map(|p| std::fs::read(p).ok()) {
        let mut ui = FontData::from_owned(bytes);
        // SF defaults to its large-text design (opsz 28). macOS draws text up to 17 pt at opsz 17.
        if cfg!(target_os = "macos") {
            let coords = egui::epaint::text::VariationCoords::new([(b"opsz", 17.0)]);
            ui = ui.tweak(egui::FontTweak { coords, ..Default::default() });
        }
        fonts.font_data.insert("ui".into(), Arc::new(ui));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "ui".into());
    }

    // Widgets center the line box. Segoe UI capitals sit low, Lucide icons on text baseline sit high.
    let mut icon_shift = 0.0;
    let primary = fonts.families.get(&FontFamily::Proportional).and_then(|f| f.first()).cloned();
    if let Some(name) = primary
        && let Some(data) = fonts.font_data.get(&name)
    {
        let (text_shift, icon) = centering(data);
        let mut data = (**data).clone();
        data.tweak.y_offset_factor = text_shift;
        fonts.font_data.insert(name, Arc::new(data));
        icon_shift = icon;
    }
    let lucide = FontData::from_static(lucide_icons::LUCIDE_FONT_BYTES).tweak(egui::FontTweak { y_offset_factor: icon_shift, ..Default::default() });
    fonts.font_data.insert("lucide".into(), Arc::new(lucide));
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push("lucide".into());
    }
    fonts
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(font_definitions());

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
    v.selection.bg_fill = accent_soft();
    v.selection.stroke = Stroke::new(1.0, accent());
    v.hyperlink_color = accent();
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

/// button for a choice that loses work: muted red fill with light red text.
pub fn danger_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (wv, fill) in [
            (&mut w.inactive, Color32::from_rgb(78, 36, 38)),
            (&mut w.hovered, Color32::from_rgb(100, 44, 46)),
            (&mut w.active, Color32::from_rgb(120, 52, 54)),
        ] {
            wv.bg_fill = fill;
            wv.weak_bg_fill = fill;
            wv.fg_stroke = Stroke::new(1.0, Color32::from_rgb(255, 190, 184));
        }
        ui.button(text)
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::text::{Fonts, TextOptions};

    /// Widgets center the line box, so icons and capitals have to sit at its center.
    #[test]
    fn icons_and_capitals_center_in_the_line_box() {
        let size = 13.5;
        let mut fonts = Fonts::new(TextOptions::default(), font_definitions());
        let text = format!("{}H", lucide_icons::Icon::Play.unicode());
        let galley = fonts.with_pixels_per_point(8.0).layout_no_wrap(text, FontId::proportional(size), Color32::WHITE);
        let row = &galley.rows[0].row;
        let ink_center = |i: usize| {
            let g = &row.glyphs[i];
            g.pos.y + g.uv_rect.offset.y + g.uv_rect.size.y / 2.0
        };
        let (icon, caps, line) = (ink_center(0), ink_center(1), row.size.y / 2.0);
        let tolerance = 0.05 * size;
        assert!((icon - caps).abs() < tolerance, "icon center {icon}, capitals {caps}");
        assert!((caps - line).abs() < tolerance, "capitals center {caps}, line box {line}");
    }
}
