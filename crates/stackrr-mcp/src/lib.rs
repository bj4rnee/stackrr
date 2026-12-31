//! stackrr's tools for AI agents, served over MCP on stdin and stdout.

mod archive;
mod args;
mod card;
mod images;
mod ops;
mod paths;
mod progress;
mod prompts;
mod retouch;
mod state;
mod suggest;
#[cfg(test)]
mod tests;

use anyhow::Result;
use args::*;
use paths::Roots;
use rmcp::handler::server::{router::prompt::PromptRouter, router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, prompt_handler, tool, tool_handler, tool_router};
use serde_json::{Value, json};
use stackrr_app::settings::{ExportFormat, StackSettings};
use stackrr_raw::Decoder;
use state::Workspace;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

#[derive(clap::Args)]
pub struct Args {
    /// Also read below this folder, repeatable. Reads go nowhere but here, --out, --write and camera cards
    #[arg(long = "allow", value_name = "DIR")]
    allow: Vec<PathBuf>,
    /// Where outputs go unless a call names a folder, writable (default: Pictures/stackrr in your home)
    #[arg(long, value_name = "DIR")]
    out: Option<PathBuf>,
    /// Also write below this folder, repeatable. Writes go nowhere but here and --out
    #[arg(long = "write", value_name = "DIR")]
    write: Vec<PathBuf>,
    /// Convert un supported raws with the installed Adobe DNG Converter.
    #[arg(long, value_name = "PATH", num_args = 0..=1, require_equals = true, hide = cfg!(not(any(target_os = "macos", windows))))]
    adobe_dng_converter: Option<Option<PathBuf>>,
}

