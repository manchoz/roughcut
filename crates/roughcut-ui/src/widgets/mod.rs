//! Custom hardware-styled UI widgets (switches, rotary knobs, GR VU meter, stem meters, oscilloscope).

pub mod knob;
pub mod switches;
pub mod vu_meter;
pub mod waveform;

pub use knob::{format_pan_readout, format_trim_readout, RotaryKnob};
pub use switches::{
    draw_ab_bypass_switch, draw_flavor_toggle_pill, draw_hardware_menu_button,
    draw_metallic_render_button, AB_SWITCH_HEIGHT,
};
pub use vu_meter::{
    draw_gr_vu_meter, draw_stem_horizontal_stereo_meter, VuMeterInput, STEM_METER_SLOT_HEIGHT,
};
pub use waveform::{
    draw_empty_oscilloscope_grid, draw_waveform_overview, WaveformAction, WaveformViewProps,
};
