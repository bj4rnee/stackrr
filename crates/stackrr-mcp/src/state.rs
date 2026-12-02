//! The server's workspace: open stacks, scored preview variants and full-resolution outputs, behind
//! short handles (`s1`, `v3`, `o2`) that tools pass around.

use stackrr_app::card::Card;
use stackrr_app::output::Output;
use stackrr_app::settings::StackSettings;
use stackrr_app::stack::{PreviewOut, Stack};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Variants that keep their preview image, per stack. Older ones keep their scores only.
const PREVIEWS_KEPT: usize = 12;
/// Full-resolution outputs kept in memory. Older ones are dropped and render again.
const OUTPUTS_KEPT: usize = 6;

pub struct StackEntry {
    pub id: String,
    pub name: String,
    pub stack: Arc<Mutex<Stack>>,
}

pub struct Variant {
    pub id: String,
    pub stack: String,
    pub settings: StackSettings,
    pub frames: Vec<usize>,
    pub score: f32,
    pub preview: Option<Arc<PreviewOut>>,
}

pub struct OutputEntry {
    pub id: String,
    pub stack: String,
    pub output: Arc<Mutex<Output>>,
    pub seconds: f64,
    pub exported: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Workspace {
    /// With how they were grouped: shortest bracket and the camera's hints.
    pub cards: Vec<(String, Arc<Card>, (usize, bool))>,
    /// Handles made so far, per kind.
    counters: std::collections::HashMap<&'static str, usize>,
    pub stacks: Vec<StackEntry>,
    pub variants: Vec<Variant>,
    pub outputs: VecDeque<OutputEntry>,
}

impl Workspace {
    fn next(&mut self, prefix: &'static str) -> String {
        let n = self.counters.entry(prefix).or_insert(0);
        *n += 1;
        format!("{prefix}{n}")
    }

    pub fn add_card(&mut self, card: Card, grouped: (usize, bool)) -> String {
        let id = self.next("c");
        self.cards.push((id.clone(), Arc::new(card), grouped));
        id
    }

    /// The latest scan of `root` grouped the same way.
    pub fn scanned(&self, root: &std::path::Path, grouped: (usize, bool)) -> Option<(String, Arc<Card>)> {
        self.cards.iter().rev().find(|(_, c, g)| c.root == root && *g == grouped).map(|(id, c, _)| (id.clone(), c.clone()))
    }

    pub fn card(&self, id: &str) -> Result<Arc<Card>, String> {
        self.cards.iter().find(|(c, ..)| c == id).map(|(_, c, _)| c.clone()).ok_or_else(|| format!("no card {id}, scan_folder returns the handle"))
    }

    pub fn add_stack(&mut self, name: String, stack: Stack) -> String {
        let id = self.next("s");
        self.stacks.push(StackEntry { id: id.clone(), name, stack: Arc::new(Mutex::new(stack)) });
        id
    }

    pub fn stack(&self, id: &str) -> Result<&StackEntry, String> {
        self.stacks.iter().find(|s| s.id == id).ok_or_else(|| format!("no stack {id}, open_stack returns the handle"))
    }

    pub fn add_variant(&mut self, stack: &str, preview: PreviewOut, score: f32) -> String {
        let id = self.next("v");
        let v = Variant {
            id: id.clone(),
            stack: stack.into(),
            settings: preview.settings.clone(),
            frames: preview.frames.clone(),
            score,
            preview: Some(Arc::new(preview)),
        };
        self.variants.push(v);
        // drop the oldest previews of this stack beyond the limit, keep their scores
        let mut kept = 0;
        for v in self.variants.iter_mut().rev().filter(|v| v.stack == stack) {
            if v.preview.is_some() {
                kept += 1;
                if kept > PREVIEWS_KEPT {
                    v.preview = None;
                }
            }
        }
        id
    }

    pub fn variant(&self, id: &str) -> Result<&Variant, String> {
        self.variants.iter().find(|v| v.id == id).ok_or_else(|| format!("no variant {id}"))
    }

    /// A kept preview of `settings` on `frames`, if one was stacked.
    pub fn preview_of(&self, stack: &str, settings: &StackSettings, frames: &[usize]) -> Option<Arc<PreviewOut>> {
        self.variants.iter().rev().find(|v| v.stack == stack && v.settings == *settings && v.frames == frames).and_then(|v| v.preview.clone())
    }

    pub fn add_output(&mut self, stack: &str, output: Output, seconds: f64) -> String {
        let id = self.next("o");
        self.outputs.push_back(OutputEntry {
            id: id.clone(),
            stack: stack.into(),
            output: Arc::new(Mutex::new(output)),
            seconds,
            exported: Vec::new(),
        });
        while self.outputs.len() > OUTPUTS_KEPT {
            self.outputs.pop_front();
        }
        id
    }

    pub fn output(&self, id: &str) -> Result<&OutputEntry, String> {
        self.outputs.iter().find(|o| o.id == id).ok_or_else(|| {
            let made = self.counters.get("o").copied().unwrap_or(0);
            let dropped = id.strip_prefix('o').and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n <= made);
            if dropped { format!("output {id} was dropped to save memory, render it again") } else { format!("no output {id}") }
        })
    }

    pub fn output_mut(&mut self, id: &str) -> Option<&mut OutputEntry> {
        self.outputs.iter_mut().find(|o| o.id == id)
    }
}
