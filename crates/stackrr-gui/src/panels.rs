use crate::app::{App, Mode};
use crate::icons::{self, Icon};
use crate::outputs::{Output, Shown};
use crate::retouch::Tool;
use crate::session::SourceState;
use crate::settings::{ExportFormat, StackSettings};
use crate::theme;
use crate::viewer::FULL_UV;
use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Margin, RichText, Sense, Slider, Ui, vec2};
use stackrr_core::{Fixes, Method};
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
        let color = if handle.hovered() || handle.dragged() { theme::TEXT_DIM } else { theme::BORDER };
        ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(1.0, color));
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.add_space(6.0);
        match app.mode {
            Mode::Stack => stack_settings(app, ui),
            Mode::Retouch => retouch(app, ui),
            Mode::Export => export(app, ui),
        }
    });
}

fn no_sources(app: &mut App, ui: &mut Ui) {
    section(ui, "Sources");
    ui.label(RichText::new("Open a folder of focus-bracketed frames. JPEG, PNG, TIFF and camera raws are supported.").color(theme::TEXT_DIM));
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
        p.rect_filled(r, 4.0, if enabled { theme::ACCENT } else { theme::SURFACE_ACTIVE });
        let pts = vec![r.left_center() + vec2(3.5, 0.5), r.center_bottom() + vec2(-1.5, -4.0), r.right_top() + vec2(-3.5, 4.5)];
        p.line(pts, egui::Stroke::new(1.8, Color32::WHITE));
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

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(title.to_uppercase()).size(11.0).strong().color(theme::TEXT_DIM));
    ui.add_space(2.0);
}

fn sources(app: &mut App, ui: &mut Ui) {
    let Some(s) = &mut app.session else { return no_sources(app, ui) };
    ui.horizontal(|ui| {
        let enabled = s.sources.iter().filter(|x| x.enabled).count();
        ui.label(RichText::new(format!("SOURCES  {enabled}/{}", s.sources.len())).size(11.0).strong().color(theme::TEXT_DIM));
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let menu = icons::small_button(ui, Icon::Ellipsis, "Selection");
            egui::Popup::menu(&menu).show(|ui| {
                if ui.button("Check all").clicked() {
                    s.sources.iter_mut().filter(|x| !matches!(x.state, SourceState::Failed(_))).for_each(|x| x.enabled = true);
                }
                if ui.button("Check every second").clicked() {
                    s.sources.iter_mut().enumerate().for_each(|(i, x)| x.enabled = i % 2 == 0 && !matches!(x.state, SourceState::Failed(_)));
                }
                if ui.button("Check every third").clicked() {
                    s.sources.iter_mut().enumerate().for_each(|(i, x)| x.enabled = i % 3 == 0 && !matches!(x.state, SourceState::Failed(_)));
                }
                if ui.button("Uncheck all").clicked() {
                    s.sources.iter_mut().for_each(|x| x.enabled = false);
                }
                ui.separator();
                if ui.button("Reverse order").clicked() {
                    s.sources.reverse();
                    s.selected = s.sources.len() - 1 - s.selected.min(s.sources.len() - 1);
                }
            });
        });
    });
    ui.add_space(2.0);
    let selected = s.selected;
    let scroll = s.scrolled_to != Some(selected);
    let mut clicked = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for (i, src) in s.sources.iter_mut().enumerate() {
            let row_h = 44.0;
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
            let response = match &src.state {
                SourceState::Failed(e) => response.on_hover_text(e),
                _ => response,
            };
            let fill = if i == selected {
                theme::ACCENT_SOFT
            } else if response.hovered() {
                theme::SURFACE
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, 6.0, fill);
            let mut child =
                ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 4.0))).layout(egui::Layout::left_to_right(Align::Center)));
            let failed = matches!(src.state, SourceState::Failed(_));
            check(&mut child, &mut src.enabled, !failed, &src.name);
            let thumb_rect = child.allocate_exact_size(vec2(48.0, 36.0), Sense::hover()).0;
            match &src.state {
                SourceState::Ready(r) => {
                    let size = r.thumb.size_vec2();
                    let sc = (thumb_rect.width() / size.x).min(thumb_rect.height() / size.y);
                    let tr = egui::Rect::from_center_size(thumb_rect.center(), size * sc);
                    child.painter().image(r.thumb.id(), tr, FULL_UV, Color32::WHITE);
                }
                SourceState::Loading => {
                    child.painter().rect_filled(thumb_rect, 4.0, theme::SURFACE);
                }
                SourceState::Failed(_) => {
                    child.painter().text(
                        thumb_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        icons::glyph(Icon::TriangleAlert),
                        egui::FontId::proportional(16.0),
                        theme::ERROR,
                    );
                }
            }
            child.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                let color = if src.enabled { theme::TEXT } else { theme::TEXT_DIM };
                ui.label(RichText::new(&src.name).color(color));
                let info = match &src.state {
                    SourceState::Ready(r) => format!("{} | {}×{} | {}-bit", i + 1, r.size.0, r.size.1, r.bits),
                    SourceState::Loading => format!("{} | loading", i + 1),
                    SourceState::Failed(_) => format!("{} | cannot be read", i + 1),
                };
                ui.label(RichText::new(info).size(11.0).color(theme::TEXT_DIM));
            });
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
        Method::A => "Weighted by local contrast. Good for short stacks; keeps colour and contrast.",
        Method::B => "Depth map. Best for textures on smooth surfaces; needs frames in order.",
        Method::C => "Pyramid. Handles crossing details and deep stacks; may add contrast and glare.",
        Method::BLegacy => "Depth map merged at full resolution. Fast; can show artefacts on smooth backgrounds.",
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

