use crate::app::{App, Mode};
use crate::display;
use crate::icons::{self, Icon};
use crate::outputs::{Done, Output, OutputState, Shown};
use crate::retouch::Tool;
use crate::session::SourceState;
use crate::settings::Layout;
use crate::theme;
use crate::viewer::{self, Layer};
use eframe::egui::{self, Color32, FontId, Id, Key, Pos2, Rect, RichText, Stroke, Ui, pos2, vec2};
use stackrr_core::depth::{frame_at, frame_code};
use stackrr_core::retouch::Point;

/// Source pane, output pane and the divider between them.
fn split(rect: Rect, layout: Layout) -> (Option<Rect>, Rect, Option<Rect>) {
    let gap = 1.0;
    match layout {
        Layout::Single => (None, rect, None),
        Layout::SideBySide => {
            let x = rect.min.x + ((rect.width() - gap) / 2.0).round();
            let (src, out) = rect.split_left_right_at_x(x);
            let divider = Rect::from_x_y_ranges(x..=x + gap, rect.y_range());
            (Some(src), Rect::from_min_max(pos2(x + gap, out.min.y), out.max), Some(divider))
        }
        Layout::Stacked => {
            let y = rect.min.y + ((rect.height() - gap) / 2.0).round();
            let (src, out) = rect.split_top_bottom_at_y(y);
            let divider = Rect::from_x_y_ranges(rect.x_range(), y..=y + gap);
            (Some(src), Rect::from_min_max(pos2(out.min.x, y + gap), out.max), Some(divider))
        }
    }
}

/// Whether dropped files reach the window. winit 0.30 has no drag and drop on Wayland (its
/// backend whenever a Wayland display is set), XWayland works.
pub fn drops_work() -> bool {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        !["WAYLAND_DISPLAY", "WAYLAND_SOCKET"].iter().any(|v| std::env::var_os(v).is_some_and(|x| !x.is_empty()))
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        true
    }
}

fn empty_state(app: &mut App, ui: &mut Ui, rect: Rect) {
    let hovering = ui.input(|i| !i.raw.hovered_files.is_empty());
    let drops = drops_work();
    let zone = Rect::from_center_size(rect.center(), vec2(440.0, 260.0).min(rect.size() - vec2(40.0, 40.0)));
    let stroke = Stroke::new(1.5, if hovering { theme::accent() } else { theme::outline() });
    ui.painter().rect(
        zone,
        16.0,
        if hovering { theme::accent_soft().gamma_multiply(0.4) } else { Color32::TRANSPARENT },
        stroke,
        egui::StrokeKind::Inside,
    );
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(zone.shrink(24.0)).layout(egui::Layout::top_down(egui::Align::Center)));
    child.add_space(18.0);
    child.label(icons::rich(Icon::Layers, 40.0).color(theme::text_dim()));
    child.add_space(10.0);
    child.label(RichText::new(if drops { "Drop a folder or images here" } else { "Open a folder or images" }).size(18.0).color(theme::text()));
    child.label(RichText::new("JPEG, PNG, TIFF, HEIC or camera raws of one focus stack").color(theme::text_dim()));
    child.add_space(14.0);
    child.horizontal(|ui| {
        let w = 2.0 * 140.0 + ui.spacing().item_spacing.x;
        ui.add_space((ui.available_width() - w) / 2.0);
        if ui.add(egui::Button::new(icons::with_label(Icon::FolderOpen, "Open folder\u{2026}")).min_size(vec2(140.0, 30.0))).clicked() {
            app.open_dialog(true);
        }
        if ui.add(egui::Button::new(icons::with_label(Icon::ImagePlus, "Open images\u{2026}")).min_size(vec2(140.0, 30.0))).clicked() {
            app.open_dialog(false);
        }
    });
    // if !drops {
    //     child.add_space(10.0);
    //     child.label(RichText::new("Drag & drop needs X11 on Wayland: start stackrr with env -u WAYLAND_DISPLAY").size(11.0).color(theme::text_dim()));
    // }
}

