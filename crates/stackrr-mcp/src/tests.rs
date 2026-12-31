//! The server through a real MCP client over an in-memory pipe: a synthetic stack from folder to
//! files, and the refusals that keep cards and other folders safe.

use crate::Server;
use crate::paths::Roots;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use stackrr_core::Image;
use stackrr_raw::Decoder;
use std::path::{Path, PathBuf};

const W: usize = 256;
const H: usize = 192;
const N: usize = 4;

/// Frame `k`: fine checkers sharp in band `k`, flat elsewhere, plus noise all frames share.
fn frame(k: usize) -> Image {
    let mut img = Image::new(W, H, 3);
    for y in 0..H {
        for x in 0..W {
            let mut h = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
            h ^= h >> 15;
            let noise = (h % 1000) as f32 / 1000.0 * 0.06 - 0.03;
            let v = if x * N / W == k { if (x / 2 + y / 2).is_multiple_of(2) { 0.15 } else { 0.85 } } else { 0.5 };
            img.data[(y * W + x) * 3..][..3].fill(v + noise);
        }
    }
    img
}

struct Fixture {
    root: PathBuf,
    client: RunningService<RoleClient, ()>,
}

impl Fixture {
    async fn new(name: &str) -> Self {
        Self::reading(name, &[]).await
    }

    /// A fixture that may also read `more`, such as the volumes folder `Roots::new` adds.
    async fn reading(name: &str, more: &[&Path]) -> Self {
        Self::decoding(name, more, Decoder::default()).await
    }

    /// As [`Fixture::reading`], with the decoder the server's options set.
    async fn decoding(name: &str, more: &[&Path], decoder: Decoder) -> Self {
        let root = std::env::temp_dir().join(format!("stackrr-mcp-{name}-{}", std::process::id()));
        let stack = root.join("Stacks").join("synthetic");
        std::fs::create_dir_all(&stack).unwrap();
        std::fs::create_dir_all(root.join("CARD").join("DCIM").join("100TEST")).unwrap();
        for k in 0..N {
            let opts = stackrr_io::SaveOptions { bits: 16, ..Default::default() };
            stackrr_io::save_image(&frame(k), &stack.join(format!("f{k}.tif")), &opts).unwrap();
        }
        // reads anywhere in the fixture, writes only to out and Pictures, as with --out and --write
        for w in ["out", "Pictures"] {
            std::fs::create_dir_all(root.join(w)).unwrap();
        }
        let reads: Vec<&Path> = [root.as_path()].into_iter().chain(more.iter().copied()).collect();
        let roots = Roots::only(&reads, &[&root.join("out"), &root.join("Pictures")]);
        let server = Server::new(roots, root.join("out"), decoder);
        let (a, b) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            if let Ok(s) = server.serve(a).await {
                let _ = s.waiting().await;
            }
        });
        let client = ().serve(b).await.unwrap();
        Self { root, client }
    }

    async fn call(&self, tool: &str, args: Value) -> CallToolResult {
        let Value::Object(args) = args else { panic!("arguments must be an object") };
        self.client.call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(args)).await.unwrap()
    }

    /// The structured result of a call that must succeed.
    async fn ok(&self, tool: &str, args: Value) -> (Value, usize) {
        let r = self.call(tool, args).await;
        let text = r.content.iter().find_map(|c| match c {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        });
        assert_ne!(r.is_error, Some(true), "{tool} failed: {text:?}");
        let images = r.content.iter().filter(|c| matches!(c, ContentBlock::Image(_))).count();
        (r.structured_content.expect("structured content"), images)
    }

    fn path(&self, rel: &str) -> String {
        self.root.join(rel).to_string_lossy().into_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn a_stack_goes_from_folder_to_files() {
    let f = Fixture::new("flow").await;
    let (open, _) = f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic"), "name": "synthetic" })).await;
    assert_eq!(open["stack"], "s1");
    assert_eq!(open["info"]["frames"], N);
    assert_eq!(open["frames"]["rows"].as_array().unwrap().len(), N);

    let (pv, images) =
        f.ok("preview", json!({ "stack": "s1", "variants": [{ "method": "d" }, { "method": "b", "radius": 4 }], "images": "best" })).await;
    assert_eq!(pv["rows"].as_array().unwrap().len(), 2);
    assert_eq!(images, 1);
    let best = pv["ranking"][0].as_str().unwrap().to_string();

    let (out, _) = f.ok("render", json!({ "stack": "s1", "variant": best })).await;
    assert_eq!(out["output"], "o1");
    let (cmp, images) = f.ok("compare", json!({ "outputs": ["o1"], "count": 1 })).await;
    assert_eq!(images, 1);
    assert!(cmp["regions"][0]["sharpest_frame"].is_number(), "{cmp}");
    let (ins, images) = f.ok("view", json!({ "output": "o1", "rect": { "x": 20, "y": 20, "w": 80, "h": 60 } })).await;
    assert_eq!(images, 1);
    assert!(ins["sharpest_frames"].as_array().is_some_and(|s| !s.is_empty()), "{ins}");

    let dir = f.path("Pictures/stackrr/test");
    let (ex, _) = f.ok("export", json!({ "output": "o1", "dir": dir, "name": "result" })).await;
    let written: Vec<String> = ex["written"].as_array().unwrap().iter().map(|w| w["path"].as_str().unwrap().to_string()).collect();
    assert!(written[0].ends_with("result.tif") && Path::new(&written[0]).exists(), "{ex}");
    let project = stackrr_app::project::Project::load(Path::new(&written[1])).unwrap();
    assert_eq!(project.sources.len(), N);
    assert_eq!(project.outputs[0].frames.len(), N);

    // a second export does not replace the first
    let again = f.call("export", json!({ "output": "o1", "dir": dir, "name": "result" })).await;
    assert_eq!(again.is_error, Some(true));
}

#[tokio::test]
async fn cards_and_other_folders_are_refused() {
    let f = Fixture::new("refuse").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    let card = f.call("export", json!({ "output": "o1", "dir": f.path("CARD/DCIM/100TEST") })).await;
    assert_eq!(card.is_error, Some(true));
    let outside = f.call("open_stack", json!({ "folder": std::env::temp_dir() })).await;
    assert_eq!(outside.is_error, Some(true));
    let unknown = f.call("render", json!({ "stack": "s9", "settings": { "method": "a" } })).await;
    assert_eq!(unknown.is_error, Some(true));
}

#[tokio::test]
async fn a_folder_is_sorted_into_groups() {
    let f = Fixture::new("card").await;
    let (scan, _) = f.ok("scan_folder", json!({ "path": f.path("Stacks") })).await;
    assert_eq!(scan["shots"], N);
    assert_eq!(scan["groups"], 1, "{scan}");
    let (files, _) = f.ok("file_info", json!({ "card": "c1", "group": "g1" })).await;
    assert_eq!(files["rows"].as_array().unwrap().len(), N);
    let (_, images) = f.ok("show_groups", json!({ "card": "c1" })).await;
    assert_eq!(images, 1);
    let (check, _) = f.ok("check_groups", json!({ "card": "c1" })).await;
    assert_eq!(check["rows"][0][0], "g1");
    let (open, _) = f.ok("open_stack", json!({ "card": "c1", "group": "g1" })).await;
    assert_eq!(open["info"]["frames"], N);
    let (meta, _) = f.ok("file_info", json!({ "card": "c1", "shots": [0], "full": true })).await;
    assert_eq!(meta["rows"].as_array().unwrap().len(), 1, "{meta}");
    assert!(meta["metadata"][0]["path"].as_str().is_some_and(|p| p.ends_with("f0.tif")), "{meta}");
    let (meta, _) = f.ok("file_info", json!({ "files": [f.path("Stacks/synthetic/f1.tif")] })).await;
    assert!(meta["metadata"][0]["path"].as_str().is_some_and(|p| p.ends_with("f1.tif")), "{meta}");
    let nine: Vec<String> = (0..9).map(|_| f.path("Stacks/synthetic/f0.tif")).collect();
    let many = f.call("file_info", json!({ "files": nine })).await;
    assert_eq!(many.is_error, Some(true));
}

/// A pipe named like a frame is left out of scans and folders and refused as a file: reading it
/// would wait for a writer forever.
#[cfg(unix)]
#[tokio::test]
async fn pipes_named_like_frames_never_block() {
    let f = Fixture::new("pipes").await;
    let pipe = f.root.join("Stacks").join("synthetic").join("f9.ORF");
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    let p = pipe.to_string_lossy().into_owned();
    for (tool, args) in [("view", json!({ "file": p })), ("file_info", json!({ "files": [p] }))] {
        assert_eq!(f.call(tool, args).await.is_error, Some(true), "{tool}");
    }
    let (scan, _) = f.ok("scan_folder", json!({ "path": f.path("Stacks") })).await;
    assert_eq!(scan["shots"], N, "{scan}");
    let (open, _) = f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    assert_eq!(open["info"]["frames"], N);
}

/// Links someone placed in a write folder are replaced or refused, never written through.
#[cfg(unix)]
#[tokio::test]
async fn writes_never_follow_planted_links() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new("links").await;
    let (pictures, outside) = (f.root.join("Pictures"), f.root.join("outside"));
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("victim.txt"), "victim").unwrap();
    // a temp file name, a project name that leads nowhere yet and a layers folder, all leading outside
    symlink(outside.join("victim.txt"), pictures.join(".n.md.partial")).unwrap();
    symlink(outside.join("new.stackrr"), pictures.join("x.stackrr")).unwrap();
    symlink(&outside, pictures.join("x_layers")).unwrap();
    f.ok("write_note", json!({ "dir": f.path("Pictures"), "name": "n.md", "markdown": "note" })).await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    f.ok("export", json!({ "output": "o1", "dir": f.path("Pictures"), "name": "x", "parts": ["project"], "overwrite": true })).await;
    let layers = f.call("export", json!({ "output": "o1", "dir": f.path("Pictures"), "name": "x", "parts": ["layers"], "overwrite": true })).await;
    assert_eq!(layers.is_error, Some(true));
    let left: Vec<_> = std::fs::read_dir(&outside).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, ["victim.txt"]);
    assert_eq!(std::fs::read_to_string(outside.join("victim.txt")).unwrap(), "victim");
    assert!(pictures.join("n.md").is_file() && pictures.join("x.stackrr").is_file());
}

