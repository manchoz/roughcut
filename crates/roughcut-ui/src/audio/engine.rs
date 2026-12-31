//! Real-time `cpal` output stream management and sample-rate bridge (`AGENTS.md` §3.3).

use crate::audio::shared::{
    AudioCallbackProcessor, AudioCommand, AudioSharedParams, AudioTelemetry, LoadedAudioSlot,
    PlaybackAudioSource, RetiredAudioResource, StreamingAudioSource, MAX_LIVE_TRACKS,
    SPECTRUM_RING_CAPACITY,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, DeviceId, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    SupportedBufferSize, SupportedStreamConfig, SupportedStreamConfigRange,
};
use roughcut_core::config::{ResolvedConfig, UiMode};
use roughcut_core::dsp::analysis::SessionAnalysis;
use roughcut_core::dsp::preview::{
    LiveCalibrationTable, LiveTrackParams, PreviewDspGraph, PreviewSpectrumTap,
    StereoCubicResampler,
};
use roughcut_core::ingest::{MultitrackSession, SessionProbe};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;

const CMD_RING_CAPACITY: usize = 64;
const RETIRE_RING_CAPACITY: usize = 64;
const DEFAULT_FALLBACK_SR: u32 = 48_000;
const PREFERRED_BUFFER_FRAMES: u32 = 256;

struct OpenedAudioStream {
    stream: Stream,
    cmd_tx: Producer<AudioCommand>,
    retired_rx: Consumer<RetiredAudioResource>,
    spectrum_rx: Consumer<PreviewSpectrumTap>,
}

/// Enumerated audio output device descriptor for UI device selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioOutputDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Real-time audio engine owning the `cpal` host, output stream, and lock-free IPC channels.
pub struct AudioEngine {
    host: Option<cpal::Host>,
    stream: Option<Stream>,
    selected_device_id: Option<String>,
    active_device_id: Option<String>,
    device_sr: u32,
    session_sr: u32,
    shared: Arc<AudioSharedParams>,
    telemetry: Arc<AudioTelemetry>,
    cmd_tx: Producer<AudioCommand>,
    retired_rx: Consumer<RetiredAudioResource>,
    spectrum_rx: Consumer<PreviewSpectrumTap>,
    last_error: Option<String>,
    last_loop: Option<(usize, usize)>,
    #[cfg(test)]
    test_devices: Vec<AudioOutputDeviceInfo>,
    #[cfg(test)]
    test_list_calls: std::cell::Cell<usize>,
}

impl AudioEngine {
    /// Initializes the real-time audio engine, opening the default output device if available.
    ///
    /// Headless or CI environments without audio hardware succeed cleanly with `last_error` set.
    #[must_use]
    pub fn new() -> Self {
        let host = Some(cpal::default_host());
        let shared = Arc::new(AudioSharedParams::new());
        let telemetry = Arc::new(AudioTelemetry::new());
        let (cmd_tx, _cmd_rx) = RingBuffer::new(CMD_RING_CAPACITY);
        let (_retired_tx, retired_rx) = RingBuffer::new(RETIRE_RING_CAPACITY);
        let (_spectrum_tx, spectrum_rx) = RingBuffer::new(SPECTRUM_RING_CAPACITY);

        let mut engine = Self {
            host,
            stream: None,
            selected_device_id: None,
            active_device_id: None,
            device_sr: 0,
            session_sr: 0,
            shared,
            telemetry,
            cmd_tx,
            retired_rx,
            spectrum_rx,
            last_error: None,
            last_loop: None,
            #[cfg(test)]
            test_devices: Vec::new(),
            #[cfg(test)]
            test_list_calls: std::cell::Cell::new(0),
        };

        if let Err(err) = engine.open_stream(DEFAULT_FALLBACK_SR) {
            engine.last_error = Some(err);
            engine.telemetry.set_stream_error(true);
        }

        engine
    }

