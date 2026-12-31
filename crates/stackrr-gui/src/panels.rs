use crate::app::{App, Mode};
use crate::dialogs::{Purpose, Request};
use crate::icons::{self, Icon};
use crate::keys::KeyText;
use crate::menu::Command;
use crate::outputs::{Output, Shown};
use crate::retouch::Tool;
use crate::session::SourceState;
use crate::settings::{AnimationFormat, ExportFormat, StackSettings};
use crate::theme;
use crate::viewer::FULL_UV;
use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Margin, RichText, Sense, Slider, Ui, WidgetText, vec2};
use stackrr_core::Method;
use stackrr_core::depth::LayerAlpha;
use std::path::PathBuf;

pub fn side(app: &mut App, ui: &mut Ui) {
    if app.mode != Mode::Export {
        let height = app.prefs.sources_height.clamp(120.0, (ui.available_height() - 160.0).max(120.0));
        let width = ui.available_width();
        ui.allocate_ui(vec2(width, height), |ui| {
            ui.set_min_size(vec2(width, height));
            sources(app, ui);
        });
        let (rect, handle) = ui.allocate_exact_size(vec2(width, 9.0), Sense::drag());
        if handle.dragged() {
            app.prefs.sources_height = height + handle.drag_delta().y;
        }
        if handle.hovered() || handle.dragged() {
            ui.set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        let color = if handle.hovered() || handle.dragged() { theme::text_dim() } else { theme::border() };
        ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(1.0, color));
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.add_space(6.0);
        match app.mode {
            Mode::Stack => stack_settings(app, ui),
            Mode::Retouch => retouch(app, ui),
            Mode::Export => export(app, ui),
            Mode::View3d => crate::view3d::panel(app, ui),
        }
    });
}

fn no_sources(app: &mut App, ui: &mut Ui) {
    section(ui, "Sources");
    ui.label(
        RichText::new("Open a folder of focus bracket images. JPEG, PNG, TIFF, HEIC, Bayer raws and linear DNGs supported.").color(theme::text_dim()),
    );
    ui.add_space(8.0);
    let w = vec2(ui.available_width(), 30.0);
    if ui.add(egui::Button::new(icons::with_label(Icon::FolderOpen, "Open folder\u{2026}")).min_size(w)).clicked() {
        app.open_dialog(true);
    }
    if ui.add(egui::Button::new(icons::with_label(Icon::ImagePlus, "Open images\u{2026}")).min_size(w)).clicked() {
        app.open_dialog(false);
    }
}

/// Rounded check box drawn in the accent color.
fn check(ui: &mut Ui, checked: &mut bool, enabled: bool, name: &str) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(18.0, 18.0), if enabled { Sense::click() } else { Sense::hover() });
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, *checked, name));
    let r = rect.shrink(1.0);
    let p = ui.painter();
    if *checked {
        p.rect_filled(r, 4.0, if enabled { theme::accent() } else { theme::surface_active() });
        let pts = vec![r.left_center() + vec2(3.5, 0.5), r.center_bottom() + vec2(-1.5, -4.0), r.right_top() + vec2(-3.5, 4.5)];
        p.line(pts, egui::Stroke::new(1.8, theme::on_accent()));
    } else {
        let stroke = if response.hovered() { theme::text_dim() } else { theme::check_outline() };
        p.rect_stroke(r, 4.0, egui::Stroke::new(1.5, stroke), egui::StrokeKind::Inside);
    }
    response
}

pub fn check_row(ui: &mut Ui, checked: &mut bool, label: &str) -> egui::Response {
    check_row_tagged(ui, checked, label, false)
}

/// A check row with a small "Experimental" tag after its label.
fn check_row_tagged(ui: &mut Ui, checked: &mut bool, label: &str, experimental: bool) -> egui::Response {
    ui.horizontal(|ui| {
        let enabled = ui.is_enabled();
        let mut r = check(ui, checked, enabled, label);
        let text =
            ui.add(egui::Label::new(RichText::new(label).color(if enabled { theme::text() } else { theme::text_dim() })).sense(Sense::click()));
        if text.clicked() && enabled {
            *checked = !*checked;
            r.mark_changed();
        }
        if experimental {
            ui.add_space(2.0);
            experimental_tag(ui);
        }
        r | text
    })
    .inner
}

/// A small amber tag for features that are still being tried out.
fn experimental_tag(ui: &mut Ui) {
    let galley = ui.painter().layout_no_wrap("Experimental".into(), egui::FontId::proportional(10.5), theme::warn());
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(10.0, 4.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 4.0, theme::panel().lerp_to_gamma(theme::warn(), 0.14));
    p.galley(rect.center() - galley.size() / 2.0, galley, theme::warn());
}

