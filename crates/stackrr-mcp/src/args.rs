//! What the tools take: their arguments as JSON schemas for the model, and how they map onto
//! stackrr's settings.

use crate::ops::Priorities;
use schemars::JsonSchema;
use serde::Deserialize;
use stackrr_app::settings::{ExportFormat, StackSettings};
use stackrr_core::depth::LayerAlpha;
use stackrr_core::{Method, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MethodArg {
    // the server instructions describe the methods, once instead of in every schema
    A,
    B,
    C,
    D,
}

impl From<MethodArg> for Method {
    fn from(m: MethodArg) -> Self {
        match m {
            MethodArg::A => Method::A,
            MethodArg::B => Method::B,
            MethodArg::C => Method::C,
            MethodArg::D => Method::D,
        }
    }
}

/// How far alignment may move a frame against its neighbor.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct LimitsArgs {
    /// % of the long side, 0 to 20, default 3
    pub shift_x_pct: Option<f64>,
    /// % of the long side, 0 to 20, default 3
    pub shift_y_pct: Option<f64>,
    /// Focus breathing, 0 to 20, default 10
    pub scale_pct: Option<f64>,
    /// 0 to 5, default 1
    pub rotation_deg: Option<f64>,
    /// Even out flash or flicker, default true
    pub brightness: Option<bool>,
}

/// Stack settings. Every field left out keeps the stack's value (from open_stack, else the default).
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct SettingsArgs {
    pub method: Option<MethodArg>,
    /// Methods A and B: 1 to 50, default 8
    pub radius: Option<f64>,
    /// Methods B, C and D: 1 to 10, default 4
    pub smoothing: Option<f64>,
    /// Method B: depth map feathering 0 to 10, default 3
    pub feathering: Option<f64>,
    /// Align the frames, default true. Off only for frames aligned already
    pub align: Option<bool>,
    pub limits: Option<LimitsArgs>,
    /// Crop to the area every frame covers, default true
    pub auto_crop: Option<bool>,
    /// Raws: fix hot and dead pixels found across the stack, default true
    pub hot_pixels: Option<bool>,
    /// Raws: merge the color planes at half resolution instead of demosaiced frames, default false
    pub raw_planes: Option<bool>,
    /// Methods C and D, experimental: broad tones near edges from the frame where the edge is sharp. Can reduce strong glows and dark rims, but results vary and it can make an image worse. Renders slower. Default false
    pub halo_reduction: Option<bool>,
}

impl SettingsArgs {
    /// `base` with the fields given here.
    pub fn over(&self, base: &StackSettings) -> StackSettings {
        let mut s = base.clone();
        if let Some(m) = self.method {
            s.method = m.into();
        }
        if let Some(v) = self.radius {
            s.radius = v.clamp(1.0, 50.0);
        }
        if let Some(v) = self.smoothing {
            s.smoothing = v.clamp(1.0, 10.0);
        }
        if let Some(v) = self.feathering {
            s.feathering = v.clamp(0.0, 10.0);
        }
        if let Some(v) = self.align {
            s.align = v;
        }
        if let Some(l) = &self.limits {
            let t = &mut s.limits;
            t.horizontal = l.shift_x_pct.map_or(t.horizontal, |v| v.clamp(0.0, 20.0));
            t.vertical = l.shift_y_pct.map_or(t.vertical, |v| v.clamp(0.0, 20.0));
            t.scale = l.scale_pct.map_or(t.scale, |v| v.clamp(0.0, 20.0));
            t.rotation = l.rotation_deg.map_or(t.rotation, |v| v.clamp(0.0, 5.0));
            t.brightness = l.brightness.unwrap_or(t.brightness);
        }
        if let Some(v) = self.auto_crop {
            s.auto_crop = v;
        }
        if let Some(v) = self.hot_pixels {
            s.hot_pixels = v;
        }
        if let Some(v) = self.raw_planes {
            s.raw_planes = v;
        }
        if let Some(v) = self.halo_reduction {
            s.halo_reduction = v;
        }
        s
    }
}

/// A method, its main setting and halo reduction, over `base`.
fn variant(base: &StackSettings, method: MethodArg, smoothing: Option<f64>, halo: bool) -> StackSettings {
    SettingsArgs { method: Some(method), smoothing, halo_reduction: Some(halo), ..Default::default() }.over(base)
}

