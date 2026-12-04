//! The server's workspace: open stacks, scored preview variants and full-resolution outputs, behind
//! short handles (`s1`, `v3`, `o2`) that tools pass around.

use stackrr_app::card::Card;
use stackrr_app::output::Output;
use stackrr_app::settings::StackSettings;
use stackrr_app::stack::{PreviewOut, Stack};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Variants that keep their preview image, per stack. Older ones keep their scores only.
const PREVIEWS_KEPT: usize = 12;
/// Full-resolution outputs kept in memory. Older ones are dropped and render again.
const OUTPUTS_KEPT: usize = 6;
/// Stacks kept open. Each holds its frames as previews, about 15 MB a frame at 1800 px, so opening
/// another closes the one used longest ago, with its outputs.
const STACKS_KEPT: usize = 2;
/// Stacks that may hold strokes no project holds. Such a stack stays open with its outputs, a GB or
/// more each for a 20 MP raw stack, so opening another one is refused beyond this: a computer
/// with 16 GB must not run out of memory.
pub const UNSAVED_KEPT: usize = 3;

/// A stack and what tools need to know about it without waiting for a job that works on it.
pub struct StackEntry {
    pub id: String,
    pub name: String,
    pub frames: usize,
    /// Settings new variants start from.
    pub base: StackSettings,
    pub stack: Arc<Mutex<Stack>>,
    /// When a tool used it last, in tool calls.
    used: u64,
}

pub struct Variant {
    pub id: String,
    pub stack: String,
    pub settings: StackSettings,
    pub frames: Vec<usize>,
    pub preview: Option<Arc<PreviewOut>>,
}

pub struct OutputEntry {
    pub id: String,
    pub stack: String,
    /// The settings `output` was rendered with. Readable without locking `output`.
    pub settings: StackSettings,
    pub frames: Vec<usize>,
    pub output: Arc<Mutex<Output>>,
}

/// How a card was grouped: shortest bracket, the camera's hints, the pause (as bits).
pub type Grouped = (usize, bool, u64);

#[derive(Default)]
pub struct Workspace {
    pub cards: Vec<(String, Arc<Card>, Grouped)>,
    /// Handles made so far, per kind.
    counters: std::collections::HashMap<&'static str, usize>,
    pub stacks: Vec<StackEntry>,
    pub variants: Vec<Variant>,
    pub outputs: VecDeque<OutputEntry>,
    /// The strokes of the last suggest_retouch per output, numbered from 1.
    pub suggestions: std::collections::HashMap<String, Vec<Option<stackrr_app::suggest::Stroke>>>,
    /// Counts uses of stacks, to close the one used longest ago.
    tick: u64,
    /// Outputs closed whose strokes a project holds, with that project.
    in_projects: std::collections::HashMap<String, std::path::PathBuf>,
}

/// Whether an output has strokes no project holds, so it must stay. An output locked by a running
/// job counts as one.
fn painted(o: &OutputEntry) -> bool {
    o.output.try_lock().map_or(true, |out| out.unsaved_strokes())
}

/// What an output still knows of a project that holds its strokes.
fn project_of(o: &OutputEntry) -> Option<std::path::PathBuf> {
    o.output.try_lock().ok().and_then(|out| out.edits.is_edited().then(|| out.saved.as_ref().map(|(_, p)| p.clone())).flatten())
}

impl Workspace {
    fn next(&mut self, prefix: &'static str) -> String {
        let n = self.counters.entry(prefix).or_insert(0);
        *n += 1;
        format!("{prefix}{n}")
    }

    pub fn add_card(&mut self, card: Card, grouped: Grouped) -> String {
        let id = self.next("c");
        self.cards.push((id.clone(), Arc::new(card), grouped));
        id
    }

    /// The latest scan of `root` grouped the same way.
    pub fn scanned(&self, root: &std::path::Path, grouped: Grouped) -> Option<(String, Arc<Card>)> {
        self.cards.iter().rev().find(|(_, c, g)| c.root == root && *g == grouped).map(|(id, c, _)| (id.clone(), c.clone()))
    }

    pub fn card(&self, id: &str) -> Result<Arc<Card>, String> {
        self.cards.iter().find(|(c, ..)| c == id).map(|(_, c, _)| c.clone()).ok_or_else(|| format!("no card {id}, scan_folder returns the handle"))
    }

    pub fn add_stack(&mut self, name: String, stack: Stack, base: StackSettings) -> String {
        let id = self.next("s");
        self.tick += 1;
        let frames = stack.len();
        self.stacks.push(StackEntry { id: id.clone(), name, frames, base, stack: Arc::new(Mutex::new(stack)), used: self.tick });
        while self.stacks.len() > STACKS_KEPT {
            // a stack with painted outputs stays: closing it would lose the strokes
            let painted: Vec<String> = self.outputs.iter().filter(|o| painted(o)).map(|o| o.stack.clone()).collect();
            let free = self.stacks.iter().enumerate().filter(|(_, s)| s.id != id && !painted.contains(&s.id));
            let Some(oldest) = free.min_by_key(|(_, s)| s.used).map(|(i, _)| i) else { break };
            let closed = self.stacks.remove(oldest).id;
            self.forget_stack(&closed);
        }
        id
    }

    /// The stacks with strokes no project holds, with those outputs.
    pub fn unsaved(&self) -> Vec<(String, Vec<String>)> {
        let mut v: Vec<(String, Vec<String>)> = Vec::new();
        for o in self.outputs.iter().filter(|o| painted(o)) {
            match v.iter_mut().find(|(s, _)| *s == o.stack) {
                Some((_, outs)) => outs.push(o.id.clone()),
                None => v.push((o.stack.clone(), vec![o.id.clone()])),
            }
        }
        v
    }

