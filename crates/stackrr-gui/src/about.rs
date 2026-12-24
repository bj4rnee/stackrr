//! About window on Windows and Linux: logo, version, license and credits. macOS uses the standard
//! About panel from the app menu.

use crate::theme;
use eframe::egui::{self, ColorImage, Frame, RichText, TextureHandle, TextureOptions, Ui, ViewportBuilder, ViewportId, vec2};

const LOGO: &[u8] = include_bytes!("../../../assets/stackrr-icon-512.png");

#[derive(Default)]
pub struct About {
    pub open: bool,
    logo: Option<TextureHandle>,
}

impl About {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        if self.logo.is_none()
            && let Ok(img) = image::load_from_memory(LOGO)
        {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            self.logo = Some(ctx.load_texture("about-logo", ColorImage::from_rgba_unmultiplied(size, &rgba), TextureOptions::LINEAR));
        }
        let logo = self.logo.clone();
        let window = ViewportBuilder::default()
            .with_title("About stackrr")
            .with_inner_size([320.0, 310.0])
            .with_resizable(false)
            .with_minimize_button(false)
            .with_maximize_button(false);
        let close = ctx.show_viewport_immediate(ViewportId::from_hash_of("about"), window, |ui, _| {
            let frame = Frame::new().fill(theme::panel()).inner_margin(20);
            egui::CentralPanel::default().frame(frame).show(ui, |ui| contents(ui, logo.as_ref()));
            ui.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape))
        });
        if close {
            self.open = false;
        }
    }
}

fn contents(ui: &mut Ui, logo: Option<&TextureHandle>) {
    ui.vertical_centered(|ui| {
        if let Some(t) = logo {
            ui.image((t.id(), vec2(128.0, 128.0)));
        }
        ui.label(RichText::new("stackrr").strong().size(22.0).color(theme::text()));
        ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(theme::text_dim()));
        ui.add_space(10.0);
        ui.label(RichText::new(format!("Licensed under {}", env!("CARGO_PKG_LICENSE"))).small().color(theme::text_dim()));
        ui.label(RichText::new("\u{a9} 2026 bj4rnee").small().color(theme::text_dim()));
        let repo = env!("CARGO_PKG_REPOSITORY");
        ui.hyperlink_to(RichText::new(repo.trim_start_matches("https://")).small(), repo);
        ui.add_space(8.0);
    });
}
