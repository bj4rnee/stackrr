//! Colors, fonts + widget style. Light or dark follows the system on macOS and Windows.
//! `STACKRR_THEME=light|dark|system` overrides. Linux has no common way to tell -> dark theme used.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke, TextStyle, Theme, ThemePreference, Visuals, vec2,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Colors of theme.
struct Palette {
    light: bool,
    /// Behind images, under segmented controls and in text fields.
    canvas: Color32,
    panel: Color32,
    /// Buttons and cards.
    surface: Color32,
    surface_hover: Color32,
    surface_active: Color32,
    /// Slider rails and handles.
    rail: Color32,
    /// Unfilled part of progress bars.
    track: Color32,
    /// Outline of an unchecked box.
    check: Color32,
    border: Color32,
    /// Outlines on the canvas.
    outline: Color32,
    divider: Color32,
    text: Color32,
    text_dim: Color32,
    /// Button text at rest.
    text_button: Color32,
    warn: Color32,
    error: Color32,
    success: Color32,
    /// Fill of buttons that lose work at rest, hovered and pressed, then their text.
    danger: [Color32; 4],
    /// Captions over images: background, then text.
    caption: [Color32; 2],
    /// Accent share of selected rows, mixed into `canvas` (dark) or `panel` (light).
    soft: f32,
}

const DARK: Palette = Palette {
    light: false,
    canvas: Color32::from_rgb(22, 22, 25),
    panel: Color32::from_rgb(31, 31, 35),
    surface: Color32::from_rgb(41, 41, 46),
    surface_hover: Color32::from_rgb(52, 52, 58),
    surface_active: Color32::from_rgb(62, 62, 70),
    rail: Color32::from_rgb(41, 41, 46),
    track: Color32::from_rgb(22, 22, 25),
    check: Color32::from_rgb(62, 62, 70),
    border: Color32::from_rgb(48, 48, 54),
    outline: Color32::from_rgb(48, 48, 54),
    divider: Color32::from_rgb(72, 72, 80),
    text: Color32::from_rgb(228, 228, 232),
    text_dim: Color32::from_rgb(146, 146, 156),
    text_button: Color32::from_rgb(208, 208, 214),
    warn: Color32::from_rgb(242, 178, 64),
    error: Color32::from_rgb(238, 92, 86),
    success: Color32::from_rgb(92, 196, 120),
    danger: [Color32::from_rgb(78, 36, 38), Color32::from_rgb(100, 44, 46), Color32::from_rgb(120, 52, 54), Color32::from_rgb(255, 190, 184)],
    caption: [Color32::from_black_alpha(150), Color32::from_rgb(228, 228, 232)],
    soft: 0.3,
};

const LIGHT: Palette = Palette {
    light: true,
    canvas: Color32::from_rgb(226, 226, 230),
    panel: Color32::from_rgb(246, 246, 248),
    surface: Color32::from_rgb(233, 233, 237),
    surface_hover: Color32::from_rgb(223, 223, 228),
    surface_active: Color32::from_rgb(206, 206, 213),
    rail: Color32::from_rgb(214, 214, 220),
    track: Color32::from_rgb(206, 206, 213),
    check: Color32::from_rgb(158, 158, 167),
    border: Color32::from_rgb(222, 222, 227),
    outline: Color32::from_rgb(196, 196, 204),
    divider: Color32::from_rgb(200, 200, 207),
    text: Color32::from_rgb(29, 29, 33),
    text_dim: Color32::from_rgb(88, 88, 97),
    text_button: Color32::from_rgb(44, 44, 50),
    warn: Color32::from_rgb(142, 86, 0),
    error: Color32::from_rgb(196, 43, 28),
    success: Color32::from_rgb(15, 123, 15),
    danger: [Color32::from_rgb(252, 228, 227), Color32::from_rgb(248, 213, 211), Color32::from_rgb(242, 198, 195), Color32::from_rgb(176, 36, 28)],
    // white at 80 %, premultiplied
    caption: [Color32::from_rgba_premultiplied(205, 205, 205, 205), Color32::from_rgb(29, 29, 33)],
    soft: 0.2,
};