    /// Creates a headless audio engine without touching OS audio drivers (used by UI tests).
    #[must_use]
    pub fn new_headless() -> Self {
        let shared = Arc::new(AudioSharedParams::new());
        let telemetry = Arc::new(AudioTelemetry::new());
        let (cmd_tx, _cmd_rx) = RingBuffer::new(CMD_RING_CAPACITY);
        let (_retired_tx, retired_rx) = RingBuffer::new(RETIRE_RING_CAPACITY);
        let (_spectrum_tx, spectrum_rx) = RingBuffer::new(SPECTRUM_RING_CAPACITY);

        Self {
            host: None,
            stream: None,
            selected_device_id: None,
            active_device_id: None,
            device_sr: 0,
            session_sr: 0,
            shared,
            telemetry,
            cmd_tx,
            retired_rx,
            spectrum_rx,
            last_error: Some("headless test audio engine".to_owned()),
            last_loop: None,
            #[cfg(test)]
            test_devices: Vec::new(),
            #[cfg(test)]
            test_list_calls: std::cell::Cell::new(0),
        }
    }

    /// Enables or disables the lock-free Master RTA stereo tap in the audio callback.
    #[inline]
    pub fn set_spectrum_enabled(&self, enabled: bool) {
        self.shared.set_spectrum_enabled(enabled);
    }

    /// Drains all pending Master RTA stereo tap samples without blocking.
    pub fn drain_spectrum_samples(&mut self, mut on_sample: impl FnMut(PreviewSpectrumTap)) {
        while let Ok(sample) = self.spectrum_rx.pop() {
            on_sample(sample);
        }
    }

    /// Discards any queued Master RTA stereo tap samples (e.g. on seek or session switch).
    pub fn clear_spectrum_samples(&mut self) {
        while self.spectrum_rx.pop().is_ok() {}
    }

    #[cfg(test)]
    pub(crate) fn set_test_output_devices(&mut self, devices: Vec<AudioOutputDeviceInfo>) {
        self.test_devices = devices;
    }

    #[cfg(test)]
    pub(crate) fn test_list_output_devices_calls(&self) -> usize {
        self.test_list_calls.get()
    }

    /// Returns the shared lock-free parameter block read by the audio callback.
    #[must_use]
    pub fn shared(&self) -> &Arc<AudioSharedParams> {
        &self.shared
    }

    /// Returns the shared lock-free telemetry block populated by the audio callback.
    #[must_use]
    pub fn telemetry(&self) -> &Arc<AudioTelemetry> {
        &self.telemetry
    }

    /// Returns the most recent device or stream error, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Returns the user-selected output device ID (`None` means system default).
    #[must_use]
    pub fn selected_device_id(&self) -> Option<&str> {
        self.selected_device_id.as_deref()
    }

    /// Lists available audio output devices, placing the system default first.
    #[must_use]
    pub fn list_output_devices(&self) -> Vec<AudioOutputDeviceInfo> {
        #[cfg(test)]
        if self.host.is_none() {
            self.test_list_calls.set(self.test_list_calls.get() + 1);
            let mut devices = self.test_devices.clone();
            sort_output_devices(&mut devices);
            return devices;
        }

        let Some(host) = self.host.as_ref() else {
            return Vec::new();
        };
        let default_id = host
            .default_output_device()
            .and_then(|dev| dev.id().ok())
            .map(|id| id.to_string());

        let mut devices = Vec::new();
        if let Ok(iter) = host.output_devices() {
            for dev in iter {
                let Ok(dev_id) = dev.id() else {
                    continue;
                };
                let id = dev_id.to_string();
                let name = dev
                    .description()
                    .map(|desc| desc.name().to_owned())
                    .unwrap_or_else(|_| id.clone());
                let is_default = default_id.as_deref() == Some(id.as_str());
                devices.push(AudioOutputDeviceInfo {
                    id,
                    name,
                    is_default,
                });
            }
        }

        sort_output_devices(&mut devices);
        devices
    }

    /// Drops any retired [`LoadedAudioSlot`] objects safely on the UI thread.
    pub fn drain_retired(&mut self) {
        while let Ok(slot) = self.retired_rx.pop() {
            drop(slot);
        }
    }

