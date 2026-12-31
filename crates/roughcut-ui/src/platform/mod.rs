//! Platform-specific file-open hooks, file manager integration, clipboard, and runtime window icon.

pub mod macos_open;

use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(not(target_os = "macos"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

#[cfg(not(target_os = "macos"))]
static DIALOG_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

#[cfg(not(target_os = "macos"))]
struct DialogInFlightGuard;

#[cfg(not(target_os = "macos"))]
impl Drop for DialogInFlightGuard {
    fn drop(&mut self) {
        DIALOG_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Unified receiver hub combining CLI arguments, `egui` drag-and-drop, and macOS `'odoc'` events.
pub struct FileOpenHub {
    tx: mpsc::Sender<PathBuf>,
    rx: mpsc::Receiver<PathBuf>,
}

impl FileOpenHub {
    /// Initializes the hub, forwards an optional positional CLI path, and installs OS hooks.
    #[must_use]
    pub fn new_with_cli_arg(cli_path: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        if let Some(path) = cli_path {
            let _ = tx.send(path);
        }
        macos_open::install_open_documents_handler(tx.clone());
        Self { tx, rx }
    }

    /// Registers the `egui::Context` so background OS open events can wake the UI loop.
    pub fn set_repaint_context(&self, ctx: egui::Context) {
        macos_open::set_repaint_context(ctx);
    }

    /// Forwards paths from `egui` drag-and-drop events into the unified channel.
    pub fn push_dropped_files(&self, dropped: &[egui::DroppedFile]) {
        for file in dropped {
            if let Some(path) = &file.path {
                let _ = self.tx.send(path.clone());
            }
        }
    }

    /// Drains all currently queued file-open paths without blocking.
    #[must_use]
    pub fn drain(&self) -> Vec<PathBuf> {
        self.rx.try_iter().collect()
    }

    /// Opens the native session picker asynchronously outside `winit`'s active event callback
    /// and delivers any chosen path into this hub's unified queue.
    pub fn request_session_dialog(&self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        {
            macos_open::request_session_path_async(self.tx.clone(), ctx.clone());
        }

        #[cfg(not(target_os = "macos"))]
        {
            self.spawn_blocking_dialog(ctx.clone(), pick_session_path);
        }
    }

    /// Opens the native folder picker asynchronously outside `winit`'s active event callback
    /// and delivers any chosen path into this hub's unified queue.
    pub fn request_folder_dialog(&self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        {
            macos_open::request_session_path_async(self.tx.clone(), ctx.clone());
        }

        #[cfg(not(target_os = "macos"))]
        {
            self.spawn_blocking_dialog(ctx.clone(), pick_folder_path);
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn spawn_blocking_dialog(
        &self,
        ctx: egui::Context,
        picker: fn() -> Option<PathBuf>,
    ) {
        if DIALOG_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let tx = self.tx.clone();
        if std::thread::Builder::new()
            .name("rc-file-dialog".to_owned())
            .spawn(move || {
                let _guard = DialogInFlightGuard;
                if let Some(path) = picker() {
                    let _ = tx.send(path);
                }
                ctx.request_repaint();
            })
            .is_err()
        {
            DIALOG_IN_FLIGHT.store(false, Ordering::Release);
        }
    }
}

/// Returns `true` when the platform's native open dialog supports picking both audio files/packages
/// (`.wav`, `.rf64`, `.wv`, `.mka`, `.tp7`) and stem folders from one unified modal.
#[must_use]
pub const fn supports_unified_session_picker() -> bool {
    cfg!(target_os = "macos")
}

/// Returns `true` if `path` should be selectable in the unified session open dialog.
#[must_use]
pub fn is_selectable_session_path(path: &Path, is_dir: bool) -> bool {
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.starts_with('.'))
    {
        return false;
    }
    if is_dir {
        return true;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "tp7" | "wav" | "rf64" | "wv" | "mka"
    )
}

/// Promotes a file picked from inside a plain `.tp7` folder (which contains `manifest.json`)
/// back to the `.tp7` bundle root directory.
#[must_use]
pub fn normalize_session_open_path(path: PathBuf) -> PathBuf {
    if path.is_file() {
        if let Some(parent) = path.parent() {
            let is_tp7_parent = parent
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("tp7"));
            if is_tp7_parent && parent.join("manifest.json").is_file() {
                return parent.to_path_buf();
            }
        }
    }
    path
}

/// Opens the unified session picker (`.wav`, `.rf64`, `.wv`, `.mka`, `.tp7` bundles, or stem folders on macOS;
/// audio files on non-macOS).
#[must_use]
pub fn pick_session_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        macos_open::pick_session_path().map(normalize_session_open_path)
    }

    #[cfg(not(target_os = "macos"))]
    {
        rfd::FileDialog::new()
            .add_filter("Audio Sessions", &["wav", "rf64", "wv", "mka", "tp7"])
            .pick_file()
            .map(normalize_session_open_path)
    }
}

/// Opens a native folder picker for stem directories and `.tp7` folders on non-macOS platforms.
#[must_use]
pub fn pick_folder_path() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .pick_folder()
        .map(normalize_session_open_path)
}

/// Opens a native save dialog on a background thread and writes `toml` to the chosen path.
/// Sends `None` if cancelled, `Some(Ok(path))` on write success, or `Some(Err(msg))` on failure.
pub fn request_save_cuts_toml_async(
    default_name: String,
    toml: String,
    ctx: egui::Context,
) -> mpsc::Receiver<Option<Result<PathBuf, String>>> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("rc-save-cuts-toml".to_owned())
        .spawn(move || {
            let chosen = pick_save_cuts_toml_path(&default_name);
            let outcome = chosen.map(|path| {
                std::fs::write(&path, toml.as_bytes())
                    .map(|()| path)
                    .map_err(|e| format!("failed to write TOML: {e}"))
            });
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
    rx
}

fn pick_save_cuts_toml_path(default_name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let escaped = default_name.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "POSIX path of (choose file name with prompt \"Export Cuts TOML\" default name \"{escaped}\")"
        );
        let output = Command::new("osascript")
            .arg("-e")
            .arg(script)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if raw.is_empty() {
            None
        } else {
            Some(PathBuf::from(raw))
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        rfd::FileDialog::new()
            .add_filter("TOML", &["toml"])
            .set_file_name(default_name)
            .save_file()
    }
}

/// Reveals `paths` in the native OS file manager, falling back to `fallback_dir` if empty.
pub fn reveal_in_file_manager(paths: &[PathBuf], fallback_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if let Some(first) = paths.first() {
            cmd.arg("-R").arg(first);
        } else {
            cmd.arg(fallback_dir);
        }
        run_status(cmd, "open")
    }

    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("explorer");
        if let Some(first) = paths.first() {
            cmd.arg(format!("/select,{}", first.display()));
        } else {
            cmd.arg(fallback_dir);
        }
        // `explorer.exe` commonly exits with code 1 even when opening a window successfully.
        cmd.status()
            .map(|_| ())
            .map_err(|err| format!("failed to launch explorer: {err}"))
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let target_dir = paths
            .first()
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(fallback_dir);
        let mut cmd = Command::new("xdg-open");
        cmd.arg(target_dir);
        run_status(cmd, "xdg-open")
    }
}

