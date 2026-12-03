//! Stack settings and export formats, shared by every interface.

use serde::{Deserialize, Serialize};
use stackrr_core::{Limits, Method, Params};
use stackrr_raw::RawMerge;
use std::cmp::Ordering;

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
    /// Methods C and D: coarse tones from the frame where nearby edges are sharp.
    pub halo_reduction: bool,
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
            halo_reduction: false,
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
            halo_reduction: self.halo_reduction && matches!(self.method, Method::C | Method::D),
            ..Params::default()
        }
    }

    pub fn raw_merge(&self) -> RawMerge {
        if self.raw_planes { RawMerge::Planes } else { RawMerge::Demosaiced }
    }

    pub fn label(&self) -> String {
        let m = self.method.short();
        match self.method {
            Method::C | Method::D if self.halo_reduction => format!("{m} {} halo", self.smoothing),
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

/// Compares names with digit runs as numbers, so `img2` sorts before `img10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    while let (Some(&p), Some(&q)) = (x.first(), y.first()) {
        if p.is_ascii_digit() && q.is_ascii_digit() {
            let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
            let (dx, dy) = (digits(x), digits(y));
            let value = |s: &[u8]| {
                let zeros = s.iter().take_while(|&&c| c == b'0').count();
                s[zeros..].to_vec()
            };
            let (vx, vy) = (value(&x[..dx]), value(&y[..dy]));
            let o = vx.len().cmp(&vy.len()).then_with(|| vx.cmp(&vy));
            if o != Ordering::Equal {
                return o;
            }
            (x, y) = (&x[dx..], &y[dy..]);
        } else {
            let o = p.to_ascii_lowercase().cmp(&q.to_ascii_lowercase());
            if o != Ordering::Equal {
                return o;
            }
            (x, y) = (&x[1..], &y[1..]);
        }
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(b))
}
