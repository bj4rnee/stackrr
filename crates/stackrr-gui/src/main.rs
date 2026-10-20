use std::path::PathBuf;

fn main() -> eframe::Result {
    let open: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    eframe::run_native("stackrr", stackrr_gui::native_options(), Box::new(|cc| Ok(Box::new(stackrr_gui::App::new(cc, open)))))
}