/// Whether this frame is drawn light. Set by [`sync`].
static LIGHT_THEME: AtomicBool = AtomicBool::new(false);

fn palette() -> &'static Palette {
    if LIGHT_THEME.load(Ordering::Relaxed) { &LIGHT } else { &DARK }
}

/// Pick the colors of the theme egui draws this frame with. Call first thing in every frame.
pub fn sync(ctx: &egui::Context) {
    LIGHT_THEME.store(ctx.theme() == Theme::Light, Ordering::Relaxed);
}

pub fn canvas() -> Color32 {
    palette().canvas
}

pub fn panel() -> Color32 {
    palette().panel
}

pub fn surface() -> Color32 {
    palette().surface
}

pub fn surface_hover() -> Color32 {
    palette().surface_hover
}

pub fn surface_active() -> Color32 {
    palette().surface_active
}

pub fn track() -> Color32 {
    palette().track
}

pub fn check_outline() -> Color32 {
    palette().check
}

pub fn border() -> Color32 {
    palette().border
}

pub fn outline() -> Color32 {
    palette().outline
}

pub fn divider() -> Color32 {
    palette().divider
}

pub fn text() -> Color32 {
    palette().text
}

pub fn text_dim() -> Color32 {
    palette().text_dim
}

pub fn warn() -> Color32 {
    palette().warn
}

pub fn error() -> Color32 {
    palette().error
}

pub fn success() -> Color32 {
    palette().success
}

/// Background and text of captions over images.
pub fn caption() -> (Color32, Color32) {
    let [fill, text] = palette().caption;
    (fill, text)
}

pub const RADIUS: u8 = 6;

/// The accent for dark and for light backgrounds.
#[derive(Clone, Copy, PartialEq)]
struct Accent {
    dark: Color32,
    light: Color32,
}

static ACCENT: Mutex<Option<Accent>> = Mutex::new(None);

fn read_accent() -> Accent {
    system_accent().unwrap_or(Accent { dark: Color32::from_rgb(82, 139, 255), light: Color32::from_rgb(36, 99, 224) })
}

fn accents() -> Accent {
    *ACCENT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(read_accent)
}

fn accent_of(p: &Palette) -> Color32 {
    if p.light { accents().light } else { accents().dark }
}

/// Windows settings changed: pick up a new accent, and set the title bar theme again, which winit
/// put back to the system's.
#[cfg(windows)]
pub fn settings_changed(ctx: &egui::Context) {
    let accent = read_accent();
    if ACCENT.lock().unwrap_or_else(|e| e.into_inner()).replace(accent) != Some(accent) {
        ctx.set_visuals_of(Theme::Dark, visuals(&DARK));
        ctx.set_visuals_of(Theme::Light, visuals(&LIGHT));
    }
    let window = match ctx.options(|o| o.theme_preference) {
        ThemePreference::Dark => egui::SystemTheme::Dark,
        ThemePreference::Light => egui::SystemTheme::Light,
        ThemePreference::System => return,
    };
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(window));
}

/// The system accent color on macOS and Windows, blue elsewhere.
pub fn accent() -> Color32 {
    accent_of(palette())
}

fn soft_of(p: &Palette) -> Color32 {
    let base = if p.light { p.panel } else { p.canvas };
    base.lerp_to_gamma(accent_of(p), p.soft)
}

/// The accent blended into the background, for selected rows.
pub fn accent_soft() -> Color32 {
    soft_of(palette())
}

fn on_accent_of(p: &Palette) -> Color32 {
    let [r, g, b, _] = accent_of(p).to_array();
    let luma = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    // light mode fills more with the accent, so text needs more contrast
    let bright = if p.light { 120.0 } else { 170.0 };
    if luma > bright { Color32::from_rgb(24, 24, 28) } else { Color32::WHITE }
}