/// Serve until the client closes the connection.
pub fn run(args: Args) -> Result<()> {
    let out = match args.out {
        Some(o) => o,
        None => std::env::home_dir().map(|h| h.join("Pictures").join("stackrr")).ok_or_else(|| anyhow::anyhow!("no home folder, pass --out"))?,
    };
    let roots = Roots::new(&args.allow, &args.write, &out)?;
    let decoder = args.adobe_dng_converter.map_or_else(Decoder::default, Decoder::with_adobe);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let used = decoder.clone();
    let served = runtime.block_on(async move {
        let server = Server::new(roots, out, used);
        let service = server.serve(rmcp::transport::stdio()).await?;
        service.waiting().await?;
        Ok(())
    });
    decoder.close();
    // jobs stop at their next frame once the client is gone. One stuck in a read or in a decoder
    // must not keep the process alive.
    runtime.shutdown_timeout(std::time::Duration::from_secs(10));
    served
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

const INSTRUCTIONS: &str = "stackrr focus-stacks brackets of photos (camera raws or TIFF, PNG, JPEG, HEIC) into one image that is sharp from front to back.
Sorting a card or a folder of shots: scan_folder reads every file (metadata and embedded previews, about 2 ms a file) and groups them into brackets, each with its evidence, a confidence, odd frames that do not fit (flash did not fire, focus did not move, looks unlike its neighbors) and how it relates to the next group: continues (the focus goes on: one deep stack in two parts or a second attempt, compare before joining and keep them apart when unsure) or repeat (same scene refocused, a second attempt, stack the better one). Single shots between groups are often separators, test shots or the start of an aborted bracket. file_info shows the evidence per shot, or every tag of a few files. show_groups draws contact sheets with odd frames framed in red. check_groups measures all groups for movement in one call: which stacks are broken and which frames disagree. Groups are a proposal: check uncertain ones. open_stack takes a card with a group, or with shot numbers to join, split or leave out shots.
Archiving: archive_status lists what a folder of bracket folders holds (numbering, notes, which groups of a card are there already), archive_group copies a bracket into its own folder, verified, with notes and a project, write_note writes a Markdown note such as a catalog. Follow the layout your user describes.
Workflow per stack: open_stack (a folder, files, a card group or a .stackrr project) gives a handle, a frame table and a first scored preview. Settings given there (alignment limits, crop, hot pixels, raw planes) hold for the stack's variants. preview stacks variants from downscaled frames in about a second each and scores them. render makes the best one or two at full resolution. compare shows crops of the regions where they differ, next to the sharpest source frame. view looks at any image file, an output, or a frame aligned onto an output, whole or as an enlarged region. retouch paints from a source frame where the result lost detail or drew something that is in no frame (compare names the sharpest frame of each region), from another spot, or back to the render; judge its before and after by eye, undo what did not help. Before export, view the whole output and look along the subject's outline against the background: ghost lines, rims and glows there escape the hard regions compare picks. export writes the result (DNG for raws by default), a .stackrr project the stackrr app opens with the same settings and outputs, and on request the depth map, layers, an animation, a 3D model and the transforms.
Frames are numbered from 0 in stack order. Coordinates are full-resolution pixels of the first frame (x right, y down).
Scores: r50 and r10 are the detail kept (1 = as sharp as the sharpest frame). lost_pct and over_pct are detail pixels lost or overshooting. doubling_pct is detail no single frame explains: doubled hairs, background drawn over the subject. range_pct are pixels brighter or darker than every frame: glare, added contrast, dark rims. grain is the noise in flat areas (1 = an average frame). score ranks variants by priorities you can set from what your user cares about. Halos and taste are judged on compare sheets.
open_stack reports how well neighboring frames agree where they are sharp: agree_next is [median correlation, % disagreeing], near [1, 0] when the subject held still. A stack that moved doubles structure with every method: say so instead of polishing it, stack the steady runs of frames apart, leave out the moved frames, or prefer B. Fine motion (hairs, small parallax) only shows at full resolution in compare.
Methods: A short stacks, keeps color. B depth map, smooth surfaces, needs frames in focus order. C pyramid, crossing details. D pyramid by local energy, hairs over busy backgrounds, smoothing calms grain. halo_reduction (C and D) is experimental and off by default. It takes the broad tones near edges from the frame where the edge is sharp. It can reduce glows and dark rims around subjects, but results vary between stacks and it can make an image worse and renders slower. Try it when compare shows strong halos, and keep it only if the sheet looks better than the same method without it. Brushes: copy with a tight stroke is the main fix. It replaces pixels with the frame's, so it removes smears, ghost outlines, ragged edges and halos that a frame shows clean. Broad copy strokes also bring in what the frame has out of focus. Where the frame is lighter or darker than the output, copy leaves a light or dark patch. keep_tone takes the frame's structure up to a third of the brush radius on the output's own brightness and color. It leaves no patch but keeps halos. clear_glows (with keep_tone, experimental) also takes the frame's tone where it is darker, so light halos the frame shows clean go away. Check its strokes on the after image. detail adds only the frame's finer texture on the output's own tones. It leaves no seams and is safe with broad strokes, but it does not fix smears or halos and often changes little. suggest_retouch finds places with halos (against a halo-reduced reference) or lost detail and tries every frame there with both brushes. It offers only strokes that cost no detail and leave no visible seam, so sometimes none: then a better render is the fix. Judge each row yourself. A halo row where the output is clean and the reference glows is the reference's flaw: skip it. Judge strokes on the image, not the numbers: where a soft stroke edge mixes two frames, doubling_pct rises a few points even when nothing doubled. A real double shows as a second hair or edge in the after image. Frames flagged small_area are the only sharp source of a thin or faint part, often an antenna tip or a leg: leaving them out leaves that part blurred. Rails and tripods rarely rotate: a rotation limit of 0 steadies their alignment.
Memory: two stacks stay open, opening a third closes the one used longest ago unless it has strokes no exported project holds. At most three stacks with such strokes stay open: export a project (parts [\"project\"]) or close_stack before opening more. close_stack frees a stack you are done with.
Camera cards are read only. Reads go only to camera cards and the folders the server was started with, writes only to its output folders. When a path is refused, ask your user to add its folder with the server's --allow option. Outputs go to <output folder>/<capture date>/<stack name> unless a call names a folder.";

struct State {
    roots: Roots,
    out: PathBuf,
    /// Reads the raws. Only the server's options turn Adobe DNG Converter on, no tool does.
    decoder: Decoder,
    /// One heavy job at a time: stacking uses every core.
    heavy: Semaphore,
    ws: Arc<Mutex<Workspace>>,
}

#[derive(Clone)]
pub struct Server {
    tool_router: ToolRouter<Self>,
    prompt_router: PromptRouter<Self>,
    state: Arc<State>,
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

/// The lock of a stack or an output for a job. A job that panicked while holding it leaves its state
/// half changed: refuse the handle instead of panicking again.
fn locked<T>(m: &Mutex<T>) -> anyhow::Result<std::sync::MutexGuard<'_, T>> {
    m.lock().map_err(|_| {
        anyhow::anyhow!("this stack stopped working after an internal error: close it with close_stack and discard true, then open it again")
    })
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
    fn new(roots: Roots, out: PathBuf, decoder: Decoder) -> Self {
        let state = State { roots, out, decoder, heavy: Semaphore::new(1), ws: Arc::new(Mutex::new(Workspace::default())) };
        Self { tool_router: Self::tool_router(), prompt_router: Self::prompt_router(), state: Arc::new(state) }
    }

    #[tool(
        description = "Open a focus bracket from a folder, files, a scanned card's group or shots, or a .stackrr project: loads downscaled previews (about 2 s for 30 raws), aligns them and stacks a first scored preview. Returns the stack handle and a table of every frame (how much of the detail it is sharpest for, brightness gain, scale, rotation, shift, flags) with frames worth leaving out. A project also brings back its outputs with their strokes."
    )]
    async fn open_stack(&self, Parameters(a): Parameters<OpenStackArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("open_stack {a:?}"));
        tried!(self.state.ws.lock().unwrap().may_open());
        let st = self.state.clone();
        let side = a.preview_side.map(|s| s.clamp(400, 4000));
        let mut name = a.name.clone();
        let from = match (&a.folder, &a.files, &a.card, &a.project) {
            (Some(f), None, None, None) => ops::Frames::Folder(f.clone()),
            (None, Some(f), None, None) => ops::Frames::Files(f.clone()),
            (None, None, Some(c), None) => {
                // shots of a card become the file list, in capture order
                let card = tried!(self.state.ws.lock().unwrap().card(c));
                let shots = tried!(card::shots_of(&card, a.group.as_deref(), a.shots.as_deref()));
                if name.is_none() {
                    name = a.group.clone().map(|g| format!("{c}-{g}"));
                }
                ops::Frames::Files(shots.iter().map(|&i| card.shots[i].meta.path.to_string_lossy().into_owned()).collect())
            }
            (None, None, None, Some(p)) => ops::Frames::Project(p.clone()),
            _ => return Ok(tool_error("give one of folder, files, card (with group or shots) or project")),
        };
        let (order, reverse, settings) = (a.order, a.reverse.unwrap_or(false), a.settings.clone());
        let opened = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                ops::open_stack(&st.roots, from, order, reverse, settings.as_ref(), name.as_deref(), side, &st.decoder, p)
            })
            .await
        );
        let ops::Opened { stack, name, base, baseline, report, excluded, outputs } = opened;
        let info = json!({
            "frames": stack.len(),
            "raw": stack.raw,
            "canvas": [stack.size.0, stack.size.1],
            "preview": [stack.previews[0].size().0, stack.previews[0].size().1],
            "captured": stack.captured,
            "folder": stack.files[0].parent(),
            "settings": ops::describe(&base),
        });
        let priorities = ops::Priorities::default();
        let mut first = json!({
            "label": baseline.settings.label(),
            "frames": baseline.frames.len(),
            "scores": ops::score_row(&baseline.scores, &priorities),
            "columns": ops::SCORE_COLUMNS,
        });
        let mut ws = self.state.ws.lock().unwrap();
        let id = ws.add_stack(name.clone(), stack, base);
        first["variant"] = json!(ws.add_variant(&id, baseline));
        let mut json = json!({ "stack": id, "name": name, "info": info, "first_preview": first, "frames": report });
        if !excluded.is_empty() || !outputs.is_empty() {
            let outs: Vec<Value> = outputs
                .into_iter()
                .map(|(o, strokes)| {
                    let (label, frames) = (ops::describe(&o.settings), o.frames.len());
                    json!({ "output": ws.add_output(&id, o), "label": label, "frames": frames, "strokes": strokes })
                })
                .collect();
            json["project"] = json!({ "unchecked_frames": excluded, "outputs": outs });
        }
        Ok(result(json, Vec::new()))
    }

    #[tool(
        description = "Stack variants from the previews (about 0.5 to 1 s each) on the stack's shared alignment, score them and rank them. Leave frames out with exclude to test whether they help."
    )]
    async fn preview(&self, Parameters(a): Parameters<PreviewArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("preview {a:?}"));
        let (stack, n, base) = tried!(self.state.ws.lock().unwrap().stack(&a.stack).map(|s| (s.stack.clone(), s.frames, s.base.clone())));
        let frames = ops::included(n, a.exclude.as_deref().unwrap_or(&[]));
        let variants: Vec<StackSettings> = match &a.variants {
            Some(v) if !v.is_empty() => v.iter().map(|v| v.over(&base)).collect(),
            _ => default_variants(&base),
        };
        let images = a.images.unwrap_or_default();
        let side = a.image_side.unwrap_or(768).clamp(128, 1568);
        let priorities = a.priorities.unwrap_or_default();
        let frames_used = frames.len();
        let outs = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let mut s = locked(&stack)?;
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
        for o in outs {
            let mut row = vec![json!(""), json!(ops::describe(&o.settings))];
            row.extend(ops::score_row(&o.scores, &priorities));
            row.push(json!(o.millis));
            let id = ws.add_variant(&a.stack, o);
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
            "frames": frames_used,
            "excluded": a.exclude.unwrap_or_default(),
            "columns": columns,
            "rows": rows,
            "ranking": order.iter().map(|&i| ids[i].clone()).collect::<Vec<_>>(),
            "images": pictures.iter().map(|p| p.info()).collect::<Vec<_>>(),
        });
        Ok(result(json, pictures))
    }

    #[tool(
        description = "Render a variant (or settings) at full resolution: about 0.25 s per 20 MP raw frame. Returns the output handle for compare, view and export."
    )]
    async fn render(&self, Parameters(a): Parameters<RenderArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("render {a:?}"));
        let (stack, settings, frames) = {
            let mut ws = self.state.ws.lock().unwrap();
            let (stack, n, base) = tried!(ws.stack(&a.stack).map(|s| (s.stack.clone(), s.frames, s.base.clone())));
            match (&a.variant, &a.settings) {
                (Some(v), None) => {
                    let v = tried!(ws.variant(v));
                    if v.stack != a.stack {
                        return Ok(tool_error(format!("{} belongs to stack {}", v.id, v.stack)));
                    }
                    (stack, v.settings.clone(), v.frames.clone())
                }
                (None, Some(s)) => (stack, s.over(&base), ops::included(n, a.exclude.as_deref().unwrap_or(&[]))),
                _ => return Ok(tool_error("give either variant or settings")),
            }
        };
        tried!(self.state.ws.lock().unwrap().room_for_output());
        let side = a.image_side.unwrap_or(0);
        let label = ops::describe(&settings);
        let rendered = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let mut s = locked(&stack)?;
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
        let id = ws.add_output(&a.stack, out);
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
            let mut ws = self.state.ws.lock().unwrap();
            let (mut outs, mut previews) = (Vec::new(), Vec::new());
            let mut stack_id: Option<String> = None;
            for id in &a.outputs {
                let o = tried!(ws.output(id));
                if stack_id.as_ref().is_some_and(|s| *s != o.stack) {
                    return Ok(tool_error("all outputs must belong to one stack"));
                }
                stack_id = Some(o.stack.clone());
                outs.push((o.id.clone(), o.output.clone()));
                previews.push(ws.preview_of(&o.stack, &o.settings, &o.frames));
            }
            let Some(sid) = stack_id else { return Ok(tool_error("no outputs given")) };
            let stack = tried!(ws.stack(&sid)).stack.clone();
            (stack, outs, previews)
        };
        let regions = a.regions.map(|r| r.iter().map(RectArgs::rect).collect());
        let (count, zoom, best) = (a.count.unwrap_or(4).clamp(1, 8), a.zoom.unwrap_or(3), a.best_frame.unwrap_or(true));
        let priorities = a.priorities.unwrap_or_default();
        let out = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let mut s = locked(&stack)?;
                ops::compare(&mut s, &outputs, previews, regions, count, zoom, best, &priorities, p)
            })
            .await
        );
        Ok(result(out.json, vec![out.sheet]))
    }

    #[tool(
        description = "Look at an image: any file stackrr reads (a source frame, a camera JPEG, another stacker's result, an export), an output, or a frame aligned onto an output. Whole, or a region enlarged without smoothing with a pixel ruler. A region of an output also lists the source frames sharpest there and the frames the output took there.",
        annotations(read_only_hint = true)
    )]
    async fn view(&self, Parameters(a): Parameters<ViewArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("view {a:?}"));
        let (rect, zoom, side) = (a.rect.as_ref().map(RectArgs::rect), a.zoom.unwrap_or(3), a.side.unwrap_or(1024).clamp(128, 1568));
        let (mut json, picture) = match (&a.file, &a.output) {
            (Some(f), None) => {
                if a.frame.is_some() {
                    return Ok(tool_error("frame goes with output, not with file"));
                }
                let path = tried!(self.state.roots.readable(Path::new(f)));
                let develop = a.develop.unwrap_or(false);
                let decoder = self.state.decoder.clone();
                tried!(progress::run_heavy(&self.state.heavy, &ctx, move |_| ops::view_file(&path, rect, zoom, side, develop, &decoder)).await)
            }
            (None, Some(o)) => {
                let (stack, output) = {
                    let mut ws = self.state.ws.lock().unwrap();
                    let (sid, output) = tried!(ws.output(o).map(|o| (o.stack.clone(), o.output.clone())));
                    (tried!(ws.stack(&sid)).stack.clone(), output)
                };
                let frame = a.frame;
                let (mut json, picture) = tried!(
                    progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                        let mut s = locked(&stack)?;
                        let out = locked(&output)?;
                        ops::view_output(&mut s, &out, frame, rect, zoom, side, p)
                    })
                    .await
                );
                json["output"] = json!(o);
                (json, picture)
            }
            _ => return Ok(tool_error("give file or output")),
        };
        if json.get("zoom").is_none() && rect.is_some() {
            json["zoom"] = json!(zoom.clamp(1, 8));
        }
        Ok(result(json, vec![picture]))
    }

    #[tool(
        description = "Brush suggestions for an output: places with a halo (tone near edges departs from a halo-reduced reference, C 4 halo, rendered once and kept as an output) or with lost detail (less fine detail than the sharpest frames), each with the frame and stroke that help most there, tried on full-resolution crops of every frame first. A sheet shows the output, the result after the stroke, the reference and the frame. Each row names its brush and the retouch call that paints it (its apply field).",
        annotations(read_only_hint = true)
    )]
    async fn suggest_retouch(&self, Parameters(a): Parameters<SuggestArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("suggest_retouch {a:?}"));
        let (halo, lost) = (a.halo.unwrap_or(true), a.lost.unwrap_or(true));
        if !halo && !lost {
            return Ok(tool_error("ask for halo, lost or both"));
        }
        let (sid, stack, output, frames, settings, base) = {
            let mut ws = self.state.ws.lock().unwrap();
            let (sid, output, frames, settings) =
                tried!(ws.output(&a.output).map(|o| (o.stack.clone(), o.output.clone(), o.frames.clone(), o.settings.clone())));
            ws.touch(&a.output);
            let s = tried!(ws.stack(&sid));
            (sid, s.stack.clone(), output, frames, settings, s.base.clone())
        };
        let reference_settings =
            SettingsArgs { method: Some(MethodArg::C), smoothing: Some(4.0), halo_reduction: Some(true), ..Default::default() }.over(&base);
        // the given reference, else one rendered before for these frames, else a new one; none when
        // the output is that reference
        let mut note = None;
        let known = {
            let ws = self.state.ws.lock().unwrap();
            match &a.reference {
                _ if !halo => None,
                Some(r) => {
                    let o = tried!(ws.output(r));
                    if o.stack != sid {
                        return Ok(tool_error(format!("{r} belongs to stack {}, {} to {sid}", o.stack, a.output)));
                    }
                    if o.id == a.output {
                        return Ok(tool_error("the reference must be another output"));
                    }
                    Some(Some((o.id.clone(), o.output.clone())))
                }
                None if settings == reference_settings => {
                    note = Some("the output is the halo-reduced reference itself: give another output as reference to look for halos");
                    None
                }
                None => Some(
                    ws.outputs
                        .iter()
                        .find(|o| o.stack == sid && o.frames == frames && o.settings == reference_settings)
                        .map(|o| (o.id.clone(), o.output.clone())),
                ),
            }
        };
        let reference = match known {
            None => None,
            Some(Some(k)) => Some(k),
            Some(None) => {
                tried!(self.state.ws.lock().unwrap().room_for_output());
                let (st, rs, fr) = (stack.clone(), reference_settings.clone(), frames.clone());
                let rendered = tried!(
                    progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                        let mut s = locked(&st)?;
                        p.task("Rendering the reference with halo reduction", 0.0, 1.0);
                        s.render(&rs, &fr, p)
                    })
                    .await
                );
                let mut ws = self.state.ws.lock().unwrap();
                let id = ws.add_output(&sid, rendered);
                let arc = tried!(ws.output(&id).map(|o| o.output.clone()));
                Some((id, arc))
            }
        };
        if !lost && reference.is_none() {
            return Ok(tool_error(note.unwrap_or("no halo reference")));
        }
        let oid = a.output.clone();
        let (count, zoom, priorities) = (a.count.unwrap_or(3).clamp(1, 6), a.zoom.unwrap_or(3), a.priorities.unwrap_or_default());
        let (mut json, picture, strokes) = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let mut s = locked(&stack)?;
                let o = locked(&output)?;
                let r = match &reference {
                    Some((id, r)) => Some((id.as_str(), locked(r)?)),
                    None => None,
                };
                let req = suggest::Request { output: &oid, reference: r.as_ref().map(|(id, g)| (*id, &**g)), lost, count, zoom, priorities };
                suggest::suggest_retouch(&mut s, &o, &req, p)
            })
            .await
        );
        if let Some(n) = note {
            json["reference_note"] = json!(n);
        }
        self.state.ws.lock().unwrap().suggestions.insert(a.output.clone(), strokes);
        Ok(result(json, picture.into_iter().collect()))
    }

    #[tool(
        description = "Paint on an output like the stackrr app's brushes: copy from a source frame to bring back detail the stack lost or remove a smear, a halo or a doubled hair (compare names the sharpest frame of each region, suggest_retouch offers ready strokes), copy with keep_tone (the frame's structure on the output's own brightness and color), detail (only the frame's finer detail, on the output's tones), clone from another spot, erase back to the render, undo, redo, clear. Shapes in canvas pixels. Returns the region before and after side by side with scores against the sharpest frames there. Strokes go into exports and projects, onto the raw data of a raw stack."
    )]
    async fn retouch(&self, Parameters(a): Parameters<RetouchArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("retouch {a:?}"));
        let (stack, output) = {
            let mut ws = self.state.ws.lock().unwrap();
            let (sid, output) = tried!(ws.output(&a.output).map(|o| (o.stack.clone(), o.output.clone())));
            (tried!(ws.stack(&sid)).stack.clone(), output)
        };
        let action = match a.action {
            RetouchAction::Copy => retouch::Action::Copy,
            RetouchAction::Detail => retouch::Action::Detail,
            RetouchAction::Clone => retouch::Action::Clone,
            RetouchAction::Erase => retouch::Action::Erase,
            RetouchAction::Undo => retouch::Action::Undo,
            RetouchAction::Redo => retouch::Action::Redo,
            RetouchAction::Clear => retouch::Action::Clear,
        };
        if a.clear_glows == Some(true) && (action != retouch::Action::Copy || a.keep_tone != Some(true)) {
            return Ok(tool_error("clear_glows works only with action copy and keep_tone true"));
        }
        // a suggestion brings its frame and stroke
        let (frame, shapes, hardness) = match a.suggestion {
            Some(n) => {
                if a.frame.is_some() || a.shapes.is_some() {
                    return Ok(tool_error("a suggestion brings its frame and stroke: leave out frame and shapes"));
                }
                let ws = self.state.ws.lock().unwrap();
                let Some(st) = ws.suggestions.get(&a.output).and_then(|v| v.get(n.wrapping_sub(1))).cloned().flatten() else {
                    return Ok(tool_error(format!("no suggestion {n} with a stroke for {}, suggest_retouch lists them", a.output)));
                };
                let wanted = if st.tool == stackrr_app::edits::Tool::Detail { retouch::Action::Detail } else { retouch::Action::Copy };
                if action != wanted {
                    return Ok(tool_error(format!("suggestion {n} is painted with action {}", suggest::action_name(st.tool))));
                }
                let r = stackrr_app::suggest::RADIUS;
                (Some(st.frame), st.dabs.iter().map(|&(x, y)| retouch::Shape::Circle { x, y, r }).collect(), stackrr_app::suggest::HARDNESS)
            }
            None => {
                if action == retouch::Action::Clone && a.offset.is_none() {
                    return Ok(tool_error("clone needs offset: where to paint from, relative to the painted spot"));
                }
                (a.frame, a.shapes.iter().flatten().map(ShapeArgs::shape).collect(), a.hardness.unwrap_or(50))
            }
        };
        let req = retouch::Request {
            action,
            frame,
            offset: a.offset.map_or((0.0, 0.0), |o| (o[0], o[1])),
            shapes,
            hardness,
            tolerance: a.tolerance.unwrap_or(100),
            brightness: a.brightness.unwrap_or(0),
            keep_tone: a.keep_tone.unwrap_or(false),
            clear_glows: a.clear_glows.unwrap_or(false),
            zoom: a.zoom.unwrap_or(3),
        };
        let (mut json, picture) = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let s = locked(&stack)?;
                let mut o = locked(&output)?;
                retouch::retouch(&s, &mut o, &req, p)
            })
            .await
        );
        json["output"] = json!(a.output);
        Ok(result(json, vec![picture]))
    }

    #[tool(
        description = "Write an output: the image (DNG for raw stacks by default, or TIFF, PNG, JPEG), a .stackrr project the stackrr app opens with the stack's outputs, settings, alignment and strokes, and on request the depth map, the aligned frames as layers, an animation, a 3D model of the relief and the transforms. Never writes to camera cards, frames from a card are copied next to a project first."
    )]
    async fn export(&self, Parameters(a): Parameters<ExportArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("export {a:?}"));
        let (stack, name, output, others) = {
            let mut ws = self.state.ws.lock().unwrap();
            let (sid, output) = tried!(ws.output(&a.output).map(|o| (o.stack.clone(), o.output.clone())));
            let others: Vec<_> = ws.outputs.iter().filter(|o| o.stack == sid && o.id != a.output).map(|o| o.output.clone()).collect();
            let s = tried!(ws.stack(&sid));
            (s.stack.clone(), s.name.clone(), output, others)
        };
        let st = self.state.clone();
        let others_all = others.clone();
        let json = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                let s = locked(&stack)?;
                let mut o = locked(&output)?;
                let format = match a.format {
                    Some(f) => ExportFormat::from(f),
                    None if s.raw => ExportFormat::Dng,
                    None => ExportFormat::Tiff16,
                };
                if !s.raw && matches!(format, ExportFormat::Dng | ExportFormat::DngLinear) {
                    let made_of = if stackrr_io::is_raw_path(&s.files[0]) {
                        "linear DNGs".to_string()
                    } else {
                        format!("{} files", s.files[0].extension().map(|e| e.to_string_lossy()).unwrap_or_default())
                    };
                    anyhow::bail!("DNG needs a raw stack with a color mosaic, this one is made of {made_of}");
                }
                let dir = match &a.dir {
                    Some(d) => PathBuf::from(d),
                    None => ops::default_dir(&st.out, &s, &name),
                };
                // the project keeps every output of the stack, the exported one first, with the
                // version of each one's edits it holds
                let (others, versions): (Vec<_>, Vec<_>) = others
                    .iter()
                    .map(|x| locked(x).map(|x| (x.project_output(|k| k), x.edits.version)))
                    .collect::<anyhow::Result<Vec<_>>>()?
                    .into_iter()
                    .unzip();
                let parts = a.parts.clone().unwrap_or_else(|| vec![PartArg::Image, PartArg::Project]);
                let job = ops::ExportJob {
                    format,
                    parts: &parts,
                    alpha: a.layer_alpha.map_or(stackrr_core::depth::LayerAlpha::Pyramid, Into::into),
                    animation: a.animation_format.unwrap_or_default(),
                    aligned: a.animation_aligned.unwrap_or(true),
                    model_depth: a.model_depth.unwrap_or(30.0),
                    model_near: a.model_near.unwrap_or_default().near_first(),
                    dir: &dir,
                    name: a.name.as_deref(),
                    overwrite: a.overwrite.unwrap_or(false),
                    default_parts: a.parts.is_none(),
                };
                let (json, project) = ops::export(&st.roots, &s, &o, others, &job, p)?;
                if let Some(path) = project {
                    o.mark_saved(&path);
                    for (x, v) in others_all.iter().zip(versions) {
                        let mut x = locked(x)?;
                        if x.edits.version == v {
                            x.mark_saved(&path);
                        }
                    }
                }
                Ok(json)
            })
            .await
        );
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
            gap_s: a.gap_s.unwrap_or(30.0).max(1.0),
            ..Default::default()
        };
        let grouped = (opts.min_frames, opts.vendor, opts.gap_s.to_bits());
        let page = a.page.unwrap_or(1);
        // a folder scanned before and unchanged since keeps its handle: paging costs no rescan
        if let Ok(root) = self.state.roots.readable(Path::new(&a.path)) {
            let known = self.state.ws.lock().unwrap().scanned(&root, grouped);
            if let Some((id, card)) = known
                && stackrr_app::card::fingerprint(&root).is_ok_and(|f| f == card.fingerprint)
            {
                return Ok(result(card::card_json(&id, &card, page), Vec::new()));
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
        Ok(result(card::card_json(&id, &card, page), Vec::new()))
    }

    #[tool(
        description = "The evidence per shot of a scanned card (file, time, group, bracket counter, focus position, flash, exposure, time to the previous shot, similarity to it, focus travel and why a split happened there), of one group, some shots or the whole card in pages. Or what stackrr reads from image files. With full: every tag and exiftool's dump, for cameras whose bracket hints stackrr does not know yet.",
        annotations(read_only_hint = true)
    )]
    async fn file_info(&self, Parameters(a): Parameters<FileInfoArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("file_info {a:?}"));
        let full = a.full.unwrap_or(false);
        let mut json = json!({});
        let mut paths: Vec<PathBuf> = Vec::new();
        match (&a.card, &a.files) {
            (Some(c), None) => {
                let card = tried!(self.state.ws.lock().unwrap().card(c));
                let list: Vec<usize> = match (&a.group, &a.shots) {
                    (None, None) => (0..card.shots.len()).collect(),
                    (g, s) => tried!(card::shots_of(&card, g.as_deref(), s.as_deref())),
                };
                json = card::files_json(&card, &list, a.from.unwrap_or(0), a.count.unwrap_or(60));
                if full {
                    if list.len() > 8 {
                        return Ok(tool_error("full reads at most 8 shots, give shots"));
                    }
                    paths = list.iter().map(|&i| card.shots[i].meta.path.clone()).collect();
                }
            }
            (None, Some(files)) => {
                for f in files {
                    paths.push(tried!(self.state.roots.readable(Path::new(f))));
                }
                if paths.is_empty() || paths.len() > 8 {
                    return Ok(tool_error("give 1 to 8 files"));
                }
            }
            _ => return Ok(tool_error("give card (with group, shots or neither) or files")),
        }
        if !paths.is_empty() {
            let meta = tried!(progress::run_heavy(&self.state.heavy, &ctx, move |p| card::metadata(&paths, full, p)).await);
            json["metadata"] = meta;
        }
        Ok(result(json, Vec::new()))
    }

    #[tool(
        description = "Contact sheets of a card's groups: per group its first and last shot, shots between and every odd one (framed in red), at most 8 groups per sheet. Check uncertain groups and join hints with it.",
        annotations(read_only_hint = true)
    )]
    async fn show_groups(&self, Parameters(a): Parameters<ShowGroupsArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        let card = tried!(self.state.ws.lock().unwrap().card(&a.card));
        let groups: Vec<usize> = match &a.groups {
            Some(ids) => tried!(ids.iter().map(|g| card::parse_group(&card, g)).collect::<anyhow::Result<Vec<_>>>()),
            None => (0..card.grouping.groups.len()).collect(),
        };
        let page = a.page.unwrap_or(1).max(1);
        let chosen: Vec<usize> = groups.iter().copied().skip((page - 1) * 8).take(8).collect();
        if chosen.is_empty() {
            return Ok(tool_error("no groups on this page"));
        }
        let per = a.per_group.unwrap_or(6);
        let pages = groups.len().div_ceil(8);
        let (mut json, picture) = tried!(progress::run_heavy(&self.state.heavy, &ctx, move |_| card::groups_sheet(&card, &chosen, per)).await);
        json["page"] = json!(page);
        json["pages"] = json!(pages);
        Ok(result(json, vec![picture]))
    }

    #[tool(
        description = "Check groups of a scanned card for movement before stacking: loads, aligns and measures each group (about 2 s for 30 raws) and returns per group how much of its sharp detail disagrees between neighboring frames, the verdict (still, unsteady, moved), the frames that disagree and suggested exclusions. Finds the broken stacks and the odd frames across a card in one call."
    )]
    async fn check_groups(&self, Parameters(a): Parameters<CheckGroupsArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("check_groups {a:?}"));
        let card = tried!(self.state.ws.lock().unwrap().card(&a.card));
        let groups: Vec<usize> = match &a.groups {
            Some(ids) => tried!(ids.iter().map(|g| card::parse_group(&card, g)).collect::<anyhow::Result<Vec<_>>>()),
            None => (0..card.grouping.groups.len()).collect(),
        };
        let decoder = self.state.decoder.clone();
        let json = tried!(progress::run_heavy(&self.state.heavy, &ctx, move |p| card::check_groups(&card, &groups, &decoder, p)).await);
        Ok(result(json, Vec::new()))
    }

    #[tool(
        description = "Archive a bracket: copy its shots (a card group, or shot numbers) into dir/name, read every copy back from the drive and compare it with its source, keep capture dates, and write stack.md (the bracket's facts plus your notes) and a .stackrr project there. Never deletes, never writes to a card, never replaces a different file. Rerunning resumes and skips verified copies, with replace_notes it rewrites stack.md to correct the notes."
    )]
    async fn archive_group(&self, Parameters(a): Parameters<ArchiveArgs>, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, ErrorData> {
        log(&format!("archive_group {} {:?} {:?} -> {} / {}", a.card, a.group, a.shots, a.dir, a.name));
        let card = tried!(self.state.ws.lock().unwrap().card(&a.card));
        let shots = tried!(card::shots_of(&card, a.group.as_deref(), a.shots.as_deref()));
        let st = self.state.clone();
        let json = tried!(
            progress::run_heavy(&self.state.heavy, &ctx, move |p| {
                archive::archive(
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
            progress::run_heavy(&self.state.heavy, &ctx, move |_| archive::archive_status(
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
        description = "Close a stack you are done with, with its outputs, to free memory. Refuses while outputs have strokes no exported project holds, unless discard is set. A closed output's strokes come back from its project with open_stack."
    )]
    async fn close_stack(&self, Parameters(a): Parameters<CloseStackArgs>) -> Result<CallToolResult, ErrorData> {
        log(&format!("close_stack {a:?}"));
        let outputs = tried!(self.state.ws.lock().unwrap().close_stack(&a.stack, a.discard.unwrap_or(false)));
        Ok(result(json!({ "closed": a.stack, "outputs_closed": outputs }), Vec::new()))
    }

    #[tool(
        description = "Write a Markdown note (a catalog, a summary) into a folder you may write to. Refuses other file types, cards and existing files unless overwrite is set."
    )]
    async fn write_note(&self, Parameters(a): Parameters<NoteArgs>) -> Result<CallToolResult, ErrorData> {
        log(&format!("write_note {} / {}", a.dir, a.name));
        let json = tried!(archive::write_note(&self.state.roots, Path::new(&a.dir), &a.name, &a.markdown, a.overwrite.unwrap_or(false)));
        Ok(result(json, Vec::new()))
    }
}

#[tool_handler(router = self.tool_router)]
#[prompt_handler(router = self.prompt_router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_prompts().build())
            .with_server_info(Implementation::new("stackrr", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}