fn slider_row(ui: &mut Ui, label: &str, value: &mut f64, range: std::ops::RangeInclusive<f64>, step: f64, enabled: bool, tip: &str) {
    ui.add_enabled_ui(enabled, |ui| {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(78.0, 20.0), Sense::hover());
            let color = if enabled { theme::TEXT } else { theme::TEXT_DIM };
            ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(13.5), color);
            ui.spacing_mut().slider_width = (ui.available_width() - 56.0).max(60.0);
            let decimals = (-step.log10()).ceil().max(0.0) as usize;
            ui.name_inputs(label, |ui| ui.add(Slider::new(value, range).step_by(step).fixed_decimals(decimals)).on_hover_text(tip));
        });
    });
}

fn stack_settings(app: &mut App, ui: &mut Ui) {
    let raw = app.session.as_ref().is_some_and(|s| s.raw);
    let st = &mut app.prefs.stack;
    section(ui, "Method");
    let mut items = vec![(Method::A, "A", "Weighted average"), (Method::B, "B", "Depth map"), (Method::C, "C", "Pyramid")];
    if app.prefs.show_legacy || st.method == Method::BLegacy {
        items.push((Method::BLegacy, "B legacy", "Depth map, merged at full resolution"));
    }
    segmented(ui, &mut st.method, &items);
    ui.add_space(2.0);
    ui.label(RichText::new(method_info(st.method)).size(12.0).color(theme::TEXT_DIM));
    ui.add_space(8.0);
    slider_row(
        ui,
        "Radius",
        &mut st.radius,
        1.0..=50.0,
        1.0,
        st.method.uses_radius(),
        "Size of the area analysed around every pixel. Small values keep fine detail, large values reduce halos.",
    );
    let smoothing_used = st.method.uses_smoothing() || st.fixes.a_weighted_average;
    slider_row(
        ui,
        "Smoothing",
        &mut st.smoothing,
        1.0..=10.0,
        1.0,
        smoothing_used,
        "How sharp areas are blended; for depth-map methods, how much the depth map is smoothed.",
    );
    if st.method.has_depth_map() {
        slider_row(ui, "Feathering", &mut st.feathering, 0.0..=10.0, 1.0, true, "Depth-map feathering: low values snap to whole frames.");
    }
    ui.add_space(6.0);

    egui::CollapsingHeader::new(RichText::new(icons::with_label(Icon::Crosshair, "Alignment")).strong()).default_open(false).show(ui, |ui| {
        check_row(ui, &mut st.align, "Align frames");
        ui.add_enabled_ui(st.align, |ui| {
            let l = &mut st.limits;
            slider_row(
                ui,
                "Shift X %",
                &mut l.horizontal,
                0.0..=20.0,
                0.5,
                true,
                "Largest horizontal shift between neighbouring frames, % of the long side",
            );
            slider_row(
                ui,
                "Shift Y %",
                &mut l.vertical,
                0.0..=20.0,
                0.5,
                true,
                "Largest vertical shift between neighbouring frames, % of the long side",
            );
            slider_row(ui, "Scale %", &mut l.scale, 0.0..=20.0, 0.5, true, "Largest magnification change between neighbouring frames");
            slider_row(ui, "Rotation °", &mut l.rotation, 0.0..=5.0, 0.1, true, "Largest rotation between neighbouring frames");
            check_row(ui, &mut l.brightness, "Equalise brightness");
        });
        check_row(ui, &mut st.auto_crop, "Crop to the area covered by all frames");
    });

    egui::CollapsingHeader::new(RichText::new(icons::with_label(Icon::WandSparkles, "Corrections")).strong()).default_open(false).show(ui, |ui| {
        let reference = st.fixes == Fixes::default();
        let all = st.fixes == Fixes::all();
        ui.horizontal(|ui| {
            if ui.selectable_label(reference, "Reference").on_hover_text("Reproduce the reference stacker exactly").clicked() {
                st.fixes = Fixes::default();
            }
            if ui.selectable_label(all, "All fixes").clicked() {
                st.fixes = Fixes::all();
            }
            if !reference && !all {
                ui.label(RichText::new("Custom").color(theme::TEXT_DIM));
            }
        });
        let f = &mut st.fixes;
        check_row(ui, &mut f.a_weighted_average, "A: weighted average")
            .on_hover_text("Blend levels with weights w^(11 − smoothing) instead of picking the maximum");
        check_row(ui, &mut f.a_contrast_unscaled, "A: contrast without brightness gain");
        check_row(ui, &mut f.c_base_average, "C: average base level")
            .on_hover_text("The coarsest level is the mean of all frames instead of the first frame");
        check_row(ui, &mut f.c_weights_clamp, "C: clamp weights").on_hover_text("Strong edges no longer wrap around to zero weight");
        check_row(ui, &mut f.luma_grey, "Luma focus measure").on_hover_text("Rec. 709 luma instead of (R + G + B) / 3");
        check_row(ui, &mut f.depth_full_range, "B: full-range depth map");
        check_row(ui, &mut f.depth_guide_registered, "A/C: registered depth guide");
        check_row(ui, &mut f.exact_8bit, "A/C: exact 8-bit expansion");
        check_row(ui, &mut f.round_8bit, "Round 8-bit output");
    });

    if raw {
        egui::CollapsingHeader::new(RichText::new(icons::with_label(Icon::Aperture, "Raw")).strong()).default_open(true).show(ui, |ui| {
            check_row(ui, &mut st.hot_pixels, "Fix hot pixels");
            ui.add_enabled_ui(st.hot_pixels, |ui| {
                let mut t = st.hot_threshold as f64;
                slider_row(ui, "Threshold", &mut t, 0.01..=0.5, 0.01, true, "Minimum level as a fraction of the raw range");
                st.hot_threshold = t as f32;
            });
            ui.label(RichText::new("Raw stacks are merged in the sensor's colour mosaic and saved as DNG, so demosaicing, denoising and lens corrections stay in your raw editor.").size(12.0).color(theme::TEXT_DIM));
        });
    }

    ui.add_space(10.0);
    ui.separator();
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        check_row(ui, &mut app.prefs.live, "Live preview");
        let sizes = [(800, "Small"), (1200, "Medium"), (1800, "Large"), (2600, "Huge")];
        let current = sizes.iter().find(|s| s.0 == app.prefs.preview_side).map(|s| s.1).unwrap_or("Custom");
        ui.name_inputs("Preview size", |ui| {
            egui::ComboBox::from_id_salt("preview-size").selected_text(current).width(90.0).show_ui(ui, |ui| {
                for (side, name) in sizes {
                    if ui.selectable_value(&mut app.prefs.preview_side, side, format!("{name} ({side} px)")).changed()
                        && let Some(s) = &app.session
                    {
                        let files = s.files();
                        app.open(files);
                    }
                }
            })
        });
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.button(icons::with_label(Icon::RotateCcw, "Reset")).on_hover_text("Default parameters").clicked() {
            app.prefs.stack = StackSettings::default();
        }
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let can = app.session.as_ref().is_some_and(|s| s.enabled().len() >= 2 && !s.is_loading());
            let b = egui::Button::new(RichText::new(icons::with_label(Icon::Play, "Render")).color(Color32::WHITE))
                .fill(theme::ACCENT)
                .min_size(vec2(110.0, 30.0));
            if ui.add_enabled(can, b).clicked() {
                app.render();
            }
        });
    });
}