/// Short notes in small text, one bullet each.
pub fn notes(ui: &mut Ui, lines: &[&str]) {
    for line in lines {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let row = ui.ctx().fonts_mut(|f| f.row_height(&egui::FontId::proportional(12.0)));
            let (dot, _) = ui.allocate_exact_size(vec2(4.0, row), Sense::hover());
            ui.painter().circle_filled(dot.center(), 2.0, theme::text_dim());
            ui.add(egui::Label::new(RichText::new(*line).size(12.0).color(theme::text_dim())).wrap());
        });
    }
}

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(title.to_uppercase()).size(11.0).strong().color(theme::text_dim()));
    ui.add_space(2.0);
}

fn sources(app: &mut App, ui: &mut Ui) {
    if app.session.is_none() {
        return no_sources(app, ui);
    }
    let ctx = ui.ctx().clone();
    let mut command = None;
    ui.horizontal(|ui| {
        let (enabled, total) = app.session.as_ref().map(|s| (s.sources.iter().filter(|x| x.checked()).count(), s.sources.len())).unwrap_or_default();
        ui.label(RichText::new(format!("SOURCES  {enabled}/{total}")).size(11.0).strong().color(theme::text_dim()));
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let menu = icons::small_button(ui, Icon::Ellipsis, "Check or uncheck");
            egui::Popup::menu(&menu).show(|ui| {
                for c in [Command::CheckAll, Command::CheckEverySecond, Command::CheckEveryThird, Command::UncheckAll] {
                    if ui.button(c.label()).clicked() {
                        command = Some(c);
                    }
                }
            });
            let sort = icons::small_button(ui, Icon::ArrowDownWideNarrow, "Sort order");
            egui::Popup::menu(&sort).show(|ui| {
                for c in [Command::SortByName, Command::SortByCaptureTime] {
                    if ui.radio(app.command_state(c).1, c.label()).clicked() {
                        command = Some(c);
                    }
                }
                ui.separator();
                let mut reversed = app.command_state(Command::ReverseOrder).1;
                if ui.checkbox(&mut reversed, Command::ReverseOrder.label()).clicked() {
                    command = Some(Command::ReverseOrder);
                }
            });
        });
    });
    if let Some(c) = command {
        app.run(&ctx, c);
    }
    let Some(s) = &mut app.session else { return };
    ui.add_space(2.0);
    let selected = s.selected;
    let scroll = s.scrolled_to != Some(selected);
    let mut clicked = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for (i, src) in s.sources.iter_mut().enumerate() {
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
            let fill = if i == selected {
                theme::accent_soft()
            } else if response.hovered() {
                theme::surface()
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, 6.0, fill);
            let inner = rect.shrink2(vec2(6.0, 4.0));
            let failed = matches!(src.state, SourceState::Failed(_));
            let check_rect = egui::Rect::from_min_size(inner.min, vec2(18.0, inner.height()));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(check_rect).layout(egui::Layout::left_to_right(Align::Center)));
            let mut checked = src.checked();
            if check(&mut child, &mut checked, !failed, &src.name).changed() {
                src.enabled = checked;
            }
            let thumb_rect = egui::Rect::from_min_size(egui::pos2(check_rect.max.x + 8.0, inner.center().y - 18.0), vec2(48.0, 36.0));
            let painter = ui.painter().with_clip_rect(rect);
            match &src.state {
                SourceState::Ready(r) => {
                    let size = r.thumb.resolution_vec2();
                    let sc = (thumb_rect.width() / size.x).min(thumb_rect.height() / size.y);
                    painter.image(r.thumb.id(), egui::Rect::from_center_size(thumb_rect.center(), size * sc), FULL_UV, Color32::WHITE);
                }
                SourceState::Loading => {
                    painter.rect_filled(thumb_rect, 4.0, theme::surface());
                }
                SourceState::Failed(_) => {
                    let font = egui::FontId::proportional(16.0);
                    painter.text(thumb_rect.center(), egui::Align2::CENTER_CENTER, icons::glyph(Icon::TriangleAlert), font, theme::error());
                }
            }
            let info = match &src.state {
                SourceState::Ready(r) => format!("{}  |  {}\u{d7}{}  |  {}-bit", i + 1, r.size.0, r.size.1, r.bits),
                SourceState::Loading => format!("{}  |  loading", i + 1),
                SourceState::Failed(_) => format!("{}  |  unreadable", i + 1),
            };
            let x = thumb_rect.max.x + 10.0;
            let color = if src.checked() { theme::text() } else { theme::text_dim() };
            let font = egui::FontId::proportional(13.5);
            let name = middle_ellipsis(&src.name, inner.max.x - x, |s| painter.layout_no_wrap(s.to_owned(), font.clone(), color).size().x);
            painter.text(egui::pos2(x, inner.center().y - 8.0), egui::Align2::LEFT_CENTER, &name, font, color);
            painter.text(egui::pos2(x, inner.center().y + 9.0), egui::Align2::LEFT_CENTER, info, egui::FontId::proportional(11.0), theme::text_dim());
            let mut tip = Vec::new();
            if name != src.name {
                tip.push(src.name.as_str());
            }
            if let SourceState::Failed(e) = &src.state {
                tip.push(e);
            }
            let response = if tip.is_empty() { response } else { response.on_hover_text(tip.join("\n")) };
            if response.clicked() {
                clicked = Some(i);
            }
            if i == selected && scroll {
                response.scroll_to_me(None);
            }
        }
    });
    s.scrolled_to = Some(selected);
    if let Some(i) = clicked {
        s.selected = i;
    }
}

