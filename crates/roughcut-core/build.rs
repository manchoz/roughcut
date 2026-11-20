use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_c_sources(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("c") {
            files.push(path);
        }
    }
    files.sort();
    files
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_bundled_wavpack)");
    println!("cargo:rerun-if-changed=vendor/wavpack");

    let vendor_dir = Path::new("vendor/wavpack");
    let bundled_requested = env::var_os("CARGO_FEATURE_BUNDLED_WAVPACK").is_some();

    if vendor_dir.is_dir() || bundled_requested {
        let c_files = collect_c_sources(vendor_dir);
        if !c_files.is_empty() {
            cc::Build::new()
                .include(vendor_dir)
                .files(&c_files)
                .warnings(false)
                .compile("wavpack");
            println!("cargo:rustc-cfg=has_bundled_wavpack");
        }
    }
}
