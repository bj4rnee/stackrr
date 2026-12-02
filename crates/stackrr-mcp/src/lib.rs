//! stackrr's tools for AI agents, served over MCP on stdin and stdout.

mod images;
mod ops;
mod paths;
mod progress;
mod state;
#[cfg(test)]
mod tests;

use anyhow::Result;
use paths::Roots;
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use stackrr_app::settings::{ExportFormat, StackSettings};
use stackrr_core::{Method, Rect};
use state::Workspace;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

#[derive(clap::Args)]
pub struct Args {
    /// Also read and write this folder (default: read home and mounted volumes, write home)
    #[arg(long = "allow", value_name = "DIR")]
    allow: Vec<PathBuf>,
    /// Where outputs go unless a call names a folder (default: Pictures/stackrr in your home)
    #[arg(long, value_name = "DIR")]
    out: Option<PathBuf>,
    /// Write only below this folder (repeatable): no writes to home or anywhere else
    #[arg(long = "write", value_name = "DIR")]
    write: Vec<PathBuf>,
}

/// Serve until the client closes the connection.
pub fn run(args: Args) -> Result<()> {
    let roots = Roots::new(&args.allow, &args.write)?;
    let out = match args.out {
        Some(o) => o,
        None => std::env::home_dir().map(|h| h.join("Pictures").join("stackrr")).ok_or_else(|| anyhow::anyhow!("no home folder, pass --out"))?,
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async move {
        let server = Server::new(roots, out);
        let service = server.serve(rmcp::transport::stdio()).await?;
        service.waiting().await?;
        Ok(())
    })
}