/// `name` cut in the middle to fit `max`, roughly like this: 1edc084...efd680.png
fn middle_ellipsis(name: &str, max: f32, width: impl Fn(&str) -> f32) -> String {
    if width(name) <= max {
        return name.to_owned();
    }
    let chars: Vec<char> = name.chars().collect();
    let ext = name.rfind('.').map_or(0, |i| name[i..].chars().count());
    let keep = |n: usize| {
        let ext = if n > ext { ext } else { 0 };
        let head = (n - ext).div_ceil(2);
        let tail: String = chars[chars.len() - (n - head)..].iter().collect();
        // ellipsis char
        format!("{}\u{2026}{tail}", chars[..head].iter().collect::<String>())
    };
    let (mut lo, mut hi) = (0, chars.len().saturating_sub(1));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(&keep(mid)) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    keep(lo)
}

fn method_info(m: Method) -> &'static str {
    match m {
        Method::A => "Weighted by local contrast. Good for short stacks. Keeps color and contrast.",
        Method::B => "Depth map. Best for textures on smooth surfaces. Needs frames in order.",
        Method::C => "Pyramid. Handles crossing details and deep stacks. May add contrast and glare.",
        Method::D => "Pyramid by local energy. Keeps thin hairs over busy backgrounds. Smoothing calms grain in flat areas.",
        Method::BLegacy => "Depth map merged at full resolution. Fast. Can show artifacts on smooth backgrounds.",
    }
}

fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, items: &[(T, &str, &str)]) -> bool {
    let items = items.iter().map(|(v, label, tip)| (*v, RichText::new(*label), (*tip).into())).collect();
    segments(ui, value, items)
}

/// [`segmented`] with icons, named in their tooltips.
fn segmented_icons<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, items: Vec<(T, Icon, WidgetText)>) -> bool {
    let items = items.into_iter().map(|(v, icon, tip)| (v, icons::rich(icon, 16.0), tip)).collect();
    segments(ui, value, items)
}

fn segments<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, items: Vec<(T, RichText, WidgetText)>) -> bool {
    let mut changed = false;
    Frame::new().fill(theme::canvas()).corner_radius(8.0).inner_margin(Margin::same(3)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let w = (ui.available_width() - 2.0 * (items.len() - 1) as f32) / items.len() as f32;
        ui.horizontal(|ui| {
            for (v, text, tip) in items {
                let sel = *value == v;
                let text = text.color(theme::choice_text(sel));
                if ui.add(egui::Button::selectable(sel, text).min_size(vec2(w, 26.0)).corner_radius(6.0)).on_hover_text(tip).clicked() && !sel {
                    *value = v;
                    changed = true;
                }
            }
        });
    });
    changed
}

/// A labeled slider. Callers leave out sliders that have no effect instead of disabling them.
pub fn slider_row(ui: &mut Ui, label: &str, value: &mut f64, range: std::ops::RangeInclusive<f64>, step: f64, tip: impl Into<WidgetText>) {
    let row = ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(78.0, 20.0), Sense::hover());
        ui.spacing_mut().slider_width = (ui.available_width() - 56.0).max(60.0);
        let decimals = (-step.log10()).ceil().max(0.0) as usize;
        ui.name_inputs(label, |ui| ui.add(Slider::new(value, range).step_by(step).fixed_decimals(decimals)).on_hover_text(tip));
        rect.left()
    });
    // after the slider (its value box can make the row taller than a label cell)
    let pos = egui::pos2(row.inner, row.response.rect.center().y);
    ui.painter().text(pos, egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(13.5), theme::text());
}

