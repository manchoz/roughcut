#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use roughcut_core::config::ConfigStore;
use std::process::ExitCode;

fn main() -> ExitCode {
    match ConfigStore::resolve(None).and_then(|store| store.load_global()) {
        Ok(cfg) => {
            println!(
                "Rough/Cut UI foundation ready (default flavor: {})",
                cfg.defaults.flavor
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