    /// Pre-allocates the 5-flavor DSP graph off-thread, ensures an optimal output stream,
    /// and transfers ownership to the real-time audio callback without allocations.
    pub fn load_session(
        &mut self,
        session: Arc<MultitrackSession>,
        analysis: &SessionAnalysis,
        calibration: LiveCalibrationTable,
        config: &ResolvedConfig,
        ceiling_dbtp: f32,
        initial_frame: usize,
    ) -> Result<(), String> {
        self.drain_retired();

        let session_sr = session.metadata.sample_rate.max(1);
        self.session_sr = session_sr;
        self.sync_shared_from_config(&session, analysis, config, ceiling_dbtp);

        let needs_reopen = self.should_reopen_stream(session_sr);
        if needs_reopen {
            if let Err(err) = self.open_stream(session_sr) {
                self.last_error = Some(err.clone());
                self.telemetry.set_stream_error(true);
                return Err(err);
            }
        }

        let effective_device_sr = self.device_sr.max(1);
        let graph = PreviewDspGraph::from_resolved_config_with_mode(
            &session,
            analysis,
            calibration,
            config,
            ceiling_dbtp,
            initial_frame,
            self.shared.mode(),
        );
        let resampler = StereoCubicResampler::new(session_sr, effective_device_sr);
        let slot = Box::new(LoadedAudioSlot {
            source: PlaybackAudioSource::Ram(session),
            graph: Box::new(graph),
            resampler,
        });

        self.last_loop = None;
        self.push_command(AudioCommand::LoadSession(slot))?;
        self.telemetry.set_stream_info(
            session_sr,
            self.device_sr,
            self.device_sr > 0 && session_sr != self.device_sr,
        );
        Ok(())
    }

    /// Starts playback from a header-only [`SessionProbe`] backed by a lock-free `rtrb` streaming source.
    #[allow(clippy::too_many_arguments)]
    pub fn load_streaming_session(
        &mut self,
        probe: &SessionProbe,
        provisional_auto_trims: &[f32],
        streaming_source: StreamingAudioSource,
        config: &ResolvedConfig,
        initial_tracks: &[LiveTrackParams],
        ceiling_dbtp: f32,
        initial_frame: usize,
        initial_mode: UiMode,
    ) -> Result<(), String> {
        self.drain_retired();

        let session_sr = probe.metadata.sample_rate.max(1);
        self.session_sr = session_sr;
        self.shared.set_mode(initial_mode);
        self.shared.set_flavor(config.flavor_engine);
        self.shared.set_macros(config.macros);
        self.shared.set_ceiling_dbtp(ceiling_dbtp);
        self.shared.set_tracks(initial_tracks);

        if self.should_reopen_stream(session_sr) {
            if let Err(err) = self.open_stream(session_sr) {
                self.last_error = Some(err.clone());
                self.telemetry.set_stream_error(true);
                return Err(err);
            }
        }

        let effective_device_sr = self.device_sr.max(1);
        let graph = PreviewDspGraph::from_probe(
            probe,
            provisional_auto_trims,
            LiveCalibrationTable::default(),
            config.subsonic_hpf_hz,
            config.flavor_engine,
            config.macros,
            initial_tracks,
            ceiling_dbtp,
            initial_frame,
            initial_mode,
        );
        let resampler = StereoCubicResampler::new(session_sr, effective_device_sr);
        let slot = Box::new(LoadedAudioSlot {
            source: PlaybackAudioSource::Streaming(streaming_source),
            graph: Box::new(graph),
            resampler,
        });

        self.last_loop = None;
        self.push_command(AudioCommand::LoadSession(slot))?;
        self.telemetry.set_stream_info(
            session_sr,
            self.device_sr,
            self.device_sr > 0 && session_sr != self.device_sr,
        );
        Ok(())
    }

    /// Promotes an active streaming slot in place to a zero-latency RAM slab (`<= 15 min` sessions).
    pub fn promote_to_ram(&mut self, session: Arc<MultitrackSession>) {
        let _ = self.push_command(AudioCommand::PromoteToRam(session));
    }

    /// Updates Pass 1 `auto_trim_db` and authoritative `is_silent` flags on live strips.
    pub fn update_auto_trim_states(
        &mut self,
        auto_trim_states: &[roughcut_core::dsp::AutoTrimState],
        ramp_ms: f32,
    ) {
        let mut states = [roughcut_core::dsp::AutoTrimState::default(); MAX_LIVE_TRACKS];
        let len = auto_trim_states.len().min(MAX_LIVE_TRACKS);
        states[..len].copy_from_slice(&auto_trim_states[..len]);
        let _ = self.push_command(AudioCommand::UpdateAutoTrims {
            states,
            len,
            ramp_ms,
        });
    }