fn stack_settings(app: &mut App, ui: &mut Ui) {
    let raw = app.session.as_ref().is_some_and(|s| s.raw);
    let st = &mut app.prefs.stack;
    section(ui, "Method");
    let mut items = vec![
        (Method::A, "A", "Weighted average"),
        (Method::B, "B", "Depth map"),
        (Method::C, "C", "Pyramid"),
        (Method::D, "D", "Pyramid by local energy"),
    ];
    if app.prefs.show_legacy || st.method == Method::BLegacy {
        items.push((Method::BLegacy, "B legacy", "Depth map, merged at full resolution"));
    }
    segmented(ui, &mut st.method, &items);
    ui.add_space(2.0);
    ui.label(RichText::new(method_info(st.method)).size(12.0).color(theme::text_dim()));
    ui.add_space(8.0);
    if st.method.uses_radius() {
        slider_row(
            ui,
            "Radius",
            &mut st.radius,
            1.0..=50.0,
            1.0,
            "Area judged for sharpness around each pixel. Lower keeps finer detail. Higher reduces halos.",
        );
    }
    if st.method.uses_smoothing() {
        slider_row(
            ui,
            "Smoothing",
            &mut st.smoothing,
            1.0..=10.0,
            1.0,
            match st.method {
                Method::D => {
                    "Blends frames of similar sharpness. 1 picks one frame per pixel. Higher means less grain in flat areas and slightly softer detail."
                }
                Method::C => "Smooths the weight of each frame. Higher means less noise and fewer artifacts. Lower keeps the finest detail.",
                _ => "Smooths the depth map. Higher removes specks taken from the wrong frame. Too high can lose small details.",
            },
        );
    }
    if st.method.has_depth_map() {
        slider_row(
            ui,
            "Feathering",
            &mut st.feathering,
            0.0..=10.0,
            1.0,
            "Softens the transitions between frames. 0 takes each pixel from one frame.",
        );
    }
    if matches!(st.method, Method::C | Method::D) {
        check_row_tagged(ui, &mut st.halo_reduction, "Halo reduction", true)
            .on_hover_text("Can reduce glows and dark rims along edges. Results vary between stacks. Renders slower.");
    }
    ui.add_space(6.0);

    egui::CollapsingHeader::new(RichText::new(icons::with_label(Icon::Crosshair, "Alignment")).strong()).default_open(false).show(ui, |ui| {
        check_row(ui, &mut st.align, "Align frames");
        if st.align {
            let l = &mut st.limits;
            slider_row(
                ui,
                "Shift X %",
                &mut l.horizontal,
                0.0..=20.0,
                0.5,
                "Largest horizontal shift between neighboring frames, % of the long side",
            );
            slider_row(ui, "Shift Y %", &mut l.vertical, 0.0..=20.0, 0.5, "Largest vertical shift between neighboring frames, % of the long side");
            slider_row(ui, "Scale %", &mut l.scale, 0.0..=20.0, 0.5, "Largest magnification change between neighboring frames");
            slider_row(ui, "Rotation °", &mut l.rotation, 0.0..=5.0, 0.1, "Largest rotation between neighboring frames");
            check_row(ui, &mut l.brightness, "Equalize brightness")
                .on_hover_text("Evens out exposure changes between frames, from flash or flickering light");
        }
        check_row(ui, &mut st.auto_crop, "Crop to common area")
            .on_hover_text("Cuts off the edges that alignment leaves empty in some frames. Keeps only the area all frames cover.");
    });

    if raw {
        egui::CollapsingHeader::new(RichText::new(icons::with_label(Icon::Aperture, "Raw")).strong()).default_open(true).show(ui, |ui| {
            check_row(ui, &mut st.hot_pixels, "Fix hot pixels")
                .on_hover_text("Corrects hot and dead pixels found across the stack. Reduces dotted trails after alignment.");
            check_row(ui, &mut st.raw_planes, "Fast merge (Bayer channels)")
                .on_hover_text("Stacks Bayer channels without demosaicing. About twice as fast. Can produce artifacts.");
        });
    }

    ui.add_space(10.0);
    ui.separator();
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        check_row(ui, &mut app.prefs.live, "Live preview");
        let sizes = [(800, "Small"), (1800, "Large"), (2600, "Huge")];
        let current = sizes.iter().find(|s| s.0 == app.prefs.preview_side).map(|s| s.1).unwrap_or("Custom");
        let mut reload = false;
        ui.name_inputs("Preview size", |ui| {
            egui::ComboBox::from_id_salt("preview-size")
                .selected_text(current)
                .width(90.0)
                .show_ui(ui, |ui| {
                    for (side, name) in sizes {
                        reload |= ui.selectable_value(&mut app.prefs.preview_side, side, format!("{name} ({side} px)")).changed();
                    }
                })
                .response
                .on_hover_text("Long side of the live preview. Larger shows more detail and updates slower.")
        });
        if reload {
            app.reload_previews();
        }
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.button(icons::with_label(Icon::RotateCcw, "Reset")).on_hover_text("Back to the default method and settings").clicked() {
            app.prefs.stack = StackSettings::default();
        }
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let can = app.session.as_ref().is_some_and(|s| s.enabled().len() >= 2 && !s.is_loading());
            if theme::accent_button(ui, can, icons::with_label(Icon::Play, "Render"), vec2(110.0, 30.0)).clicked() {
                app.render();
            }
        });
    });
}

