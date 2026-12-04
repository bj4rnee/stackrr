// Release builds on Windows start without a console window next to the gui
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;

fn main() -> eframe::Result {
    let open: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    #[cfg(target_os = "macos")]
    stackrr_gui::listen_for_finder();
    eframe::run_native(
        "stackrr",
        stackrr_gui::native_options(),
        Box::new(|cc| {
            #[allow(unused_mut)]
            let mut app = stackrr_gui::App::new(cc, open);
            #[cfg(target_os = "macos")]
            app.install_menu(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}
