//! The stackrr desktop app.

#[cfg(not(target_os = "macos"))]
mod about;
mod app;
#[cfg(target_os = "macos")]
mod apple_events;
mod assembly;
mod canvas;
mod dialogs;
mod display;
mod icons;
mod jobs;
mod keys;
mod menu;
#[cfg(target_os = "macos")]
mod menubar;
mod outputs;
mod panels;
mod raw_edit;
mod retouch;
mod session;
mod settings;
mod shortcuts;
mod theme;
mod update;
mod view3d;
mod viewer;
#[cfg(windows)]
mod windows_events;

pub use app::{App, Mode};
#[cfg(target_os = "macos")]
pub use apple_events::listen as listen_for_apple_events;
pub use outputs::{OutputState, Shown};
pub use retouch::Tool;
pub use settings::Layout;

/// The window icon on Windows and Linux.
#[cfg(not(target_os = "macos"))]
const ICON: &[u8] = include_bytes!("../../../assets/stackrr-icon-square-256.png");
/// The Dock icon of a bare binary (`cargo run`): macOS only draws icons itself for app bundles.
#[cfg(target_os = "macos")]
const ICON: &[u8] = include_bytes!("../../../assets/stackrr-icon-512.png");

/// Whether this runs from an app bundle (`stackrr.app/Contents/MacOS/stackrr`).
#[cfg(target_os = "macos")]
fn bundled() -> bool {
    let exe = std::env::current_exe().unwrap_or_default();
    let mut dirs = exe.ancestors().skip(1).filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    matches!((dirs.next(), dirs.next(), dirs.next()), (Some(m), Some(c), Some(app)) if m == "MacOS" && c == "Contents" && app.ends_with(".app"))
}

/// Narrowest window the top bar fits in. The in-window menu row needs about 180 pt more
#[cfg(target_os = "macos")]
const MIN_WIDTH: f32 = 960.0;
#[cfg(not(target_os = "macos"))]
const MIN_WIDTH: f32 = 1200.0;

pub fn native_options() -> eframe::NativeOptions {
    let mut viewport = eframe::egui::ViewportBuilder::default();
    #[cfg(target_os = "macos")]
    let runtime_icon = !bundled();
    #[cfg(not(target_os = "macos"))]
    let runtime_icon = true;
    if runtime_icon && let Ok(icon) = eframe::icon_data::from_png_bytes(ICON) {
        viewport = viewport.with_icon(icon);
    } else {
        // An empty icon keeps eframe from setting its own, so the bundle's icon shows.
        viewport = viewport.with_icon(eframe::egui::IconData::default());
    }
    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions {
        viewport: viewport.with_title("stackrr").with_inner_size([1480.0, 920.0]).with_min_inner_size([MIN_WIDTH, 600.0]).with_drag_and_drop(true),
        ..Default::default()
    };
    #[cfg(windows)]
    windows_wgpu(&mut options.wgpu_options);
    options
}

/// use DX12 or fallback to OpenGL on Windows. wgpu otherwise picks Vulkan (-> crash)
/// `WGPU_BACKEND=vulkan` opts back in.
/// DX12 presents through DirectComposition: on resize, show last frame unscaled
/// instead of stretched. `WGPU_DX12_PRESENTATION_SYSTEM=hwnd` falls back to old behavior.
#[cfg(windows)]
fn windows_wgpu(wgpu: &mut eframe::egui_wgpu::WgpuConfiguration) {
    use eframe::egui_wgpu::{SurfaceConfig, WgpuSetup, wgpu::Backends, wgpu::Dx12SwapchainKind};
    // frame waits for 1 vsync instead of 2
    wgpu.surface = SurfaceConfig::LOW_LATENCY;
    if let WgpuSetup::CreateNew(setup) = &mut wgpu.wgpu_setup {
        if Backends::from_env().is_none() {
            setup.instance_descriptor.backends.remove(Backends::VULKAN);
        }
        setup.instance_descriptor.backend_options.dx12.presentation_system =
            Dx12SwapchainKind::from_env().unwrap_or(Dx12SwapchainKind::DxgiFromVisual);
    }
}