    /// Backfills the true total frame count once an unknown-length stream finishes scanning.
    pub fn update_total_frames(&mut self, total_frames: usize) {
        let _ = self.push_command(AudioCommand::UpdateTotalFrames(total_frames));
    }

    /// Pushes a calibration table update with an explicit ramp duration in ms.
    pub fn update_calibration_with_ramp(&mut self, calib: LiveCalibrationTable, ramp_ms: f32) {
        let _ = self.push_command(AudioCommand::UpdateCalibrationWithRamp {
            calibration: calib,
            ramp_ms,
        });
    }

    /// Unloads the active session and clears loop state.
    pub fn unload_session(&mut self) {
        self.drain_retired();
        self.last_loop = None;
        let _ = self.push_command(AudioCommand::UnloadSession);
        if self.stream.is_none() {
            self.telemetry.clear_playback_meters();
            self.telemetry.set_stream_info(0, self.device_sr, false);
        }
    }

    /// Starts or pauses real-time transport playback.
    pub fn set_playing(&mut self, playing: bool) {
        let _ = self.push_command(AudioCommand::SetPlaying(playing));
    }

    /// Seeks cleanly to `frame` via the DSP graph's 8 ms fade envelope.
    pub fn seek(&mut self, frame: usize) {
        let _ = self.push_command(AudioCommand::Seek(frame));
    }

    /// Sets or clears the transport loop region `(start_frame, end_frame)`.
    pub fn set_loop(&mut self, range: Option<(usize, usize)>) {
        self.last_loop = range;
        let _ = self.push_command(AudioCommand::SetLoop(range));
    }

    /// Pushes a newly computed solo-frozen [`LiveCalibrationTable`] to the audio thread.
    pub fn update_calibration(&mut self, calib: LiveCalibrationTable) {
        let _ = self.push_command(AudioCommand::UpdateCalibration(calib));
    }

    /// Switches to `device_id` (`None` = system default) and seamlessly resumes at the
    /// current playhead frame and playing state when a session is loaded.
    pub fn select_output_device(
        &mut self,
        device_id: Option<String>,
        current_session: Option<(
            &Arc<MultitrackSession>,
            &SessionAnalysis,
            LiveCalibrationTable,
            &ResolvedConfig,
            f32,
        )>,
    ) -> Result<(), String> {
        self.drain_retired();
        let prev_snap = self.telemetry.snapshot();
        let resume_frame = prev_snap.playhead_frame;
        let was_playing = prev_snap.is_playing;

        self.selected_device_id = device_id;
        let fallback_sr = if self.session_sr > 0 {
            self.session_sr
        } else {
            DEFAULT_FALLBACK_SR
        };
        let target_sr = current_session.as_ref().map_or(fallback_sr, |(session, ..)| {
            session.metadata.sample_rate.max(1)
        });

        if let Err(err) = self.open_stream(target_sr) {
            self.last_error = Some(err.clone());
            self.telemetry.set_stream_error(true);
            return Err(err);
        }

        if let Some((session, analysis, calibration, config, ceiling_dbtp)) = current_session {
            let session_sr = session.metadata.sample_rate.max(1);
            self.session_sr = session_sr;
            let graph = PreviewDspGraph::from_resolved_config_with_mode(
                session,
                analysis,
                calibration,
                config,
                ceiling_dbtp,
                resume_frame,
                self.shared.mode(),
            );
            let resampler = StereoCubicResampler::new(session_sr, self.device_sr.max(1));
            let slot = Box::new(LoadedAudioSlot {
                source: PlaybackAudioSource::Ram(Arc::clone(session)),
                graph: Box::new(graph),
                resampler,
            });
            self.push_command(AudioCommand::LoadSession(slot))?;
            if let Some(loop_range) = self.last_loop {
                let _ = self.push_command(AudioCommand::SetLoop(Some(loop_range)));
            }
            if was_playing {
                let _ = self.push_command(AudioCommand::SetPlaying(true));
            }
            self.telemetry.set_stream_info(
                session_sr,
                self.device_sr,
                self.device_sr > 0 && session_sr != self.device_sr,
            );
        } else {
            self.telemetry.set_stream_info(0, self.device_sr, false);
        }

        Ok(())
    }