fn retouch(app: &mut App, ui: &mut Ui) {
    section(ui, "Brush");
    if app.shown_output().and_then(Output::done).is_none() {
        ui.label(RichText::new("Render the stack and select an output below to retouch it.").color(theme::text_dim()));
        return;
    }
    let ctx = ui.ctx().clone();
    let tip = || KeyText::new(&ctx, 13.5, theme::text_dim());
    let hint = || KeyText::new(&ctx, 12.0, theme::text_dim());
    let b = &mut app.brush;
    segmented_icons(
        ui,
        &mut b.tool,
        vec![
            (Tool::CopySource, Icon::Copy, "Copy\nPaints from the selected source frame into the result".into()),
            (Tool::Clone, Icon::Stamp, tip().text("Clone\nCopies from another spot of the result. ").alt().text("-click sets the source.").into()),
            (Tool::Erase, Icon::Eraser, "Erase\nBrings back the result as rendered".into()),
            (
                Tool::Detail,
                Icon::Focus,
                "Detail\nAdds fine detail from the selected source frame where it is sharper. Keeps the result's tones.".into(),
            ),
        ],
    );
    ui.add_space(6.0);
    let mut size = b.size as f64;
    let size_tip = tip().text("Brush diameter in pixels. ").key("[").text(" and ").key("]").text(" change size.");
    slider_row(ui, "Size", &mut size, 4.0..=600.0, 1.0, size_tip);
    b.size = size as i32;
    let mut hardness = b.hardness as f64;
    slider_row(ui, "Hardness", &mut hardness, 0.0..=100.0, 1.0, "0 is a soft edge, 100 a hard one");
    b.hardness = hardness as i32;
    let mut tolerance = b.tolerance as f64;
    slider_row(
        ui,
        "Tolerance",
        &mut tolerance,
        0.0..=100.0,
        1.0,
        "Below 100 the brush only changes pixels close in color to the one under its center",
    );
    b.tolerance = tolerance as i32;
    if b.tool == Tool::CopySource {
        check_row(ui, &mut b.keep_tone, "Keep tone").on_hover_text(
            "Copies frame's detail in result's brightness and color. Leaves no light or dark patches. Halo artifacts are kept while this setting is on.",
        );
        if b.keep_tone {
            check_row_tagged(ui, &mut b.clear_glows, "Clear glows", true)
                .on_hover_text("Also takes the frame's tone where it is darker. Clears light halos.");
        } else {
            let mut brightness = b.brightness as f64;
            slider_row(ui, "Brightness", &mut brightness, -100.0..=100.0, 1.0, "Brightens or darkens the copied pixels");
            b.brightness = brightness as i32;
        }
    }
    if b.tool.uses_source() {
        let keys = hint().key("F9").text(" selects the sharpest frame under the cursor. ");
        ui.label(keys.icon(Icon::ArrowUp).text(" and ").icon(Icon::ArrowDown).text(" step through the sources."));
    }
    if b.tool == Tool::Clone {
        ui.label(hint().alt().text("-click sets the source. The first stroke fixes the offset."));
    }
    ui.add_space(4.0);
    check_row(ui, &mut app.show_source_map, "Source map").on_hover_text("Highlights where the selected source is used in the result");
    ui.add_space(8.0);
    section(ui, "History");
    let id = match app.shown {
        Shown::Output(id) => id,
        Shown::Live => return,
    };
    let mut command = None;
    ui.horizontal(|ui| {
        for (c, icon, label) in [(Command::Undo, Icon::Undo2, "Undo"), (Command::Redo, Icon::Redo2, "Redo")] {
            if ui
                .add_enabled(app.command_state(c).0, egui::Button::new(icons::with_label(icon, label)))
                .on_hover_text(App::tip(&ctx, label, c))
                .clicked()
            {
                command = Some(c);
            }
        }
        if let Some(d) = app.outputs.iter().find(|o| o.id == id).and_then(Output::done)
            && ui
                .add_enabled(d.edits.is_edited(), egui::Button::new(icons::with_label(Icon::RotateCcw, "Revert")))
                .on_hover_text("Removes all strokes. Can't be undone.")
                .clicked()
        {
            app.reverting = Some(id);
        }
    });
    if let Some(c) = command {
        app.run(&ctx, c);
    }
    let Some(d) = app.outputs.iter().find(|o| o.id == id).and_then(Output::done) else { return };
    let n = d.edits.strokes.len();
    ui.label(RichText::new(format!("{n} stroke{}", if n == 1 { "" } else { "s" })).size(12.0).color(theme::text_dim()));
}