#[tokio::test]
async fn brackets_are_archived_verified_and_never_replaced() {
    let f = Fixture::new("archive").await;
    f.ok("scan_folder", json!({ "path": f.path("Stacks") })).await;
    // an unchanged folder keeps its handle, a page of it costs no rescan
    let (rescan, _) = f.ok("scan_folder", json!({ "path": f.path("Stacks"), "page": 2 })).await;
    assert_eq!(rescan["card"], "c1");
    let dir = f.path("Pictures/stacks/2026/11");
    let (a, _) = f.ok("archive_group", json!({ "card": "c1", "group": "g1", "dir": dir, "name": "01-test", "notes": "## Notes\nA test." })).await;
    assert_eq!(a["copied"], N);
    let folder = std::path::PathBuf::from(&dir).join("01-test");
    for k in 0..N {
        let (src, dst) = (f.root.join("Stacks").join("synthetic").join(format!("f{k}.tif")), folder.join(format!("f{k}.tif")));
        assert_eq!(std::fs::read(src).unwrap(), std::fs::read(dst).unwrap());
    }
    let md = std::fs::read_to_string(folder.join("stack.md")).unwrap();
    assert!(md.starts_with("# 01-test") && md.contains("A test."), "{md}");
    assert!(!a["folder"].as_str().unwrap().ends_with('/'), "{}", a["folder"]);
    let project = stackrr_app::project::Project::load(&folder.join("01-test.stackrr")).unwrap();
    assert_eq!(project.sources.len(), N);
    // again: everything is there already
    let (again, _) = f.ok("archive_group", json!({ "card": "c1", "group": "g1", "dir": dir, "name": "01-test" })).await;
    assert_eq!((again["copied"].as_u64(), again["already_there"].as_u64()), (Some(0), Some(N as u64)));
    // corrected notes
    let (fixed, _) = f
        .ok("archive_group", json!({ "card": "c1", "group": "g1", "dir": dir, "name": "01-test", "notes": "- Fixed.", "replace_notes": true }))
        .await;
    assert_eq!(fixed["written"][0]["note"], "rewritten");
    let md = std::fs::read_to_string(folder.join("stack.md")).unwrap();
    assert!(md.contains("- Fixed.") && !md.contains("A test.") && md.contains("| Frames |"), "{md}");
    // what the archive holds, and which groups of the card are in it
    let (status, _) = f.ok("archive_status", json!({ "dir": dir, "card": "c1" })).await;
    assert_eq!(status["next_number"], "02");
    let folder0 = &status["folders"][0];
    assert_eq!(
        (folder0["folder"].as_str(), folder0["images"].as_u64(), folder0["stack_md"].as_bool(), folder0["project"].as_bool()),
        (Some("01-test"), Some(N as u64), Some(true), Some(true))
    );
    assert_eq!(status["card_in_archive"]["rows"][0], json!(["g1", N, N, ["01-test"]]));
    // the year above it holds month folders, not brackets
    let (year, _) = f.ok("archive_status", json!({ "dir": f.path("Pictures/stacks/2026") })).await;
    assert_eq!((year["folders"].as_array().map(Vec::len), &year["next_number"]), (Some(0), &Value::Null), "{year}");
    assert_eq!(year["folders_of_folders"], json!([{ "folder": "11", "folders": 1 }]));
    // from the top of a year/month layout the card's groups are found in their brackets
    let (top, _) = f.ok("archive_status", json!({ "dir": f.path("Pictures/stacks"), "card": "c1" })).await;
    assert_eq!(top["card_in_archive"]["rows"][0], json!(["g1", N, N, ["2026/11/01-test"]]), "{top}");
    // a folder made ahead keeps its number, a dated folder has none
    std::fs::create_dir_all(folder.with_file_name("03-later")).unwrap();
    std::fs::create_dir_all(folder.with_file_name("2026-11-30 walk")).unwrap();
    let (more, _) = f.ok("archive_status", json!({ "dir": dir })).await;
    assert_eq!(more["next_number"], "04", "{more}");
    let later = more["folders"].as_array().unwrap().iter().find(|x| x["folder"] == "03-later").cloned();
    assert_eq!(later.map(|x| x["empty"].clone()), Some(json!(true)), "{more}");
    // a different file of the same name is never replaced
    std::fs::write(folder.join("f0.tif"), b"other").unwrap();
    let clash = f.call("archive_group", json!({ "card": "c1", "group": "g1", "dir": dir, "name": "01-test" })).await;
    assert_eq!(clash.is_error, Some(true));
    assert_eq!(std::fs::read(folder.join("f0.tif")).unwrap(), b"other");
    let (_, _) = f.ok("write_note", json!({ "dir": dir, "name": "catalog.md", "markdown": "# November" })).await;
    let twice = f.call("write_note", json!({ "dir": dir, "name": "catalog.md", "markdown": "# again" })).await;
    assert_eq!(twice.is_error, Some(true));
    let bad = f.call("write_note", json!({ "dir": dir, "name": "script.sh", "markdown": "rm -rf" })).await;
    assert_eq!(bad.is_error, Some(true));
}

