use serde::{Deserialize, Serialize};
use stackrr_core::depth::LayerAlpha;
use stackrr_core::{Limits, Method, Params};
use stackrr_raw::RawMerge;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StackSettings {
    pub method: Method,
    pub radius: f64,
    pub smoothing: f64,
    pub feathering: f64,
    pub align: bool,
    pub limits: Limits,
    pub auto_crop: bool,
    pub hot_pixels: bool,
    /// Merge raws as half-resolution colour planes instead of demosaiced frames.
    pub raw_planes: bool,
}

impl Default for StackSettings {
    fn default() -> Self {
        Self {
            method: Method::B,
            radius: 8.0,
            smoothing: 4.0,
            feathering: 3.0,
            align: true,
            limits: Limits::default(),
            auto_crop: true,
            hot_pixels: true,
            raw_planes: false,
        }
    }
}

impl StackSettings {
    pub fn params(&self) -> Params {
        Params {
            method: self.method,
            radius: self.radius,
            smoothing: self.smoothing,
            feathering: self.feathering,
            depth_map: true,
            align: self.align.then_some(self.limits),
            auto_crop: self.auto_crop,
            ..Params::default()
        }
    }

    pub fn raw_merge(&self) -> RawMerge {
        if self.raw_planes { RawMerge::Planes } else { RawMerge::Demosaiced }
    }

    pub fn label(&self) -> String {
        let m = self.method.short();
        match self.method {
            Method::C | Method::D => format!("{m} {}", self.smoothing),
            Method::A => format!("{m} {}", self.radius),
            _ => format!("{m} {} {}", self.radius, self.smoothing),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortOrder {
    #[default]
    Name,
    CaptureTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    Single,
    SideBySide,
    Stacked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportFormat {
    Tiff16,
    Tiff8,
    Png16,
    Jpeg,
    Dng,
    DngLinear,
}

impl ExportFormat {
    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Tiff16 => "TIFF 16-bit",
            ExportFormat::Tiff8 => "TIFF 8-bit",
            ExportFormat::Png16 => "PNG 16-bit",
            ExportFormat::Jpeg => "JPEG",
            ExportFormat::Dng => "DNG (mosaic)",
            ExportFormat::DngLinear => "DNG (linear)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Tiff16 | ExportFormat::Tiff8 => "tif",
            ExportFormat::Png16 => "png",
            ExportFormat::Jpeg => "jpg",
            ExportFormat::Dng | ExportFormat::DngLinear => "dng",
        }
    }

    pub fn bits(self) -> u8 {
        match self {
            ExportFormat::Tiff8 | ExportFormat::Jpeg => 8,
            _ => 16,
        }
    }
}

/// Version of the stored preferences, raised when a changed default should reach existing users.
const PREFS_VERSION: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// 0 for preferences saved before versions were stored.
    #[serde(default)]
    pub version: u32,
    pub preview_side: usize,
    pub layout: Layout,
    pub show_legacy: bool,
    pub live: bool,
    pub last_dir: Option<std::path::PathBuf>,
    pub format: ExportFormat,
    pub raw_format: ExportFormat,
    pub sources_height: f32,
    pub sort: SortOrder,
    pub layer_alpha: LayerAlpha,
    pub stack: StackSettings,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            version: PREFS_VERSION,
            preview_side: 1800,
            layout: Layout::SideBySide,
            show_legacy: false,
            live: true,
            last_dir: None,
            format: ExportFormat::Tiff16,
            raw_format: ExportFormat::Dng,
            sources_height: 300.0,
            sort: SortOrder::Name,
            layer_alpha: LayerAlpha::Pyramid,
            stack: StackSettings::default(),
        }
    }
}

impl Prefs {
    /// Preferences saved by an older version with the defaults changed since.
    pub fn migrate(&mut self) {
        if self.version < 1 {
            // 0.4: rotation is aligned by default, the 1200 px preview size is gone
            if self.stack.limits.rotation == 0.0 {
                self.stack.limits.rotation = Limits::default().rotation;
            }
            if self.preview_side == 1200 {
                self.preview_side = 1800;
            }
        }
        if self.version < 2 {
            // after 0.4.0: scale up to 10 %, hot pixels found over the whole stack and fixed by default
            if self.stack.limits.scale == 5.0 {
                self.stack.limits.scale = Limits::default().scale;
            }
            self.stack.hot_pixels = true;
        }
        self.version = PREFS_VERSION;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_preferences_get_the_new_defaults() {
        let mut old: Prefs = serde_json::from_str(
            r#"{"preview_side": 1200, "stack": {"hot_pixels": false, "limits": {"horizontal": 3.0, "vertical": 3.0, "rotation": 0.0, "scale": 5.0, "brightness": true}}}"#,
        )
        .unwrap();
        assert_eq!(old.version, 0);
        old.migrate();
        assert_eq!((old.stack.limits.rotation, old.stack.limits.scale, old.stack.hot_pixels, old.preview_side), (1.0, 10.0, true, 1800));
        let mut chosen = Prefs::default();
        chosen.stack.limits.rotation = 0.0;
        chosen.stack.limits.scale = 5.0;
        chosen.stack.hot_pixels = false;
        chosen.preview_side = 800;
        chosen.migrate();
        assert_eq!((chosen.stack.limits.rotation, chosen.stack.limits.scale, chosen.stack.hot_pixels, chosen.preview_side), (0.0, 5.0, false, 800));
    }
}