/// Text and marks drawn on the accent color.
pub fn on_accent() -> Color32 {
    on_accent_of(palette())
}

/// Text of a button that is one of a group or a toggle.
pub fn choice_text(selected: bool) -> Color32 {
    let p = palette();
    match (selected, p.light) {
        (false, true) => p.text_button,
        (false, false) => p.text_dim,
        (true, true) => on_accent_of(p),
        (true, false) => p.text,
    }
}

/// `STACKRR_THEME`, else the system's theme on macOS and Windows and dark elsewhere.
fn preference() -> ThemePreference {
    let system = if cfg!(any(target_os = "macos", windows)) { ThemePreference::System } else { ThemePreference::Dark };
    let Ok(value) = std::env::var("STACKRR_THEME") else { return system };
    match value.trim().to_ascii_lowercase().as_str() {
        "dark" => ThemePreference::Dark,
        "light" => ThemePreference::Light,
        "" | "system" => system,
        _ => {
            eprintln!("stackrr: STACKRR_THEME={value} is not dark, light or system. Ignored.");
            system
        }
    }
}

/// `controlAccentColor` as it resolves in dark and in light appearance, a little
/// darker in light mode (white text stays readable).
#[cfg(target_os = "macos")]
fn system_accent() -> Option<Accent> {
    use objc2_app_kit::{NSAppearance, NSAppearanceName, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor, NSColorSpace};
    use std::cell::Cell;
    let channel = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let resolve = |name: &NSAppearanceName| {
        let appearance = NSAppearance::appearanceNamed(name)?;
        let color = Cell::new(None);
        appearance.performAsCurrentDrawingAppearance(&block2::StackBlock::new(|| {
            let c = NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace());
            color.set(c.map(|c| Color32::from_rgb(channel(c.redComponent()), channel(c.greenComponent()), channel(c.blueComponent()))));
        }));
        color.get()
    };
    // SAFETY: AppKit's constant appearance names.
    let (dark, light) = unsafe { (NSAppearanceNameDarkAqua, NSAppearanceNameAqua) };
    Some(Accent { dark: resolve(dark)?, light: resolve(light)?.lerp_to_gamma(Color32::BLACK, 0.12) })
}

/// The accent color, and on light backgrounds the darker shade Windows itself uses there.
#[cfg(windows)]
fn system_accent() -> Option<Accent> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW};
    let read = |key: &str, name: &str, kind: u32, buf: &mut [u8]| {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (key, name, mut size) = (wide(key), wide(name), buf.len() as u32);
        // SAFETY: NUL-terminated strings and a buffer of `size` bytes.
        let status =
            unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), kind, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size) };
        status == 0
    };
    // 0xAABBGGRR
    let mut rgba = [0u8; 4];
    if !read("Software\\Microsoft\\Windows\\DWM", "AccentColor", RRF_RT_REG_DWORD, &mut rgba) {
        return None;
    }
    let dark = Color32::from_rgb(rgba[0], rgba[1], rgba[2]);
    // RGBA shades from light 3 to dark 3. Light theme buttons use dark 1.
    let mut shades = [0u8; 32];
    let light = if read("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent", "AccentPalette", RRF_RT_REG_BINARY, &mut shades) {
        Color32::from_rgb(shades[16], shades[17], shades[18])
    } else {
        dark.lerp_to_gamma(Color32::BLACK, 0.2)
    };
    Some(Accent { dark, light })
}

#[cfg(not(any(target_os = "macos", windows)))]
fn system_accent() -> Option<Accent> {
    None
}

