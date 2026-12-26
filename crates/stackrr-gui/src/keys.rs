//! Text with key caps in it, like <kbd> in HTML

use crate::icons::{self, Icon};
use crate::menu::Command;
use crate::theme;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Align, Color32, Context, FontId, Margin, Stroke, WidgetText};

pub struct KeyText {
    ctx: Context,
    size: f32,
    color: Color32,
    job: LayoutJob,
}

impl KeyText {
    pub fn new(ctx: &Context, size: f32, color: Color32) -> Self {
        Self { ctx: ctx.clone(), size, color, job: LayoutJob::default() }
    }

    fn format(&self, size: f32, color: Color32) -> TextFormat {
        // room for caps above each other in wrapped text
        let line_height = Some((self.size * 1.5).round());
        TextFormat { valign: Align::Center, line_height, ..TextFormat::simple(FontId::proportional(size), color) }
    }

    pub fn text(mut self, text: &str) -> Self {
        let format = self.format(self.size, self.color);
        self.job.append(text, 0.0, format);
        self
    }

    pub fn key(mut self, key: &str) -> Self {
        let mut format = self.format(self.size - 1.0, theme::text());
        let width = self.ctx.fonts_mut(|f| f.layout_no_wrap(key.into(), format.font_id.clone(), format.color).size().x);
        // narrow keys such as [ get a square cap
        let side = ((self.size + 5.0 - width) / 2.0).round().max(5.0) as i8;
        format.background = theme::surface();
        format.background_stroke = Stroke::new(1.0, theme::divider());
        format.background_corner_radius = 4.into();
        format.background_margin = Margin::symmetric(side, 1);
        format.expand_bg = 0.0;
        self.job.append(key, 0.0, format);
        self
    }

    pub fn icon(self, icon: Icon) -> Self {
        self.key(&icons::glyph(icon))
    }

    pub fn alt(self) -> Self {
        if self.ctx.os().is_mac() { self.icon(Icon::Option) } else { self.key("Alt") }
    }

    /// All keys of `c`, one cap each.
    pub fn command(mut self, c: Command) -> Self {
        for (i, key) in c.keys(&self.ctx).iter().enumerate() {
            if i > 0 {
                // epaint joins the backgrounds of adjacent caps. No-break space keeps on one line.
                let gap = self.format(self.size * 0.6, self.color);
                self.job.append("\u{a0}", 0.0, gap);
            }
            self = self.key(key);
        }
        self
    }
}

impl From<KeyText> for WidgetText {
    fn from(k: KeyText) -> Self {
        k.job.into()
    }
}
