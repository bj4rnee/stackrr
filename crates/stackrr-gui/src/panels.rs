use crate::app::{App, Mode};
use crate::dialogs::{Purpose, Request};
use crate::icons::{self, Icon};
use crate::menu::Command;
use crate::outputs::{Output, Shown};
use crate::retouch::Tool;
use crate::session::SourceState;
use crate::settings::{ExportFormat, StackSettings};
use crate::theme;
use crate::viewer::FULL_UV;
use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Margin, RichText, Sense, Slider, Ui, vec2};
use stackrr_core::Method;
use stackrr_core::depth::LayerAlpha;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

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
        let color = if handle.hovered() || handle.dragged() { theme::TEXT_DIM } else { theme::BORDER };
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
        RichText::new("Open a folder of focus bracket images. JPEG, PNG, TIFF and raws from 2x2 Bayer sensors supported.").color(theme::TEXT_DIM),
    );
    ui.add_space(8.0);
    let w = vec2(ui.available_width(), 30.0);
    if ui.add(egui::Button::new(icons::with_label(Icon::FolderOpen, "Open folder…")).min_size(w)).clicked() {
        app.open_dialog(true);
    }
    if ui.add(egui::Button::new(icons::with_label(Icon::ImagePlus, "Open images…")).min_size(w)).clicked() {
        app.open_dialog(false);
    }
}

/// Rounded check box drawn in the accent colour.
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
        p.rect_filled(r, 4.0, if enabled { theme::accent() } else { theme::SURFACE_ACTIVE });
        let pts = vec![r.left_center() + vec2(3.5, 0.5), r.center_bottom() + vec2(-1.5, -4.0), r.right_top() + vec2(-3.5, 4.5)];
        p.line(pts, egui::Stroke::new(1.8, theme::on_accent()));
    } else {
        let stroke = if response.hovered() { theme::TEXT_DIM } else { theme::SURFACE_ACTIVE };
        p.rect_stroke(r, 4.0, egui::Stroke::new(1.5, stroke), egui::StrokeKind::Inside);
    }
    response
}

pub fn check_row(ui: &mut Ui, checked: &mut bool, label: &str) -> egui::Response {
    ui.horizontal(|ui| {
        let enabled = ui.is_enabled();
        let mut r = check(ui, checked, enabled, label);
        let text = ui.add(egui::Label::new(RichText::new(label).color(if enabled { theme::TEXT } else { theme::TEXT_DIM })).sense(Sense::click()));
        if text.clicked() && enabled {
            *checked = !*checked;
            r.mark_changed();
        }
        r | text
    })
    .inner
}

/// Short notes in small text, one bullet each.
pub fn notes(ui: &mut Ui, lines: &[&str]) {
    for line in lines {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let row = ui.ctx().fonts_mut(|f| f.row_height(&egui::FontId::proportional(12.0)));
            let (dot, _) = ui.allocate_exact_size(vec2(4.0, row), Sense::hover());
            ui.painter().circle_filled(dot.center(), 2.0, theme::TEXT_DIM);
            ui.add(egui::Label::new(RichText::new(*line).size(12.0).color(theme::TEXT_DIM)).wrap());
        });
    }
}

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(title.to_uppercase()).size(11.0).strong().color(theme::TEXT_DIM));
    ui.add_space(2.0);
}