pub fn centered_note(ui: &Ui, pane: Rect, text: &str, spinner: bool) {
    let p = ui.painter();
    if spinner {
        let t = ui.input(|i| i.time) as f32;
        let c = pane.center() - vec2(0.0, 18.0);
        for k in 0..8 {
            let a = t * 6.0 + k as f32 * std::f32::consts::TAU / 8.0;
            let alpha = (k as f32 + 1.0) / 8.0 * 0.8;
            p.circle_filled(c + vec2(a.cos(), a.sin()) * 10.0, 2.2, theme::text().gamma_multiply(alpha));
        }
        ui.ctx().request_repaint();
    }
    // long errors wrap inside the pane
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(13.0), theme::text_dim(), (pane.width() - 48.0).max(120.0));
    job.halign = egui::Align::Center;
    let galley = p.layout_job(job);
    let at = pane.center() + vec2(0.0, 6.0 - galley.size().y / 2.0);
    p.galley(at, galley, theme::text_dim());
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let full = ui.max_rect();
    ui.painter().rect_filled(full, 0.0, theme::canvas());
    if app.session.is_none() {
        empty_state(app, ui, full);
        return;
    }
    if app.mode == Mode::View3d {
        app.hover = None;
        return crate::view3d::show(app, ui, full);
    }
    let sid = app.session.as_ref().map(|s| s.id).unwrap_or(0);
    let retouchable = app.mode == Mode::Retouch && app.shown_output().is_some_and(|o| o.session == sid && o.done().is_some());
    let layout = if retouchable && app.prefs.layout == Layout::Single { Layout::SideBySide } else { app.prefs.layout };
    let (src_pane, out_pane, divider) = split(full, layout);

    let full_size = app.session.as_ref().and_then(|s| s.full_size());
    let content = match app.shown_output().and_then(Output::done) {
        Some(d) => d.layer.canvas_rect(),
        None => match &app.live.result {
            Some(l) => l.layer.canvas_rect(),
            None => full_size
                .map(|(w, h)| Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32)))
                // nothing to fit to until a source is loaded
                .unwrap_or(Rect::NOTHING),
        },
    };

    if retouchable {
        request_aligned_source(app);
    }
    let mut hover = None;
    let mut painting = None;
    // Space-drag pans while retouching, like the hand tool in Photoshop. Not in the middle of a stroke.
    let stroke = retouchable && shown_done(app).is_some_and(|d| d.edits.painting());
    let space = !stroke && ui.memory(|m| m.focused().is_none()) && ui.input(|i| i.key_down(Key::Space));
    for (pane, id) in [(src_pane, "pane-src"), (Some(out_pane), "pane-out")] {
        let Some(pane) = pane else { continue };
        let input = viewer::interact(ui, pane, Id::unique(id), &mut app.view, content, !retouchable || space);
        if input.hover.is_some() {
            hover = input.hover;
        }
        if retouchable && !space {
            let r = &input.response;
            let alt = ui.input(|i| i.modifiers.alt);
            if app.brush.tool == Tool::Clone && alt {
                if r.clicked_by(egui::PointerButton::Primary) || r.drag_started_by(egui::PointerButton::Primary) {
                    pick_clone_source(app, input.hover);
                }
            } else if r.drag_started_by(egui::PointerButton::Primary)
                || r.dragged_by(egui::PointerButton::Primary)
                || r.drag_stopped_by(egui::PointerButton::Primary)
            {
                painting = Some((r.drag_started_by(egui::PointerButton::Primary), r.drag_stopped_by(egui::PointerButton::Primary), input.hover));
            }
        }
    }
    app.hover = hover;

    if let Some(pane) = src_pane {
        paint_source(app, ui, pane, retouchable);
    }
    paint_output(app, ui, out_pane);
    if let Some(d) = divider {
        ui.painter().rect_filled(d, 0.0, theme::divider());
    }

    if retouchable {
        if let Some((start, stop, at)) = painting {
            paint_stroke(app, start, stop, at);
        }
        retouch_keys(app, ui);
        if let Some(h) = hover {
            let r = app.brush.size as f32 / 2.0 * app.view.zoom;
            for pane in [src_pane, Some(out_pane)].into_iter().flatten() {
                let c = app.view.to_screen(pane, h);
                if pane.contains(c) {
                    let p = ui.painter().with_clip_rect(pane);
                    p.circle_stroke(c, r, Stroke::new(2.5, Color32::from_black_alpha(140)));
                    p.circle_stroke(c, r, Stroke::new(1.0, Color32::WHITE));
                }
            }
            if app.brush.tool == Tool::Clone
                && let Some(c) = clone_marker(app, h)
            {
                for pane in [src_pane, Some(out_pane)].into_iter().flatten() {
                    let s = app.view.to_screen(pane, c);
                    let p = ui.painter().with_clip_rect(pane);
                    p.circle_stroke(s, r, Stroke::new(1.0, theme::accent()));
                    p.line_segment([s - vec2(6.0, 0.0), s + vec2(6.0, 0.0)], Stroke::new(1.5, theme::accent()));
                    p.line_segment([s - vec2(0.0, 6.0), s + vec2(0.0, 6.0)], Stroke::new(1.5, theme::accent()));
                }
            }
            if !space {
                ui.set_cursor_icon(egui::CursorIcon::Crosshair);
            }
        }
    }
}

