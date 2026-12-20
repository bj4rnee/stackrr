// Release builds on Windows start without a console window next to the gui
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;

/// Commands of the command line tool. The app would take them for files to open, and an MCP client
/// started with the app would wait for a server that never answers.
const CLI_COMMANDS: [&str; 3] = ["mcp", "stack", "compare"];

/// Where the command line tool is in the download.
#[cfg(target_os = "macos")]
const CLI_TOOL: &str = "the file stackrr next to stackrr.app in stackrr-macos.zip";
#[cfg(windows)]
const CLI_TOOL: &str = "stackrr.exe, next to stackrr-gui.exe";
#[cfg(not(any(target_os = "macos", windows)))]
const CLI_TOOL: &str = "stackrr, next to stackrr-gui";

fn main() -> eframe::Result {
    let open: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if let Some(cmd) = open.first().filter(|p| !p.exists()).and_then(|p| CLI_COMMANDS.into_iter().find(|c| p.as_os_str() == *c)) {
        wrong_program(cmd);
    }
    #[cfg(target_os = "macos")]
    stackrr_gui::listen_for_apple_events();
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

/// The app was started with a command of the command line tool: say where that tool is and quit.
fn wrong_program(cmd: &str) -> ! {
    use std::io::Write;
    let text = format!(
        "This is the stackrr app. `{cmd}` is a command of the stackrr command line tool, which is in the same download: {CLI_TOOL}. Run `{cmd}` with that one instead."
    );
    // MCP clients keep a server's stderr in their logs. A closed stderr must not turn exit 2 into a panic
    let _ = writeln!(std::io::stderr(), "stackrr: {text}");
    // release builds on Windows have no console for stderr
    #[cfg(windows)]
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Warning).set_title("Wrong stackrr program").set_description(text).show();
    std::process::exit(2)
}
