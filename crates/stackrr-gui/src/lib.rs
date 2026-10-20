//! The stackrr desktop app.

mod app;
mod canvas;
mod display;
mod icons;
mod jobs;
mod outputs;
mod panels;
mod retouch;
mod session;
mod settings;
mod theme;
mod viewer;

pub use app::{App, Mode};
pub use outputs::{OutputState, Shown};
pub use retouch::Tool;
pub use settings::Layout;

pub fn native_options() -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("stackrr")
            .with_inner_size([1480.0, 920.0])
            .with_min_inner_size([960.0, 600.0])
            .with_drag_and_drop(true),
        ..Default::default()
    }
}
