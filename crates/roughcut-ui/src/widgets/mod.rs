//! Custom hardware-styled UI widgets (switches, rotary knobs, GR VU meter, stem meters, oscilloscope).

pub mod knob;
pub mod spectrum;
pub mod switches;
pub mod vu_meter;
pub mod waveform;

pub use knob::{format_pan_readout, format_trim_readout, RotaryKnob};
pub use spectrum::{
    draw_spectrum_analyzer, draw_spectrum_toggle_button, SpectrumAction, SpectrumAnalyzer,
    SpectrumViewProps,
};
pub use switches::{
    draw_ab_bypass_switch, draw_flavor_toggle_pill, draw_hardware_fader,
    draw_hardware_menu_button, draw_metallic_render_button, flavor_toggle_pill_width,
    HardwareFader, AB_SWITCH_HEIGHT,
};
pub use vu_meter::{
    draw_gr_vu_meter, draw_horizontal_meter_trough, draw_stem_horizontal_stereo_meter,
    VuMeterInput, STEM_METER_SLOT_HEIGHT,
};
pub use waveform::{
    draw_empty_oscilloscope_grid, draw_waveform_overview, format_duration_mmss, WaveformAction,
    WaveformViewProps,
};

/// Locks arrow keys to a focused custom control and applies normalized arrow stepping
/// plus `Backspace`/`Delete` reset to `default_value`.
pub(crate) fn apply_keyboard_step(
    ui: &egui::Ui,
    response: &mut egui::Response,
    value: &mut f32,
    min: f32,
    max: f32,
    default_value: f32,
    fine: bool,
) {
    if !response.has_focus() {
        return;
    }
    ui.ctx().memory_mut(|m| {
        m.set_focus_lock_filter(
            response.id,
            egui::EventFilter {
                horizontal_arrows: true,
                vertical_arrows: true,
                ..Default::default()
            },
        );
    });
    let span = (max - min).max(f32::EPSILON);
    let (step_dir, reset_key) = ui.input(|i| {
        let up = i.key_pressed(egui::Key::ArrowUp) || i.key_pressed(egui::Key::ArrowRight);
        let down = i.key_pressed(egui::Key::ArrowDown) || i.key_pressed(egui::Key::ArrowLeft);
        let reset = i.key_pressed(egui::Key::Backspace) || i.key_pressed(egui::Key::Delete);
        (i32::from(up) - i32::from(down), reset)
    });
    if reset_key {
        let reset_val = default_value.clamp(min, max);
        if (*value - reset_val).abs() > 1e-6 {
            *value = reset_val;
            response.mark_changed();
        }
    } else if step_dir != 0 {
        let step = if fine { 0.005 } else { 0.025 };
        let norm = ((*value - min) / span).clamp(0.0, 1.0);
        let next_norm = (norm + step_dir as f32 * step).clamp(0.0, 1.0);
        let next_val = (min + next_norm * span).clamp(min, max);
        if (next_val - *value).abs() > 1e-6 {
            *value = next_val;
            response.mark_changed();
        }
    }
}