fn sources(app: &mut App, ui: &mut Ui) {
    if app.session.is_none() {
        return no_sources(app, ui);
    }
    let ctx = ui.ctx().clone();
    let mut command = None;
    ui.horizontal(|ui| {
        let (enabled, total) = app.session.as_ref().map(|s| (s.sources.iter().filter(|x| x.enabled).count(), s.sources.len())).unwrap_or_default();
        ui.label(RichText::new(format!("SOURCES  {enabled}/{total}")).size(11.0).strong().color(theme::TEXT_DIM));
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
            let response = match &src.state {
                SourceState::Failed(e) => response.on_hover_text(e),
                _ => response,
            };
            let fill = if i == selected {
                theme::accent_soft()
            } else if response.hovered() {
                theme::SURFACE
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, 6.0, fill);
            let inner = rect.shrink2(vec2(6.0, 4.0));
            let failed = matches!(src.state, SourceState::Failed(_));
            let check_rect = egui::Rect::from_min_size(inner.min, vec2(18.0, inner.height()));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(check_rect).layout(egui::Layout::left_to_right(Align::Center)));
            check(&mut child, &mut src.enabled, !failed, &src.name);
            let thumb_rect = egui::Rect::from_min_size(egui::pos2(check_rect.max.x + 8.0, inner.center().y - 18.0), vec2(48.0, 36.0));
            let painter = ui.painter().with_clip_rect(rect);
            match &src.state {
                SourceState::Ready(r) => {
                    let size = r.thumb.size_vec2();
                    let sc = (thumb_rect.width() / size.x).min(thumb_rect.height() / size.y);
                    painter.image(r.thumb.id(), egui::Rect::from_center_size(thumb_rect.center(), size * sc), FULL_UV, Color32::WHITE);
                }
                SourceState::Loading => {
                    painter.rect_filled(thumb_rect, 4.0, theme::SURFACE);
                }
                SourceState::Failed(_) => {
                    let font = egui::FontId::proportional(16.0);
                    painter.text(thumb_rect.center(), egui::Align2::CENTER_CENTER, icons::glyph(Icon::TriangleAlert), font, theme::ERROR);
                }
            }
            let info = match &src.state {
                SourceState::Ready(r) => format!("{}  |  {}×{}  |  {}-bit", i + 1, r.size.0, r.size.1, r.bits),
                SourceState::Loading => format!("{}  |  loading", i + 1),
                SourceState::Failed(_) => format!("{}  |  cannot be read", i + 1),
            };
            let x = thumb_rect.max.x + 10.0;
            let color = if src.enabled { theme::TEXT } else { theme::TEXT_DIM };
            painter.text(egui::pos2(x, inner.center().y - 8.0), egui::Align2::LEFT_CENTER, &src.name, egui::FontId::proportional(13.5), color);
            painter.text(egui::pos2(x, inner.center().y + 9.0), egui::Align2::LEFT_CENTER, info, egui::FontId::proportional(11.0), theme::TEXT_DIM);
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
    let mut changed = false;
    Frame::new().fill(theme::CANVAS).corner_radius(8.0).inner_margin(Margin::same(3)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let w = (ui.available_width() - 2.0 * (items.len() - 1) as f32) / items.len() as f32;
        ui.horizontal(|ui| {
            for (v, label, tip) in items {
                let sel = *value == *v;
                let text = RichText::new(*label).color(if sel { theme::TEXT } else { theme::TEXT_DIM });
                if ui.add(egui::Button::selectable(sel, text).min_size(vec2(w, 26.0)).corner_radius(6.0)).on_hover_text(*tip).clicked() && !sel {
                    *value = *v;
                    changed = true;
                }
            }
        });
    });
    changed
}

/// A labeled slider. Callers leave out sliders that have no effect instead of disabling them.
pub fn slider_row(ui: &mut Ui, label: &str, value: &mut f64, range: std::ops::RangeInclusive<f64>, step: f64, tip: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(78.0, 20.0), Sense::hover());
        ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(13.5), theme::TEXT);
        ui.spacing_mut().slider_width = (ui.available_width() - 56.0).max(60.0);
        let decimals = (-step.log10()).ceil().max(0.0) as usize;
        ui.name_inputs(label, |ui| ui.add(Slider::new(value, range).step_by(step).fixed_decimals(decimals)).on_hover_text(tip));
    });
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
    ui.label(RichText::new(method_info(st.method)).size(12.0).color(theme::TEXT_DIM));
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
            let b = egui::Button::new(RichText::new(icons::with_label(Icon::Play, "Render")).color(theme::on_accent()))
                .fill(theme::accent())
                .min_size(vec2(110.0, 30.0));
            if ui.add_enabled(can, b).clicked() {
                app.render();
            }
        });
    });
}

