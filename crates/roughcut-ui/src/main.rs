#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use roughcut_core::config::ConfigStore;
use roughcut_ui::app::RoughCutApp;
use roughcut_ui::platform::{build_runtime_window_icon, FileOpenHub};
use roughcut_ui::theme;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

const DEFAULT_WINDOW_WIDTH: f32 = 1360.0;
const DEFAULT_WINDOW_HEIGHT: f32 = 760.0;
const MIN_WINDOW_WIDTH: f32 = 1020.0;
const MIN_WINDOW_HEIGHT: f32 = 640.0;

fn main() -> ExitCode {
    let store = match ConfigStore::resolve(None) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let global_cfg = store.load_global().unwrap_or_default();
    let window_w = global_cfg
        .ui
        .window_width
        .filter(|w| w.is_finite() && *w >= MIN_WINDOW_WIDTH)
        .unwrap_or(DEFAULT_WINDOW_WIDTH);
    let window_h = global_cfg
        .ui
        .window_height
        .filter(|h| h.is_finite() && *h >= MIN_WINDOW_HEIGHT)
        .unwrap_or(DEFAULT_WINDOW_HEIGHT);

    // Install macOS 'odoc' AppleEvent hook and capture positional CLI arg before `eframe::run_native`.
    let file_open_hub = FileOpenHub::new_with_cli_arg(std::env::args_os().nth(1).map(PathBuf::from));
    let window_icon = build_runtime_window_icon();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("roughcut-ui")
            .with_inner_size([window_w, window_h])
            .with_min_inner_size([MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT])
            .with_icon(Arc::new(window_icon)),
        ..Default::default()
    };

    match eframe::run_native(
        "Rough/Cut",
        native_options,
        Box::new(move |cc| {
            theme::apply_industrial_theme(&cc.egui_ctx);
            file_open_hub.set_repaint_context(cc.egui_ctx.clone());
            Ok(Box::new(RoughCutApp::new(store, file_open_hub)))
        }),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error launching Rough/Cut UI: {err}");
            ExitCode::FAILURE
        }
    }
}