#[tokio::test]
async fn the_stack_used_longest_ago_is_closed() {
    let f = Fixture::new("evict").await;
    let folder = f.path("Stacks/synthetic");
    for _ in 0..2 {
        f.ok("open_stack", json!({ "folder": folder })).await;
    }
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    // s1 was used after s2, so the third stack closes s2 and keeps s1 with its output
    f.ok("open_stack", json!({ "folder": folder })).await;
    let closed = f.call("preview", json!({ "stack": "s2" })).await;
    assert_eq!(closed.is_error, Some(true));
    assert!(format!("{:?}", closed.content).contains("closed to save memory"), "{:?}", closed.content);
    f.ok("compare", json!({ "outputs": ["o1"], "count": 1 })).await;
}

#[tokio::test]
async fn writes_go_only_where_the_server_was_told() {
    let f = Fixture::new("writes").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    // readable, but not a write root
    let read_only = f.call("export", json!({ "output": "o1", "dir": f.path("Stacks/out") })).await;
    assert_eq!(read_only.is_error, Some(true));
    let hidden = f.call("write_note", json!({ "dir": f.path("Pictures/.claude"), "name": "CLAUDE.md", "markdown": "x" })).await;
    assert_eq!(hidden.is_error, Some(true));
    let escape = f.call("write_note", json!({ "dir": f.path("Pictures/new/../../Stacks"), "name": "a.md", "markdown": "x" })).await;
    assert_eq!(escape.is_error, Some(true));
    assert!(!f.root.join("Stacks").join("a.md").exists() && !f.root.join("Pictures").join("new").exists());
    // the default output folder is writable
    let (ex, _) = f.ok("export", json!({ "output": "o1" })).await;
    let out = stackrr_app::paths::canonicalize(&f.root.join("out")).unwrap();
    assert!(Path::new(ex["written"][0]["path"].as_str().unwrap()).starts_with(&out), "{ex}");
}