fn retouch(app: &mut App, ui: &mut Ui) {
    section(ui, "Brush");
    if app.shown_output().and_then(Output::done).is_none() {
        ui.label(RichText::new("Render the stack and select an output below to retouch it.").color(theme::TEXT_DIM));
        return;
    }
    let alt_click = if ui.ctx().os().is_mac() { "⌥-click" } else { "Alt-click" };
    let clone_tip = format!("Copies from another spot of the result. {alt_click} sets the source.");
    let b = &mut app.brush;
    segmented(
        ui,
        &mut b.tool,
        &[
            (Tool::CopySource, "Copy", "Paints from the selected source frame into the result"),
            (Tool::Clone, "Clone", &clone_tip),
            (Tool::Erase, "Erase", "Brings back the result as rendered"),
        ],
    );
    ui.add_space(6.0);
    let mut size = b.size as f64;
    slider_row(ui, "Size", &mut size, 4.0..=600.0, 1.0, "Brush diameter in pixels. [ and ] change it.");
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
        let mut brightness = b.brightness as f64;
        slider_row(ui, "Brightness", &mut brightness, -100.0..=100.0, 1.0, "Brightens or darkens the copied pixels");
        b.brightness = brightness as i32;
        ui.label(
            RichText::new("F9 selects the sharpest frame under the cursor. ↑ and ↓ step through the sources.").size(12.0).color(theme::TEXT_DIM),
        );
    }
    if b.tool == Tool::Clone {
        ui.label(RichText::new(format!("{alt_click} sets the source. The first stroke fixes the offset.")).size(12.0).color(theme::TEXT_DIM));
    }
    ui.add_space(4.0);
    check_row(ui, &mut app.show_source_map, "Source map").on_hover_text("Highlights where the selected source is used in the result");
    ui.add_space(8.0);
    section(ui, "History");
    let id = match app.shown {
        Shown::Output(id) => id,
        Shown::Live => return,
    };
    let ctx = ui.ctx().clone();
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
        if let Some(d) = app.outputs.iter_mut().find(|o| o.id == id).and_then(Output::done_mut)
            && ui
                .add_enabled(d.edits.is_edited(), egui::Button::new(icons::with_label(Icon::RotateCcw, "Revert")))
                .on_hover_text("Removes all strokes. Can't be undone.")
                .clicked()
        {
            let display = app.session.as_ref().map(|s| s.display.clone()).unwrap_or_default();
            d.edits.revert_all();
            d.refresh_all(&display);
        }
    });
    if let Some(c) = command {
        app.run(&ctx, c);
    }
    let Some(d) = app.outputs.iter().find(|o| o.id == id).and_then(Output::done) else { return };
    let n = d.edits.strokes.len();
    ui.label(RichText::new(format!("{n} stroke{}", if n == 1 { "" } else { "s" })).size(12.0).color(theme::TEXT_DIM));
}