    fn push_command(&mut self, cmd: AudioCommand) -> Result<(), String> {
        self.drain_retired();
        self.cmd_tx
            .push(cmd)
            .map_err(|_| "audio command ring buffer is full".to_owned())
    }

    fn sync_shared_from_config(
        &self,
        session: &MultitrackSession,
        analysis: &SessionAnalysis,
        config: &ResolvedConfig,
        ceiling_dbtp: f32,
    ) {
        self.shared.set_flavor(config.flavor_engine);
        self.shared.set_macros(config.macros);
        self.shared.set_ceiling_dbtp(ceiling_dbtp);

        let initial_tracks =
            roughcut_core::dsp::live_track_params_from_resolved(session, analysis, config);
        self.shared.set_tracks(&initial_tracks);
    }

    fn resolve_target_device(&self) -> Result<(cpal::Device, String), String> {
        let host = self
            .host
            .as_ref()
            .ok_or_else(|| "audio host unavailable in headless mode".to_owned())?;
        if let Some(wanted) = self.selected_device_id.as_deref() {
            let parsed_id = wanted
                .parse::<DeviceId>()
                .map_err(|e| format!("invalid audio output device id '{wanted}': {e}"))?;
            let dev = host
                .device_by_id(&parsed_id)
                .ok_or_else(|| format!("audio output device '{wanted}' not found"))?;
            if !dev.supports_output() {
                return Err(format!(
                    "audio device '{wanted}' does not support output"
                ));
            }
            return Ok((dev, wanted.to_owned()));
        }

        let dev = host
            .default_output_device()
            .ok_or_else(|| "no default audio output device available".to_owned())?;
        let id = dev
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|_| "default".to_owned());
        Ok((dev, id))
    }

    fn should_reopen_stream(&self, target_sr: u32) -> bool {
        let Some(_) = self.stream.as_ref() else {
            return true;
        };

        let Ok((device, resolved_id)) = self.resolve_target_device() else {
            return true;
        };

        if self.active_device_id.as_deref() != Some(resolved_id.as_str()) {
            return true;
        }

        if self.device_sr == target_sr {
            return false;
        }

        device_supports_sample_rate(&device, target_sr)
    }

    fn open_stream(&mut self, preferred_sr: u32) -> Result<(), String> {
        // Drop any existing stream on the UI thread before opening the replacement stream
        // so exclusive-mode backends never contend and dropped processors never free on audio threads.
        self.stream = None;
        self.active_device_id = None;
        self.device_sr = 0;
        self.drain_retired();

        let (device, device_id) = self.resolve_target_device()?;
        let selection = select_stream_config(&device, preferred_sr)?;
        let describe_device = || {
            device
                .description()
                .map(|desc| desc.name().to_owned())
                .unwrap_or_else(|_| device_id.clone())
        };

        let opened =
            match self.try_open_with_config(&device, selection.preferred_config, selection.format) {
                Ok(opened) => opened,
                Err(first_err)
                    if !matches!(selection.preferred_config.buffer_size, BufferSize::Default) =>
                {
                    let mut fallback_cfg = selection.preferred_config;
                    fallback_cfg.buffer_size = BufferSize::Default;
                    self.try_open_with_config(&device, fallback_cfg, selection.format)
                        .map_err(|fallback_err| {
                            let device_name = describe_device();
                            format!(
                                "failed to open output stream on '{device_name}': {first_err}; fallback failed: {fallback_err}"
                            )
                        })?
                }
                Err(err) => {
                    let device_name = describe_device();
                    return Err(format!(
                        "failed to open output stream on '{device_name}': {err}"
                    ));
                }
            };

        self.stream = Some(opened.stream);
        self.cmd_tx = opened.cmd_tx;
        self.retired_rx = opened.retired_rx;
        self.spectrum_rx = opened.spectrum_rx;
        self.active_device_id = Some(device_id);
        self.device_sr = selection.actual_sr;
        self.last_error = None;
        self.telemetry.set_stream_error(false);
        self.telemetry.set_stream_info(
            self.session_sr,
            self.device_sr,
            self.session_sr > 0 && self.session_sr != self.device_sr,
        );
        Ok(())
    }

    fn try_open_with_config(
        &self,
        device: &cpal::Device,
        config: StreamConfig,
        format: SampleFormat,
    ) -> Result<OpenedAudioStream, String> {
        let (cmd_tx, cmd_rx) = RingBuffer::new(CMD_RING_CAPACITY);
        let (retired_tx, retired_rx) = RingBuffer::new(RETIRE_RING_CAPACITY);
        let (spectrum_tx, spectrum_rx) = RingBuffer::new(SPECTRUM_RING_CAPACITY);
        let processor = AudioCallbackProcessor::new(
            Arc::clone(&self.shared),
            Arc::clone(&self.telemetry),
            cmd_rx,
            retired_tx,
            spectrum_tx,
        );
        let telemetry_err = Arc::clone(&self.telemetry);

        let stream = match format {
            SampleFormat::F32 => build_typed_stream::<f32>(device, config, processor, telemetry_err),
            SampleFormat::I32 => build_typed_stream::<i32>(device, config, processor, telemetry_err),
            SampleFormat::I24 => {
                build_typed_stream::<cpal::I24>(device, config, processor, telemetry_err)
            }
            SampleFormat::F64 => build_typed_stream::<f64>(device, config, processor, telemetry_err),
            SampleFormat::U32 => build_typed_stream::<u32>(device, config, processor, telemetry_err),
            SampleFormat::U24 => {
                build_typed_stream::<cpal::U24>(device, config, processor, telemetry_err)
            }
            SampleFormat::I16 => build_typed_stream::<i16>(device, config, processor, telemetry_err),
            SampleFormat::U16 => build_typed_stream::<u16>(device, config, processor, telemetry_err),
            other => {
                return Err(format!("unsupported output sample format: {other}"));
            }
        }
        .map_err(|e| e.to_string())?;

        stream.play().map_err(|e| format!("stream play failed: {e}"))?;
        Ok(OpenedAudioStream {
            stream,
            cmd_tx,
            retired_rx,
            spectrum_rx,
        })
    }
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        // Ensure the audio stream stops before draining any retired audio slots.
        self.stream = None;
        self.drain_retired();
    }
}