/// A line on stderr, and in the file named by `STACKRR_MCP_LOG` when it is set. Clients often hide
/// a server's stderr, the file shows what a client really sends.
fn log(line: &str) {
    eprintln!("stackrr mcp: {line}");
    if let Some(path) = std::env::var_os("STACKRR_MCP_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
}

const INSTRUCTIONS: &str = "stackrr focus-stacks brackets of photos (camera raws or TIFF, PNG, JPEG) into one image that is sharp from front to back.
Sorting a card or a folder of shots: scan_folder reads every file (metadata and embedded previews, about 2 ms a file) and groups them into brackets, each with its evidence, a confidence, odd frames that do not fit (flash did not fire, focus did not move, looks unlike its neighbors) and how it relates to the next group: continues (the focus goes on: one deep stack in two parts or a second attempt, compare before joining and keep them apart when unsure) or repeat (same scene refocused, a second attempt, stack the better one). Photographers often shoot a single separator frame between brackets: singles between groups are boundaries. card_files shows the evidence per shot (times, bracket counter, focus position, similarity to the previous shot, why a split happened). show_groups draws contact sheets with odd frames framed in red. check_groups measures all groups for movement in one call: which stacks are broken and which frames disagree. Groups are a proposal: check uncertain ones. archive_status shows what a folder of bracket folders holds (the next free number, catalog.md, which groups of a card are there already), archive_group copies a bracket into its own folder (verified, with notes and a project), write_note writes a catalog. open_stack with card and group, or with card and explicit shot numbers to join, split or leave out shots.
Workflow per stack: open_stack (a folder or a list of frames) gives a handle, a frame table and a first scored preview. preview stacks variants from downscaled frames in about a second each and scores them. render makes the best one or two at full resolution. compare shows crops of the regions where they differ, next to the sharpest source frame. export writes the result (DNG for raws by default) and a .stackrr project the stackrr app opens with the same settings.
Frames are numbered from 0 in stack order. Coordinates are full-resolution pixels of the first frame (x right, y down).
Scores: r50 and r10 are the detail kept (1 = as sharp as the sharpest frame). lost_pct and over_pct are detail pixels lost or overshooting. doubling_pct is detail no single frame explains: doubled hairs, background drawn over the subject. range_pct are pixels brighter or darker than every frame: glare, added contrast, dark rims. grain is the noise in flat areas (1 = an average frame). score ranks variants by priorities you can set from what your user cares about. Halos and taste are judged on compare sheets.
open_stack reports how well neighboring frames agree where they are sharp: agree_next is [median correlation, % disagreeing], near [1, 0] when the subject held still. A stack that moved doubles structure with every method: say so instead of polishing it, stack the steady runs of frames apart, leave out the moved frames, or prefer B. Fine motion (hairs, small parallax) only shows at full resolution in compare.
Methods: A short stacks, keeps color. B depth map, smooth surfaces, needs frames in focus order. C pyramid, crossing details, may add glare. D pyramid by local energy, hairs over busy backgrounds, smoothing calms grain.
Camera cards are read-only. Outputs go to Pictures/stackrr/<capture date>/<stack name> unless a call names a folder.";

struct State {
    roots: Roots,
    out: PathBuf,
    /// One heavy job at a time: stacking uses every core.
    heavy: Semaphore,
    ws: Arc<Mutex<Workspace>>,
}

#[derive(Clone)]
pub struct Server {
    tool_router: ToolRouter<Self>,
    state: Arc<State>,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum MethodArg {
    /// Weighted average. Short stacks, keeps color and contrast
    A,
    /// Depth map. Textures on smooth surfaces, needs the frames in focus order
    B,
    /// Pyramid. Crossing details and deep stacks, may add contrast and glare
    C,
    /// Pyramid by local energy. Thin hairs over busy backgrounds, smoothing calms grain
    D,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct VariantArgs {
    method: MethodArg,
    /// Methods A and B: 1 to 50, default 8
    radius: Option<f64>,
    /// Methods B, C and D: 1 to 10, default 4
    smoothing: Option<f64>,
    /// Method B: depth map feathering 0 to 10, default 3
    feathering: Option<f64>,
}

impl VariantArgs {
    fn settings(&self) -> StackSettings {
        let d = StackSettings::default();
        StackSettings {
            method: match self.method {
                MethodArg::A => Method::A,
                MethodArg::B => Method::B,
                MethodArg::C => Method::C,
                MethodArg::D => Method::D,
            },
            radius: self.radius.unwrap_or(d.radius).clamp(1.0, 50.0),
            smoothing: self.smoothing.unwrap_or(d.smoothing).clamp(1.0, 10.0),
            feathering: self.feathering.unwrap_or(d.feathering).clamp(0.0, 10.0),
            ..d
        }
    }
}

/// The variants a preview tries when none are given.
fn default_variants() -> Vec<StackSettings> {
    [(MethodArg::A, None), (MethodArg::B, None), (MethodArg::C, Some(4.0)), (MethodArg::D, Some(4.0)), (MethodArg::D, Some(8.0))]
        .into_iter()
        .map(|(method, smoothing)| VariantArgs { method, radius: None, smoothing, feathering: None }.settings())
        .collect()
}

#[derive(Debug, Deserialize, JsonSchema)]
struct OpenStackArgs {
    /// A folder with one focus bracket, frames in file name order
    folder: Option<String>,
    /// Or the frames as files, in stack order
    files: Option<Vec<String>>,
    /// Or a card handle from scan_folder, with group or shots
    card: Option<String>,
    /// A group of the card, for example "g3"
    group: Option<String>,
    /// Or shot numbers of the card (as in card_files), to join groups or leave shots out
    shots: Option<Vec<usize>>,
    /// Name of the stack for its output folder, for example "butterfly-3". Default: the first frame's name
    name: Option<String>,
    /// Longer side of the previews in pixels, default 1800
    preview_side: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ImagesArg {
    /// No images
    #[default]
    None,
    /// The best variant only
    Best,
    /// Every variant
    All,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct PreviewArgs {
    /// Stack handle from open_stack
    stack: String,
    /// Variants to stack, default: A 8, B 8 4, C 4, D 4, D 8
    variants: Option<Vec<VariantArgs>>,
    /// Frame numbers to leave out
    exclude: Option<Vec<usize>>,
    /// Images to return, default none
    images: Option<ImagesArg>,
    /// Longer side of returned images in pixels, default 768
    image_side: Option<usize>,
    /// How much each flaw costs in the ranking, from what your user cares about
    priorities: Option<ops::Priorities>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RenderArgs {
    /// Stack handle
    stack: String,
    /// A preview variant to render at full resolution, for example "v4". It brings its settings and frames
    variant: Option<String>,
    /// Or the settings to render
    settings: Option<VariantArgs>,
    /// With settings: frame numbers to leave out
    exclude: Option<Vec<usize>>,
    /// Longer side of a returned overview image, default none
    image_side: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RectArgs {
    x: i32,
    y: i32,
    /// Default 160
    w: Option<i32>,
    /// Default 120
    h: Option<i32>,
}

impl RectArgs {
    fn rect(&self) -> Rect {
        Rect { x1: self.x, y1: self.y, x2: self.x + self.w.unwrap_or(160).max(1), y2: self.y + self.h.unwrap_or(120).max(1) }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct CompareArgs {
    /// Output handles of one stack, for example ["o1", "o2"]
    outputs: Vec<String>,
    /// Regions in canvas pixels. Default: the hard regions, where the outputs differ or lose detail
    regions: Option<Vec<RectArgs>>,
    /// How many hard regions, default 4
    count: Option<usize>,
    /// Enlargement without smoothing, default 3
    zoom: Option<usize>,
    /// Add the sharpest source frame of each region as the last column, default true
    best_frame: Option<bool>,
    /// How much each flaw costs in the region scores, from what your user cares about
    priorities: Option<ops::Priorities>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct InspectArgs {
    /// Output handle
    output: String,
    /// Region in canvas pixels, default 160 by 120
    rect: RectArgs,
    /// Enlargement without smoothing, default 3
    zoom: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum FormatArg {
    /// Raw stacks: the sensor's color mosaic, edited like any raw
    Dng,
    /// Raw stacks: demosaiced camera colors, keeps more fine detail
    DngLinear,
    Tiff16,
    Tiff8,
    Png16,
    Jpeg,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ExportArgs {
    /// Output handle
    output: String,
    /// Default dng for raw stacks, tiff16 otherwise
    format: Option<FormatArg>,
    /// Folder to write to. Default: Pictures/stackrr/<capture date>/<stack name>
    dir: Option<String>,
    /// File name, default <first frame>_<settings>
    name: Option<String>,
    /// Also write a .stackrr project, default true. Frames from a camera card are copied next to it
    project: Option<bool>,
    /// Replace existing files, default false
    overwrite: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ScanArgs {
    /// A folder or a card (any folder below DCIM, or the card itself)
    path: String,
    /// Shortest bracket, default 3
    min_frames: Option<usize>,
    /// Use the camera's bracket counter and focus position where known, default true
    vendor_hints: Option<bool>,
    /// Page of the group table, 25 groups per page
    page: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct CardFilesArgs {
    /// Card handle from scan_folder
    card: String,
    /// One group, for example "g3". Default: the whole card
    group: Option<String>,
    /// First row, default 0
    from: Option<usize>,
    /// Rows, default 60, at most 200
    count: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ShowGroupsArgs {
    /// Card handle from scan_folder
    card: String,
    /// Groups to show, default all (8 per page)
    groups: Option<Vec<String>>,
    /// Shots per group, default 6
    per_group: Option<usize>,
    /// Page, default 1
    page: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ArchiveArgs {
    /// Card handle from scan_folder
    card: String,
    /// A group of the card, for example "g3"
    group: Option<String>,
    /// Or shot numbers of the card
    shots: Option<Vec<usize>>,
    /// The folder that holds the bracket folders, for example .../stacks/2026/11
    dir: String,
    /// The bracket's folder name, for example "03-spider-pink-petal"
    name: String,
    /// Markdown for stack.md after the facts, one bullet per point: subject, verdict, recommendation, relations
    notes: Option<String>,
    /// Also write a .stackrr project of the copies, default true
    project: Option<bool>,
    /// Rewrite an existing stack.md with the facts and these notes, default false
    replace_notes: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ArchiveStatusArgs {
    /// The folder that holds the bracket folders, for example .../stacks/2026/11
    dir: String,
    /// A card handle: which of its groups are archived there already
    card: Option<String>,
    /// Include every stack.md, default false
    notes: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct NoteArgs {
    /// Folder to write into
    dir: String,
    /// File name ending in .md
    name: String,
    markdown: String,
    /// Replace an existing note, default false
    overwrite: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct CheckGroupsArgs {
    /// Card handle from scan_folder
    card: String,
    /// Groups to check, default all
    groups: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MetadataArgs {
    /// Files to read, at most 8
    files: Option<Vec<String>>,
    /// Or a card handle with shot numbers
    card: Option<String>,
    shots: Option<Vec<usize>>,
    /// Add exiftool's full dump (if installed), much longer, default false
    exiftool: Option<bool>,
}

/// An error for the model, with its causes: "flushing x.partial: Operation timed out".
fn tool_error(e: impl std::fmt::Display) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!("{e:#}"))])
}

/// A result with `json` as text and as structured content, plus images.
fn result(json: Value, pictures: Vec<images::Picture>) -> CallToolResult {
    let mut content = vec![ContentBlock::text(json.to_string())];
    content.extend(pictures.into_iter().map(|p| p.block));
    let mut r = CallToolResult::success(content);
    r.structured_content = Some(json);
    r
}

/// Frame numbers of a stack of `n` without `exclude`.
fn included(n: usize, exclude: &[usize]) -> Vec<usize> {
    (0..n).filter(|k| !exclude.contains(k)).collect()
}

macro_rules! tried {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return Ok(tool_error(e)),
        }
    };
}

#[tool_router]
impl Server {
    fn new(roots: Roots, out: PathBuf) -> Self {
        let state = State { roots, out, heavy: Semaphore::new(1), ws: Arc::new(Mutex::new(Workspace::default())) };
        Self { tool_router: Self::tool_router(), state: Arc::new(state) }
    }

    #[tool(
        description = "Open a focus bracket: loads downscaled previews (about 2 s for 30 raws), aligns them and stacks a first scored preview. Returns the stack handle and a table of every frame (how much of the detail it is sharpest for, brightness gain, scale, rotation, shift, flags) with frames worth leaving out."
    )]
    async fn open_stack(&self, Parameters(a): Parameters<OpenStackArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("open_stack {a:?}"));
        let st = self.state.clone();
        let side = a.preview_side.unwrap_or(1800).clamp(400, 4000);
        // shots of a card become the file list
        let mut files = a.files.clone();
        let mut name = a.name.clone();
        if let Some(c) = &a.card {
            let card = tried!(self.state.ws.lock().unwrap().card(c));
            let shots: Vec<usize> = match (&a.group, &a.shots) {
                (Some(g), None) => card.grouping.groups[tried!(ops::parse_group(&card, g))].frames.clone(),
                (None, Some(s)) => s.clone(),
                _ => return Ok(tool_error("with card, give group or shots")),
            };
            if let Some(bad) = shots.iter().find(|&&i| i >= card.shots.len()) {
                return Ok(tool_error(format!("shot {bad} does not exist, the card has {}", card.shots.len())));
            }
            files = Some(shots.iter().map(|&i| card.shots[i].meta.path.to_string_lossy().into_owned()).collect());
            if name.is_none() {
                name = a.group.clone().map(|g| format!("{c}-{g}"));
            }
        }
        let folder = a.folder.clone();
        let opened = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| ops::open_stack(
                &st.roots,
                folder.as_deref(),
                files.as_deref(),
                name.as_deref(),
                side,
                p
            ))
            .await
        );
        let ops::Opened { stack, name, baseline, report } = opened;
        let info = json!({
            "frames": stack.len(),
            "raw": stack.raw,
            "canvas": [stack.size.0, stack.size.1],
            "preview": [stack.previews[0].size().0, stack.previews[0].size().1],
            "captured": stack.captured,
            "folder": stack.files[0].parent(),
        });
        let priorities = ops::Priorities::default();
        let first =
            json!({ "label": baseline.settings.label(), "scores": ops::score_row(&baseline.scores, &priorities), "columns": ops::SCORE_COLUMNS });
        let score = priorities.score(&baseline.scores);
        let mut ws = self.state.ws.lock().unwrap();
        let id = ws.add_stack(name.clone(), stack);
        let vid = ws.add_variant(&id, baseline, score);
        let mut first = first;
        first["variant"] = json!(vid);
        Ok(result(json!({ "stack": id, "name": name, "info": info, "first_preview": first, "frames": report }), Vec::new()))
    }

    #[tool(
        description = "Stack variants from the previews (about 0.5 to 1 s each) on the stack's shared alignment, score them and rank them. Leave frames out with exclude to test whether they help."
    )]
    async fn preview(&self, Parameters(a): Parameters<PreviewArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("preview {a:?}"));
        let stack = tried!(self.state.ws.lock().unwrap().stack(&a.stack).map(|s| s.stack.clone()));
        let n = stack.lock().unwrap().len();
        let frames = included(n, a.exclude.as_deref().unwrap_or(&[]));
        let variants: Vec<StackSettings> = match &a.variants {
            Some(v) if !v.is_empty() => v.iter().map(VariantArgs::settings).collect(),
            _ => default_variants(),
        };
        let images = a.images.unwrap_or_default();
        let side = a.image_side.unwrap_or(768).clamp(128, 1568);
        let priorities = a.priorities.unwrap_or_default();
        let outs = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let mut s = stack.lock().unwrap();
                ops::previews(&mut s, &variants, &frames, p)
            })
            .await
        );
        let scores: Vec<f32> = outs.iter().map(|o| priorities.score(&o.scores)).collect();
        let best = scores.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i).unwrap_or(0);
        let mut pictures = Vec::new();
        for (i, o) in outs.iter().enumerate() {
            if images == ImagesArg::All || (images == ImagesArg::Best && i == best) {
                pictures.push(tried!(images::jpeg(&o.image, side)));
            }
        }
        let mut ws = self.state.ws.lock().unwrap();
        let mut rows = Vec::new();
        let mut ids = Vec::new();
        for (o, s) in outs.into_iter().zip(&scores) {
            let mut row = vec![json!(""), json!(o.settings.label())];
            row.extend(ops::score_row(&o.scores, &priorities));
            row.push(json!(o.millis));
            let id = ws.add_variant(&a.stack, o, *s);
            row[0] = json!(id);
            ids.push(id);
            rows.push(row);
        }
        let mut order: Vec<usize> = (0..ids.len()).collect();
        order.sort_by(|&x, &y| scores[y].total_cmp(&scores[x]));
        let mut columns = vec!["variant", "label"];
        columns.extend(ops::SCORE_COLUMNS);
        columns.push("ms");
        let json = json!({
            "stack": a.stack,
            "frames": n - a.exclude.as_ref().map_or(0, |e| e.iter().filter(|&&k| k < n).count()),
            "excluded": a.exclude.unwrap_or_default(),
            "columns": columns,
            "rows": rows,
            "ranking": order.iter().map(|&i| ids[i].clone()).collect::<Vec<_>>(),
            "images": pictures.iter().map(|p| p.info()).collect::<Vec<_>>(),
        });
        Ok(result(json, pictures))
    }

    #[tool(
        description = "Render a variant (or settings) at full resolution: about 0.25 s per 20 MP raw frame. Returns the output handle for compare, inspect and export."
    )]
    async fn render(&self, Parameters(a): Parameters<RenderArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("render {a:?}"));
        let (stack, settings, frames) = {
            let ws = self.state.ws.lock().unwrap();
            let stack = tried!(ws.stack(&a.stack)).stack.clone();
            let n = stack.lock().unwrap().len();
            match (&a.variant, &a.settings) {
                (Some(v), None) => {
                    let v = tried!(ws.variant(v));
                    if v.stack != a.stack {
                        return Ok(tool_error(format!("{} belongs to stack {}", v.id, v.stack)));
                    }
                    (stack, v.settings.clone(), v.frames.clone())
                }
                (None, Some(s)) => (stack, s.settings(), included(n, a.exclude.as_deref().unwrap_or(&[]))),
                _ => return Ok(tool_error("give either variant or settings")),
            }
        };
        let side = a.image_side.unwrap_or(0);
        let label = settings.label();
        let rendered = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let mut s = stack.lock().unwrap();
                p.task(&format!("Rendering {}", settings.label()), 0.0, 1.0);
                let t0 = std::time::Instant::now();
                let out = s.render(&settings, &frames, p)?;
                let picture = if side > 0 { Some(images::jpeg(&out.result.image.to_unit(), side.clamp(128, 1568))?) } else { None };
                Ok((out, t0.elapsed().as_secs_f64(), picture))
            })
            .await
        );
        let (out, seconds, picture) = rendered;
        let rect = out.canvas_rect();
        let warnings: Vec<Value> = out.result.warnings.iter().map(|w| ops::warning_json(w, &out.files)).collect();
        let frames = out.frames.clone();
        let mut ws = self.state.ws.lock().unwrap();
        let id = ws.add_output(&a.stack, out, seconds);
        let json = json!({
            "output": id,
            "label": label,
            "frames": frames.len(),
            "canvas_rect": { "x": rect.x1, "y": rect.y1, "w": rect.width(), "h": rect.height() },
            "warnings": warnings,
            "seconds": ops::r(seconds as f32, 1),
            "image": picture.as_ref().map(|p| p.info()),
        });
        Ok(result(json, picture.into_iter().collect()))
    }

    #[tool(
        description = "Compare outputs of one stack on a sheet of crops (160 by 120 canvas pixels, enlarged without smoothing): rows are the hard regions where they differ or lose detail, columns the outputs plus the sharpest source frame there. Judge hairs, edges, halos and grain here, not on whole-image numbers.",
        annotations(read_only_hint = true)
    )]
    async fn compare(&self, Parameters(a): Parameters<CompareArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("compare {a:?}"));
        let (stack, outputs, previews) = {
            let ws = self.state.ws.lock().unwrap();
            let mut outs = Vec::new();
            let mut stack_id: Option<String> = None;
            for id in &a.outputs {
                let o = tried!(ws.output(id));
                if stack_id.as_ref().is_some_and(|s| *s != o.stack) {
                    return Ok(tool_error("all outputs must belong to one stack"));
                }
                stack_id = Some(o.stack.clone());
                outs.push((o.id.clone(), o.output.clone()));
            }
            let Some(sid) = stack_id else { return Ok(tool_error("no outputs given")) };
            let stack = tried!(ws.stack(&sid)).stack.clone();
            let previews = outs
                .iter()
                .map(|(_, o)| {
                    let o = o.lock().unwrap();
                    ws.preview_of(&sid, &o.settings, &o.frames)
                })
                .collect::<Vec<_>>();
            (stack, outs, previews)
        };
        let regions = a.regions.map(|r| r.iter().map(RectArgs::rect).collect());
        let (count, zoom, best) = (a.count.unwrap_or(4).clamp(1, 8), a.zoom.unwrap_or(3), a.best_frame.unwrap_or(true));
        let priorities = a.priorities.unwrap_or_default();
        let out = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let mut s = stack.lock().unwrap();
                ops::compare(&mut s, &outputs, previews, regions, count, zoom, best, &priorities, p)
            })
            .await
        );
        Ok(result(out.json, vec![out.sheet]))
    }

    #[tool(
        description = "Look closely at one region of an output: an enlarged crop with a pixel ruler in canvas coordinates, the source frames that are sharpest there, and the frames the output took there.",
        annotations(read_only_hint = true)
    )]
    async fn inspect(&self, Parameters(a): Parameters<InspectArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("inspect {a:?}"));
        let (stack, output) = {
            let ws = self.state.ws.lock().unwrap();
            let o = tried!(ws.output(&a.output));
            (tried!(ws.stack(&o.stack)).stack.clone(), o.output.clone())
        };
        let (rect, zoom) = (a.rect.rect(), a.zoom.unwrap_or(3));
        let (mut json, picture) = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let mut s = stack.lock().unwrap();
                let o = output.lock().unwrap();
                ops::inspect(&mut s, &o, rect, zoom, p)
            })
            .await
        );
        json["output"] = json!(a.output);
        Ok(result(json, vec![picture]))
    }

    #[tool(
        description = "Write an output: DNG for raw stacks by default, or TIFF, PNG, JPEG, plus a .stackrr project with the sources, settings, alignment and strokes. Never writes to camera cards, frames from a card are copied next to the project first."
    )]
    async fn export(&self, Parameters(a): Parameters<ExportArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("export {a:?}"));
        let (stack, name, output) = {
            let ws = self.state.ws.lock().unwrap();
            let o = tried!(ws.output(&a.output));
            let s = tried!(ws.stack(&o.stack));
            (s.stack.clone(), s.name.clone(), o.output.clone())
        };
        let st = self.state.clone();
        let id = a.output.clone();
        let json = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let s = stack.lock().unwrap();
                let o = output.lock().unwrap();
                let format = match a.format {
                    Some(FormatArg::Dng) => ExportFormat::Dng,
                    Some(FormatArg::DngLinear) => ExportFormat::DngLinear,
                    Some(FormatArg::Tiff16) => ExportFormat::Tiff16,
                    Some(FormatArg::Tiff8) => ExportFormat::Tiff8,
                    Some(FormatArg::Png16) => ExportFormat::Png16,
                    Some(FormatArg::Jpeg) => ExportFormat::Jpeg,
                    None if s.raw => ExportFormat::Dng,
                    None => ExportFormat::Tiff16,
                };
                if !s.raw && matches!(format, ExportFormat::Dng | ExportFormat::DngLinear) {
                    anyhow::bail!(
                        "DNG needs a raw stack, this one is made of {} files",
                        s.files[0].extension().map(|e| e.to_string_lossy()).unwrap_or_default()
                    );
                }
                let dir = match &a.dir {
                    Some(d) => PathBuf::from(d),
                    None => ops::default_dir(&st.out, &s, &name),
                };
                ops::export(&st.roots, &s, &o, format, &dir, a.name.as_deref(), a.project.unwrap_or(true), a.overwrite.unwrap_or(false), p)
            })
            .await
        );
        if let Some(e) = self.state.ws.lock().unwrap().output_mut(&id) {
            e.exported.extend(json["written"].as_array().into_iter().flatten().filter_map(|w| w["path"].as_str().map(PathBuf::from)));
        }
        Ok(result(json, Vec::new()))
    }

    #[tool(
        description = "Read every shot in a folder or on a camera card (metadata and embedded previews, about 2 ms a file, read only) and group them into focus brackets. Returns a card handle and a table of groups with evidence, confidence, odd frames and their relation to the next group (continues or repeat). Groups are a proposal for you to check."
    )]
    async fn scan_folder(&self, Parameters(a): Parameters<ScanArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("scan_folder {a:?}"));
        let st = self.state.clone();
        let opts = stackrr_app::card::group::Options {
            min_frames: a.min_frames.unwrap_or(3).max(2),
            vendor: a.vendor_hints.unwrap_or(true),
            ..Default::default()
        };
        let grouped = (opts.min_frames, opts.vendor);
        let page = a.page.unwrap_or(1);
        // a folder scanned before and unchanged since keeps its handle: paging costs no rescan
        if let Ok(root) = self.state.roots.readable(Path::new(&a.path)) {
            let known = self.state.ws.lock().unwrap().scanned(&root, grouped);
            if let Some((id, card)) = known
                && stackrr_app::card::fingerprint(&root).is_ok_and(|f| f == card.fingerprint)
            {
                return Ok(result(ops::card_json(&id, &card, page), Vec::new()));
            }
        }
        let path = a.path.clone();
        let card = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let root = st.roots.readable(Path::new(&path))?;
                p.task("Reading the shots", 0.0, 1.0);
                stackrr_app::card::scan(&root, &opts, p)
            })
            .await
        );
        let mut ws = self.state.ws.lock().unwrap();
        let id = ws.add_card(card, grouped);
        let card = ws.card(&id).expect("card was just added");
        Ok(result(ops::card_json(&id, &card, page), Vec::new()))
    }

    #[tool(
        description = "The evidence per shot of a scanned card: file, time, group, bracket counter, focus position, flash, exposure, time to the previous shot, similarity to it, focus travel and why a split happened there. Of one group, or the whole card in pages.",
        annotations(read_only_hint = true)
    )]
    async fn card_files(&self, Parameters(a): Parameters<CardFilesArgs>) -> Result<CallToolResult, ErrorData> {
        let card = tried!(self.state.ws.lock().unwrap().card(&a.card));
        let group = match &a.group {
            Some(g) => Some(tried!(ops::parse_group(&card, g))),
            None => None,
        };
        Ok(result(ops::files_json(&card, group, a.from.unwrap_or(0), a.count.unwrap_or(60)), Vec::new()))
    }

    #[tool(
        description = "Contact sheets of a card's groups: per group its first and last shot, shots between and every odd one (framed in red), at most 8 groups per sheet. Check uncertain groups and join hints with it.",
        annotations(read_only_hint = true)
    )]
    async fn show_groups(&self, Parameters(a): Parameters<ShowGroupsArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let card = tried!(self.state.ws.lock().unwrap().card(&a.card));
        let groups: Vec<usize> = match &a.groups {
            Some(ids) => tried!(ids.iter().map(|g| ops::parse_group(&card, g)).collect::<anyhow::Result<Vec<_>>>()),
            None => (0..card.grouping.groups.len()).collect(),
        };
        let page = a.page.unwrap_or(1).max(1);
        let chosen: Vec<usize> = groups.iter().copied().skip((page - 1) * 8).take(8).collect();
        if chosen.is_empty() {
            return Ok(tool_error("no groups on this page"));
        }
        let per = a.per_group.unwrap_or(6);
        let pages = groups.len().div_ceil(8);
        let (mut json, picture) = tried!(progress::run_heavy(&self.state.heavy, &ctx, move |_| ops::groups_sheet(&card, &chosen, per)).await);
        json["page"] = json!(page);
        json["pages"] = json!(pages);
        Ok(result(json, vec![picture]))
    }

    #[tool(
        description = "Everything readable about some files: EXIF, vendor bracket hints and every other tag stackrr can read, plus exiftool's full dump when asked and installed. For cameras whose bracket hints stackrr does not know yet.",
        annotations(read_only_hint = true)
    )]
    async fn file_metadata(&self, Parameters(a): Parameters<MetadataArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let mut paths: Vec<PathBuf> = Vec::new();
        if let Some(c) = &a.card {
            let card = tried!(self.state.ws.lock().unwrap().card(c));
            for &i in a.shots.as_deref().unwrap_or(&[]) {
                match card.shots.get(i) {
                    Some(s) => paths.push(s.meta.path.clone()),
                    None => return Ok(tool_error(format!("shot {i} does not exist"))),
                }
            }
        }
        let st = self.state.clone();
        let files = a.files.clone().unwrap_or_default();
        let exiftool = a.exiftool.unwrap_or(false);
        let json = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |_| {
                for f in &files {
                    paths.push(st.roots.readable(Path::new(f))?);
                }
                anyhow::ensure!(!paths.is_empty() && paths.len() <= 8, "give 1 to 8 files");
                ops::metadata(&paths, exiftool)
            })
            .await
        );
        Ok(result(json!({ "files": json }), Vec::new()))
    }

    #[tool(
        description = "Check groups of a scanned card for movement before stacking: loads, aligns and measures each group (about 2 s for 30 raws) and returns per group how much of its sharp detail disagrees between neighboring frames, the verdict (still, unsteady, moved), the frames that disagree and suggested exclusions. Finds the broken stacks and the odd frames across a card in one call."
    )]
    async fn check_groups(&self, Parameters(a): Parameters<CheckGroupsArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("check_groups {a:?}"));
        let card = tried!(self.state.ws.lock().unwrap().card(&a.card));
        let groups: Vec<usize> = match &a.groups {
            Some(ids) => tried!(ids.iter().map(|g| ops::parse_group(&card, g)).collect::<anyhow::Result<Vec<_>>>()),
            None => (0..card.grouping.groups.len()).collect(),
        };
        let json = tried!(progress::run_heavy(&self.state.heavy, &ctx, move |p| ops::check_groups(&card, &groups, p)).await);
        Ok(result(json, Vec::new()))
    }

    #[tool(
        description = "Archive a bracket: copy its shots (a card group, or shot numbers) into dir/name, read every copy back from the drive and compare it with its source, keep capture dates, and write stack.md (the bracket's facts plus your notes) and a .stackrr project there. Never deletes, never writes to a card, never replaces a different file. Rerunning resumes and skips verified copies, with replace_notes it rewrites stack.md to correct the notes."
    )]
    async fn archive_group(&self, Parameters(a): Parameters<ArchiveArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("archive_group {} {:?} {:?} -> {} / {}", a.card, a.group, a.shots, a.dir, a.name));
        let card = tried!(self.state.ws.lock().unwrap().card(&a.card));
        let shots: Vec<usize> = match (&a.group, &a.shots) {
            (Some(g), None) => card.grouping.groups[tried!(ops::parse_group(&card, g))].frames.clone(),
            (None, Some(s)) if !s.is_empty() => s.clone(),
            _ => return Ok(tool_error("give group or shots")),
        };
        if let Some(bad) = shots.iter().find(|&&i| i >= card.shots.len()) {
            return Ok(tool_error(format!("shot {bad} does not exist, the card has {}", card.shots.len())));
        }
        let st = self.state.clone();
        let json = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                ops::archive(
                    &st.roots,
                    &card,
                    &shots,
                    Path::new(&a.dir),
                    &a.name,
                    a.notes.as_deref(),
                    a.project.unwrap_or(true),
                    a.replace_notes.unwrap_or(false),
                    p,
                )
            })
            .await
        );
        Ok(result(json, Vec::new()))
    }

    #[tool(
        description = "What a folder of archived brackets holds: per bracket folder its images, size, stack.md, project and unfinished copies, the next free number and catalog.md. With a card handle, which of its groups are archived there already (same file names and sizes). Read it before archiving into a folder that has brackets: continue the numbering, extend the catalog, skip what is there.",
        annotations(read_only_hint = true)
    )]
    async fn archive_status(
        &self,
        Parameters(a): Parameters<ArchiveStatusArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        log(&format!("archive_status {} {:?}", a.dir, a.card));
        let card = match &a.card {
            Some(c) => Some(tried!(self.state.ws.lock().unwrap().card(c))),
            None => None,
        };
        let st = self.state.clone();
        let json = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |_| ops::archive_status(
                &st.roots,
                Path::new(&a.dir),
                card.as_deref(),
                a.notes.unwrap_or(false)
            ))
            .await
        );
        Ok(result(json, Vec::new()))
    }

    #[tool(
        description = "Write a Markdown note (a catalog, a summary) into a folder you may write to. Refuses other file types, cards and existing files unless overwrite is set."
    )]
    async fn write_note(&self, Parameters(a): Parameters<NoteArgs>) -> Result<CallToolResult, ErrorData> {
        log(&format!("write_note {} / {}", a.dir, a.name));
        let json = tried!(ops::write_note(&self.state.roots, Path::new(&a.dir), &a.name, &a.markdown, a.overwrite.unwrap_or(false)));
        Ok(result(json, Vec::new()))
    }

    #[tool(
        description = "List the open stacks, their scored variants and the outputs in memory, with their handles.",
        annotations(read_only_hint = true)
    )]
    async fn workspace(&self) -> Result<CallToolResult, ErrorData> {
        let ws = self.state.ws.lock().unwrap();
        let stacks: Vec<Value> = ws
            .stacks
            .iter()
            .map(|s| {
                let st = s.stack.lock().unwrap();
                json!({ "stack": s.id, "name": s.name, "frames": st.len(), "raw": st.raw, "folder": st.files[0].parent().map(Path::to_path_buf) })
            })
            .collect();
        let variants: Vec<Value> =
            ws.variants.iter().map(|v| json!([v.id, v.stack, v.settings.label(), v.frames.len(), ops::r(v.score, 3)])).collect();
        let outputs: Vec<Value> = ws
            .outputs
            .iter()
            .map(|o| {
                let out = o.output.lock().unwrap();
                json!({ "output": o.id, "stack": o.stack, "label": out.settings.label(), "frames": out.frames.len(), "seconds": ops::r(o.seconds as f32, 1), "edited": out.edits.is_edited(), "exported": o.exported })
            })
            .collect();
        let json = json!({
            "write_roots": self.state.roots.write_roots(),
            "stacks": stacks,
            "variants": { "columns": ["variant", "stack", "label", "frames", "score"], "rows": variants },
            "outputs": outputs,
        });
        Ok(result(json, Vec::new()))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("stackrr", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}