#[tokio::test]
async fn frames_from_a_card_are_copied_verified_on_export() {
    let f = Fixture::new("import").await;
    let card = f.root.join("CARD").join("DCIM").join("100TEST");
    for k in 0..N {
        std::fs::copy(f.root.join("Stacks").join("synthetic").join(format!("f{k}.tif")), card.join(format!("f{k}.tif"))).unwrap();
    }
    f.ok("open_stack", json!({ "folder": card })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    let dir = f.path("Pictures/stackrr/card");
    let (ex, _) = f.ok("export", json!({ "output": "o1", "dir": dir, "name": "first" })).await;
    assert_eq!(ex["sources_copied"], true);
    let sources = Path::new(&dir).join("sources");
    for k in 0..N {
        let name = format!("f{k}.tif");
        assert_eq!(std::fs::read(card.join(&name)).unwrap(), std::fs::read(sources.join(&name)).unwrap());
    }
    // a second export reuses the verified copies, a different file of the same name stops it
    f.ok("export", json!({ "output": "o1", "dir": dir, "name": "second" })).await;
    std::fs::write(sources.join("f0.tif"), b"other").unwrap();
    let clash = f.call("export", json!({ "output": "o1", "dir": dir, "name": "third" })).await;
    assert_eq!(clash.is_error, Some(true));
    assert_eq!(std::fs::read(sources.join("f0.tif")).unwrap(), b"other");
}

#[tokio::test]
async fn settings_and_order_reach_the_stack() {
    let f = Fixture::new("settings").await;
    let settings = json!({ "align": false, "auto_crop": false, "method": "a" });
    let (open, _) = f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic"), "order": "name", "reverse": true, "settings": settings })).await;
    let files: Vec<&str> = open["frames"]["rows"].as_array().unwrap().iter().map(|r| r[1].as_str().unwrap()).collect();
    assert_eq!(files, ["f3.tif", "f2.tif", "f1.tif", "f0.tif"]);
    assert_eq!(open["info"]["settings"], "A 8, not aligned, not cropped", "{open}");
    // variants start from the stack's settings, a variant can change them again
    let (pv, _) = f.ok("preview", json!({ "stack": "s1", "variants": [{ "method": "d" }, { "method": "c", "align": true }] })).await;
    assert_eq!(pv["rows"][0][1], "D 4, not aligned, not cropped", "{pv}");
    assert_eq!(pv["rows"][1][1], "C 4, not cropped", "{pv}");
    let (r, _) = f.ok("render", json!({ "stack": "s1", "settings": { "limits": { "rotation_deg": 3 } } })).await;
    assert_eq!(r["label"], "A 8, not aligned, not cropped", "{r}");
}

#[tokio::test]
async fn a_project_comes_back_with_its_outputs() {
    let f = Fixture::new("project").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic"), "settings": { "hot_pixels": false } })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "d" }, "exclude": [3] })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "b" } })).await;
    let dir = f.path("Pictures/project");
    let (ex, _) = f.ok("export", json!({ "output": "o1", "dir": dir, "name": "bee", "parts": ["project"] })).await;
    assert_eq!(ex["written"].as_array().unwrap().len(), 1, "{ex}");
    let (open, _) = f.ok("open_stack", json!({ "project": format!("{dir}/bee.stackrr") })).await;
    assert_eq!(open["name"], "bee");
    // the project keeps the settings of the output it was exported from
    assert_eq!(open["info"]["settings"], "D 4, hot pixels kept", "{open}");
    let outs = open["project"]["outputs"].as_array().unwrap();
    assert_eq!(outs.len(), 2, "{open}");
    assert_eq!((outs[0]["label"].as_str(), outs[0]["frames"].as_u64()), (Some("D 4, hot pixels kept"), Some(N as u64 - 1)));
    assert_eq!(open["project"]["unchecked_frames"], json!([3]));
    // the outputs are ready to look at and export again
    let o = outs[1]["output"].as_str().unwrap();
    f.ok("view", json!({ "output": o })).await;
    let ordered = f.call("open_stack", json!({ "project": format!("{dir}/bee.stackrr"), "order": "time" })).await;
    assert_eq!(ordered.is_error, Some(true));
}

#[tokio::test]
async fn every_part_of_an_output_can_be_written() {
    let f = Fixture::new("parts").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "b" } })).await;
    let dir = f.path("Pictures/parts");
    let parts = json!(["image", "depth", "transforms", "layers", "animation", "model"]);
    let (ex, _) = f.ok("export", json!({ "output": "o1", "dir": dir, "name": "fly", "format": "png16", "parts": parts })).await;
    let names: Vec<String> = ex["written"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| Path::new(w["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["fly.png", "fly_depth.tif", "fly_transforms.json", "fly_layers", "fly_animation.webp", "fly_3d.glb"], "{ex}");
    assert_eq!(ex["written"][3]["files"], N, "{ex}");
    assert_eq!(&std::fs::read(ex["written"][5]["path"].as_str().unwrap()).unwrap()[..4], b"glTF");
    let model = json!({ "output": "o1", "dir": dir, "name": "fly", "parts": ["model"], "model_depth": 150, "overwrite": true });
    assert_eq!(f.call("export", model).await.is_error, Some(true));
    let model = json!({ "output": "o1", "dir": dir, "name": "fly", "parts": ["model"], "model_depth": 50, "model_near": "last", "overwrite": true });
    f.ok("export", model).await;
    let video = json!({ "output": "o1", "dir": dir, "name": "fly", "parts": ["animation"], "animation_format": "mp4", "animation_aligned": false });
    let (ex, _) = f.ok("export", video).await;
    let mp4 = ex["written"][0]["path"].as_str().unwrap().to_string();
    assert!(mp4.ends_with("fly_animation.mp4"), "{ex}");
    assert_eq!(&std::fs::read(&mp4).unwrap()[4..8], b"ftyp");
    let escape = f.call("export", json!({ "output": "o1", "dir": dir, "name": "../../Stacks/x" })).await;
    assert_eq!(escape.is_error, Some(true));
}

#[tokio::test]
async fn files_outputs_and_frames_can_be_viewed() {
    let f = Fixture::new("view").await;
    let file = f.path("Stacks/synthetic/f2.tif");
    let (whole, images) = f.ok("view", json!({ "file": file, "side": 128 })).await;
    assert_eq!((images, whole["size"].clone()), (1, json!([W, H])), "{whole}");
    let (part, _) = f.ok("view", json!({ "file": file, "rect": { "x": 200, "y": 150, "w": 100, "h": 100 } })).await;
    // clipped to the image
    assert_eq!(part["rect"], json!({ "x": 200, "y": 150, "w": W - 200, "h": H - 150 }), "{part}");
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    let (out, _) = f.ok("view", json!({ "output": "o1" })).await;
    assert!(out["canvas_rect"]["w"].as_i64().is_some_and(|w| w > 0), "{out}");
    let (frame, images) = f.ok("view", json!({ "output": "o1", "frame": 1, "rect": { "x": 64, "y": 40, "w": 64, "h": 40 } })).await;
    assert_eq!((images, frame["file"].as_str()), (1, Some("f1.tif")), "{frame}");
    let (whole_frame, _) = f.ok("view", json!({ "output": "o1", "frame": 0 })).await;
    assert_eq!(whole_frame["frame"], 0);
    let missing = f.call("view", json!({ "output": "o1", "frame": 9 })).await;
    assert_eq!(missing.is_error, Some(true));
}

#[test]
fn deep_stacks_get_smaller_previews() {
    assert_eq!(crate::ops::preview_side(30), 1800);
    assert_eq!(crate::ops::preview_side(270), 1800);
    let side = crate::ops::preview_side(500);
    assert!((1300..1360).contains(&side), "{side}");
    assert_eq!(crate::ops::preview_side(100_000), 800);
}

#[tokio::test]
async fn workflows_come_as_prompts() {
    use rmcp::model::GetPromptRequestParams;
    let f = Fixture::new("prompts").await;
    let list = f.client.list_all_prompts().await.unwrap();
    let names: Vec<&str> = list.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    for name in ["sort_card", "stack_card", "archive_card"] {
        assert!(names.contains(&name), "{names:?}");
    }
    let mut args = serde_json::Map::new();
    args.insert("path".into(), json!("/Volumes/CARD"));
    args.insert("archive".into(), json!("/Volumes/nas/stacks"));
    let p = f.client.get_prompt(GetPromptRequestParams::new("archive_card").with_arguments(args)).await.unwrap();
    let text = format!("{:?}", p.messages);
    assert!(text.contains("/Volumes/CARD") && text.contains("NN-short-description"), "{text}");
}

#[tokio::test]
async fn brushes_paint_from_frames_and_come_back_with_projects() {
    let f = Fixture::new("retouch").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    // band 2 is sharp only in frame 2: painting frame 0 there loses the detail, frame 2 brings it back
    let rect = json!([{ "shape": "rect", "x": 140, "y": 60, "w": 40, "h": 40 }]);
    let r50 = |v: &Value, when: &str| v["scores"][when][0].as_f64().unwrap();
    let (lost, images) = f.ok("retouch", json!({ "output": "o1", "action": "copy", "frame": 0, "shapes": rect })).await;
    assert_eq!(images, 1);
    assert!(r50(&lost, "after") < r50(&lost, "before") - 0.3, "{lost}");
    let (back, _) = f.ok("retouch", json!({ "output": "o1", "action": "copy", "frame": 2, "shapes": rect, "hardness": 100 })).await;
    assert!(r50(&back, "after") > r50(&back, "before") + 0.3, "{back}");
    assert_eq!(back["strokes"], 2);
    let (undone, _) = f.ok("retouch", json!({ "output": "o1", "action": "undo" })).await;
    assert_eq!((undone["strokes"].as_u64(), undone["can_redo"].as_bool()), (Some(1), Some(true)));
    let (redone, _) = f.ok("retouch", json!({ "output": "o1", "action": "redo" })).await;
    assert_eq!(redone["strokes"], 2);
    // a frame outside the output, a clone without offset
    assert_eq!(f.call("retouch", json!({ "output": "o1", "action": "copy", "frame": 9, "shapes": rect })).await.is_error, Some(true));
    assert_eq!(f.call("retouch", json!({ "output": "o1", "action": "clone", "shapes": rect })).await.is_error, Some(true));
    // the strokes travel with the project and are painted again when it opens
    let dir = f.path("Pictures/retouch");
    f.ok("export", json!({ "output": "o1", "dir": dir, "name": "painted", "parts": ["image", "project"] })).await;
    let (open, _) = f.ok("open_stack", json!({ "project": format!("{dir}/painted.stackrr") })).await;
    assert_eq!(open["project"]["outputs"][0]["strokes"], 2, "{open}");
    let reopened = open["project"]["outputs"][0]["output"].as_str().unwrap().to_string();
    let (same, _) = f.ok("view", json!({ "output": reopened, "rect": { "x": 140, "y": 60, "w": 40, "h": 40 } })).await;
    let (orig, _) = f.ok("view", json!({ "output": "o1", "rect": { "x": 140, "y": 60, "w": 40, "h": 40 } })).await;
    assert_eq!(same["scores"], orig["scores"], "replayed strokes give the same pixels");
    let (cleared, _) = f.ok("retouch", json!({ "output": "o1", "action": "clear" })).await;
    assert_eq!((cleared["strokes"].as_u64(), cleared["can_undo"].as_bool()), (Some(0), Some(false)));
}

/// Shapes that cannot be painted are refused before anything is painted, and the stack keeps working.
#[tokio::test]
async fn unpaintable_shapes_are_refused() {
    let f = Fixture::new("shapes").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    let circle = json!({ "shape": "circle", "x": 150, "y": 80, "r": 10 });
    let refused = [
        json!([{ "shape": "line", "points": [], "r": 5 }, circle]),
        json!([{ "shape": "polygon", "points": [[100, 80], [200, 80]] }, circle]),
        json!([{ "shape": "line", "points": [[150, 80], [1e30, 80]], "r": 5 }]),
        json!([{ "shape": "line", "points": [[150, 80], [1e300, 80]], "r": 5 }]),
        json!([{ "shape": "circle", "x": 150, "y": 80, "r": 1e30 }]),
        json!([{ "shape": "polygon", "points": [[0, 0], [1e9, 0], [1e9, 1e9]], "r": 1 }]),
    ];
    for shapes in refused {
        let r = f.call("retouch", json!({ "output": "o1", "action": "clone", "offset": [5, 5], "shapes": shapes })).await;
        assert_eq!(r.is_error, Some(true), "{shapes}");
    }
    let (painted, _) = f.ok("retouch", json!({ "output": "o1", "action": "clone", "offset": [5, 5], "shapes": [circle] })).await;
    assert_eq!(painted["strokes"], 1);
}

/// A stack or output whose job panicked is refused with what to do, never with a second panic.
#[test]
fn poisoned_handles_are_refused() {
    let m = std::sync::Arc::new(std::sync::Mutex::new(0));
    let held = m.clone();
    let _ = std::thread::spawn(move || {
        let _g = held.lock().unwrap();
        panic!("a job fails while it holds the lock");
    })
    .join();
    let err = crate::locked(&m).unwrap_err().to_string();
    assert!(err.contains("close_stack"), "{err}");
}

/// A tool call that panics outside its job is answered with an error, and the server goes on.
#[tokio::test]
async fn a_panic_in_a_handler_is_answered() {
    let root = std::env::temp_dir().join(format!("stackrr-mcp-panic-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let server = Server::new(Roots::only(&[&root], &[&root]), root.clone(), Decoder::default());
    // every handler that uses the workspace panics on its poisoned lock
    let ws = server.state.ws.clone();
    let _ = std::thread::spawn(move || {
        let _g = ws.lock().unwrap();
        panic!("a handler fails while it holds the workspace");
    })
    .join();
    let (a, b) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        if let Ok(s) = server.serve(a).await {
            let _ = s.waiting().await;
        }
    });
    let client = ().serve(b).await.unwrap();
    let call = |tool: &'static str, args: Value| {
        let request = CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone());
        tokio::time::timeout(std::time::Duration::from_secs(10), client.call_tool(request))
    };
    let panicked = call("close_stack", json!({ "stack": "s1" })).await;
    let after = call("write_note", json!({ "dir": root, "name": "note.md", "markdown": "still here" })).await;
    std::fs::remove_dir_all(&root).unwrap();
    let err = panicked.expect("the panic left the call without an answer").unwrap_err();
    assert!(matches!(&err, rmcp::ServiceError::McpError(e) if e.code == rmcp::model::ErrorCode::INTERNAL_ERROR), "{err:?}");
    assert_ne!(after.expect("no answer after the panic").unwrap().is_error, Some(true));
}