fn shown_done(app: &mut App) -> Option<&mut Done> {
    let shown = app.shown;
    app.outputs.iter_mut().find(|o| Shown::Output(o.id) == shown).and_then(Output::done_mut)
}

fn pick_clone_source(app: &mut App, at: Option<Pos2>) {
    let Some(at) = at else { return };
    let Some(d) = shown_done(app) else { return };
    d.clone_source = d.pixel_at(at);
    d.clone_offset = None;
}

/// Canvas position the clone brush currently copies from.
fn clone_marker(app: &mut App, hover: Pos2) -> Option<Pos2> {
    let d = shown_done(app)?;
    let (x, y) = match (d.clone_offset, d.clone_source) {
        (Some((ox, oy)), _) => d.pixel_at(hover).map(|(x, y)| (x + ox, y + oy))?,
        (None, Some(p)) => p,
        _ => return None,
    };
    Some(d.canvas_at(x as f32, y as f32))
}

fn paint_source(app: &mut App, ui: &mut Ui, pane: Rect, retouchable: bool) {
    let painter = ui.painter().with_clip_rect(pane);
    let Some(s) = app.session.as_mut() else { return };
    let sid = s.id;
    let idx = s.selected.min(s.sources.len().saturating_sub(1));
    let key = s.sources.get(idx).map(|x| x.key).unwrap_or(0);
    let name = s.sources.get(idx).map(|x| x.name.clone()).unwrap_or_default();
    let n = s.sources.len();
    let mut caption = format!("Source {}/{n}  |  {name}", idx + 1);
    let mut drawn = false;
    if retouchable {
        let shown = app.shown;
        if let Some(o) = app.outputs.iter_mut().find(|o| Shown::Output(o.id) == shown) {
            let k = o.frame_index(sid, key);
            if let (Some(k), Some(d)) = (k, o.done_mut()) {
                if let Some(layer) = d.source_layers.get_mut(&k) {
                    layer.paint(ui, &painter, &app.view, pane, Color32::WHITE);
                    caption += "  |  aligned";
                    drawn = true;
                } else {
                    centered_note(ui, pane, "Aligning source\u{2026}", true);
                    drawn = true;
                }
            } else if k.is_none() {
                caption += "  |  not part of this output";
            }
        }
    }
    if !drawn {
        let Some(s) = app.session.as_mut() else { return };
        let magnified = s.layer(idx).is_some_and(|l| app.view.zoom * l.scale * ui.pixels_per_point() > 1.05);
        let (full, request) = if magnified { s.full_layer(idx) } else { (None, false) };
        if let Some(layer) = full {
            layer.paint(ui, &painter, &app.view, pane, Color32::WHITE);
        } else {
            let failed = match s.sources.get(idx).map(|x| &x.state) {
                Some(SourceState::Failed(e)) => Some(format!("Can't read {name}: {e}")),
                _ => None,
            };
            if let Some(layer) = s.layer(idx) {
                layer.paint(ui, &painter, &app.view, pane, Color32::WHITE);
            } else if let Some(text) = failed {
                centered_note(ui, pane, &text, false);
            } else {
                centered_note(ui, pane, "Loading\u{2026}", true);
            }
            if magnified {
                caption += "  |  loading full size";
            }
        }
        if request {
            let path = s.sources[idx].path.clone();
            app.jobs.load_full(s.id, key, path, s.display.clone(), s.look);
        }
    }
    viewer::caption(&painter, pane, &caption, false);
}

