use serde::{Deserialize, Serialize};
pub use stackrr_app::settings::{ExportFormat, SortOrder, StackSettings};
use stackrr_core::Limits;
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
    pub animation_format: AnimationFormat,
    /// Animation frames aligned like output or as shot.
    pub animation_aligned: bool,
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

    /// Preferences as the app reads them at start: RON from eframe's storage, then migrated.
    /// `None` where the app would fall back to the defaults.
    fn load(ron: &str) -> Option<Prefs> {
        let mut s = Stored::default();
        eframe::Storage::set_string(&mut s, eframe::APP_KEY, ron.into());
        let mut p: Prefs = eframe::get_value(&s, eframe::APP_KEY)?;
        p.migrate();
        Some(p)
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
        // 0.1.0: no version, sort or layer transparency, two stack settings since removed. The keys are
        // spelled as 0.1.0 stored them.
        let v010 = concat!(
            "(preview_side:1200,layout:Single,show_legacy:true,live:false,last_dir:None,format:Jpeg,raw_format:Tiff8,sources_height:250.0,",
            "stack:(method:BLegacy,radius:5.0,smoothing:2.0,feathering:0.0,align:true,",
            "limits:(horizontal:3.0,vertical:3.0,rotation:0.0,scale:5.0,brightness:true),auto_crop:true,",
            "fixes:(a_weighted_average:true,a_contrast_unscaled:false,c_base_average:true,c_weights_clamp:true,luma_grey:false,",
            "depth_full_range:true,depth_guide_registered:true,round_8bit:true,exact_8bit:true),hot_pixels:false,hot_threshold:0.4))"
        );
        let p = load(v010).expect("preferences of 0.1.0");
        assert_eq!(shown(&p), "2 1800 Single true false None Jpeg Tiff8 250 Name Pyramid");
        let migrated = Limits { horizontal: 3.0, vertical: 3.0, rotation: 1.0, scale: 10.0, brightness: true };
        assert_eq!(
            (p.stack.method, p.stack.radius, p.stack.smoothing, p.stack.feathering, p.stack.limits, p.stack.hot_pixels),
            (stackrr_core::Method::BLegacy, 5.0, 2.0, 0.0, migrated, true)
        );
    }
}