struct StreamSelection {
    preferred_config: StreamConfig,
    format: SampleFormat,
    actual_sr: u32,
}

fn sort_output_devices(devices: &mut [AudioOutputDeviceInfo]) {
    devices.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn is_supported_sample_format(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::F32
            | SampleFormat::I32
            | SampleFormat::I24
            | SampleFormat::F64
            | SampleFormat::U32
            | SampleFormat::U24
            | SampleFormat::I16
            | SampleFormat::U16
    )
}

fn format_rank(format: SampleFormat) -> u8 {
    match format {
        SampleFormat::F32 => 8,
        SampleFormat::I32 => 7,
        SampleFormat::I24 => 6,
        SampleFormat::F64 => 5,
        SampleFormat::U32 => 4,
        SampleFormat::U24 => 3,
        SampleFormat::I16 => 2,
        SampleFormat::U16 => 1,
        _ => 0,
    }
}

fn channel_rank(channels: u16) -> (u8, u16) {
    if channels == 2 {
        (3, 0)
    } else if channels > 2 {
        // Prefer >= 2 channels, fewest extra channels first.
        (2, u16::MAX - channels)
    } else if channels == 1 {
        (1, 0)
    } else {
        (0, 0)
    }
}

fn device_supports_sample_rate(device: &cpal::Device, target_sr: u32) -> bool {
    let Ok(ranges) = device.supported_output_configs() else {
        return false;
    };
    for range in ranges {
        if is_supported_sample_format(range.sample_format())
            && range.channels() >= 2
            && range.min_sample_rate() <= target_sr
            && target_sr <= range.max_sample_rate()
        {
            return true;
        }
    }
    false
}

fn select_buffer_size(supported: &SupportedBufferSize) -> BufferSize {
    match supported {
        SupportedBufferSize::Range { min, max } => {
            if *min <= *max {
                BufferSize::Fixed(PREFERRED_BUFFER_FRAMES.clamp(*min, *max))
            } else {
                BufferSize::Default
            }
        }
        SupportedBufferSize::Unknown => BufferSize::Default,
    }
}

