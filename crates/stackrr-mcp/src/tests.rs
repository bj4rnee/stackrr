//! The server through a real MCP client over an in-memory pipe: a synthetic stack from folder to
//! files, and the refusals that keep cards and other folders safe.

use crate::Server;
use crate::paths::Roots;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use stackrr_core::Image;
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
        let root = std::env::temp_dir().join(format!("stackrr-mcp-{name}-{}", std::process::id()));
        let stack = root.join("Stacks").join("synthetic");
        std::fs::create_dir_all(&stack).unwrap();
        std::fs::create_dir_all(root.join("CARD").join("DCIM").join("100TEST")).unwrap();
        for k in 0..N {
            let opts = stackrr_io::SaveOptions { bits: 16, ..Default::default() };
            stackrr_io::save_image(&frame(k), &stack.join(format!("f{k}.tif")), &opts).unwrap();
        }
        let roots = Roots::only(&[&root]);
        let server = Server::new(roots, root.join("out"));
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
    let (ins, images) = f.ok("inspect", json!({ "output": "o1", "rect": { "x": 20, "y": 20, "w": 80, "h": 60 } })).await;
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
    let (files, _) = f.ok("card_files", json!({ "card": "c1", "group": "g1" })).await;
    assert_eq!(files["rows"].as_array().unwrap().len(), N);
    let (_, images) = f.ok("show_groups", json!({ "card": "c1" })).await;
    assert_eq!(images, 1);
    let (check, _) = f.ok("check_groups", json!({ "card": "c1" })).await;
    assert_eq!(check["rows"][0][0], "g1");
    let (open, _) = f.ok("open_stack", json!({ "card": "c1", "group": "g1" })).await;
    assert_eq!(open["info"]["frames"], N);
    let (meta, _) = f.ok("file_metadata", json!({ "card": "c1", "shots": [0] })).await;
    assert!(meta["files"][0]["path"].as_str().is_some_and(|p| p.ends_with("f0.tif")), "{meta}");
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