/// What Windows paints in a growing window before the next frame: the panel color instead of
/// black strips. Cheap when the theme didn't change.
#[cfg(windows)]
pub fn set_window_background(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    use std::sync::atomic::AtomicU32;
    use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GCLP_HBRBACKGROUND, SetClassLongPtrW};
    static PAINTED: AtomicU32 = AtomicU32::new(u32::MAX);
    let [r, g, b, _] = panel().to_array();
    let rgb = r as u32 | (g as u32) << 8 | (b as u32) << 16;
    if PAINTED.load(Ordering::Relaxed) == rgb {
        return;
    }
    let Ok(RawWindowHandle::Win32(h)) = window.window_handle().map(|h| h.as_raw()) else { return };
    // SAFETY: live window of this process. The class gives up the old brush, so it is ours to free.
    unsafe {
        let brush = CreateSolidBrush(rgb);
        if brush.is_null() {
            return;
        }
        let old = SetClassLongPtrW(h.hwnd.get() as _, GCLP_HBRBACKGROUND, brush as isize);
        if old != 0 {
            DeleteObject(old as _);
        }
    }
    PAINTED.store(rgb, Ordering::Relaxed);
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

fn visuals(p: &Palette) -> Visuals {
    let mut v = if p.light { Visuals::light() } else { Visuals::dark() };
    let r = CornerRadius::same(RADIUS);
    v.panel_fill = p.panel;
    v.window_fill = p.panel;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = p.canvas;
    v.faint_bg_color = p.surface;
    v.override_text_color = None;
    // shortcuts in menus, egui fades too much on light backgrounds
    v.weak_text_color = p.light.then_some(p.text_dim);
    // Selected buttons and slider fills. A tint looks switched off on light backgrounds.
    let (fill, mark) = if p.light { (accent_of(p), on_accent_of(p)) } else { (soft_of(p), accent_of(p)) };
    v.selection.bg_fill = fill;
    v.selection.stroke = Stroke::new(1.0, mark);
    v.hyperlink_color = accent_of(p);
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.error;
    v.slider_trailing_fill = true;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.panel;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text_dim);
    w.noninteractive.corner_radius = r;
    for (wv, fill) in
        [(&mut w.inactive, p.surface), (&mut w.hovered, p.surface_hover), (&mut w.active, p.surface_active), (&mut w.open, p.surface_hover)]
    {
        wv.bg_fill = fill;
        wv.weak_bg_fill = fill;
        wv.bg_stroke = Stroke::NONE;
        wv.fg_stroke = Stroke::new(1.0, p.text);
        wv.corner_radius = r;
        wv.expansion = 0.0;
    }
    w.inactive.fg_stroke = Stroke::new(1.0, p.text_button);
    w.inactive.bg_fill = p.rail;
    v
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(font_definitions());
    // egui keeps the title bar (and the app appearance on macOS) in step with this
    ctx.options_mut(|o| {
        o.theme_preference = preference();
        o.fallback_theme = Theme::Dark;
        o.sync_window_theme = true;
    });
    ctx.set_visuals_of(Theme::Dark, visuals(&DARK));
    ctx.set_visuals_of(Theme::Light, visuals(&LIGHT));

    ctx.all_styles_mut(|s| {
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

/// Main button of a view, filled with accent. Disabled in light mode it is gray: white
/// text on a faded accent is unreadable.
pub fn accent_button(ui: &mut egui::Ui, enabled: bool, text: String, min_size: egui::Vec2) -> egui::Response {
    let p = palette();
    let (fill, color) = if p.light && !enabled { (p.surface_active, p.text_button) } else { (accent_of(p), on_accent_of(p)) };
    ui.add_enabled(enabled, egui::Button::new(egui::RichText::new(text).color(color)).fill(fill).min_size(min_size))
}

/// button for a choice that loses work: muted red fill with red text.
pub fn danger_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let [rest, hovered, pressed, label] = palette().danger;
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (wv, fill) in [(&mut w.inactive, rest), (&mut w.hovered, hovered), (&mut w.active, pressed)] {
            wv.bg_fill = fill;
            wv.weak_bg_fill = fill;
            wv.fg_stroke = Stroke::new(1.0, label);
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