fn export(app: &mut App, ui: &mut Ui) {
    section(ui, "Export");
    let id = match app.shown {
        Shown::Output(id) => id,
        Shown::Live => {
            ui.label(RichText::new("Render the stack and select an output below to save it.").color(theme::text_dim()));
            return;
        }
    };
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(d) = o.done() else {
        ui.label(RichText::new("This output is not ready.").color(theme::text_dim()));
        return;
    };
    let raw = d.result.raw.is_some();
    Frame::new().fill(theme::surface()).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(format!("Output {}  |  {}", o.label(), o.settings.label())).strong());
        ui.label(
            RichText::new(format!(
                "{} \u{d7} {}  |  {} frames  |  {:.1} s",
                d.result.image.w,
                d.result.image.h,
                o.files.len(),
                d.elapsed.as_secs_f64()
            ))
            .size(12.0)
            .color(theme::text_dim()),
        );
        if d.edits.is_edited() {
            let n = d.edits.strokes.len();
            ui.label(RichText::new(format!("Retouched with {n} stroke{}", if n == 1 { "" } else { "s" })).size(12.0).color(theme::text_dim()));
        }
        for w in &d.result.warnings {
            ui.label(
                RichText::new(icons::with_label(Icon::TriangleAlert, &crate::outputs::warning_text(w, &o.files))).size(12.0).color(theme::warn()),
            );
        }
    });
    ui.add_space(10.0);
    let formats: &[ExportFormat] = if raw {
        &[ExportFormat::Dng, ExportFormat::DngLinear, ExportFormat::Tiff16, ExportFormat::Tiff8, ExportFormat::Jpeg]
    } else {
        &[ExportFormat::Tiff16, ExportFormat::Tiff8, ExportFormat::Png16, ExportFormat::Jpeg]
    };
    let format = if raw { &mut app.prefs.raw_format } else { &mut app.prefs.format };
    if !formats.contains(format) {
        *format = formats[0];
    }
    ui.horizontal(|ui| {
        ui.add_sized(vec2(76.0, 20.0), egui::Label::new("Format"));
        ui.name_inputs("Format", |ui| {
            egui::ComboBox::from_id_salt("format").selected_text(format.label()).width(ui.available_width()).show_ui(ui, |ui| {
                for f in formats {
                    ui.selectable_value(format, *f, f.label());
                }
            })
        });
    });
    ui.add_space(2.0);
    notes(ui, format_notes(*format, raw));
    ui.add_space(8.0);
    let full = vec2(ui.available_width(), 30.0);
    let ctx = ui.ctx().clone();
    let save = theme::accent_button(ui, true, icons::with_label(Icon::Save, "Save\u{2026}"), full);
    if save.on_hover_text(App::tip(&ctx, "Save the output", Command::Save)).clicked() {
        save_dialog(app, id);
    }
    if ui
        .add(egui::Button::new(icons::with_label(Icon::Mountain, "Save depth map\u{2026}")).min_size(full))
        .on_hover_text("16-bit grayscale TIFF or PNG. Black is the first frame, white the last.")
        .clicked()
    {
        save_depth_dialog(app, id);
    }
    if ui
        .add(egui::Button::new(icons::with_label(Icon::FileOutput, "Save transforms\u{2026}")).min_size(full))
        .on_hover_text("The alignment of each frame as JSON. Can be read with the command line tool.")
        .clicked()
    {
        save_transforms_dialog(app, id);
    }
    ui.add_space(10.0);
    section(ui, "Frames");
    ui.horizontal(|ui| {
        ui.add_sized(vec2(76.0, 20.0), egui::Label::new("Layers"));
        let modes = [(LayerAlpha::Pyramid, "Blend masks"), (LayerAlpha::Regions, "Used areas"), (LayerAlpha::Opaque, "No masks")];
        let current = modes.iter().find(|m| m.0 == app.prefs.layer_alpha).map(|m| m.1).unwrap_or_default();
        ui.name_inputs("Layers", |ui| {
            egui::ComboBox::from_id_salt("layer-alpha").selected_text(current).width(ui.available_width()).show_ui(ui, |ui| {
                for (m, label) in modes {
                    ui.selectable_value(&mut app.prefs.layer_alpha, m, label);
                }
            })
        });
    });
    let hint = match app.prefs.layer_alpha {
        LayerAlpha::Pyramid => "Stacked in frame order, the layers add up to the result. The first one is opaque.",
        LayerAlpha::Regions => "Each layer shows only where its frame is used in the result.",
        LayerAlpha::Opaque => "The aligned frames as they are.",
    };
    ui.label(RichText::new(hint).size(12.0).color(theme::text_dim()));
    if ui
        .add(egui::Button::new(icons::with_label(Icon::Layers, "Save layers\u{2026}")).min_size(full))
        .on_hover_text("One 16-bit TIFF per frame into a folder, aligned and cropped like the output")
        .clicked()
    {
        app.dialogs.request(Request::open(Purpose::SaveLayers(id)));
    }
    ui.add_space(10.0);
    section(ui, "Animation");
    let format = &mut app.prefs.animation_format;
    ui.horizontal(|ui| {
        ui.add_sized(vec2(76.0, 20.0), egui::Label::new("Format"));
        ui.name_inputs("Animation format", |ui| {
            egui::ComboBox::from_id_salt("animation-format").selected_text(format.label()).width(ui.available_width()).show_ui(ui, |ui| {
                for f in AnimationFormat::ALL {
                    ui.selectable_value(format, f, f.label());
                }
            })
        });
    });
    ui.add_space(2.0);
    notes(ui, animation_notes(*format));
    let aligned =
        app.outputs.iter().find(|o| o.id == id).is_some_and(|o| o.settings.align && o.done().is_some_and(|d| !d.result.transforms.is_empty()));
    if aligned {
        ui.add_space(4.0);
        check_row(ui, &mut app.prefs.animation_aligned, "Aligned frames")
            .on_hover_text("Off shows the frames as shot. The result is shown at the end.");
    }
    ui.add_space(4.0);
    if ui
        .add(egui::Button::new(icons::with_label(Icon::Film, "Save animation\u{2026}")).min_size(full))
        .on_hover_text("Steps through the frames, then shows the result. 1080 px.")
        .clicked()
    {
        let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
        let f = app.prefs.animation_format;
        app.dialogs.request(Request::save(Purpose::SaveAnimation(id), default_name(o, f.extension(), "_animation"), (f.label(), &[f.extension()])));
    }
}

