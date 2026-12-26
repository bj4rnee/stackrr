use crate::menu::{Command, Entry, MENUS};
use eframe::egui::{Context, Key, KeyboardShortcut};
use muda::accelerator::{Key as Logical, KeyAccelerator, Modifiers};
use muda::{AboutMetadata, CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use std::sync::Arc;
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

/// The menus key equivalent of a shortcut. Characters, not physical keys, as macOS matches
/// them: Cmd+Plus is Shift and = on a US keyboard and its own key on many others.
fn accelerator(s: KeyboardShortcut) -> Option<KeyAccelerator> {
    let key = match s.logical_key {
        Key::Plus => "+",
        Key::Minus => "-",
        Key::Equals => "=",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Slash => "/",
        k => k.name(),
    };
    if key.chars().count() != 1 {
        return None;
    }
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
    Some(KeyAccelerator::new(m, Logical::Character(key.to_lowercase())))
}

fn plain(c: Command) -> MenuItem {
    let item = MenuItem::with_id(format!("{c:?}"), c.label(), true, None);
    let _ = item.set_key_accelerator(c.shortcut().and_then(accelerator));
    item
}

fn item(c: Command) -> Item {
    if !c.is_toggle() {
        return Item::Plain(plain(c));
    }
    let item = CheckMenuItem::with_id(format!("{c:?}"), c.label(), true, false, None);
    let _ = item.set_key_accelerator(c.shortcut().and_then(accelerator));
    Item::Toggle(item)
}

impl NativeMenu {
    pub fn install(ctx: &Context) -> Self {
        // One window, so leave out 'Show Tab Bar' and 'Show All Tabs' in View menu
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            objc2_app_kit::NSWindow::setAllowsAutomaticWindowTabbing(false, mtm);
        }
        let menu = Menu::new();
        let app = Submenu::new("stackrr", true);
        // The standard About panel: a real window with the app icon as the system draws it.
        let about = AboutMetadata {
            name: Some("stackrr".into()),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            short_version: Some(String::new()),
            copyright: Some(format!(
                "\u{a9} 2026 bj4rnee\nLicensed under {}\n{}",
                env!("CARGO_PKG_LICENSE"),
                env!("CARGO_PKG_REPOSITORY").trim_start_matches("https://")
            )),
            ..Default::default()
        };
        // Not the predefined Quit, which ends the app without asking while files are saved.
        let (quit, settings, updates) = (plain(Command::Quit), plain(Command::Settings), plain(Command::CheckForUpdates));
        let app_items: [&dyn IsMenuItem; 12] = [
            &PredefinedMenuItem::about(Some(Command::About.label()), Some(about)),
            &updates,
            &PredefinedMenuItem::separator(),
            &settings,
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

        let mut items = vec![
            Bound { command: Command::Quit, item: Item::Plain(quit), applied: None },
            Bound { command: Command::Settings, item: Item::Plain(settings), applied: None },
            Bound { command: Command::CheckForUpdates, item: Item::Plain(updates), applied: None },
        ];
        for (title, entries) in MENUS {
            let sub = Submenu::new(*title, true);
            // The macOS app menu already has these. Drop them and the separator before them.
            let in_app_menu = |c: Command| matches!(c, Command::About | Command::CheckForUpdates | Command::Settings | Command::Quit);
            let mut entries: Vec<&Entry> = entries.iter().filter(|e| !matches!(e, Entry::Item(c) if in_app_menu(*c))).collect();
            if matches!(entries.last(), Some(Entry::Separator)) {
                entries.pop();
            }
            for e in entries {
                match e {
                    Entry::Separator => {
                        let _ = sub.append(&PredefinedMenuItem::separator());
                    }
                    Entry::Item(c) => {
                        let item = item(*c);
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
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            let _ = tx.send(e.id);
            ctx.request_repaint();
        })));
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