/// Copies rendered files onto the native OS clipboard so they paste directly into apps/Finder.
pub fn copy_files_to_clipboard(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("no exported files to copy to clipboard".to_owned());
    }

    let abs_paths: Vec<PathBuf> = paths
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();

    #[cfg(target_os = "macos")]
    {
        let script = "\
on run argv
    set fileList to {}
    repeat with p in argv
        set end of fileList to (POSIX file (contents of p))
    end repeat
    if (count of fileList) is 1 then
        set the clipboard to item 1 of fileList
    else
        set the clipboard to fileList
    end if
end run";
        let mut cmd = Command::new("osascript");
        cmd.arg("-e").arg(script);
        for path in &abs_paths {
            cmd.arg(path);
        }
        run_status(cmd, "osascript")
    }

    #[cfg(target_os = "windows")]
    {
        let quoted: Vec<String> = abs_paths
            .iter()
            .map(|p| {
                let escaped = p.display().to_string().replace('\'', "''");
                format!("'{escaped}'")
            })
            .collect();
        let ps_cmd = format!("Set-Clipboard -Path @({})", quoted.join(", "));
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-Command", &ps_cmd]);
        run_status(cmd, "powershell")
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        use std::io::Write;
        use std::process::Stdio;

        let uri_list = abs_paths
            .iter()
            .map(|p| format!("file://{}\r\n", percent_encode_uri_path(p)))
            .collect::<String>();

        let try_tool = |program: &str, args: &[&str]| -> Result<bool, String> {
            let mut child = match Command::new(program)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(child) => child,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(err) => return Err(format!("failed to start {program}: {err}")),
            };

            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(uri_list.as_bytes())
                    .map_err(|err| format!("failed to write clipboard URI list to {program}: {err}"))?;
            }
            let output = child
                .wait_with_output()
                .map_err(|err| format!("failed waiting for {program}: {err}"))?;
            if output.status.success() {
                Ok(true)
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(format!("{program} exited with {}: {}", output.status, stderr.trim()))
            }
        };

        if try_tool("wl-copy", &["--type", "text/uri-list"])? {
            return Ok(());
        }
        if try_tool("xclip", &["-selection", "clipboard", "-t", "text/uri-list"])? {
            return Ok(());
        }
        Err(
            "clipboard file copy on Linux requires `wl-copy` (Wayland) or `xclip` (X11) on PATH"
                .to_owned(),
        )
    }
}