/// What each animation format is good for, under its menu.
fn animation_notes(format: AnimationFormat) -> &'static [&'static str] {
    match format {
        AnimationFormat::WebP => &["Loops, small files for the web"],
        AnimationFormat::Mp4 => &["H.264 video", "For video editors and YouTube"],
        AnimationFormat::Gif => &["256 colors", "For old forums :)"],
    }
}

/// What each format is good for (roughly explained), under the format menu.
fn format_notes(format: ExportFormat, raw: bool) -> &'static [&'static str] {
    match (format, raw) {
        (ExportFormat::Dng, _) => {
            &["Edits like a raw from your camera", "Demosaicing, noise reduction and lens corrections happen in your raw editor"]
        }
        (ExportFormat::DngLinear, _) => &[
            "Demosaiced by stackrr, keeps a little more fine detail",
            "White balance and exposure stay fully editable",
            "Demosaic and raw denoise settings in your raw editor have no effect",
        ],
        (ExportFormat::Tiff16, true) => &[
            "Developed by stackrr with the camera's white balance and tone curve",
            "No noise reduction or lens corrections",
            "16-bit sRGB for further editing",
        ],
        (ExportFormat::Tiff8, true) => {
            &["Developed by stackrr with the camera's white balance and tone curve", "No noise reduction or lens corrections"]
        }
        (ExportFormat::Jpeg, true) => &["Developed by stackrr with the camera's white balance and tone curve", "Quality 95, for sharing"],
        (ExportFormat::Tiff16, false) => &["Keeps full precision of 16-bit sources", "Color profile and EXIF data of the first frame"],
        (ExportFormat::Tiff8 | ExportFormat::Png16, false) => &["Lossless", "Color profile and EXIF data of the first frame"],
        (ExportFormat::Jpeg, false) => &["Quality 95, for sharing", "Color profile and EXIF data of the first frame"],
        (ExportFormat::Png16, true) => &[],
    }
}

