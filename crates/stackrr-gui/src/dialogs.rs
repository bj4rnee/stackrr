use eframe::egui::Context;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use rfd::{AsyncFileDialog, FileHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

/// What a file dialog was opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    OpenFolder,
    OpenImages,
    OpenProject,
    SaveProject,
    SaveOutput(usize),
    SaveDepth(usize),
    SaveTransforms(usize),
    SaveLayers(usize),
    SaveAnimation(usize),
    /// 3D view as a PNG.
    SaveView,
    /// 3D relief as a GLB model.
    SaveModel,
    /// Adobe DNG Converter, where stackrr doesn't find it.
    LocateConverter,
}

pub struct Request {
    purpose: Purpose,
    file_name: Option<String>,
    filter: Option<(String, Vec<String>)>,
}

impl Request {
    pub fn open(purpose: Purpose) -> Self {
        let filter = match purpose {
            Purpose::OpenImages => {
                let exts = stackrr_io::load::IMAGE_EXTENSIONS.iter().chain(stackrr_io::load::RAW_EXTENSIONS);
                Some(("Images and raws".to_string(), exts.map(|e| e.to_string()).collect()))
            }
            Purpose::OpenProject => Some(("stackrr project".to_string(), vec![stackrr_app::project::EXTENSION.to_string()])),
            Purpose::LocateConverter => {
                let extension = if cfg!(target_os = "macos") { "app" } else { "exe" };
                Some(("Adobe DNG Converter".to_string(), vec![extension.to_string()]))
            }
            _ => None,
        };
        Self { purpose, file_name: None, filter }
    }

    pub fn save(purpose: Purpose, file_name: String, filter: (&str, &[&str])) -> Self {
        let filter = (filter.0.to_string(), filter.1.iter().map(|e| e.to_string()).collect());
        Self { purpose, file_name: Some(file_name), filter: Some(filter) }
    }
}

/// File dialogs that do not block the event loop.
#[derive(Default)]
pub struct Dialogs {
    request: Option<Request>,
    pending: Option<(Purpose, Receiver<Vec<PathBuf>>)>,
}

impl Dialogs {
    /// Ask for a dialog; ignored while another one is open.
    pub fn request(&mut self, r: Request) {
        if self.pending.is_none() {
            self.request = Some(r);
        }
    }

    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    /// Show the requested dialog, if any, attached to `parent`.
    pub fn show<W: HasWindowHandle + HasDisplayHandle>(&mut self, ctx: &Context, parent: &W, dir: Option<&Path>) {
        let Some(r) = self.request.take() else { return };
        let mut d = AsyncFileDialog::new().set_parent(parent);
        let applications = Path::new("/Applications");
        let dir = if cfg!(target_os = "macos") && r.purpose == Purpose::LocateConverter { Some(applications) } else { dir };
        if let Some(dir) = dir {
            d = d.set_directory(dir);
        }
        if let Some((name, exts)) = &r.filter {
            d = d.add_filter(name, exts);
        }
        if let Some(name) = r.file_name {
            d = d.set_file_name(name);
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let finish = move |paths: Vec<PathBuf>| {
            let _ = tx.send(paths);
            ctx.request_repaint();
        };
        let path = |h: FileHandle| h.path().to_path_buf();
        match r.purpose {
            Purpose::OpenFolder | Purpose::SaveLayers(_) => {
                let f = d.pick_folder();
                std::thread::spawn(move || finish(pollster::block_on(f).map(path).into_iter().collect()));
            }
            Purpose::OpenProject | Purpose::LocateConverter => {
                let f = d.pick_file();
                std::thread::spawn(move || finish(pollster::block_on(f).map(path).into_iter().collect()));
            }
            Purpose::OpenImages => {
                let f = d.pick_files();
                std::thread::spawn(move || finish(pollster::block_on(f).unwrap_or_default().into_iter().map(path).collect()));
            }
            Purpose::SaveOutput(_)
            | Purpose::SaveDepth(_)
            | Purpose::SaveTransforms(_)
            | Purpose::SaveProject
            | Purpose::SaveAnimation(_)
            | Purpose::SaveView
            | Purpose::SaveModel => {
                let f = d.save_file();
                std::thread::spawn(move || finish(pollster::block_on(f).map(path).into_iter().collect()));
            }
        }
        self.pending = Some((r.purpose, rx));
    }

    /// The chosen paths of a finished dialog, `None` while open or when canceled.
    pub fn poll(&mut self) -> Option<(Purpose, Vec<PathBuf>)> {
        let (purpose, rx) = self.pending.as_ref()?;
        let purpose = *purpose;
        let paths = match rx.try_recv() {
            Ok(p) => p,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Vec::new(),
        };
        self.pending = None;
        (!paths.is_empty()).then_some((purpose, paths))
    }
}