fn paint_output(app: &mut App, ui: &mut Ui, pane: Rect) {
    let painter = ui.painter().with_clip_rect(pane);
    let depth = app.show_depth;
    match app.shown {
        Shown::Live => {
            let busy = app.live_busy();
            let label = app.prefs.stack.label();
            match &mut app.live.result {
                Some(l) => {
                    let layer: &mut Layer = if depth { l.depth_layer.as_mut().unwrap_or(&mut l.layer) } else { &mut l.layer };
                    layer.paint(ui, &painter, &app.view, pane, Color32::WHITE);
                    let mut text = format!("Live  |  {label}");
                    if depth {
                        text += "  |  depth map";
                    }
                    if app.view.zoom * l.layer.scale * ui.pixels_per_point() > 1.05 {
                        text += "  |  preview resolution";
                    }
                    viewer::caption(&painter, pane, &text, false);
                    if busy {
                        viewer::caption(&painter, pane, "updating", true);
                        ui.ctx().request_repaint();
                    }
                }
                None if !app.prefs.live => centered_note(ui, pane, "Live preview is off", false),
                None if app.session.as_ref().is_some_and(|s| !s.is_loading() && s.enabled().len() < 2) => {
                    centered_note(ui, pane, "Select at least two input frames", false)
                }
                None => match &app.live.error {
                    Some(e) => centered_note(ui, pane, &format!("Preview failed: {e}"), false),
                    None => centered_note(ui, pane, "Preparing preview\u{2026}", true),
                },
            }
        }
        Shown::Output(id) => {
            let source_map = app.mode == Mode::Retouch && app.show_source_map && !depth;
            let selected = app.session.as_ref().and_then(|s| Some((s.id, s.selected_key()?)));
            let Some(o) = app.outputs.iter_mut().find(|o| o.id == id) else { return };
            let title = format!("Output {}  |  {}", o.label(), o.settings.label());
            let k = selected.and_then(|(sid, key)| o.frame_index(sid, key));
            let (method, n) = (o.settings.method, o.frames.len());
            match &mut o.state {
                OutputState::Done(d) => {
                    let layer: &mut Layer = if depth { d.depth_layer.as_mut().unwrap_or(&mut d.layer) } else { &mut d.layer };
                    let fill = match o.assembly.as_mut().filter(|_| !depth) {
                        Some(a) => a.paint(ui, &painter, &app.view, pane),
                        None => 1.0,
                    };
                    layer.paint(ui, &painter, &app.view, pane, Color32::WHITE.gamma_multiply(fill));
                    if fill < 1.0 {
                        ui.ctx().request_repaint();
                    } else {
                        o.assembly = None;
                    }
                    if let (true, Some(k)) = (source_map, k) {
                        let step = frame_code(method, 1, n).max(1);
                        paint_source_map(ui, &painter, &app.view, pane, d, frame_code(method, k, n), step);
                    }
                    let mut text = title;
                    if depth {
                        text += "  |  depth map";
                    }
                    if d.edits.is_edited() {
                        text += "  |  retouched";
                    }
                    viewer::caption(&painter, pane, &text, false);
                }
                OutputState::Waiting | OutputState::Queued | OutputState::Running { .. } => {
                    let note = match &o.state {
                        OutputState::Running { fraction, stage } => format!("{} {:.0} %", crate::outputs::stage_label(*stage), *fraction * 100.0),
                        _ => "Queued".to_string(),
                    };
                    match &mut o.assembly {
                        Some(a) => {
                            a.paint(ui, &painter, &app.view, pane);
                            viewer::caption(&painter, pane, &format!("{title}  |  {note}"), false);
                            ui.ctx().request_repaint();
                        }
                        None => centered_note(ui, pane, &note, true),
                    }
                }
                OutputState::Unloaded => centered_note(ui, pane, "Canceled. Select the output to render it again.", false),
                OutputState::Failed(e) => centered_note(ui, pane, &format!("Failed: {e}"), false),
                OutputState::Canceled => centered_note(ui, pane, "Canceled", false),
            }
        }
    }
}

/// Tint where the frame with depth code `code` contributes to the result.
fn paint_source_map(ui: &Ui, painter: &egui::Painter, view: &viewer::View, pane: Rect, d: &mut Done, code: u16, step: u16) {
    let version = d.edits.version;
    let stale = d.source_map.as_ref().is_none_or(|(c, v, _)| (*c, *v) != (code, version));
    if stale
        && !d.edits.painting()
        && let Some((depth, scale)) = d.shown_depth()
    {
        let levels = display::levels(display::source_map(&depth, code, step as f32, theme::accent()), 64);
        d.source_map = Some((code, version, Layer::new(format!("srcmap:{code}:{version}"), levels, scale, d.layer.offset)));
    }
    if let Some((_, _, layer)) = d.source_map.as_mut() {
        layer.paint(ui, painter, view, pane, Color32::WHITE);
    }
}

fn request_aligned_source(app: &mut App) {
    let Some(s) = &app.session else { return };
    let (sid, idx) = (s.id, s.selected);
    let Some(key) = s.selected_key() else { return };
    let path = s.sources.get(idx).map(|x| x.path.clone());
    let display = s.display.clone();
    let shown = app.shown;
    let Some(o) = app.outputs.iter_mut().find(|o| Shown::Output(o.id) == shown) else { return };
    let Some(k) = o.frame_index(sid, key) else { return };
    let id = o.id;
    let Some(d) = o.done_mut() else { return };
    if d.edits.sources.contains_key(&k) || !d.requested.insert(k) {
        return;
    }
    let (Some(path), Some(t)) = (path, d.result.transforms.get(k).copied()) else { return };
    let raw = d.raw.clone().map(|r| (r, d.result.raw.as_ref().map(|x| x.defects.clone()).unwrap_or_default()));
    app.jobs.align_source(id, k, path, t, d.result.crop, display, raw, d.result.look);
}

