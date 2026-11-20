use std::path::Path;

fn main() {
    let ico_path = Path::new("../../assets/icon/roughcut.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") && ico_path.exists() {
        let mut res = winres::WindowsResource::new();
        res.set_icon(ico_path.to_string_lossy().as_ref());
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows icon resource: {err}");
        }
    }
}