#[tokio::test]
async fn suggestions_find_lost_detail_and_paint_it_back() {
    let f = Fixture::new("suggest").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    // band 1 is sharp only in frame 1: frame 0 painted there loses the detail
    let damage = json!([{ "shape": "rect", "x": 72, "y": 40, "w": 48, "h": 100 }]);
    f.ok("retouch", json!({ "output": "o1", "action": "copy", "frame": 0, "shapes": damage })).await;
    let (s, images) = f.ok("suggest_retouch", json!({ "output": "o1", "halo": false })).await;
    assert_eq!(images, 1);
    let rows = s["suggestions"].as_array().unwrap();
    let fix = rows.iter().find(|r| r["frame"] == 1).unwrap_or_else(|| panic!("no stroke from frame 1: {s}"));
    assert_eq!(fix["kind"], "lost detail");
    // the place holds the damage
    let (x, w) = (fix["x"].as_i64().unwrap(), fix["w"].as_i64().unwrap());
    assert!(x <= 80 && x + w >= 112, "{fix}");
    let n = fix["n"].as_u64().unwrap();
    let (after, before) = (fix["lost_pct_after"].as_f64().unwrap(), fix["lost_pct_before"].as_f64().unwrap());
    assert!(before > 10.0 && after < before / 3.0, "the estimate brings the detail back: {fix}");
    let action = fix["apply"]["action"].as_str().unwrap();
    let (painted, _) = f.ok("retouch", json!({ "output": "o1", "action": action, "suggestion": n })).await;
    let r50 = |when: &str| painted["scores"][when][0].as_f64().unwrap();
    assert!(r50("after") > r50("before") + 0.1, "{painted}");
    assert_eq!(painted["strokes"], 2);
    // a suggestion goes with its own action, without frame or shapes, and must exist
    assert_eq!(f.call("retouch", json!({ "output": "o1", "action": "erase", "suggestion": n })).await.is_error, Some(true));
    let clone = f.call("retouch", json!({ "output": "o1", "action": "clone", "suggestion": n })).await;
    assert!(format!("{:?}", clone.content).contains("is painted with action"), "{:?}", clone.content);
    assert_eq!(f.call("retouch", json!({ "output": "o1", "action": action, "suggestion": n, "frame": 1 })).await.is_error, Some(true));
    assert_eq!(f.call("retouch", json!({ "output": "o1", "action": action, "suggestion": 99 })).await.is_error, Some(true));
    // halos: the reference renders once and is kept, and it has nothing to compare with itself
    let (h, _) = f.ok("suggest_retouch", json!({ "output": "o1", "lost": false })).await;
    assert!(h["suggestions"].is_array(), "{h}");
    let (reference, _) = f.ok("view", json!({ "output": "o2" })).await;
    assert!(reference["label"].as_str().is_some_and(|l| l.starts_with("C 4 halo")), "{reference}");
    f.ok("suggest_retouch", json!({ "output": "o1", "lost": false })).await;
    assert_eq!(f.call("view", json!({ "output": "o3" })).await.is_error, Some(true));
    assert_eq!(f.call("suggest_retouch", json!({ "output": "o2", "lost": false })).await.is_error, Some(true));
    assert_eq!(f.call("suggest_retouch", json!({ "output": "o1", "reference": "o1" })).await.is_error, Some(true));
}

