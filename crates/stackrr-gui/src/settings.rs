use serde::{Deserialize, Serialize};
use stackrr_core::depth::LayerAlpha;
use stackrr_core::{Fixes, Limits, Method, Params};
use stackrr_raw::{HotPixels, RawMerge};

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
    pub fixes: Fixes,
    pub hot_pixels: bool,
    pub hot_threshold: f32,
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
            limits: Limits::gui_default(),
            auto_crop: true,
            fixes: Fixes::default(),
            hot_pixels: false,
            hot_threshold: HotPixels::default().threshold,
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
            fixes: self.fixes,
            depth_map: true,
            align: self.align.then_some(self.limits),
            auto_crop: self.auto_crop,
            ..Params::default()
        }
    }

    pub fn hot_pixels(&self) -> Option<HotPixels> {
        self.hot_pixels.then(|| HotPixels { threshold: self.hot_threshold, ..HotPixels::default() })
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
}

impl ExportFormat {
    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Tiff16 => "TIFF 16-bit",
            ExportFormat::Tiff8 => "TIFF 8-bit",
            ExportFormat::Png16 => "PNG 16-bit",
            ExportFormat::Jpeg => "JPEG",
            ExportFormat::Dng => "DNG (CFA raw)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Tiff16 | ExportFormat::Tiff8 => "tif",
            ExportFormat::Png16 => "png",
            ExportFormat::Jpeg => "jpg",
            ExportFormat::Dng => "dng",
        }
    }

    pub fn bits(self) -> u8 {
        match self {
            ExportFormat::Tiff8 | ExportFormat::Jpeg => 8,
            _ => 16,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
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
            preview_side: 1200,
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
