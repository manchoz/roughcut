#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use roughcut_core::config::{ConfigStore, UiMode};
use roughcut_ui::app::RoughCutApp;
use roughcut_ui::platform::{build_runtime_window_icon, FileOpenHub};
use roughcut_ui::theme;
use std::backtrace::Backtrace;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_WINDOW_WIDTH: f32 = 1360.0;
const DEFAULT_WINDOW_HEIGHT: f32 = 760.0;
const MASTER_MIN_WINDOW_WIDTH: f32 = 1020.0;
const MASTER_MIN_WINDOW_HEIGHT: f32 = 640.0;
const PLAYER_MIN_WINDOW_WIDTH: f32 = 640.0;
const PLAYER_MIN_WINDOW_HEIGHT: f32 = 480.0;

fn install_crash_log_hook(log_path: PathBuf) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::File::create(&log_path) {
            let unix_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let bt = Backtrace::force_capture();
            let _ = writeln!(
                file,
                "Rough/Cut v{} panic (unix={unix_secs})\n{info}\n\nBacktrace:\n{bt}",
                env!("CARGO_PKG_VERSION")
            );
        }
        default_hook(info);
    }));
}

fn main() -> ExitCode {
    let store = match ConfigStore::resolve(None) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    install_crash_log_hook(store.root_dir().join("last-crash.log"));

    let global_cfg = store.load_global().unwrap_or_default();
    let (min_w, min_h) = match global_cfg.ui.mode {
        UiMode::Player => (PLAYER_MIN_WINDOW_WIDTH, PLAYER_MIN_WINDOW_HEIGHT),
        UiMode::Master => (MASTER_MIN_WINDOW_WIDTH, MASTER_MIN_WINDOW_HEIGHT),
    };
    let window_w = global_cfg
        .ui
        .window_width
        .filter(|w| w.is_finite() && *w >= min_w)
        .unwrap_or(DEFAULT_WINDOW_WIDTH.max(min_w));
    let window_h = global_cfg
        .ui
        .window_height
        .filter(|h| h.is_finite() && *h >= min_h)
        .unwrap_or(DEFAULT_WINDOW_HEIGHT.max(min_h));

    // Install macOS 'odoc' AppleEvent hook and capture positional CLI arg before `eframe::run_native`.
    let file_open_hub = FileOpenHub::new_with_cli_arg(std::env::args_os().nth(1).map(PathBuf::from));
    let window_icon = build_runtime_window_icon();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("roughcut-ui")
            .with_inner_size([window_w, window_h])
            .with_min_inner_size([min_w, min_h])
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