fn retouch(app: &mut App, ui: &mut Ui) {
    section(ui, "Brush");
    let usable = app.shown_output().and_then(Output::done).is_some_and(|d| d.result.raw.is_none());
    if !usable {
        let text = match app.shown_output().and_then(Output::done) {
            Some(_) => "Retouching raw stacks is not available yet.",
            None => "Render the stack and select an output below to retouch it.",
        };
        ui.label(RichText::new(text).color(theme::TEXT_DIM));
        return;
    }
    let b = &mut app.brush;
    segmented(
        ui,
        &mut b.tool,
        &[
            (Tool::CopySource, "Copy", "Copy from source: paint pixels of the selected source frame into the result"),
            (Tool::Clone, "Clone", "Clone area: Option-click sets the source, strokes copy from the same offset"),
            (Tool::Erase, "Erase", "Restore the unretouched result"),
        ],
    );
    ui.add_space(6.0);
    let mut size = b.size as f64;
    slider_row(ui, "Size", &mut size, 4.0..=600.0, 1.0, true, "Brush diameter in pixels ([ and ])");
    b.size = size as i32;
    let mut hardness = b.hardness as f64;
    slider_row(ui, "Hardness", &mut hardness, 0.0..=100.0, 1.0, true, "Edge softness");
    b.hardness = hardness as i32;
    let mut tolerance = b.tolerance as f64;
    slider_row(
        ui,
        "Tolerance",
        &mut tolerance,
        0.0..=100.0,
        1.0,
        true,
        "Colour tolerance: below 100 only pixels similar to the colour under the brush centre are changed",
    );
    b.tolerance = tolerance as i32;
    if b.tool == Tool::CopySource {
        let mut brightness = b.brightness as f64;
        slider_row(ui, "Brightness", &mut brightness, -100.0..=100.0, 1.0, true, "Brighten or darken the copied pixels");
        b.brightness = brightness as i32;
        ui.label(
            RichText::new("F9 picks the sharpest frame under the cursor. Page Up and Page Down step through the sources.")
                .size(12.0)
                .color(theme::TEXT_DIM),
        );
    }
    if b.tool == Tool::Clone {
        ui.label(RichText::new("Option-click to set the source; the first stroke fixes the offset.").size(12.0).color(theme::TEXT_DIM));
    }
    ui.add_space(4.0);
    check_row(ui, &mut app.show_source_map, "Source map").on_hover_text("Highlight where the selected source frame is used in the result");
    ui.add_space(8.0);
    section(ui, "History");
    let id = match app.shown {
        Shown::Output(id) => id,
        Shown::Live => return,
    };
    let Some(d) = app.outputs.iter_mut().find(|o| o.id == id).and_then(Output::done_mut) else { return };
    let display = app.session.as_ref().map(|s| s.display.clone()).unwrap_or_default();
    ui.horizontal(|ui| {
        if ui.add_enabled(d.edits.can_undo(), egui::Button::new(icons::with_label(Icon::Undo2, "Undo"))).on_hover_text("⌘Z").clicked()
            && let Some(r) = d.edits.undo()
        {
            d.refresh(&display, r);
        }
        if ui.add_enabled(d.edits.can_redo(), egui::Button::new(icons::with_label(Icon::Redo2, "Redo"))).on_hover_text("⇧⌘Z").clicked()
            && let Some(r) = d.edits.redo()
        {
            d.refresh(&display, r);
        }
        if ui.add_enabled(d.edits.is_edited(), egui::Button::new(icons::with_label(Icon::RotateCcw, "Revert"))).clicked() {
            d.edits.revert_all();
            d.refresh_all(&display);
        }
    });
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
        ui.label(RichText::new(format!("Output {} | {}", o.id, o.settings.label())).strong());
        ui.label(
            RichText::new(format!("{} × {} | {} frames | {:.1} s", d.result.image.w, d.result.image.h, o.files.len(), d.elapsed.as_secs_f64()))
                .size(12.0)
                .color(theme::TEXT_DIM),
        );
        if d.edits.is_edited() {
            ui.label(RichText::new(format!("Retouched, {} strokes", d.edits.strokes.len())).size(12.0).color(theme::TEXT_DIM));
        }
        for w in &d.result.warnings {
            ui.label(RichText::new(icons::with_label(Icon::TriangleAlert, &crate::outputs::warning_text(w))).size(12.0).color(theme::WARN));
        }
    });
    ui.add_space(10.0);
    let formats: &[ExportFormat] = if raw {
        &[ExportFormat::Dng, ExportFormat::Tiff16, ExportFormat::Tiff8, ExportFormat::Jpeg]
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
    if raw && *format == ExportFormat::Dng {
        ui.label(
            RichText::new("The DNG keeps the colour mosaic of the sensor: demosaicing, denoising and lens corrections stay in your raw editor.")
                .size(12.0)
                .color(theme::TEXT_DIM),
        );
    } else if raw {
        ui.label(RichText::new("TIFF and JPEG use a basic development (white balance, camera matrix, sRGB).").size(12.0).color(theme::TEXT_DIM));
    } else {
        ui.label(RichText::new("The colour profile of the first source is embedded.").size(12.0).color(theme::TEXT_DIM));
    }
    ui.add_space(8.0);
    let full = vec2(ui.available_width(), 30.0);
    let save = egui::Button::new(RichText::new(icons::with_label(Icon::Save, "Save…")).color(Color32::WHITE)).fill(theme::ACCENT).min_size(full);
    if ui.add(save).on_hover_text("⌘S").clicked() {
        save_dialog(app, id);
    }
    if ui.add(egui::Button::new(icons::with_label(Icon::Mountain, "Save depth map…")).min_size(full)).clicked() {
        save_depth_dialog(app, id);
    }
    if ui
        .add(egui::Button::new(icons::with_label(Icon::FileOutput, "Save transforms…")).min_size(full))
        .on_hover_text("Per-frame alignment as JSON, reusable from the command line")
        .clicked()
    {
        save_transforms_dialog(app, id);
    }
}

