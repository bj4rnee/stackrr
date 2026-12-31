use serde::{Deserialize, Serialize};
pub use stackrr_app::settings::{ExportFormat, SortOrder, StackSettings};
use stackrr_core::depth::LayerAlpha;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    Single,
    SideBySide,
    Stacked,
}

/// Format of the animation through the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnimationFormat {
    WebP,
    Mp4,
    Gif,
}

impl AnimationFormat {
    pub const ALL: [Self; 3] = [Self::WebP, Self::Mp4, Self::Gif];

    pub fn label(self) -> &'static str {
        match self {
            Self::WebP => "WebP",
            Self::Mp4 => "MP4",
            Self::Gif => "GIF",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::WebP => "webp",
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
        }
    }
}

/// Version of the stored preferences, raised when a changed default should reach existing users.
const PREFS_VERSION: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// 0 if the stored preferences have none.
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
    pub animation_format: AnimationFormat,
    /// Animation frames aligned like output or as shot.
    pub animation_aligned: bool,
    /// Raws stackrr doesnt support go through Adobe DNG Converter. Without effect on Linux (no setting).
    pub adobe_converter: bool,
    /// The converter if it is not where its installer puts it.
    pub adobe_path: Option<std::path::PathBuf>,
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
            animation_format: AnimationFormat::WebP,
            animation_aligned: true,
            adobe_converter: false,
            adobe_path: None,
            stack: StackSettings::default(),
        }
    }
}

/// Whether there is an Adobe DNG Converter for this os.
pub const HAS_CONVERTER: bool = cfg!(any(target_os = "macos", windows));

impl Prefs {
    /// Reads raws as set here.
    pub fn decoder(&self) -> stackrr_raw::Decoder {
        if self.adobe_converter && HAS_CONVERTER { stackrr_raw::Decoder::with_adobe(self.located().map(Into::into)) } else { Default::default() }
    }

    /// Adobe DNG Converter if it is installed. Only looked for while it is turned on.
    pub fn converter(&self) -> Option<std::path::PathBuf> {
        if self.adobe_converter && HAS_CONVERTER { stackrr_raw::adobe::find(self.located()) } else { None }
    }

    /// The chosen path, unless the converter was moved or removed since.
    fn located(&self) -> Option<&std::path::Path> {
        self.adobe_path.as_deref().filter(|p| p.exists())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stackrr_core::Limits;

    /// eframe's storage, in memory.
    #[derive(Default)]
    struct Stored(std::collections::HashMap<String, String>);

    impl eframe::Storage for Stored {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.into(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }

        fn flush(&mut self) {}
    }

    /// Preferences as the app reads them at start: RON from eframe's storage.
    /// `None` where the app would fall back to the defaults.
    fn load(ron: &str) -> Option<Prefs> {
        let mut s = Stored::default();
        eframe::Storage::set_string(&mut s, eframe::APP_KEY, ron.into());
        eframe::get_value(&s, eframe::APP_KEY)
    }

    /// The values of `p` that the tests compare, `StackSettings` aside.
    fn shown(p: &Prefs) -> String {
        format!(
            "{} {} {:?} {} {} {:?} {:?} {:?} {} {:?} {:?}",
            p.version, p.preview_side, p.layout, p.show_legacy, p.live, p.last_dir, p.format, p.raw_format, p.sources_height, p.sort, p.layer_alpha
        )
    }

    #[test]
    fn stored_preferences_of_older_versions_keep_every_value() {
        // as 0.5.4 stores them, every value away from its default
        let v054 = format!(
            "(version:2,preview_side:2600,layout:Stacked,show_legacy:true,live:false,last_dir:Some(\"{}\"),format:Png16,raw_format:DngLinear,\
             sources_height:412.5,sort:CaptureTime,layer_alpha:Regions,stack:(method:D,radius:12.0,smoothing:6.0,feathering:5.0,align:false,\
             limits:(horizontal:8.5,vertical:7.5,rotation:0.0,scale:5.0,brightness:false),auto_crop:false,hot_pixels:false,raw_planes:true))",
            "/Volumes/Fotos/2026 M\u{e4}rz"
        );
        let p = load(&v054).expect("preferences of 0.5.4");
        assert_eq!(shown(&p), "2 2600 Stacked true false Some(\"/Volumes/Fotos/2026 M\u{e4}rz\") Png16 DngLinear 412.5 CaptureTime Regions");
        assert_eq!((p.animation_format, p.animation_aligned), (AnimationFormat::WebP, true));
        assert!(!p.adobe_converter);
        let limits = Limits { horizontal: 8.5, vertical: 7.5, rotation: 0.0, scale: 5.0, brightness: false };
        let stack = StackSettings {
            method: stackrr_core::Method::D,
            radius: 12.0,
            smoothing: 6.0,
            feathering: 5.0,
            align: false,
            limits,
            auto_crop: false,
            hot_pixels: false,
            raw_planes: true,
            halo_reduction: false,
        };
        assert_eq!(p.stack, stack);
        // stored again with the new key, then read back unchanged
        let mut s = Stored::default();
        eframe::set_value(&mut s, eframe::APP_KEY, &p);
        let again = load(&s.0[eframe::APP_KEY]).expect("preferences stored by this version");
        assert_eq!((shown(&again), &again.stack), (shown(&p), &p.stack));
    }
}