/// The variants a preview tries when none are given: A 8, B 8 4, C 4, D 4, D 8.
pub fn default_variants(base: &StackSettings) -> Vec<StackSettings> {
    let d = StackSettings::default();
    let base = StackSettings { radius: d.radius, smoothing: d.smoothing, feathering: d.feathering, ..base.clone() };
    vec![
        variant(&base, MethodArg::A, None, false),
        variant(&base, MethodArg::B, None, false),
        variant(&base, MethodArg::C, Some(4.0), false),
        variant(&base, MethodArg::D, Some(4.0), false),
        variant(&base, MethodArg::D, Some(8.0), false),
    ]
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OrderArg {
    /// By file name, digits as numbers (P9999 before P10000)
    Name,
    /// By capture time, then name
    Time,
    /// As listed: files as given, card shots in capture order, project sources as saved
    Given,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OpenStackArgs {
    /// A folder with one focus bracket
    pub folder: Option<String>,
    /// Or the frames as files
    pub files: Option<Vec<String>>,
    /// Or a card handle from scan_folder, with group or shots
    pub card: Option<String>,
    /// A group of the card, for example "g3"
    pub group: Option<String>,
    /// Or shot numbers of the card (as in file_info), to join groups or leave shots out
    pub shots: Option<Vec<usize>>,
    /// Or a .stackrr project (from the stackrr app or export): its frames, settings and outputs with their strokes
    pub project: Option<String>,
    /// Frame order. Default: name for a folder, given otherwise. Methods B and C need the frames in focus order
    pub order: Option<OrderArg>,
    /// Reverse the order, default false
    pub reverse: Option<bool>,
    /// Settings for this stack: alignment, limits, crop, hot pixels, raw planes, and the method for its first preview
    pub settings: Option<SettingsArgs>,
    /// Name of the stack for its output folder, for example "butterfly-3". Default: the first frame's name
    pub name: Option<String>,
    /// Longer side of the previews in pixels, default 1800, less for stacks deeper than about 270 frames
    pub preview_side: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ImagesArg {
    /// No images
    #[default]
    None,
    /// The best variant only
    Best,
    /// Every variant
    All,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PreviewArgs {
    /// Stack handle from open_stack
    pub stack: String,
    /// Variants to stack, default: A 8, B 8 4, C 4, D 4, D 8
    pub variants: Option<Vec<SettingsArgs>>,
    /// Frame numbers to leave out
    pub exclude: Option<Vec<usize>>,
    /// Images to return, default none
    pub images: Option<ImagesArg>,
    /// Longer side of returned images in pixels, default 768
    pub image_side: Option<usize>,
    /// How much each flaw costs in the ranking, from what your user cares about
    pub priorities: Option<Priorities>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RenderArgs {
    /// Stack handle
    pub stack: String,
    /// A preview variant to render at full resolution, for example "v4". It brings its settings and frames
    pub variant: Option<String>,
    /// Or the settings to render
    pub settings: Option<SettingsArgs>,
    /// With settings: frame numbers to leave out
    pub exclude: Option<Vec<usize>>,
    /// Longer side of a returned overview image, default none
    pub image_side: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RectArgs {
    pub x: i32,
    pub y: i32,
    /// Default 160
    pub w: Option<i32>,
    /// Default 120
    pub h: Option<i32>,
}

impl RectArgs {
    pub fn rect(&self) -> Rect {
        Rect { x1: self.x, y1: self.y, x2: self.x + self.w.unwrap_or(160).max(1), y2: self.y + self.h.unwrap_or(120).max(1) }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CompareArgs {
    /// Output handles of one stack, for example ["o1", "o2"]
    pub outputs: Vec<String>,
    /// Regions in canvas pixels. Default: the hard regions, where the outputs differ or lose detail
    pub regions: Option<Vec<RectArgs>>,
    /// How many hard regions, default 4
    pub count: Option<usize>,
    /// Enlargement without smoothing, default 3
    pub zoom: Option<usize>,
    /// Add the sharpest source frame of each region as the last column, default true
    pub best_frame: Option<bool>,
    /// How much each flaw costs in the region scores, from what your user cares about
    pub priorities: Option<Priorities>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ViewArgs {
    /// An image file: a source frame, a camera JPEG, another stacker's result, an export
    pub file: Option<String>,
    /// Or an output handle
    pub output: Option<String>,
    /// With output: show this frame of the output (as numbered in its stack) aligned onto it instead
    pub frame: Option<usize>,
    /// Region to look at, in the file's pixels or an output's canvas pixels. Default: the whole image
    pub rect: Option<RectArgs>,
    /// Region enlargement without smoothing, default 3
    pub zoom: Option<usize>,
    /// Longer side of a whole image, default 1024, at most 1568
    pub side: Option<usize>,
    /// Raw files: develop the raw instead of showing the camera's embedded JPEG, default false. Regions always develop it
    pub develop: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SuggestArgs {
    /// Output handle
    pub output: String,
    /// Places of each kind, default 3, at most 6
    pub count: Option<usize>,
    /// Look for halos, default true: places whose tone near edges departs from a halo-reduced reference
    pub halo: Option<bool>,
    /// Look for lost detail, default true: places that keep less fine detail than the sharpest frames
    pub lost: Option<bool>,
    /// Halo reference, an output of the same stack. Default: C 4 with halo reduction on the same frames, rendered once and kept as an output
    pub reference: Option<String>,
    /// Enlargement without smoothing, default 3
    pub zoom: Option<usize>,
    /// How much each flaw costs when strokes are weighed, as in compare
    pub priorities: Option<Priorities>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RetouchAction {
    /// Paint from a source frame aligned onto the output: brings back detail the stack lost there, removes a halo or a doubled hair
    Copy,
    /// Paint a source frame's fine detail where it is sharper than the output, keeping the output's tones: no seams, safe with broad strokes, does not add structure that moved between frames. Cannot change tones, so not for halos
    Detail,
    /// Paint from another spot of the output (offset): covers dust or a stray hair
    Clone,
    /// Paint the rendered result back over earlier strokes
    Erase,
    Undo,
    Redo,
    /// Remove every stroke, cannot be undone
    Clear,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(tag = "shape", rename_all = "lowercase")]
pub enum ShapeArgs {
    /// One dab of radius r
    Circle { x: f32, y: f32, r: f32 },
    /// A brush of radius r along the points [[x, y], ...]
    Line { points: Vec<[f32; 2]>, r: f32 },
    /// The area inside the points, painted in rows of a brush of radius r (default a sixth of the smaller side, 4 to 60)
    Polygon { points: Vec<[f32; 2]>, r: Option<f32> },
    /// A rectangle, painted like a polygon
    Rect { x: f32, y: f32, w: f32, h: f32, r: Option<f32> },
}

impl ShapeArgs {
    pub fn shape(&self) -> crate::retouch::Shape {
        use crate::retouch::Shape;
        let pts = |v: &[[f32; 2]]| v.iter().map(|p| (p[0], p[1])).collect::<Vec<_>>();
        let auto = |points: &[(f32, f32)], r: Option<f32>| {
            r.unwrap_or_else(|| {
                let (x0, x1) = points.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
                let (y0, y1) = points.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
                ((x1 - x0).min(y1 - y0) / 6.0).clamp(4.0, 60.0)
            })
            .max(1.0)
        };
        match self {
            ShapeArgs::Circle { x, y, r } => Shape::Circle { x: *x, y: *y, r: r.max(1.0) },
            ShapeArgs::Line { points, r } => Shape::Line { points: pts(points), r: r.max(1.0) },
            ShapeArgs::Polygon { points, r } => {
                let p = pts(points);
                Shape::Polygon { r: auto(&p, *r), points: p }
            }
            ShapeArgs::Rect { x, y, w, h, r } => {
                let p = vec![(*x, *y), (x + w, *y), (x + w, y + h), (*x, y + h)];
                Shape::Polygon { r: auto(&p, *r), points: p }
            }
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RetouchArgs {
    /// Output handle
    pub output: String,
    pub action: RetouchAction,
    /// copy and detail: the frame to paint from, as numbered in the stack (compare names the sharpest frame of each region)
    pub frame: Option<usize>,
    /// Paint suggestion n of the last suggest_retouch on this output, with the action it names, instead of frame and shapes
    pub suggestion: Option<usize>,
    /// clone: where to paint from, relative to the painted spot, [dx, dy] in canvas pixels
    pub offset: Option<[f32; 2]>,
    /// Where to paint, in canvas pixels
    pub shapes: Option<Vec<ShapeArgs>>,
    /// Brush edge, 0 soft to 100 hard, default 50
    pub hardness: Option<i32>,
    /// Paint only pixels close in color to where the brush starts, 0 to 100, default 100 (all)
    pub tolerance: Option<i32>,
    /// copy: lighter or darker than the source, -100 to 100, default 0
    pub brightness: Option<i32>,
    /// copy: take the frame's structure and keep the output's brightness and color, default false
    pub keep_tone: Option<bool>,
    /// copy with keep_tone, experimental: also take the frame's tone where it is darker, which clears light halos, default false
    pub clear_glows: Option<bool>,
    /// Enlargement of the before and after crops, default 3
    pub zoom: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FormatArg {
    /// Raw stacks: the sensor's color mosaic, edited like any raw
    Dng,
    /// Raw stacks: demosaiced camera colors, keeps more fine detail
    DngLinear,
    Tiff16,
    Tiff8,
    Png16,
    Jpeg,
}

impl From<FormatArg> for ExportFormat {
    fn from(f: FormatArg) -> Self {
        match f {
            FormatArg::Dng => ExportFormat::Dng,
            FormatArg::DngLinear => ExportFormat::DngLinear,
            FormatArg::Tiff16 => ExportFormat::Tiff16,
            FormatArg::Tiff8 => ExportFormat::Tiff8,
            FormatArg::Png16 => ExportFormat::Png16,
            FormatArg::Jpeg => ExportFormat::Jpeg,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PartArg {
    /// The result in the chosen format
    Image,
    /// A .stackrr project with the stack's outputs, settings, alignment and strokes, for the stackrr app
    Project,
    /// The depth map: which frame each pixel came from, 16-bit
    Depth,
    /// The aligned frames as 16-bit TIFF layers in a folder, for retouching in an editor
    Layers,
    /// An animation through the aligned frames, then the result
    Animation,
    /// The relief of the stack with the result on it as a 3D model (GLB), for Blender and web viewers
    Model,
    /// The alignment of every frame as JSON
    Transforms,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AnimationFormatArg {
    /// Animated WebP, loops, for the web
    #[default]
    Webp,
    /// H.264 video, for video editors
    Mp4,
    /// GIF, 256 colors
    Gif,
}

impl AnimationFormatArg {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NearArg {
    /// From focus distance in the files, else guessed from magnification change
    #[default]
    Auto,
    /// first frame is focused nearest
    First,
    /// last frame is focused nearest
    Last,
}

impl NearArg {
    /// Whether first frame is nearest, `None` for auto.
    pub fn near_first(self) -> Option<bool> {
        match self {
            Self::Auto => None,
            Self::First => Some(true),
            Self::Last => Some(false),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LayerAlphaArg {
    /// Every layer opaque
    Opaque,
    /// Each layer visible where its frame contributes
    Regions,
    /// The first layer opaque, the others where they lie in front: stacked in order they give the result
    Pyramid,
}

impl From<LayerAlphaArg> for LayerAlpha {
    fn from(a: LayerAlphaArg) -> Self {
        match a {
            LayerAlphaArg::Opaque => LayerAlpha::Opaque,
            LayerAlphaArg::Regions => LayerAlpha::Regions,
            LayerAlphaArg::Pyramid => LayerAlpha::Pyramid,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExportArgs {
    /// Output handle
    pub output: String,
    /// Default dng for raw stacks, tiff16 otherwise
    pub format: Option<FormatArg>,
    /// What to write, default ["image", "project"]. Frames from a camera card are copied next to a project
    pub parts: Option<Vec<PartArg>>,
    /// Layers: their transparency, default pyramid
    pub layer_alpha: Option<LayerAlphaArg>,
    /// Animation: its format, default webp
    pub animation_format: Option<AnimationFormatArg>,
    /// Animation: frames aligned like the output, default true. False shows them as shot.
    pub animation_aligned: Option<bool>,
    /// Model: height of the relief in % of the image width, 0 to 100, default 30
    pub model_depth: Option<f64>,
    /// Model: the end of the stack focused nearest, default auto. Change when the relief is inside out
    pub model_near: Option<NearArg>,
    /// Folder to write to. Default: <output folder>/<capture date>/<stack name>
    pub dir: Option<String>,
    /// File name, default <first frame>_<settings>
    pub name: Option<String>,
    /// Replace existing files, default false.
    /// Projects output was exported to or opened from updated anyway.
    pub overwrite: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScanArgs {
    /// A folder or a card (any folder below DCIM, or the card itself)
    pub path: String,
    /// Shortest bracket, default 3
    pub min_frames: Option<usize>,
    /// Use the camera's bracket counter and focus position where known, default true
    pub vendor_hints: Option<bool>,
    /// Seconds of pause that end a bracket unless the shots around come as slowly (rails, long exposures), default 30
    pub gap_s: Option<f64>,
    /// Page of the group table, 25 groups per page
    pub page: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileInfoArgs {
    /// Card handle from scan_folder: the evidence per shot, of one group, some shots or the whole card in pages
    pub card: Option<String>,
    /// One group of the card, for example "g3"
    pub group: Option<String>,
    /// Or shot numbers of the card
    pub shots: Option<Vec<usize>>,
    /// Or image files (not on a scanned card): what stackrr reads from them
    pub files: Option<Vec<String>>,
    /// First row of a card table, default 0
    pub from: Option<usize>,
    /// Rows of a card table, default 60, at most 200
    pub count: Option<usize>,
    /// Every tag stackrr reads plus exiftool's full dump (when installed) for up to 8 shots or files, default false
    pub full: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ShowGroupsArgs {
    /// Card handle from scan_folder
    pub card: String,
    /// Groups to show, default all (8 per page)
    pub groups: Option<Vec<String>>,
    /// Shots per group, default 6
    pub per_group: Option<usize>,
    /// Page, default 1
    pub page: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ArchiveArgs {
    /// Card handle from scan_folder
    pub card: String,
    /// A group of the card, for example "g3"
    pub group: Option<String>,
    /// Or shot numbers of the card
    pub shots: Option<Vec<usize>>,
    /// The folder that holds the bracket folders
    pub dir: String,
    /// The bracket's folder name, for example "03-spider-pink-petal"
    pub name: String,
    /// Markdown for stack.md after the facts: subject, verdict, recommendation, relations
    pub notes: Option<String>,
    /// Also write a .stackrr project of the copies, default true
    pub project: Option<bool>,
    /// Rewrite an existing stack.md with the facts and these notes, default false
    pub replace_notes: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ArchiveStatusArgs {
    /// The folder that holds the bracket folders
    pub dir: String,
    /// A card handle: which of its groups are archived there already
    pub card: Option<String>,
    /// Include every stack.md, default false
    pub notes: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CloseStackArgs {
    /// Stack handle
    pub stack: String,
    /// Close it even when outputs have strokes no exported project holds, losing them. Default false
    pub discard: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoteArgs {
    /// Folder to write into
    pub dir: String,
    /// File name ending in .md
    pub name: String,
    pub markdown: String,
    /// Replace an existing note, default false
    pub overwrite: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CheckGroupsArgs {
    /// Card handle from scan_folder
    pub card: String,
    /// Groups to check, default all
    pub groups: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_keep_what_is_not_given() {
        let base = SettingsArgs { align: Some(false), raw_planes: Some(true), ..Default::default() }.over(&StackSettings::default());
        let limits = LimitsArgs { rotation_deg: Some(9.0), ..Default::default() };
        let s = SettingsArgs { method: Some(MethodArg::D), smoothing: Some(0.0), limits: Some(limits), ..Default::default() }.over(&base);
        assert_eq!((s.method, s.smoothing, s.align, s.raw_planes), (Method::D, 1.0, false, true));
        assert_eq!((s.limits.rotation, s.limits.scale), (5.0, StackSettings::default().limits.scale));
        // the default variants keep the stack's alignment but use the default method values
        let v = default_variants(&s);
        assert_eq!(v.iter().map(|v| v.label()).collect::<Vec<_>>(), ["A 8", "B 8 4", "C 4", "D 4", "D 8"]);
        assert!(v.iter().all(|v| !v.align && v.raw_planes && v.limits.rotation == 5.0));
    }
}