    /// Refuses to open another stack while too many hold strokes no project holds.
    pub fn may_open(&self) -> Result<(), String> {
        let unsaved = self.unsaved();
        if unsaved.len() < UNSAVED_KEPT {
            return Ok(());
        }
        let list: Vec<String> = unsaved.iter().map(|(s, o)| format!("{s} (outputs {})", o.join(", "))).collect();
        Err(format!(
            "{} stacks have strokes no project holds: {}. To keep memory in bounds, export a project of one (export with parts [\"project\"]) or close one with close_stack, then open the next",
            unsaved.len(),
            list.join(", ")
        ))
    }

    /// Refuses another output while every kept output holds strokes no project holds.
    pub fn room_for_output(&self) -> Result<(), String> {
        if self.outputs.len() < OUTPUTS_KEPT || self.outputs.iter().any(|o| !painted(o)) {
            return Ok(());
        }
        let ids: Vec<&str> = self.outputs.iter().map(|o| o.id.as_str()).collect();
        Err(format!(
            "all {} outputs in memory have strokes no project holds ({}). Export a project of their stack or close it with close_stack, then render again",
            ids.len(),
            ids.join(", ")
        ))
    }

    /// Close stack `id` with its outputs. Strokes no project holds are lost only with `discard`.
    pub fn close_stack(&mut self, id: &str, discard: bool) -> Result<Vec<String>, String> {
        let Some(k) = self.stacks.iter().position(|s| s.id == id) else {
            return Err(if self.made("s", id) { format!("stack {id} is closed already") } else { format!("no stack {id}") });
        };
        if let Some((_, outs)) = self.unsaved().into_iter().find(|(s, _)| s == id)
            && !discard
        {
            return Err(format!(
                "{id} has outputs with strokes no project holds ({}): export a project first, or pass discard true to lose them",
                outs.join(", ")
            ));
        }
        self.stacks.remove(k);
        Ok(self.forget_stack(id))
    }

    /// Drop what belongs to a closed stack, keep the scores of its variants. Returns its outputs.
    fn forget_stack(&mut self, id: &str) -> Vec<String> {
        for v in self.variants.iter_mut().filter(|v| v.stack == id) {
            v.preview = None;
        }
        let (gone, kept): (VecDeque<OutputEntry>, VecDeque<OutputEntry>) = std::mem::take(&mut self.outputs).into_iter().partition(|o| o.stack == id);
        self.outputs = kept;
        gone.into_iter().map(|o| self.forget_output(o)).collect()
    }

    fn forget_output(&mut self, o: OutputEntry) -> String {
        self.suggestions.remove(&o.id);
        if let Some(p) = project_of(&o) {
            self.in_projects.insert(o.id.clone(), p);
        }
        o.id
    }

    /// The stack `id`, marked as used now.
    pub fn stack(&mut self, id: &str) -> Result<&StackEntry, String> {
        self.tick += 1;
        let Some(k) = self.stacks.iter().position(|s| s.id == id) else {
            return Err(if self.made("s", id) {
                format!("stack {id} was closed to save memory ({STACKS_KEPT} stay open), open it again with open_stack")
            } else {
                format!("no stack {id}, open_stack returns the handle")
            });
        };
        self.stacks[k].used = self.tick;
        Ok(&self.stacks[k])
    }

    /// Whether handle `id` of kind `prefix` was handed out before.
    fn made(&self, prefix: &str, id: &str) -> bool {
        let made = self.counters.get(prefix).copied().unwrap_or(0);
        id.strip_prefix(prefix).and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n >= 1 && n <= made)
    }

    pub fn add_variant(&mut self, stack: &str, preview: PreviewOut) -> String {
        let id = self.next("v");
        let v = Variant {
            id: id.clone(),
            stack: stack.into(),
            settings: preview.settings.clone(),
            frames: preview.frames.clone(),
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

    pub fn add_output(&mut self, stack: &str, output: Output) -> String {
        let id = self.next("o");
        self.outputs.push_back(OutputEntry {
            id: id.clone(),
            stack: stack.into(),
            settings: output.settings.clone(),
            frames: output.frames.clone(),
            output: Arc::new(Mutex::new(output)),
        });
        // the outputs used longest ago go first, painted ones stay
        while self.outputs.len() > OUTPUTS_KEPT {
            let Some(k) = self.outputs.iter().position(|o| !painted(o)) else { break };
            if let Some(gone) = self.outputs.remove(k) {
                self.forget_output(gone);
            }
        }
        id
    }

    /// Mark output `id` as used now: the outputs used longest ago are dropped first.
    pub fn touch(&mut self, id: &str) {
        if let Some(k) = self.outputs.iter().position(|o| o.id == id) {
            let o = self.outputs.remove(k).expect("an index found just now");
            self.outputs.push_back(o);
        }
    }

    pub fn output(&self, id: &str) -> Result<&OutputEntry, String> {
        self.outputs.iter().find(|o| o.id == id).ok_or_else(|| {
            match self.in_projects.get(id) {
                Some(p) => format!("output {id} was closed to save memory. Its strokes are in {}: open_stack with that project brings it back", p.display()),
                None if self.made("o", id) => format!("output {id} was closed to save memory, render it again"),
                None => format!("no output {id}"),
            }
        })
    }
}
