use crate::menu::{Command, Entry, MENUS};
use eframe::egui::{Context, Key, KeyboardShortcut};
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{AboutMetadata, CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use std::sync::mpsc::{Receiver, channel};

enum Item {
    Plain(MenuItem),
    Toggle(CheckMenuItem),
}

struct Bound {
    command: Command,
    item: Item,
    /// Enabled and checked state last applied to the item.
    applied: Option<(bool, bool)>,
}

/// The native menu bar on macOS.
pub struct NativeMenu {
    _menu: Menu,
    items: Vec<Bound>,
    events: Receiver<MenuId>,
}

fn accelerator(s: KeyboardShortcut) -> Option<Accelerator> {
    let code = match s.logical_key {
        Key::O => Code::KeyO,
        Key::R => Code::KeyR,
        Key::S => Code::KeyS,
        Key::Z => Code::KeyZ,
        Key::Q => Code::KeyQ,
        Key::Num0 => Code::Digit0,
        Key::Num1 => Code::Digit1,
        Key::Num2 => Code::Digit2,
        Key::Num3 => Code::Digit3,
        Key::Num4 => Code::Digit4,
        Key::Equals => Code::Equal,
        Key::Minus => Code::Minus,
        _ => return None,
    };
    let mut m = Modifiers::empty();
    if s.modifiers.command {
        m |= Modifiers::META;
    }
    if s.modifiers.shift {
        m |= Modifiers::SHIFT;
    }
    if s.modifiers.alt {
        m |= Modifiers::ALT;
    }
    Some(Accelerator::new(m, code))
}

impl NativeMenu {
    pub fn install(ctx: &Context) -> Self {
        let menu = Menu::new();
        let app = Submenu::new("stackrr", true);
        // The standard About panel: a real window with the app icon as the system draws it.
        let about = AboutMetadata {
            name: Some("stackrr".into()),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            short_version: Some(String::new()),
            copyright: Some(format!("© 2026 bj4rnee\nLicensed under {}", env!("CARGO_PKG_LICENSE"))),
            ..Default::default()
        };
        // Not the predefined Quit, which ends the app without asking while files are saved.
        let quit = MenuItem::with_id(format!("{:?}", Command::Quit), Command::Quit.label(), true, Command::Quit.shortcut().and_then(accelerator));
        let app_items: [&dyn IsMenuItem; 9] = [
            &PredefinedMenuItem::about(Some(Command::About.label()), Some(about)),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::services(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::show_all(None),
            &PredefinedMenuItem::separator(),
            &quit,
        ];
        let _ = app.append_items(&app_items);
        let _ = menu.append(&app);

        let mut items = vec![Bound { command: Command::Quit, item: Item::Plain(quit), applied: None }];
        for (title, entries) in MENUS {
            let sub = Submenu::new(*title, true);
            // About lives in the app menu here, so drop it and the separator before it.
            let mut entries: Vec<&Entry> = entries.iter().filter(|e| !matches!(e, Entry::Item(Command::About))).collect();
            if matches!(entries.last(), Some(Entry::Separator)) {
                entries.pop();
            }
            for e in entries {
                match e {
                    Entry::Separator => {
                        let _ = sub.append(&PredefinedMenuItem::separator());
                    }
                    Entry::Item(c) => {
                        let id = format!("{c:?}");
                        let accel = c.shortcut().and_then(accelerator);
                        let item = if c.is_toggle() {
                            Item::Toggle(CheckMenuItem::with_id(id, c.label(), true, false, accel))
                        } else {
                            Item::Plain(MenuItem::with_id(id, c.label(), true, accel))
                        };
                        let _ = match &item {
                            Item::Plain(i) => sub.append(i),
                            Item::Toggle(i) => sub.append(i),
                        };
                        items.push(Bound { command: *c, item, applied: None });
                    }
                }
            }
            if *title == "File" {
                let _ = sub.append_items(&[&PredefinedMenuItem::separator(), &PredefinedMenuItem::close_window(None)]);
            }
            if *title == "Help" {
                let window = Submenu::new("Window", true);
                let window_items: [&dyn IsMenuItem; 4] = [
                    &PredefinedMenuItem::minimize(None),
                    &PredefinedMenuItem::maximize(None),
                    &PredefinedMenuItem::separator(),
                    &PredefinedMenuItem::fullscreen(None),
                ];
                let _ = window.append_items(&window_items);
                let _ = menu.append(&window);
                window.set_as_windows_menu_for_nsapp();
                let _ = menu.append(&sub);
                sub.set_as_help_menu_for_nsapp();
            } else {
                let _ = menu.append(&sub);
            }
        }
        menu.init_for_nsapp();

        let (tx, events) = channel();
        let ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            let _ = tx.send(e.id);
            ctx.request_repaint();
        }));
        Self { _menu: menu, items, events }
    }

    /// Commands chosen since the last call.
    pub fn poll(&self) -> Vec<Command> {
        self.events.try_iter().filter_map(|id| self.items.iter().find(|b| format!("{:?}", b.command) == id.0).map(|b| b.command)).collect()
    }

    /// Update enabled and checked states from `state(command) = (enabled, checked)`.
    pub fn sync(&mut self, state: impl Fn(Command) -> (bool, bool)) {
        for b in &mut self.items {
            let s = state(b.command);
            if b.applied == Some(s) {
                continue;
            }
            match &b.item {
                Item::Plain(i) => i.set_enabled(s.0),
                Item::Toggle(i) => {
                    i.set_enabled(s.0);
                    i.set_checked(s.1);
                }
            }
            b.applied = Some(s);
        }
    }
}
