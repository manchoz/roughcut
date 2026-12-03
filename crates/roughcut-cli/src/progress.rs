//! Lightweight zero-dependency terminal throbber & determinate progress bar on `stderr`.

use roughcut_core::progress::{ProgressCallback, ProgressEvent, ProgressStage};
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const BAR_WIDTH: usize = 20;

#[derive(Debug, Clone)]
struct ProgressState {
    stage: ProgressStage,
    fraction: Option<f32>,
    detail: String,
}

/// Manages a single-line ANSI progress indicator on `stderr` when attached to a TTY.
pub struct CliProgress {
    state: Arc<Mutex<ProgressState>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    enabled: bool,
}

impl CliProgress {
    /// Starts the progress renderer when `enabled` is true and `stderr` is an interactive TTY.
    #[must_use]
    pub fn start(enabled: bool, initial_stage: ProgressStage, initial_detail: &str) -> Self {
        let active = enabled && io::stderr().is_terminal();
        let state = Arc::new(Mutex::new(ProgressState {
            stage: initial_stage,
            fraction: None,
            detail: initial_detail.to_owned(),
        }));
        let stop = Arc::new(AtomicBool::new(false));

        let handle = if active {
            let state_bg = Arc::clone(&state);
            let stop_bg = Arc::clone(&stop);
            Some(thread::spawn(move || {
                let start_time = Instant::now();
                let mut tick = 0usize;
                while !stop_bg.load(Ordering::Relaxed) {
                    if let Ok(snap) = state_bg.lock() {
                        let line = format_progress_line(
                            SPINNER_FRAMES[tick % SPINNER_FRAMES.len()],
                            &snap,
                            start_time.elapsed(),
                        );
                        let mut stderr = io::stderr().lock();
                        let _ = write!(stderr, "\r\x1b[2K{line}");
                        let _ = stderr.flush();
                    }
                    tick = tick.wrapping_add(1);
                    thread::park_timeout(Duration::from_millis(80));
                }
            }))
        } else {
            None
        };

        Self {
            state,
            stop,
            handle,
            enabled: active,
        }
    }

    /// Updates the displayed stage and optional determinate fraction.
    pub fn update(&self, event: ProgressEvent) {
        if let Ok(mut guard) = self.state.lock() {
            guard.stage = event.stage;
            guard.fraction = event.fraction;
            guard.detail = event.detail;
        }
    }

    /// Returns a thread-safe [`ProgressCallback`] bound to this renderer.
    #[must_use]
    pub fn callback(&self) -> Option<ProgressCallback> {
        if !self.enabled {
            return None;
        }
        let state = Arc::clone(&self.state);
        Some(Arc::new(move |event: ProgressEvent| {
            if let Ok(mut guard) = state.lock() {
                guard.stage = event.stage;
                guard.fraction = event.fraction;
                guard.detail = event.detail;
            }
        }))
    }

    /// Prints a message to `stderr` without stopping the active progress ticker.
    pub fn println_stderr(&self, msg: &str) {
        if self.enabled {
            let _state_guard = self.state.lock();
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K{msg}\n");
            let _ = stderr.flush();
        } else {
            eprintln!("{msg}");
        }
    }

    /// Stops the background ticker and clears the terminal progress line.
    pub fn finish(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
        if self.enabled {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K");
            let _ = stderr.flush();
            self.enabled = false;
        }
    }
}

impl Drop for CliProgress {
    fn drop(&mut self) {
        self.finish();
    }
}

fn format_progress_line(spinner: &str, state: &ProgressState, elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    let mins = (secs / 60.0).floor() as u64;
    let rem = secs - (mins as f64 * 60.0);
    let elapsed_str = format!("{mins:02}:{rem:04.1}");

    let detail_part = if state.detail.is_empty() {
        String::new()
    } else {
        format!(" ({})", state.detail)
    };

    if let Some(frac) = state.fraction {
        let clamped = frac.clamp(0.0, 1.0);
        let filled = ((clamped * BAR_WIDTH as f32).round() as usize).min(BAR_WIDTH);
        let empty = BAR_WIDTH - filled;
        let pct = (clamped * 100.0).round() as u32;
        format!(
            "{spinner} {:<19} [{}{}] {:>3}%{}  [{elapsed_str}]",
            state.stage.label(),
            "█".repeat(filled),
            "░".repeat(empty),
            pct,
            detail_part
        )
    } else {
        format!(
            "{spinner} {}{}  [{elapsed_str}]",
            state.stage.label(),
            detail_part
        )
    }
}