fn export(app: &mut App, ui: &mut Ui) {
    section(ui, "Export");
    let id = match app.shown {
        Shown::Output(id) => id,
        Shown::Live => {
            ui.label(RichText::new("Render the stack and select an output below to save it.").color(theme::TEXT_DIM));
            return;
        }
    };
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(d) = o.done() else {
        ui.label(RichText::new("This output is not ready.").color(theme::TEXT_DIM));
        return;
    };
    let raw = d.result.raw.is_some();
    Frame::new().fill(theme::SURFACE).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(format!("Output {}  |  {}", o.id, o.settings.label())).strong());
        ui.label(
            RichText::new(format!("{} × {}  |  {} frames  |  {:.1} s", d.result.image.w, d.result.image.h, o.files.len(), d.elapsed.as_secs_f64()))
                .size(12.0)
                .color(theme::TEXT_DIM),
        );
        if d.edits.is_edited() {
            let n = d.edits.strokes.len();
            ui.label(RichText::new(format!("Retouched with {n} stroke{}", if n == 1 { "" } else { "s" })).size(12.0).color(theme::TEXT_DIM));
        }
        for w in &d.result.warnings {
            ui.label(RichText::new(icons::with_label(Icon::TriangleAlert, &crate::outputs::warning_text(w, &o.files))).size(12.0).color(theme::WARN));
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
    let save =
        egui::Button::new(RichText::new(icons::with_label(Icon::Save, "Save…")).color(theme::on_accent())).fill(theme::accent()).min_size(full);
    if ui.add(save).on_hover_text(App::tip(&ctx, "Save the output", Command::Save)).clicked() {
        save_dialog(app, id);
    }
    if ui
        .add(egui::Button::new(icons::with_label(Icon::Mountain, "Save depth map…")).min_size(full))
        .on_hover_text("16-bit grayscale TIFF or PNG. Black is the first frame, white the last.")
        .clicked()
    {
        save_depth_dialog(app, id);
    }
    if ui
        .add(egui::Button::new(icons::with_label(Icon::FileOutput, "Save transforms…")).min_size(full))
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
    ui.label(RichText::new(hint).size(12.0).color(theme::TEXT_DIM));
    if ui
        .add(egui::Button::new(icons::with_label(Icon::Layers, "Save layers…")).min_size(full))
        .on_hover_text("One 16-bit TIFF per frame into a folder, aligned and cropped like the output")
        .clicked()
    {
        app.dialogs.request(Request::open(Purpose::SaveLayers(id)));
    }
    if ui
        .add(egui::Button::new(icons::with_label(Icon::Film, "Save animation…")).min_size(full))
        .on_hover_text("Steps through the aligned frames, then shows the result. WebP or GIF, 1080 px.")
        .clicked()
    {
        let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
        app.dialogs.request(Request::save(Purpose::SaveAnimation(id), default_name(o, "webp", "_animation"), ("Animation", &["webp", "gif"])));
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
        (ExportFormat::Tiff16, false) => &["Keeps the full precision of 16-bit sources", "Color profile and EXIF data of the first frame"],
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
    let (files, transforms, crop) = (o.files.clone(), d.result.transforms.clone(), d.result.crop);
    let (method, mode) = (o.settings.method, app.prefs.layer_alpha);
    let raw = d.result.raw.as_ref().zip(d.raw.clone()).map(|(r, edit)| (r.stacked.clone(), r.first.orientation(), r.defects.clone(), edit));
    let edited = d.edits.is_edited().then(|| (d.edits.current.clone(), d.edits.edited_rects()));
    let shown = match (&d.raw, &edited) {
        (Some(_), Some(_)) => None,
        (Some(_), None) => Some(d.result.image.to_unit()),
        (None, _) => Some(d.edits.current.to_unit()),
    };
    let depth = d.shown_depth().map(|(dm, _)| dm);
    let icc = app.session.as_ref().and_then(|s| s.icc.clone()).filter(|_| raw.is_none());
    let stem = default_name(o, "tif", "").trim_end_matches(".tif").to_string();
    let target = layers.clone().or_else(|| animation.clone()).unwrap_or_default();
    app.save(None, &target, move |progress| {
        let view = match &raw {
            Some((stacked, orientation, defects, edit)) => {
                stackrr_raw::FrameView::Raw { codec: &edit.codec, defects, stacked, look: edit.look, orientation: *orientation }
            }
            None => stackrr_raw::FrameView::Images { crop },
        };
        let result = match (shown, &raw, edited) {
            (Some(img), ..) => img,
            (None, Some((_, orientation, _, edit)), Some((planes, rects))) => {
                stackrr_raw::develop(&edit.raw(&planes, &rects)?, &edit.look, None)?.oriented(*orientation)
            }
            _ => anyhow::bail!("no image to export"),
        };
        let n = files.len();
        let done = AtomicUsize::new(0);
        let frame = |k: usize| {
            let f = view.frame(&files[k], &transforms.get(k).copied().unwrap_or_else(stackrr_core::Transform::zero));
            progress.set((done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / (n + 1) as f32);
            f
        };
        if let Some(dir) = layers {
            let depth = depth.map(|dm| {
                if (dm.w, dm.h) == (result.w, result.h) {
                    dm
                } else {
                    stackrr_core::resample::resize_to_u16(&dm, result.w, result.h, stackrr_core::resample::Kernel::Triangle)
                }
            });
            let alpha = |k: usize| depth.as_ref().and_then(|dm| stackrr_core::depth::layer_alpha(dm, method, k, n, mode));
            let opts = stackrr_io::SaveOptions { bits: 16, icc: icc.as_deref(), ..Default::default() };
            stackrr_io::export::write_layers(&dir, &stem, "tif", n, frame, alpha, &opts)?;
            return Ok(dir);
        }
        let path = animation.ok_or_else(|| anyhow::anyhow!("nothing to save"))?;
        stackrr_io::export::write_animation(&path, n, frame, &result, 1080)?;
        Ok(path)
    });
}

fn default_name(o: &Output, ext: &str, suffix: &str) -> String {
    let stem = o.files.first().and_then(|f| f.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "stack".into());
    format!("{stem}_{}{suffix}.{ext}", o.settings.label().replace(' ', "-"))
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
    let raw = d.result.raw.is_some();
    let format = if raw { app.prefs.raw_format } else { app.prefs.format };
    let icc = app.session.as_ref().and_then(|s| s.icc.clone()).filter(|_| !raw);
    let metadata = match &d.result.raw {
        Some(r) => stackrr_raw::metadata(&r.first),
        None => o.files.first().and_then(|f| stackrr_io::read_metadata(f)),
    };
    let edited = d.edits.is_edited().then(|| (d.edits.current.clone(), d.edits.edited_rects()));
    let image = match (&d.raw, &edited) {
        (Some(_), Some(_)) => None,
        (Some(_), None) => Some(d.result.image.to_unit()),
        (None, _) => Some(d.edits.current.to_unit()),
    };
    let raw_data = d
        .result
        .raw
        .as_ref()
        .zip(d.raw.clone())
        .map(|(r, edit)| (r.stacked.clone(), r.first.clone(), r.look, edit, r.linear.clone(), r.planes.clone()));
    let description = format!("Stacked from {} images, method {}", o.files.len(), o.settings.label());
    let software = format!("stackrr {}", env!("CARGO_PKG_VERSION"));
    app.save(Some(id), &path.clone(), move |_| {
        let opts = stackrr_io::SaveOptions {
            bits: format.bits(),
            round8: true,
            icc: icc.as_deref(),
            metadata: metadata.as_ref(),
            software: Some(&software),
        };
        if let Some((stacked, first, look, edit, linear, planes)) = raw_data {
            if format == ExportFormat::DngLinear {
                let lin = match (linear, &edited) {
                    (Some(l), None) => (*l).clone(),
                    (Some(l), Some((edited, rects))) => {
                        let mut l = (*l).clone();
                        stackrr_raw::patch_linear(&mut l, edited, &planes, &edit.codec, rects);
                        l
                    }
                    (None, e) => stackrr_raw::linear_from_planes(&stacked, e.as_ref().map_or(&planes, |(p, _)| p), &edit.codec),
                };
                let out =
                    stackrr_raw::DngOut { source: &first, look, software: software.clone(), copy_raw_tags: false, description: Some(description) };
                stackrr_raw::write_cfa_dng(&path, &lin, &out)?;
                return Ok(path);
            }
            let stacked = match edited {
                Some((planes, rects)) => edit.raw(&planes, &rects)?,
                None => stacked,
            };
            if format == ExportFormat::Dng {
                let out =
                    stackrr_raw::DngOut { source: &first, look, software: software.clone(), copy_raw_tags: true, description: Some(description) };
                stackrr_raw::write_cfa_dng(&path, &stacked, &out)?;
                return Ok(path);
            }
            let rgb = match image {
                Some(i) => i,
                None => stackrr_raw::develop(&stacked, &look, None)?.oriented(first.orientation()),
            };
            stackrr_io::save_image(&rgb, &path, &opts)?;
        } else if let Some(image) = image {
            stackrr_io::save_image(&image, &path, &opts)?;
        }
        Ok(path)
    });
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