fn paint_stroke(app: &mut App, start: bool, stop: bool, at: Option<Pos2>) {
    let (sid, key) = app.session.as_ref().and_then(|s| Some((s.id, s.selected_key()?))).unwrap_or((0, 0));
    let display = app.session.as_ref().map(|s| s.display.clone()).unwrap_or_default();
    let brush = app.brush.clone();
    let shown = app.shown;
    let Some(o) = app.outputs.iter_mut().find(|o| Shown::Output(o.id) == shown) else { return };
    let k = o.frame_index(sid, key);
    let (method, n) = (o.settings.method, o.frames.len());
    let Some(d) = o.done_mut() else { return };
    let pixel = at.and_then(|at| d.pixel_at(at));
    let per_pixel = d.image_scale();
    if start {
        let mut offset = (0, 0);
        match brush.tool {
            t if t.uses_source() && !k.is_some_and(|k| d.edits.sources.contains_key(&k)) => return,
            Tool::Clone => {
                let Some((x, y)) = pixel else { return };
                match (d.clone_offset, d.clone_source) {
                    (Some(o), _) => offset = o,
                    (None, Some((sx, sy))) => {
                        offset = (sx - x, sy - y);
                        d.clone_offset = Some(offset);
                    }
                    (None, None) => return,
                }
            }
            _ => {}
        }
        let reference = d.raw.as_ref().filter(|_| brush.tolerance < 100).map(|r| r.rgb(&d.edits.current));
        d.edits.begin(brush.tool, k, offset, reference);
        d.stroke_last = None;
    }
    if !d.edits.painting() {
        return;
    }
    if let Some((x, y)) = pixel {
        let spacing = (brush.size as f32 / 8.0 / per_pixel).max(1.0);
        let far = d.stroke_last.is_none_or(|q: Pos2| q.distance(pos2(x as f32, y as f32)) >= spacing);
        if far {
            let point = Point {
                x,
                y,
                segment: d.stroke_last.is_some(),
                radius: ((brush.size as f32 / 2.0 / per_pixel).round() as i32).max(1),
                brightness: match brush.tool {
                    Tool::CopySource if brush.keep_tone => 0,
                    Tool::CopySource => brush.brightness,
                    _ => 100,
                },
                inv_tolerance: 100 - brush.tolerance.clamp(0, 100),
                hardness: brush.hardness,
                keep_tone: brush.tool == Tool::CopySource && brush.keep_tone,
                clear_glows: brush.tool == Tool::CopySource && brush.keep_tone && brush.clear_glows,
                preview: false,
            };
            let code = k.map(|k| frame_code(method, k, n)).unwrap_or(0);
            if let Some(r) = d.edits.add_point(point, code) {
                d.refresh(&display, r);
            }
            d.stroke_last = Some(pos2(x as f32, y as f32));
            o.saved = false;
        }
    }
    if stop && let Some(d) = o.done_mut() {
        d.edits.end();
        d.stroke_last = None;
    }
}

fn retouch_keys(app: &mut App, ui: &Ui) {
    let (bigger, smaller, pick) = ui.input(|i| (i.key_pressed(Key::CloseBracket), i.key_pressed(Key::OpenBracket), i.key_pressed(Key::F9)));
    if bigger {
        app.brush.size = (app.brush.size as f32 * 1.2).round().min(600.0) as i32;
    }
    if smaller {
        app.brush.size = (app.brush.size as f32 / 1.2).round().max(4.0) as i32;
    }
    let hover = app.hover;
    let shown = app.shown;
    let Some(o) = app.outputs.iter_mut().find(|o| Shown::Output(o.id) == shown) else { return };
    let (method, frames) = (o.settings.method, o.frames.clone());
    let Some(d) = o.done_mut() else { return };
    if pick
        && let Some((x, y)) = hover.and_then(|h| d.pixel_at(h))
        && let Some(depth) = d.edits.depth.as_ref().filter(|dm| x >= 0 && y >= 0 && (x as usize) < dm.w && (y as usize) < dm.h)
    {
        let k = frame_at(method, depth.get(x as usize, y as usize), frames.len());
        if let Some(s) = app.session.as_mut() {
            s.select_key(frames[k]);
        }
    }
}
