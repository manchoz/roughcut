//! Real-time `cpal` audio engine and lock-free IPC primitives.

pub mod engine;
pub mod shared;

pub use engine::{AudioEngine, AudioOutputDeviceInfo};
pub use shared::{
    AtomicTrackParams, AudioCommand, AudioSharedParams, AudioTelemetry, LoadedAudioSlot,
    PlaybackAudioSource, RetiredAudioResource, StreamSeekControl, StreamingAudioSource,
    TelemetrySnapshot, MAX_LIVE_TRACKS,
};
