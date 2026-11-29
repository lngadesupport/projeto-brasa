#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod backend;
mod patch;
mod storage;
mod ui;

use anyhow::Result;
use eframe::egui;

fn main() -> Result<()> {
    let core = backend::LauncherCore::open()?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ASHEN FALL — Launcher")
            .with_inner_size([1280.0, 720.0])
            .with_min_inner_size([900.0, 600.0])
            .with_decorations(false)
            .with_resizable(true)
            .with_transparent(false),
        ..Default::default()
    };

    eframe::run_native(
        "ASHEN FALL Launcher",
        options,
        Box::new(move |creation_context| {
            Ok(Box::new(ui::LauncherApp::new(creation_context, core.clone())))
        }),
    )?;
    Ok(())
}