fn default_name(o: &Output, ext: &str, suffix: &str) -> String {
    let stem = o.files.first().and_then(|f| f.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "stack".into());
    format!("{stem}_{}{suffix}.{ext}", o.settings.label().replace(' ', "-"))
}

fn ask_path(app: &App, name: &str, filter: (&str, &[&str])) -> Option<PathBuf> {
    let mut d = rfd::FileDialog::new().set_file_name(name).add_filter(filter.0, filter.1);
    if let Some(dir) = &app.prefs.last_dir {
        d = d.set_directory(dir);
    }
    d.save_file()
}

pub fn save_dialog(app: &mut App, id: usize) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(d) = o.done() else { return };
    let raw = d.result.raw.is_some();
    let format = if raw { app.prefs.raw_format } else { app.prefs.format };
    let Some(path) = ask_path(app, &default_name(o, format.extension(), ""), (format.label(), &[format.extension()])) else { return };
    let icc = app.session.as_ref().and_then(|s| s.icc.clone()).filter(|_| !raw);
    let metadata = match &d.result.raw {
        Some(r) => stackrr_raw::metadata(&r.first),
        None => o.files.first().and_then(|f| stackrr_io::read_metadata(f)),
    };
    let round8 = o.settings.fixes.round_8bit;
    let image = d.edits.current.to_unit();
    let raw_data = d.result.raw.as_ref().map(|r| (r.stacked.clone(), r.first.clone()));
    let description = format!("Stacked from {} images, method {}", o.files.len(), o.settings.label());
    let software = format!("stackrr {}", env!("CARGO_PKG_VERSION"));
    app.jobs.save(Some(id), move || {
        match (format, raw_data) {
            (ExportFormat::Dng, Some((stacked, first))) => {
                let out = stackrr_raw::DngOut { source: &first, software, copy_raw_tags: true, description: Some(description) };
                stackrr_raw::write_cfa_dng(&path, &stacked, &out)?;
            }
            _ => {
                let opts = stackrr_io::SaveOptions {
                    bits: format.bits(),
                    round8,
                    icc: icc.as_deref(),
                    metadata: metadata.as_ref(),
                    software: Some(&software),
                };
                stackrr_io::save_rgb(&image, &path, &opts)?
            }
        }
        Ok(path)
    });
}

fn save_depth_dialog(app: &mut App, id: usize) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(depth) = o.done().and_then(|d| d.edits.depth.clone().or_else(|| d.result.depth.clone())) else { return };
    let Some(path) = ask_path(app, &default_name(o, "tif", "_depth"), ("16-bit TIFF or PNG", &["tif", "tiff", "png"])) else { return };
    app.jobs.save(None, move || {
        stackrr_io::save_gray16(&depth, &path)?;
        Ok(path)
    });
}

fn save_transforms_dialog(app: &mut App, id: usize) {
    let Some(o) = app.outputs.iter().find(|o| o.id == id) else { return };
    let Some(d) = o.done() else { return };
    if d.result.transforms.is_empty() {
        return app.notify("This output was not aligned", true);
    }
    let Some(path) = ask_path(app, &default_name(o, "json", "_transforms"), ("JSON", &["json"])) else { return };
    let (files, transforms) = (o.files.clone(), d.result.transforms.clone());
    app.jobs.save(None, move || {
        stackrr_io::transforms::save_transforms(&path, &files, &transforms)?;
        Ok(path)
    });
}