fn run_status(mut cmd: Command, tool_name: &str) -> Result<(), String> {
    let output = cmd
        .output()
        .map_err(|err| format!("failed to launch {tool_name}: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            Err(format!("{tool_name} failed with status {}", output.status))
        } else {
            Err(format!("{tool_name} failed: {detail}"))
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn percent_encode_uri_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        let keep = matches!(
            byte,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/'
        );
        if keep {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

const MASTER_ICON_PNG: &[u8] = include_bytes!("../../../../assets/icon/roughcut-icon.png");
const RUNTIME_ICON_SIZE: usize = 256;

/// Returns the runtime 256x256 RGBA window/Dock icon decoded from the embedded master PNG.
#[must_use]
pub fn build_runtime_window_icon() -> egui::IconData {
    decode_embedded_icon_256().expect("embedded roughcut-icon.png must decode as RGBA PNG")
}

fn decode_embedded_icon_256() -> Option<egui::IconData> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(MASTER_ICON_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let src_w = info.width as usize;
    let src_h = info.height as usize;
    if src_w == 0 || src_h == 0 || info.color_type != png::ColorType::Rgba {
        return None;
    }

    let rgba_src = &buf[..info.buffer_size()];
    let rgba = if src_w == RUNTIME_ICON_SIZE && src_h == RUNTIME_ICON_SIZE {
        rgba_src.to_vec()
    } else {
        box_downsample_rgba(rgba_src, src_w, src_h, RUNTIME_ICON_SIZE, RUNTIME_ICON_SIZE)
    };

    Some(egui::IconData {
        rgba,
        width: RUNTIME_ICON_SIZE as u32,
        height: RUNTIME_ICON_SIZE as u32,
    })
}

fn box_downsample_rgba(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    let mut out = vec![0u8; dst_w * dst_h * 4];
    for oy in 0..dst_h {
        let y0 = oy * src_h / dst_h;
        let y1 = ((oy + 1) * src_h / dst_h).max(y0 + 1).min(src_h);
        for ox in 0..dst_w {
            let x0 = ox * src_w / dst_w;
            let x1 = ((ox + 1) * src_w / dst_w).max(x0 + 1).min(src_w);

            let mut sum_r = 0.0_f32;
            let mut sum_g = 0.0_f32;
            let mut sum_b = 0.0_f32;
            let mut sum_a = 0.0_f32;
            let mut count = 0.0_f32;

            for sy in y0..y1 {
                let row_off = sy * src_w;
                for sx in x0..x1 {
                    let i = (row_off + sx) * 4;
                    let a = f32::from(src[i + 3]);
                    sum_r += f32::from(src[i]) * a;
                    sum_g += f32::from(src[i + 1]) * a;
                    sum_b += f32::from(src[i + 2]) * a;
                    sum_a += a;
                    count += 1.0;
                }
            }

            let dst_idx = (oy * dst_w + ox) * 4;
            if count > 0.0 && sum_a > 0.0 {
                out[dst_idx] = (sum_r / sum_a).round().clamp(0.0, 255.0) as u8;
                out[dst_idx + 1] = (sum_g / sum_a).round().clamp(0.0, 255.0) as u8;
                out[dst_idx + 2] = (sum_b / sum_a).round().clamp(0.0, 255.0) as u8;
                out[dst_idx + 3] = (sum_a / count).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_window_icon_has_expected_dimensions_and_non_empty_pixels() {
        let icon = build_runtime_window_icon();
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);

        let pixel_at = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 256 + x) * 4;
            [icon.rgba[i], icon.rgba[i + 1], icon.rgba[i + 2], icon.rgba[i + 3]]
        };

        assert_eq!(pixel_at(0, 0)[3], 0, "top-left corner must be transparent");
        assert_eq!(pixel_at(255, 0)[3], 0, "top-right corner must be transparent");
        assert_eq!(pixel_at(0, 255)[3], 0, "bottom-left corner must be transparent");
        assert_eq!(pixel_at(255, 255)[3], 0, "bottom-right corner must be transparent");
        assert_eq!(pixel_at(128, 128)[3], 255, "center artwork must be opaque");

        let opaque_pixels = icon
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 200)
            .count();
        assert!(
            (34_000..48_000).contains(&opaque_pixels),
            "expected macOS HIG (~80.5%) chassis area, got {opaque_pixels}"
        );
        assert!(pixel_at(10, 128)[3] < 25, "left HIG margin must remain transparent");
        assert!(pixel_at(245, 128)[3] < 25, "right HIG margin must remain transparent");
        assert!(pixel_at(128, 10)[3] < 25, "top HIG margin must remain transparent");
        assert!(
            pixel_at(128, 245)[3] < 45,
            "bottom HIG margin must be transparent or soft shadow only"
        );

        let has_orange_slash = icon
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[3] > 200 && px[0] > 200 && px[1] < 130 && px[2] < 50);
        assert!(has_orange_slash, "expected glowing #FF5500 diagonal slash pixels");
    }

    #[test]
    fn file_open_hub_collects_cli_arg_and_dropped_files() {
        let cli_path = PathBuf::from("/tmp/session_cli.wav");
        let drop_a = PathBuf::from("/tmp/drop_a.tp7");
        let drop_b = PathBuf::from("/tmp/drop_b.wv");

        let hub = FileOpenHub::new_with_cli_arg(Some(cli_path.clone()));
        hub.push_dropped_files(&[
            egui::DroppedFile {
                path: Some(drop_a.clone()),
                ..Default::default()
            },
            egui::DroppedFile {
                path: None,
                name: "ignored_in_memory".to_owned(),
                ..Default::default()
            },
            egui::DroppedFile {
                path: Some(drop_b.clone()),
                ..Default::default()
            },
        ]);

        let drained = hub.drain();
        assert_eq!(drained, vec![cli_path, drop_a, drop_b]);
        assert!(hub.drain().is_empty());
    }

    #[test]
    fn selectable_session_path_accepts_tp7_packages_folders_and_audio_files() {
        assert!(is_selectable_session_path(
            Path::new("/tmp/session.wav"),
            false
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/session.WAV"),
            false
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/session.rf64"),
            false
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/session.RF64"),
            false
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/session.wv"),
            false
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/session.mka"),
            false
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/session.MKA"),
            false
        ));
        assert!(!is_selectable_session_path(
            Path::new("/tmp/stem.flac"),
            false
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/bundle_with_finderinfo.tp7"),
            false
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/plain_folder.tp7"),
            true
        ));
        assert!(is_selectable_session_path(
            Path::new("/tmp/stem_folder"),
            true
        ));

        assert!(!is_selectable_session_path(
            Path::new("/tmp/config.toml"),
            false
        ));
        assert!(!is_selectable_session_path(
            Path::new("/tmp/mix.mp3"),
            false
        ));
        assert!(!is_selectable_session_path(
            Path::new("/tmp/manifest.json"),
            false
        ));
        assert!(!is_selectable_session_path(
            Path::new("/tmp/notes.txt"),
            false
        ));
        assert!(!is_selectable_session_path(
            Path::new("/tmp/.git"),
            true
        ));
        assert!(!is_selectable_session_path(
            Path::new("/tmp/.DS_Store"),
            false
        ));
        assert!(!is_selectable_session_path(
            Path::new("/tmp/.hidden.mka"),
            false
        ));
    }

    #[test]
    fn normalize_session_open_path_promotes_inner_tp7_file_to_bundle_root() {
        let root = std::env::temp_dir().join("rc_test_norm_tp7");
        let _ = std::fs::remove_dir_all(&root);
        let tp7 = root.join("jam_session.tp7");
        std::fs::create_dir_all(&tp7).expect("create tp7 dir");
        let manifest = tp7.join("manifest.json");
        let stem = tp7.join("pair1_ch1-2.flac");
        std::fs::write(&manifest, "{}").expect("write manifest");
        std::fs::write(&stem, "flac").expect("write stem");

        let standalone_wav = root.join("standalone.wav");
        std::fs::write(&standalone_wav, "wav").expect("write wav");

        assert_eq!(normalize_session_open_path(stem), tp7);
        assert_eq!(normalize_session_open_path(manifest), tp7);
        assert_eq!(normalize_session_open_path(tp7.clone()), tp7);
        assert_eq!(
            normalize_session_open_path(standalone_wav.clone()),
            standalone_wav
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