/// Write the aligned frames of an output as layers into `layers`, or as an animation to
/// `animation`.
pub fn save_frames(app: &mut App, id: usize, layers: Option<PathBuf>, animation: Option<PathBuf>) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(d) = o.done() else { return };
    let icc = app.session.as_ref().and_then(|s| s.icc.clone());
    let alpha = app.prefs.layer_alpha;
    let job = stackrr_app::export::FramesExport::new(&o.files, &o.settings, &d.result, &d.edits, d.raw.as_ref(), alpha, icc, &app.jobs.decoder);
    let aligned = app.prefs.animation_aligned;
    let target = layers.clone().or_else(|| animation.clone()).unwrap_or_default();
    app.save(None, &target, move |progress| match (layers, animation) {
        (Some(dir), _) => job.write_layers(&dir, |f| progress.set(f)),
        (None, Some(path)) => job.write_animation(&path, aligned, |f| progress.set(f)),
        (None, None) => anyhow::bail!("nothing to save"),
    });
}

fn default_name(o: &Output, ext: &str, suffix: &str) -> String {
    stackrr_app::export::default_name(&o.files, &o.settings, ext, suffix)
}

pub fn save_dialog(app: &mut App, id: usize) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(d) = o.done() else { return };
    let format = if d.result.raw.is_some() { app.prefs.raw_format } else { app.prefs.format };
    let request = Request::save(Purpose::SaveOutput(id), default_name(o, format.extension(), ""), (format.label(), &[format.extension()]));
    app.dialogs.request(request);
}

pub fn save_output(app: &mut App, id: usize, path: PathBuf) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(d) = o.done() else { return };
    let format = if d.result.raw.is_some() { app.prefs.raw_format } else { app.prefs.format };
    let icc = app.session.as_ref().and_then(|s| s.icc.clone());
    let job = stackrr_app::export::Export::new(format, &o.files, &o.settings, &d.result, &d.edits, d.raw.as_ref(), icc);
    app.save(Some(id), &path.clone(), move |_| job.write(&path));
}

pub fn save_depth_dialog(app: &mut App, id: usize) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let request = Request::save(Purpose::SaveDepth(id), default_name(o, "tif", "_depth"), ("16-bit TIFF or PNG", &["tif", "tiff", "png"]));
    app.dialogs.request(request);
}

pub fn save_depth(app: &mut App, id: usize, path: PathBuf) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(depth) = o.done().and_then(|d| d.shown_depth().map(|(d, _)| d).or_else(|| d.result.depth.clone())) else { return };
    app.save(None, &path.clone(), move |_| {
        stackrr_io::save_gray16(&depth, &path)?;
        Ok(path)
    });
}

pub fn save_transforms_dialog(app: &mut App, id: usize) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    if o.done().is_some_and(|d| d.result.transforms.is_empty()) {
        return app.notify("This output was not aligned", true);
    }
    app.dialogs.request(Request::save(Purpose::SaveTransforms(id), default_name(o, "json", "_transforms"), ("JSON", &["json"])));
}

pub fn save_transforms(app: &mut App, id: usize, path: PathBuf) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(d) = o.done() else { return };
    let (files, transforms) = (o.files.clone(), d.result.transforms.clone());
    app.save(None, &path.clone(), move |_| {
        stackrr_io::transforms::save_transforms(&path, &files, &transforms)?;
        Ok(path)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_keep_start_and_extension() {
        let chars = |s: &str| s.chars().count() as f32;
        assert_eq!(middle_ellipsis("1edc084354c3a9afb31593a8cbefd680.png", 18.0, chars), "1edc084\u{2026}efd680.png");
        // \u{e4}: a two-byte character
        let umlauts = format!("{}.tif", "\u{e4}".repeat(30));
        assert_eq!(middle_ellipsis(&umlauts, 10.0, chars), "\u{e4}\u{e4}\u{e4}\u{2026}\u{e4}\u{e4}.tif");
    }
}