fn stream_config_from_supported(supported: &SupportedStreamConfig) -> StreamConfig {
    StreamConfig {
        channels: supported.channels(),
        sample_rate: supported.sample_rate(),
        buffer_size: select_buffer_size(supported.buffer_size()),
    }
}

fn select_stream_config(device: &cpal::Device, preferred_sr: u32) -> Result<StreamSelection, String> {
    let ranges: Vec<SupportedStreamConfigRange> = device
        .supported_output_configs()
        .map(|iter| {
            iter.filter(|r| is_supported_sample_format(r.sample_format()) && r.channels() >= 1)
                .collect()
        })
        .unwrap_or_default();

    // 1. Prefer exact native `preferred_sr` (`channels >= 2`, `F32` first).
    let exact_match = ranges
        .iter()
        .copied()
        .filter(|r| r.min_sample_rate() <= preferred_sr && preferred_sr <= r.max_sample_rate())
        .max_by_key(|r| (channel_rank(r.channels()), format_rank(r.sample_format())))
        .and_then(|r| r.try_with_sample_rate(preferred_sr));

    if let Some(cfg) = exact_match {
        let actual_sr = cfg.sample_rate();
        let format = cfg.sample_format();
        return Ok(StreamSelection {
            preferred_config: stream_config_from_supported(&cfg),
            format,
            actual_sr,
        });
    }

    // 2. Fall back to the device's default stereo output config (`StereoCubicResampler` handles rate).
    if let Ok(default_cfg) = device.default_output_config() {
        if is_supported_sample_format(default_cfg.sample_format()) && default_cfg.channels() >= 2 {
            let actual_sr = default_cfg.sample_rate();
            let format = default_cfg.sample_format();
            return Ok(StreamSelection {
                preferred_config: stream_config_from_supported(&default_cfg),
                format,
                actual_sr,
            });
        }
    }

    // 3. Final fallback: best supported range clamped to `preferred_sr`.
    if let Some(best) = ranges
        .into_iter()
        .max_by_key(|r| (channel_rank(r.channels()), format_rank(r.sample_format())))
    {
        let clamped_sr = preferred_sr.clamp(best.min_sample_rate(), best.max_sample_rate());
        let cfg = best.with_sample_rate(clamped_sr);
        let actual_sr = cfg.sample_rate();
        let format = cfg.sample_format();
        return Ok(StreamSelection {
            preferred_config: stream_config_from_supported(&cfg),
            format,
            actual_sr,
        });
    }

    Err("output device reported no supported stream configurations".to_owned())
}

fn build_typed_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut processor: AudioCallbackProcessor,
    telemetry_err: Arc<AudioTelemetry>,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    device.build_output_stream(
        config,
        move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
            let frame_count = data.len() / channels;
            let mut chunks = data.chunks_exact_mut(channels);
            processor.render_stereo_frames(frame_count, |_idx, left, right| {
                if let Some(frame_out) = chunks.next() {
                    if channels == 1 {
                        frame_out[0] = T::from_sample(0.5 * (left + right));
                    } else {
                        frame_out[0] = T::from_sample(left);
                        frame_out[1] = T::from_sample(right);
                        frame_out[2..].fill(T::EQUILIBRIUM);
                    }
                }
            });
            chunks.into_remainder().fill(T::EQUILIBRIUM);
        },
        move |_err| {
            telemetry_err.set_stream_error(true);
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_format_support_and_rank_ordering() {
        let ranked = [
            SampleFormat::F32,
            SampleFormat::I32,
            SampleFormat::I24,
            SampleFormat::F64,
            SampleFormat::U32,
            SampleFormat::U24,
            SampleFormat::I16,
            SampleFormat::U16,
        ];

        for fmt in ranked {
            assert!(
                is_supported_sample_format(fmt),
                "expected {fmt:?} to be supported"
            );
        }
        assert!(!is_supported_sample_format(SampleFormat::I8));
        assert_eq!(format_rank(SampleFormat::I8), 0);

        for pair in ranked.windows(2) {
            assert!(
                format_rank(pair[0]) > format_rank(pair[1]),
                "expected {:?} rank ({}) > {:?} rank ({})",
                pair[0],
                format_rank(pair[0]),
                pair[1],
                format_rank(pair[1])
            );
        }
    }
}