#[tokio::test]
async fn the_detail_brush_brings_back_detail_and_replays() {
    let f = Fixture::new("detail").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    // band 1 is sharp only in frame 1: the flat frame 0 painted there loses it
    let rect = json!([{ "shape": "rect", "x": 72, "y": 50, "w": 48, "h": 80 }]);
    f.ok("retouch", json!({ "output": "o1", "action": "copy", "frame": 0, "shapes": rect })).await;
    let region = json!({ "x": 80, "y": 60, "w": 32, "h": 60 });
    let (back, images) = f.ok("retouch", json!({ "output": "o1", "action": "detail", "frame": 1, "shapes": rect, "hardness": 100 })).await;
    assert_eq!(images, 1);
    let r50 = |v: &Value, when: &str| v["scores"][when][0].as_f64().unwrap();
    assert!(r50(&back, "after") > r50(&back, "before") + 0.3, "{back}");
    assert_eq!(back["strokes"], 2);
    let (painted, _) = f.ok("view", json!({ "output": "o1", "rect": region })).await;
    // the stroke goes into the project as a detail stroke and is painted again
    let dir = f.path("Pictures/detail");
    f.ok("export", json!({ "output": "o1", "dir": dir, "name": "detail", "parts": ["project"] })).await;
    let (open, _) = f.ok("open_stack", json!({ "project": format!("{dir}/detail.stackrr") })).await;
    let reopened = open["project"]["outputs"][0]["output"].as_str().unwrap().to_string();
    let (again, _) = f.ok("view", json!({ "output": reopened, "rect": region })).await;
    assert_eq!(again["scores"], painted["scores"]);
}

#[tokio::test]
async fn keep_tone_copy_brings_back_detail_and_replays() {
    let f = Fixture::new("keep-tone").await;
    f.ok("open_stack", json!({ "folder": f.path("Stacks/synthetic") })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    // band 2 is sharp only in frame 2: frame 0 painted there loses it, frame 2 with keep tone brings it back
    let rect = json!([{ "shape": "rect", "x": 140, "y": 60, "w": 40, "h": 40 }]);
    f.ok("retouch", json!({ "output": "o1", "action": "copy", "frame": 0, "shapes": rect })).await;
    let (back, _) =
        f.ok("retouch", json!({ "output": "o1", "action": "copy", "frame": 2, "shapes": rect, "hardness": 100, "keep_tone": true })).await;
    let r50 = |v: &Value, when: &str| v["scores"][when][0].as_f64().unwrap();
    assert!(r50(&back, "after") > r50(&back, "before") + 0.3, "{back}");
    let alone = f.call("retouch", json!({ "output": "o1", "action": "copy", "frame": 2, "shapes": rect, "clear_glows": true })).await;
    assert_eq!(alone.is_error, Some(true), "clear_glows needs keep_tone");
    let glows = json!({ "output": "o1", "action": "copy", "frame": 2, "shapes": rect, "keep_tone": true, "clear_glows": true });
    f.ok("retouch", glows).await;
    let region = json!({ "x": 140, "y": 60, "w": 40, "h": 40 });
    let (painted, _) = f.ok("view", json!({ "output": "o1", "rect": region })).await;
    let dir = f.path("Pictures/keep-tone");
    f.ok("export", json!({ "output": "o1", "dir": dir, "name": "kept", "parts": ["project"] })).await;
    let project = std::fs::read_to_string(format!("{dir}/kept.stackrr")).unwrap();
    assert!(project.contains("\"keep_tone\": true"), "the flag is stored with the stroke");
    assert!(project.contains("\"clear_glows\": true"));
    let (open, _) = f.ok("open_stack", json!({ "project": format!("{dir}/kept.stackrr") })).await;
    let reopened = open["project"]["outputs"][0]["output"].as_str().unwrap().to_string();
    let (again, _) = f.ok("view", json!({ "output": reopened, "rect": region })).await;
    assert_eq!(again["scores"], painted["scores"]);
}

#[tokio::test]
async fn strokes_no_project_holds_keep_their_stack_open() {
    let f = Fixture::new("unsaved").await;
    let folder = f.path("Stacks/synthetic");
    let rect = json!([{ "shape": "rect", "x": 140, "y": 60, "w": 40, "h": 40 }]);
    f.ok("open_stack", json!({ "folder": folder })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    f.ok("retouch", json!({ "output": "o1", "action": "copy", "frame": 0, "shapes": rect })).await;
    // painted and not saved: closing would lose the strokes
    let refused = f.call("close_stack", json!({ "stack": "s1" })).await;
    assert_eq!(refused.is_error, Some(true));
    let dir = f.path("Pictures/unsaved");
    f.ok("export", json!({ "output": "o1", "dir": dir, "name": "one", "parts": ["project"] })).await;
    let (closed, _) = f.ok("close_stack", json!({ "stack": "s1" })).await;
    assert_eq!(closed["outputs_closed"], json!(["o1"]));
    let gone = f.call("view", json!({ "output": "o1" })).await;
    assert!(format!("{:?}", gone.content).contains("one.stackrr"), "{:?}", gone.content);
    // three stacks with unsaved strokes stay open, a fourth is refused before it loads
    for k in 2..5 {
        let (s, _) = f.ok("open_stack", json!({ "folder": folder })).await;
        assert_eq!(s["stack"], format!("s{k}"));
        let (o, _) = f.ok("render", json!({ "stack": s["stack"], "settings": { "method": "a" } })).await;
        f.ok("retouch", json!({ "output": o["output"], "action": "copy", "frame": 0, "shapes": rect })).await;
    }
    let full = f.call("open_stack", json!({ "folder": folder })).await;
    assert_eq!(full.is_error, Some(true));
    assert!(format!("{:?}", full.content).contains("close_stack"), "{:?}", full.content);
    f.ok("close_stack", json!({ "stack": "s2", "discard": true })).await;
    // a project's outputs come back saved: its stack may close
    let (back, _) = f.ok("open_stack", json!({ "project": format!("{dir}/one.stackrr") })).await;
    assert_eq!(back["project"]["outputs"][0]["strokes"], 1, "{back}");
    f.ok("close_stack", json!({ "stack": back["stack"] })).await;
}

#[tokio::test]
async fn a_project_with_missing_frames_says_why() {
    // the server reads below /Volumes on macOS, so a card that is not there is looked up and missing
    #[cfg(target_os = "macos")]
    let f = Fixture::reading("missing", &[Path::new("/Volumes")]).await;
    #[cfg(not(target_os = "macos"))]
    let f = Fixture::new("missing").await;
    let copy = f.root.join("Pictures").join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    for k in 0..N {
        std::fs::copy(f.root.join("Stacks").join("synthetic").join(format!("f{k}.tif")), copy.join(format!("f{k}.tif"))).unwrap();
    }
    f.ok("open_stack", json!({ "folder": copy })).await;
    f.ok("render", json!({ "stack": "s1", "settings": { "method": "a" } })).await;
    let dir = f.path("Pictures/p");
    f.ok("export", json!({ "output": "o1", "dir": dir, "name": "p", "parts": ["project"] })).await;
    std::fs::remove_file(copy.join("f2.tif")).unwrap();
    let r = f.call("open_stack", json!({ "project": format!("{dir}/p.stackrr") })).await;
    let text = format!("{:?}", r.content);
    assert_eq!(r.is_error, Some(true));
    assert!(text.contains("1 of the 4 source images of this project were not found") && text.contains("f2.tif"), "{text}");
    assert!(text.contains("another computer"), "{text}");
    // a project saved on a Mac with its frames on a card that is not there: the same answer
    #[cfg(any(windows, target_os = "macos"))]
    {
        use stackrr_app::project::{Project, ProjectSource};
        let mac = std::path::PathBuf::from(f.path("Pictures/mac"));
        std::fs::create_dir_all(&mac).unwrap();
        let sources = vec![ProjectSource { path: "/Volumes/NO CARD/DCIM/100OMSYS/P1.ORF".into(), enabled: true }];
        let project = Project::of(sources, stackrr_app::settings::StackSettings::default(), Vec::new());
        std::fs::write(mac.join("mac.stackrr"), serde_json::to_string(&project).unwrap()).unwrap();
        let r = f.call("open_stack", json!({ "project": mac.join("mac.stackrr") })).await;
        let text = format!("{:?}", r.content);
        assert!(text.contains("None of the 1 source images") && text.contains("/Volumes/NO CARD"), "{text}");
    }
}

/// Standard deviation of each of the `N` focus bands of an image of the synthetic stack: high
/// where the band's checkers made it into the result.
fn band_contrast(img: &Image) -> Vec<f32> {
    (0..N)
        .map(|k| {
            let v: Vec<f32> =
                (H / 4..3 * H / 4).flat_map(|y| (k * W / N + 4..(k + 1) * W / N - 4).map(move |x| (x, y))).map(|(x, y)| img.px(x, y)[1]).collect();
            let mean = v.iter().sum::<f32>() / v.len() as f32;
            (v.iter().map(|a| (a - mean) * (a - mean)).sum::<f32>() / v.len() as f32).sqrt()
        })
        .collect()
}

/// Phone files: linear DNGs (Apple ProRAW) and HEIC stack as images, without DNG output, and
/// linear DNGs don't mix with mosaic raws.
#[tokio::test]
async fn phone_files_stack_as_images() {
    use stackrr_raw::testraw;
    let f = Fixture::new("phones").await;
    let dirs = ["linear", "heic", "mixed"].map(|d| f.root.join("Stacks").join(d));
    for d in &dirs {
        std::fs::create_dir_all(d).unwrap();
    }
    for k in 0..N {
        let img = frame(k);
        // sensor values of the frame's linear light
        let data = img.data.chunks(3).flat_map(|p| (0..3).map(move |c| testraw::sample(p[c].powf(2.2), c))).collect();
        testraw::write_dng(&dirs[0].join(format!("f{k}.dng")), &testraw::linear(W, H, data));
        let rgba = img.data.chunks(3).flat_map(|p| [p[0], p[1], p[2], 1.0].map(|v| (v * 255.0).round() as u16)).collect();
        let picture = heifer::Image::new(W as u32, H as u32, 8, false, rgba);
        let bytes = heifer::encode_with_metadata(&picture, &heifer::Metadata::new(), &heifer::EncodeOptions::new().with_quality(95)).unwrap();
        std::fs::write(dirs[1].join(format!("f{k}.heic")), bytes).unwrap();
    }
    for (k, (dir, stack, output)) in [(&dirs[0], "s1", "o1"), (&dirs[1], "s2", "o2")].into_iter().enumerate() {
        let (open, _) = f.ok("open_stack", json!({ "folder": dir })).await;
        assert_eq!((open["info"]["raw"].clone(), open["info"]["canvas"].clone()), (json!(false), json!([W, H])), "{open}");
        f.ok("render", json!({ "stack": stack, "settings": { "method": "b" } })).await;
        let out = f.path("out");
        let (ex, _) = f.ok("export", json!({ "output": output, "dir": out, "name": format!("r{k}") })).await;
        let tif = ex["written"][0]["path"].as_str().unwrap().to_string();
        let result = stackrr_io::load_frame(Path::new(&tif)).unwrap().image;
        let contrast = band_contrast(&result);
        assert!(contrast.iter().all(|&c| c > 0.15), "{tif}: {contrast:?}");
        let dng = f.call("export", json!({ "output": output, "dir": out, "name": format!("d{k}"), "format": "dng" })).await;
        assert_eq!(dng.is_error, Some(true));
    }
    std::fs::copy(dirs[0].join("f0.dng"), dirs[2].join("f0.dng")).unwrap();
    testraw::write_dng(&dirs[2].join("f1.dng"), &testraw::bayer(W, H, vec![4000; W * H]));
    let mixed = f.call("open_stack", json!({ "folder": dirs[2] })).await;
    let text = format!("{:?}", mixed.content);
    assert!(mixed.is_error == Some(true) && text.contains("can't be mixed"), "{text}");
}

/// Adobe DNG Converter is a choice of who starts the server: without its option nothing is
/// converted, and no tool can turn it on. A project of such raws says why it doesn't open.
#[tokio::test]
async fn only_the_server_options_turn_the_converter_on() {
    use stackrr_raw::testraw;
    let lab = testraw::temp_dir("mcp-adobe");
    let on = Fixture::decoding("adobe-on", &[], Decoder::with_adobe(Some(testraw::fake_converter(&lab)))).await;
    let off = Fixture::reading("adobe-off", &[&on.root]).await;
    let gone = Fixture::decoding("adobe-gone", &[&on.root], Decoder::with_adobe(Some(lab.join("gone")))).await;
    let stack = on.root.join("Stacks").join("he");
    std::fs::create_dir_all(&stack).unwrap();
    for k in 0..N {
        let img = frame(k);
        let v = |x: usize, y: usize| (img.data[(y * W + x) * 3].powf(2.2), y % 2 + x % 2);
        let data = (0..W * H).map(|i| v(i % W, i / W)).map(|(v, c)| testraw::sample(v, c)).collect();
        testraw::high_efficiency(&stack.join(format!("DSC_{k}.NEF")), "convert", &testraw::bayer(W, H, data));
    }
    let refused = |r: CallToolResult, why: &str| {
        let text = format!("{:?}", r.content);
        assert!(r.is_error == Some(true) && text.contains("DSC_") && text.contains(why), "{text}");
    };

    let folder = json!({ "folder": on.path("Stacks/he") });
    refused(off.call("open_stack", folder.clone()).await, "High Efficiency compression isn't supported");
    refused(gone.call("open_stack", folder.clone()).await, "Adobe DNG Converter wasn't found");
    let tools = serde_json::to_string(&off.client.list_all_tools().await.unwrap()).unwrap().to_lowercase();
    assert!(tools.contains("open_stack") && !tools.contains("adobe") && !tools.contains("converter"));
    assert!(testraw::converter_runs(&lab).is_empty());

    on.ok("open_stack", folder).await;
    on.ok("render", json!({ "stack": "s1", "settings": { "method": "b" } })).await;
    let dir = on.path("Pictures/he");
    on.ok("export", json!({ "output": "o1", "dir": dir, "name": "he", "parts": ["image", "project"] })).await;
    assert_eq!(testraw::converter_runs(&lab), ["DSC_0.NEF DSC_1.NEF DSC_2.NEF DSC_3.NEF"]);
    let project = PathBuf::from(format!("{dir}/he.stackrr"));
    let bytes = std::fs::read(&project).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("DSC_0.NEF") && !String::from_utf8_lossy(&bytes).contains("stackrr-dng"));

    refused(off.call("open_stack", json!({ "project": project })).await, "High Efficiency compression isn't supported");
    refused(gone.call("open_stack", json!({ "project": project })).await, "Adobe DNG Converter wasn't found");
    assert_eq!(std::fs::read(&project).unwrap(), bytes);
    let (open, _) = on.ok("open_stack", json!({ "project": project })).await;
    assert_eq!(open["project"]["outputs"].as_array().unwrap().len(), 1);
    assert_eq!((testraw::converter_runs(&lab).len(), std::fs::read_dir(&stack).unwrap().count()), (1, N));
    let _ = std::fs::remove_dir_all(&lab);
}
