//! Unit and headless UI layout tests for `RoughCutApp`.

use super::*;
use crate::state::TrackUiState;
use roughcut_core::config::{MacroSettings, MetadataOverrides};
use roughcut_core::dsp::{WaveformBin, WaveformOverview};
use roughcut_core::ingest::{
    MultitrackSession, SessionMetadata, SessionProbe, SourceKind, StemChannels, StemTrack,
    TrackProbe,
};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_config_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "roughcut_ui_app_test_{tag}_{}_{}",
        std::process::id(),
        nanos
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn attach_dummy_session(app: &mut RoughCutApp) {
    let sr = 48_000_u32;
    let frames = 48_000 * 20;
    let session = Arc::new(MultitrackSession {
        source_path: PathBuf::from("/tmp/app_test.wav"),
        source_kind: SourceKind::WavFile,
        name: "app_test".to_owned(),
        metadata: SessionMetadata {
            sample_rate: sr,
            bit_depth: 24,
            num_frames: frames,
            bpm_acid: None,
            bpm_detected: None,
            bwf: None,
            cue_markers: Vec::new(),
            raw_riff_chunks: Vec::new(),
        },
        tracks: vec![StemTrack {
            track_index: 1,
            source_channels: (1, 1),
            name: "Bass".to_owned(),
            audio: StemChannels::Mono(vec![0.1; frames]),
            is_silent: false,
        }],
    });
    let probe = SessionProbe {
        source_path: session.source_path.clone(),
        source_kind: session.source_kind,
        name: session.name.clone(),
        metadata: session.metadata.clone(),
        tracks: session
            .tracks
            .iter()
            .map(|t| TrackProbe {
                track_index: t.track_index,
                source_channels: t.source_channels,
                name: t.name.clone(),
                is_stereo: matches!(t.audio, StemChannels::Stereo(_)),
                is_silent: Some(t.is_silent),
                peak_dbfs: None,
                rms_dbfs: None,
            })
            .collect(),
    };
    let analysis = roughcut_core::dsp::analyze_session(&session, -18.0, 16.0);
    let resolved = app.state.build_resolved_config(false).expect("resolved");
    let raw_wf = WaveformOverview {
        bins: vec![WaveformBin::default(); 16],
        left_bins: vec![WaveformBin::default(); 16],
        right_bins: vec![WaveformBin::default(); 16],
        total_frames: frames,
        sample_rate: sr,
    };
    let n_tracks = probe.tracks.len();
    app.state.apply_probed_session(
        probe,
        1024 * 1024,
        PathBuf::from("/tmp/app_test.roughcut.toml"),
        false,
        MetadataOverrides::default(),
        &vec![0.0; n_tracks],
        &vec![false; n_tracks],
        resolved,
        true,
        &vec![false; n_tracks],
    );
    if let Some(s) = &mut app.state.session {
        s.session = Some(session);
        s.analysis = Some(analysis);
        s.raw_waveform = raw_wf;
        s.is_ram_promoted = true;
    }
}

#[test]
fn app_flavor_switch_and_loop_toggle_semantics() {
    let dir = temp_config_dir("flavor_loop");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    app.state.macros = MacroSettings {
        drive: 0.85,
        glue: 0.65,
        tone: -0.20,
        width: 1.30,
    };
    app.select_flavor_engine(FlavorEngine::VcaBus);
    assert_eq!(app.state.flavor_engine, FlavorEngine::VcaBus);
    assert!((app.state.macros.drive - 0.85).abs() < 1e-6);

    attach_dummy_session(&mut app);
    app.toggle_loop(48_000 * 10);
    let sess = app.state.session.as_ref().expect("session");
    assert!(sess.loop_enabled);
    let (ls, le) = sess.loop_range.expect("12s loop created");
    assert_eq!(le - ls, 48_000 * 12);

    app.toggle_loop(48_000 * 10);
    assert!(!app.state.session.as_ref().expect("session").loop_enabled);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_headless_update_renders_empty_and_loaded_frames() {
    let dir = temp_config_dir("headless_frame");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);

    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1360.0, 760.0),
        )),
        ..Default::default()
    };

    // Render empty state frame without panicking.
    let _ = ctx.run(raw_input.clone(), |ctx| {
        app.update_ui(ctx);
    });

    // Attach a loaded session with an active solo track and render ConfirmSolo + loaded + INFO UI.
    attach_dummy_session(&mut app);
    if let Some(sess) = &mut app.state.session {
        sess.tracks[0] = TrackUiState {
            solo: true,
            ..sess.tracks[0].clone()
        };
    }
    assert!(app.state.any_solo_active());
    app.state.export_state = ExportUiState::ConfirmSolo;
    app.info_overlay_open = true;

    let _ = ctx.run(raw_input.clone(), |ctx| {
        app.update_ui(ctx);
    });

    // Also exercise the live loading readout overlay with probe + analysis populated.
    app.info_overlay_open = false;
    app.state.loading_path = Some(PathBuf::from("/tmp/jam.tp7"));
    app.state.loading_progress = Some(ProgressEvent::determinate(
        ProgressStage::Analysis,
        0.75,
        "Analyzing stems",
    ));
    let _ = ctx.run(raw_input, |ctx| {
        app.update_ui(ctx);
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_peak_hold_decay_and_min_viewport_states() {
    let dir = temp_config_dir("peak_hold_min");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    attach_dummy_session(&mut app);

    let mut tel = TelemetrySnapshot::default();
    tel.stem_peaks_l[0] = 0.8;
    tel.stem_peaks_r[0] = 0.6;
    app.update_stem_peak_holds(&tel);
    assert_eq!(app.stem_peak_holds.len(), 1);
    assert!((app.stem_peak_holds[0].0 - 0.8).abs() < 1e-6);
    assert!((app.stem_peak_holds[0].1 - 0.6).abs() < 1e-6);

    // Within hold window (< 450 ms), peak-hold stays latched when input drops.
    tel.stem_peaks_l[0] = 0.0;
    tel.stem_peaks_r[0] = 0.0;
    app.last_frame_instant = Instant::now() - Duration::from_millis(100);
    app.update_stem_peak_holds(&tel);
    assert!((app.stem_peak_holds[0].0 - 0.8).abs() < 1e-6);

    // Exhaust hold timer and decay over several steps.
    for _ in 0..8 {
        app.last_frame_instant = Instant::now() - Duration::from_millis(100);
        app.update_stem_peak_holds(&tel);
    }
    assert!(app.stem_peak_holds[0].0 < 0.8);

    // Verify min viewport (1020 x 640) renders Rendering state and collapsed drawer cleanly.
    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let min_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1020.0, 640.0),
        )),
        ..Default::default()
    };
    app.state.export_state = ExportUiState::Rendering(ProgressEvent::determinate(
        ProgressStage::Precondition,
        0.5,
        "Encoding WAV",
    ));
    let _ = ctx.run(min_input.clone(), |ctx| {
        app.update_ui(ctx);
    });
    app.state.stems_drawer_open = false;
    let _ = ctx.run(min_input, |ctx| {
        app.update_ui(ctx);
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_polish_pass_full_width_bottom_bar_and_rack_geometry() {
    let dir = temp_config_dir("polish_geometry");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    attach_dummy_session(&mut app);
    app.state.stems_drawer_open = true;

    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1360.0, 760.0),
        )),
        ..Default::default()
    };

    // Run 2 frames so egui panel sizes settle.
    let mut last_output = None;
    let mut center_rect = egui::Rect::NOTHING;
    for _ in 0..2 {
        last_output = Some(ctx.run(input.clone(), |ctx| {
            app.update_ui(ctx);
            center_rect = ctx.available_rect();
        }));
    }
    let output = last_output.expect("frame output");

    let bottom_bar_rect = output.shapes.iter().find_map(|clipped| {
        if let egui::epaint::Shape::Rect(r) = &clipped.shape {
            if r.fill == BG_PANEL
                && (r.rect.width() - 1360.0).abs() < 1.0
                && r.rect.bottom() >= 759.0
            {
                return Some(r.rect);
            }
        }
        None
    });
    let bottom_rect = bottom_bar_rect.expect("full-width bottom_bar BG_PANEL rect");
    assert!(
        bottom_rect.height() >= 152.0,
        "bottom_bar height expected >= 152.0, got {bottom_rect:?}"
    );
    assert!(
        (center_rect.left() - STEMS_DEFAULT_WIDTH).abs() < 1.0,
        "stems_drawer width expected {STEMS_DEFAULT_WIDTH}, got {}",
        center_rect.left()
    );
    assert!(
        (center_rect.top() - 62.0).abs() < 1.0,
        "top_bar height expected 62.0, got {}",
        center_rect.top()
    );
    assert!(
        (center_rect.bottom() - bottom_rect.top()).abs() < 1.0,
        "center bottom {} should meet bottom_bar top {}",
        center_rect.bottom(),
        bottom_rect.top()
    );

    // Verify 6-track STEMS drawer never clips/paints past `bottom_bar.top()`.
    if let Some(sess) = &mut app.state.session {
        while sess.tracks.len() < 6 {
            let mut cloned = sess.tracks[0].clone();
            cloned.track_index = sess.tracks.len() + 1;
            sess.tracks.push(cloned);
        }
    }
    let multi_output = ctx.run(input.clone(), |ctx| {
        app.update_ui(ctx);
    });
    for clipped in &multi_output.shapes {
        if clipped.clip_rect.left() < center_rect.left() - 1.0
            && clipped.clip_rect.top() >= center_rect.top() - 1.0
            && clipped.clip_rect.right() <= center_rect.left() + 1.0
        {
            assert!(
                clipped.clip_rect.bottom() <= bottom_rect.top() + 0.5,
                "stems_drawer clip_rect {:?} overflowed bottom_bar top {}",
                clipped.clip_rect,
                bottom_rect.top()
            );
        }
    }

    // Exercise minimum 1020x640 viewport for clean layout without overflow.
    let min_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1020.0, 640.0),
        )),
        ..Default::default()
    };
    let min_output = ctx.run(min_input, |ctx| {
        app.update_ui(ctx);
    });
    assert!(!min_output.shapes.is_empty());

    // Exercise bypassed and looped Option 1 waveform frames.
    app.state.bypass = BypassMode::Matched;
    app.toggle_loop(48_000 * 10);
    let _ = ctx.run(input, |ctx| {
        app.update_ui(ctx);
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn top_bar_never_overlaps_flavor_pills_and_presets_at_min_width() {
    let dir = temp_config_dir("top_bar_overlap");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    attach_dummy_session(&mut app);
    app.state.stems_drawer_open = true;

    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);

    for (w, h, stems_w) in [
        (1020.0_f32, 640.0_f32, STEMS_DEFAULT_WIDTH),
        (1020.0_f32, 640.0_f32, STEMS_MAX_WIDTH),
        (1060.0_f32, 680.0_f32, STEMS_DEFAULT_WIDTH),
        (1120.0_f32, 700.0_f32, STEMS_DEFAULT_WIDTH),
        (1180.0_f32, 720.0_f32, STEMS_DEFAULT_WIDTH),
    ] {
        app.stems_panel_width = stems_w;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w, h),
            )),
            ..Default::default()
        };

        let mut last_output = None;
        for _ in 0..2 {
            last_output = Some(ctx.run(input.clone(), |ctx| {
                app.update_ui(ctx);
            }));
        }
        let output = last_output.expect("frame output");

        let mut vca_max_x: Option<f32> = None;
        let mut presets_min_x: Option<f32> = None;
        for clipped in &output.shapes {
            if let egui::epaint::Shape::Text(text_shape) = &clipped.shape {
                if text_shape.pos.y < 62.0 {
                    let txt = text_shape.galley.text();
                    let bounds = text_shape.galley.rect.translate(text_shape.pos.to_vec2());
                    if txt == "VCA BUS" {
                        vca_max_x = Some(bounds.max.x);
                    } else if txt == "PRESETS" {
                        presets_min_x = Some(bounds.min.x);
                    }
                }
            }
        }

        let vca_x = vca_max_x.expect("VCA BUS text in top_bar");
        let pre_x = presets_min_x.expect("PRESETS text in top_bar");
        assert!(
            vca_x + 4.0 <= pre_x,
            "VCA BUS ({vca_x}) overlapped PRESETS ({pre_x}) at {w}x{h} (stems_w={stems_w})"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn track_strip_layout_centers_mid_controls_and_aligns_trk_with_ms() {
    // 1. Pure geometry check across min/default/max drawer widths:
    //    visual gap (VU right -> M left) matches visual gap (S right -> TRIM dial left).
    const TRIM_DIAL_LEFT_INSET: f32 = 33.0 - 38.0 * 0.45; // 15.9 px inside 66 px right_col
    for drawer_w in [STEMS_MIN_WIDTH, STEMS_DEFAULT_WIDTH, STEMS_MAX_WIDTH] {
        let content_w = drawer_w - 28.0;
        let layout = TrackStripLayout::compute(egui::vec2(content_w, 84.0));
        let visual_left_gap = layout.gap_left;
        let visual_right_gap = layout.gap_right + TRIM_DIAL_LEFT_INSET;
        assert!(
            (visual_left_gap - visual_right_gap).abs() < 0.5,
            "mid column not centered at drawer_w={drawer_w}: left={visual_left_gap}, right={visual_right_gap}"
        );
        assert_eq!(layout.mid_col_w, 52.0);
        assert_eq!(layout.top_row_h, 20.0);
    }
    assert_eq!(
        TrackStripLayout::left_stack_height(),
        TrackStripLayout::MID_STACK_H,
        "left column stack (header + meter + quick info) must match middle column height without inflating strip"
    );

    // Quick info formatting tiers: silent, narrow, default, wide.
    let mut sample_track = TrackUiState {
        track_index: 1,
        name: "TRK 01".to_owned(),
        is_stereo: true,
        is_silent: false,
        auto_trim_db: 2.4,
        crest_factor_db: 12.1,
        gated_rms_dbfs: -18.4,
        auto_tame_recommended: false,
        trim_db: 0.0,
        pan: 0.0,
        tame: false,
        mute: false,
        solo: false,
        polarity_invert: false,
        rumble_cut: false,
        user_touched: false,
    };
    assert_eq!(format_track_quick_info(&sample_track, 120.0), "ST · -18 dB · CF 12");
    assert_eq!(format_track_quick_info(&sample_track, 150.0), "ST · -18.4 dB · CF 12.1");
    assert_eq!(
        format_track_quick_info(&sample_track, 220.0),
        "ST · -18.4 dB · CF 12.1 · AUTO +2.4"
    );
    sample_track.is_stereo = false;
    sample_track.is_silent = true;
    assert_eq!(format_track_quick_info(&sample_track, 150.0), "MONO · SILENT");

    // 2. Headless rendered frame check: `TRK 01` and `M`/`S` share the exact vertical center.
    let dir = temp_config_dir("track_strip_align");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);
    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let mut app = RoughCutApp::new_for_test(store, hub);
    attach_dummy_session(&mut app);
    app.state.stems_drawer_open = true;

    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 820.0),
        )),
        ..Default::default()
    };
    let mut last_output = None;
    for _ in 0..2 {
        last_output = Some(ctx.run(input.clone(), |ctx| {
            app.update_ui(ctx);
        }));
    }
    let output = last_output.expect("frame output");

    // Embossed `TRK 01` emits 3 text passes (-0.5, +1.0, 0.0); take the middle (primary) y.
    let mut trk_ys = Vec::new();
    let mut m_y: Option<f32> = None;
    let mut s_y: Option<f32> = None;
    for clipped in &output.shapes {
        if let egui::epaint::Shape::Text(text_shape) = &clipped.shape {
            if text_shape.pos.x < STEMS_DEFAULT_WIDTH && text_shape.pos.y > 60.0 {
                let txt = text_shape.galley.text();
                let bounds = text_shape.galley.rect.translate(text_shape.pos.to_vec2());
                if txt == "TRK 01" {
                    trk_ys.push(bounds.center().y);
                } else if txt == "M" && m_y.is_none() {
                    m_y = Some(bounds.center().y);
                } else if txt == "S" && s_y.is_none() {
                    s_y = Some(bounds.center().y);
                }
            }
        }
    }

    assert_eq!(trk_ys.len(), 3, "expected 3 recessed passes for TRK 01");
    trk_ys.sort_by(f32::total_cmp);
    let trk_center_y = trk_ys[1];
    let m_center_y = m_y.expect("M button text in stems drawer");
    let s_center_y = s_y.expect("S button text in stems drawer");
    assert!(
        (trk_center_y - m_center_y).abs() < 1.0,
        "TRK 01 center_y ({trk_center_y}) should align with M ({m_center_y})"
    );
    assert!(
        (trk_center_y - s_center_y).abs() < 1.0,
        "TRK 01 center_y ({trk_center_y}) should align with S ({s_center_y})"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn footer_vu_meter_symmetry_and_face_markings() {
    let dir = temp_config_dir("footer_vu_symmetry");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);
    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let mut app = RoughCutApp::new_for_test(store, hub);
    attach_dummy_session(&mut app);

    let screen_h = 820.0_f32;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, screen_h),
        )),
        ..Default::default()
    };

    let mut last_output = None;
    for _ in 0..2 {
        last_output = Some(ctx.run(input.clone(), |ctx| {
            app.update_ui(ctx);
        }));
    }
    let output = last_output.expect("frame output");

    let footer_top = screen_h - 168.0;
    let bezel_fill = egui::Color32::from_rgb(0x13, 0x15, 0x19);
    let mut bezel_rect_found: Option<egui::Rect> = None;
    let mut saw_gain_reduction_caption = false;
    let mut saw_db = false;
    let mut saw_gr = false;
    let mut saw_300ms = false;
    let mut saw_lim = false;
    let mut saw_ceil = false;
    let mut saw_out = false;

    for clipped in &output.shapes {
        match &clipped.shape {
            egui::epaint::Shape::Rect(rect_shape)
                if rect_shape.rect.top() > footer_top
                    && (rect_shape.rect.width() - 260.0).abs() < 0.5
                    && (rect_shape.rect.height() - 136.0).abs() < 0.5
                    && rect_shape.fill == bezel_fill =>
            {
                bezel_rect_found = Some(rect_shape.rect);
            }
            egui::epaint::Shape::Text(text_shape) if text_shape.pos.y > footer_top => {
                let txt = text_shape.galley.text();
                if txt == "GAIN REDUCTION" {
                    saw_gain_reduction_caption = true;
                } else if txt == "dB" {
                    saw_db = true;
                } else if txt == "GR" {
                    saw_gr = true;
                } else if txt == "300 ms" {
                    saw_300ms = true;
                } else if txt == "LIM" {
                    saw_lim = true;
                } else if txt.starts_with("CEIL ") {
                    saw_ceil = true;
                } else if txt.starts_with("OUT ") {
                    saw_out = true;
                }
            }
            _ => {}
        }
    }

    let bezel_rect = bezel_rect_found.expect("full-height 260x136 VU bezel rect in footer");
    let top_margin = bezel_rect.top() - footer_top;
    let bottom_margin = screen_h - bezel_rect.bottom();
    assert!(
        (top_margin - 16.0).abs() <= 1.0 && (bottom_margin - 16.0).abs() <= 1.0,
        "VU bezel should have symmetric ~16 px footer margins (top={top_margin}, bottom={bottom_margin})"
    );

    assert!(
        !saw_gain_reduction_caption,
        "did not expect external 'GAIN REDUCTION' caption beneath VU meter"
    );
    assert!(saw_db, "expected 'dB' unit in footer VU meter");
    assert!(saw_gr, "expected internal 'GR' label in footer VU meter");
    assert!(saw_300ms, "expected '300 ms' marking in footer VU meter");
    assert!(saw_lim, "expected 'LIM' marking in footer VU meter");
    assert!(saw_ceil, "expected 'CEIL ...' marking in footer VU meter");
    assert!(saw_out, "expected 'OUT ...' marking in footer VU meter");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn player_layout_renders_at_min_viewport_and_master_gates_render_while_analyzing() {
    use roughcut_core::config::UiMode;
    use roughcut_core::ingest::{SessionMetadata, SessionProbe, SourceKind, TrackProbe};

    let dir = std::env::temp_dir().join(format!(
        "roughcut_player_layout_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConfigStore::resolve(Some(&dir)).expect("config store");
    let hub = FileOpenHub::new_with_cli_arg(None);
    let mut app = RoughCutApp::new_for_test(store, hub);

    let probe = SessionProbe {
        source_path: dir.join("jam.wav"),
        source_kind: SourceKind::WavFile,
        name: "jam".to_owned(),
        metadata: SessionMetadata {
            sample_rate: 48_000,
            bit_depth: 24,
            num_frames: 48_000 * 10,
            bpm_acid: None,
            bpm_detected: None,
            bwf: None,
            cue_markers: Vec::new(),
            raw_riff_chunks: Vec::new(),
        },
        tracks: vec![
            TrackProbe {
                track_index: 1,
                source_channels: (1, 1),
                name: "Kick".to_owned(),
                is_stereo: false,
                is_silent: Some(false),
                peak_dbfs: Some(-6.0),
                rms_dbfs: Some(-18.0),
            },
            TrackProbe {
                track_index: 2,
                source_channels: (2, 3),
                name: "Keys".to_owned(),
                is_stereo: true,
                is_silent: Some(false),
                peak_dbfs: Some(-4.0),
                rms_dbfs: Some(-16.0),
            },
        ],
    };
    let resolved = app.state.build_resolved_config(false).expect("resolved");
    app.state.apply_probed_session(
        probe,
        1024,
        dir.join("jam.roughcut.toml"),
        false,
        roughcut_core::config::MetadataOverrides::default(),
        &[0.0, 0.0],
        &[false, false],
        resolved,
        false,
        &[false, false],
    );

    let ctx = egui::Context::default();
    // 1. `PLAYER` mode at 640x480 renders cleanly with PLAYER/MASTER toggle and STEMS mixer.
    app.set_ui_mode(&ctx, UiMode::Player);
    assert_eq!(app.state.ui_mode, UiMode::Player);
    let raw_player = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(640.0, 480.0),
        )),
        ..Default::default()
    };
    let out_player = ctx.run(raw_player, |ctx| app.update_ui(ctx));
    let mut texts = Vec::new();
    fn collect_texts(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(ts) => out.push(ts.galley.text().to_owned()),
            egui::Shape::Vec(children) => {
                for ch in children {
                    collect_texts(ch, out);
                }
            }
            _ => {}
        }
    }
    for clipped in &out_player.shapes {
        collect_texts(&clipped.shape, &mut texts);
    }
    assert!(texts.iter().any(|t| t.contains("PLAYER")), "expected PLAYER toggle");
    assert!(texts.iter().any(|t| t.contains("MASTER")), "expected MASTER toggle");
    assert!(texts.iter().any(|t| t.contains("Kick")), "expected Kick track row in PLAYER stacked mixer");

    // 2. `MASTER` mode while `analysis` is `None` shows `Analyzing…` on the disabled render button.
    app.set_ui_mode(&ctx, UiMode::Master);
    let mk_master_input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1280.0, 720.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run(mk_master_input(), |ctx| app.update_ui(ctx));
    let out_master = ctx.run(mk_master_input(), |ctx| app.update_ui(ctx));
    let mut master_texts = Vec::new();
    for clipped in &out_master.shapes {
        collect_texts(&clipped.shape, &mut master_texts);
    }
    assert!(
        master_texts
            .iter()
            .any(|t| t.to_ascii_uppercase().contains("ANALYZING")),
        "expected MASTER [ RENDER ] button to show Analyzing… while analysis is pending (got: {master_texts:?})"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bypass_changes_clear_stale_exports_and_preserve_active_renders() {
    use roughcut_core::dsp::{SessionAnalysis, StereoSumMetrics};
    use roughcut_core::export::ExportReport;

    let dir = std::env::temp_dir().join(format!("roughcut_bypass_test_{}", std::process::id()));
    let store = ConfigStore::resolve(Some(&dir)).expect("config store");
    let mut app = RoughCutApp::new_for_test(store, FileOpenHub::new_with_cli_arg(None));
    let report = ExportReport {
        output_dir: dir.clone(),
        artifacts: Vec::new(),
        analysis: SessionAnalysis {
            stems: Vec::new(),
            raw_sum_lufs: -14.0,
            raw_sum_rms_dbfs: -14.0,
            raw_sum_peak_dbfs: -1.0,
            raw_sum_crest_factor_db: 13.0,
            top_energy_timestamps_sec: Vec::new(),
            sum_rms_envelope_dbfs: Vec::new(),
        },
        sum_metrics: StereoSumMetrics {
            integrated_lufs: -14.0,
            gated_rms_dbfs: -14.0,
            peak_dbfs: -1.0,
            crest_factor_db: 13.0,
        },
        auto_calibrate_gain_db: 0.0,
        max_flavor_gr_db: 0.0,
        avg_flavor_gr_db: 0.0,
    };
    app.finish_export(BypassMode::Off, Ok(report.clone()));
    app.set_bypass_mode(BypassMode::Off);
    assert!(matches!(app.state.export_state, ExportUiState::Done(_)));
    app.set_bypass_mode(BypassMode::Raw);
    assert!(matches!(app.state.export_state, ExportUiState::Idle));

    app.state.export_state = ExportUiState::Failed("stale error".to_owned());
    app.set_bypass_mode(BypassMode::Matched);
    assert!(matches!(app.state.export_state, ExportUiState::Idle));

    app.state.export_state = ExportUiState::Rendering(ProgressEvent::indeterminate(
        ProgressStage::Precondition,
        "Rendering",
    ));
    app.set_bypass_mode(BypassMode::Off);
    assert!(matches!(app.state.export_state, ExportUiState::Rendering(_)));
    app.finish_export(BypassMode::Matched, Ok(report.clone()));
    assert!(matches!(app.state.export_state, ExportUiState::Idle));
    assert_eq!(app.state.status_toast, Some(("MATCH export complete".to_owned(), false)));

    app.state.export_state = ExportUiState::Rendering(ProgressEvent::indeterminate(
        ProgressStage::Precondition,
        "Rendering",
    ));
    app.set_bypass_mode(BypassMode::Raw);
    app.set_bypass_mode(BypassMode::Off);
    app.finish_export(BypassMode::Off, Ok(report));
    assert!(matches!(app.state.export_state, ExportUiState::Done(_)));

    app.finish_export(BypassMode::Raw, Err("disk full".to_owned()));
    assert!(matches!(app.state.export_state, ExportUiState::Idle));
    assert_eq!(app.state.status_toast, Some(("RAW export failed: disk full".to_owned(), true)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mode_scoped_shortcuts_isolate_player_and_master() {
    use roughcut_core::config::UiMode;
    use roughcut_core::ingest::{SessionMetadata, SessionProbe, SourceKind, TrackProbe};

    let dir = std::env::temp_dir().join(format!(
        "roughcut_shortcuts_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConfigStore::resolve(Some(&dir)).expect("config store");
    let hub = FileOpenHub::new_with_cli_arg(None);
    let mut app = RoughCutApp::new_for_test(store, hub);
    let probe = SessionProbe {
        source_path: dir.join("s.wav"),
        source_kind: SourceKind::WavFile,
        name: "s".to_owned(),
        metadata: SessionMetadata {
            sample_rate: 48_000,
            bit_depth: 24,
            num_frames: 48_000 * 30,
            bpm_acid: None,
            bpm_detected: None,
            bwf: None,
            cue_markers: Vec::new(),
            raw_riff_chunks: Vec::new(),
        },
        tracks: vec![TrackProbe {
            track_index: 1,
            source_channels: (1, 1),
            name: "Vox".to_owned(),
            is_stereo: false,
            is_silent: Some(false),
            peak_dbfs: None,
            rms_dbfs: None,
        }],
    };
    let resolved = app.state.build_resolved_config(false).expect("resolved");
    app.state.apply_probed_session(
        probe,
        100,
        dir.join("s.roughcut.toml"),
        false,
        roughcut_core::config::MetadataOverrides::default(),
        &[0.0],
        &[false],
        resolved,
        true,
        &[false],
    );

    let key_event = |key: egui::Key, shift: bool| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers {
            shift,
            ..Default::default()
        },
    };

    let ctx = egui::Context::default();
    app.set_ui_mode(&ctx, UiMode::Player);

    // In PLAYER: `Num1` mutes track 1 (scheduling calibration & resetting Done badge),
    // `Shift+Num1` solos track 1, `B` is ignored.
    app.state.export_state = ExportUiState::Failed("stale error".to_owned());
    let mut inp = egui::RawInput::default();
    inp.events.push(key_event(egui::Key::Num1, false));
    inp.events.push(key_event(egui::Key::B, false));
    let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
    assert!(app.state.session.as_ref().unwrap().tracks[0].mute);
    assert_eq!(
        app.state.bypass,
        BypassMode::Off,
        "`B` must be ignored in PLAYER mode"
    );
    assert!(app.workers.is_calibration_pending(), "PLAYER mute must schedule calibration");
    assert!(matches!(app.state.export_state, ExportUiState::Idle), "PLAYER mute must reset Done export badge");

    let mut inp = egui::RawInput::default();
    inp.modifiers.shift = true;
    inp.events.push(egui::Event::Key {
        key: egui::Key::Num1,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: egui::Modifiers {
            shift: true,
            ..Default::default()
        },
    });
    inp.events.push(key_event(egui::Key::Num1, true));
    inp.events.push(key_event(egui::Key::B, true));
    let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
    assert!(app.state.session.as_ref().unwrap().tracks[0].solo);
    assert_eq!(
        app.state.bypass,
        BypassMode::Off,
        "`Shift+B` must be ignored in PLAYER mode"
    );

    // In MASTER: `Num2` selects Tube60 and `B` toggles Off <-> Matched without muting track 1.
    app.set_ui_mode(&ctx, UiMode::Master);
    let mut inp = egui::RawInput::default();
    inp.events.push(key_event(egui::Key::Num2, false));
    inp.events.push(key_event(egui::Key::B, false));
    let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
    assert_eq!(app.state.flavor_engine, FlavorEngine::Tube60);
    assert_eq!(app.state.bypass, BypassMode::Matched);

    // `Shift+B` switches Matched -> Raw.
    let mut tracks = std::array::from_fn(|_| Default::default());
    app.state.export_state = ExportUiState::Failed("stale error".to_owned());
    let mut inp = egui::RawInput::default();
    inp.modifiers.shift = true;
    inp.events.push(key_event(egui::Key::B, true));
    let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
    assert_eq!(app.state.bypass, BypassMode::Raw);
    assert_eq!(app.audio_engine.shared().read_into(&mut tracks).bypass, BypassMode::Raw);
    assert!(matches!(app.state.export_state, ExportUiState::Idle));

    // `B` switches Raw -> Matched.
    let mut inp = egui::RawInput::default();
    inp.events.push(key_event(egui::Key::B, false));
    let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
    assert_eq!(app.state.bypass, BypassMode::Matched);
    assert_eq!(app.audio_engine.shared().read_into(&mut tracks).bypass, BypassMode::Matched);

    // `B` again toggles Matched -> Off.
    let mut inp = egui::RawInput::default();
    inp.events.push(key_event(egui::Key::B, false));
    let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
    assert_eq!(app.state.bypass, BypassMode::Off);

    // `Shift+B` toggles Off -> Raw -> Off.
    let mut inp = egui::RawInput::default();
    inp.modifiers.shift = true;
    inp.events.push(key_event(egui::Key::B, true));
    let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
    assert_eq!(app.state.bypass, BypassMode::Raw);

    let mut inp = egui::RawInput::default();
    inp.modifiers.shift = true;
    inp.events.push(key_event(egui::Key::B, true));
    let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
    assert_eq!(app.state.bypass, BypassMode::Off);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn audio_menu_refreshes_devices_on_first_open() {
    fn collect_text_entries(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
        match shape {
            egui::Shape::Text(ts) => {
                out.push((
                    egui::Rect::from_min_size(ts.pos, ts.galley.size()),
                    ts.galley.text().to_owned(),
                ));
            }
            egui::Shape::Vec(children) => {
                for child in children {
                    collect_text_entries(child, out);
                }
            }
            _ => {}
        }
    }

    fn click_at(pos: egui::Pos2) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1360.0, 820.0),
            )),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        }
    }

    fn frame_input() -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1360.0, 820.0),
            )),
            ..Default::default()
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "roughcut_audio_menu_refresh_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConfigStore::resolve(Some(&dir)).expect("config store");
    let mut app = RoughCutApp::new_for_test(store, FileOpenHub::new_with_cli_arg(None));

    // Simulate hot-plugging DX3 Pro+ after app startup.
    app.audio_engine.set_test_output_devices(vec![
        AudioOutputDeviceInfo {
            id: "coreaudio:builtin".to_owned(),
            name: "Built-in Output".to_owned(),
            is_default: true,
        },
        AudioOutputDeviceInfo {
            id: "coreaudio:dx3".to_owned(),
            name: "DX3 Pro+".to_owned(),
            is_default: false,
        },
    ]);
    assert_eq!(
        app.audio_engine.test_list_output_devices_calls(),
        0,
        "startup must not enumerate output devices before AUDIO opens"
    );

    let ctx = egui::Context::default();
    // Settle layout and locate the AUDIO menu button.
    let mut audio_pos = None;
    for _ in 0..2 {
        let out = ctx.run(frame_input(), |ctx| app.update_ui(ctx));
        let mut entries = Vec::new();
        for s in &out.shapes {
            collect_text_entries(&s.shape, &mut entries);
        }
        if let Some((rect, _)) = entries.into_iter().find(|(_, text)| text == "AUDIO") {
            audio_pos = Some(rect.center());
        }
    }
    let audio_pos = audio_pos.expect("AUDIO menu button must be visible");

    // Open AUDIO menu: DX3 Pro+ must appear on the first open frame, calling list_output_devices once.
    let out_open = ctx.run(click_at(audio_pos), |ctx| app.update_ui(ctx));
    let mut entries = Vec::new();
    for s in &out_open.shapes {
        collect_text_entries(&s.shape, &mut entries);
    }
    // In egui bar menus, clicking opens the popup on the next immediate repaint frame.
    let out_open = if entries.iter().any(|(_, t)| t == "DX3 Pro+") {
        out_open
    } else {
        ctx.run(frame_input(), |ctx| app.update_ui(ctx))
    };
    let mut entries = Vec::new();
    for s in &out_open.shapes {
        collect_text_entries(&s.shape, &mut entries);
    }
    let dx3_pos = entries
        .iter()
        .find(|(_, t)| t == "DX3 Pro+")
        .map(|(rect, _)| rect.center())
        .unwrap_or_else(|| {
            panic!(
                "DX3 Pro+ must appear on first AUDIO menu open; got: {:?}",
                entries.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>()
            )
        });
    assert_eq!(
        app.audio_engine.test_list_output_devices_calls(),
        1,
        "list_output_devices must be called exactly once when AUDIO opens"
    );

    // Staying open across subsequent frames must not re-query devices.
    let _ = ctx.run(frame_input(), |ctx| app.update_ui(ctx));
    assert_eq!(
        app.audio_engine.test_list_output_devices_calls(),
        1,
        "list_output_devices must not be re-called while AUDIO remains open"
    );

    // Click DX3 Pro+ row: must pass dev.id (not dev.name) and close the menu.
    let _ = ctx.run(click_at(dx3_pos), |ctx| app.update_ui(ctx));
    let _ = ctx.run(frame_input(), |ctx| app.update_ui(ctx));
    assert_eq!(app.audio_engine.selected_device_id(), Some("coreaudio:dx3"));

    // Hot-plug a second DAC and reopen AUDIO.
    app.audio_engine.set_test_output_devices(vec![
        AudioOutputDeviceInfo {
            id: "coreaudio:builtin".to_owned(),
            name: "Built-in Output".to_owned(),
            is_default: true,
        },
        AudioOutputDeviceInfo {
            id: "coreaudio:dx3".to_owned(),
            name: "DX3 Pro+".to_owned(),
            is_default: false,
        },
        AudioOutputDeviceInfo {
            id: "coreaudio:dac2".to_owned(),
            name: "Studio Monitor DAC".to_owned(),
            is_default: false,
        },
    ]);

    let out_reopen = ctx.run(click_at(audio_pos), |ctx| app.update_ui(ctx));
    let mut entries = Vec::new();
    for s in &out_reopen.shapes {
        collect_text_entries(&s.shape, &mut entries);
    }
    let out_reopen = if entries.iter().any(|(_, t)| t == "Studio Monitor DAC") {
        out_reopen
    } else {
        ctx.run(frame_input(), |ctx| app.update_ui(ctx))
    };
    let mut entries = Vec::new();
    for s in &out_reopen.shapes {
        collect_text_entries(&s.shape, &mut entries);
    }
    assert!(
        entries.iter().any(|(_, t)| t == "Studio Monitor DAC"),
        "newly connected DAC must appear on first AUDIO reopen frame"
    );
    assert_eq!(
        app.audio_engine.test_list_output_devices_calls(),
        2,
        "list_output_devices must be called once more on reopen"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn first_flavor_switch_during_streaming_load_never_restarts_waveform_progress() {
    let dir = temp_config_dir("first_flavor_switch_progress");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);

    // Attach a probed streaming-only session (`sess.session = None`, `sess.analysis = None`),
    // simulating the window immediately after opening a > 15 min session while Pass 1 runs.
    attach_dummy_session(&mut app);
    let analysis = {
        let sess = app.state.session.as_mut().expect("session");
        let an = sess.analysis.take().expect("analysis");
        sess.session = None;
        sess.is_ram_promoted = false;
        sess.processed_waveform = None;
        sess.processed_waveform_ready_bins = 0;
        an
    };

    // User switches Flavor the first time while Pass 1 is still running (or while calibration runs).
    app.select_flavor_engine(FlavorEngine::Tube60);
    // Wait past the 300 ms waveform debounce window before Pass 1 completes.
    std::thread::sleep(Duration::from_millis(320));

    // Now Pass 1 finishes (`AnalysisReady`) on the streaming-only session (`!has_ram`).
    let load_gen = app.workers.test_load_generation();
    let total_frames = app.state.session.as_ref().unwrap().total_frames();
    app.workers
        .test_tx()
        .send(WorkerEvent::AnalysisReady {
            generation: load_gen,
            analysis,
            total_frames,
        })
        .expect("send AnalysisReady");

    let frame_input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 760.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run(frame_input(), |ctx| app.update_ui(ctx));

    // While streaming calibration is still pending (`is_calibration_pending() == true`),
    // processed waveform MUST NOT launch prematurely (otherwise it reaches ~45% and restarts
    // from 0% when CalibrationReady arrives!).
    assert!(
        app.workers.is_calibration_active(false),
        "streaming calibration should be active immediately after AnalysisReady"
    );
    assert!(
        !app.workers.test_waveform_in_flight(),
        "processed waveform launched prematurely while calibration was still pending — will hit ~45% and restart on CalibrationReady!"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn master_stem_strip_labels_never_overlap_vertically() {
    let dir = temp_config_dir("stem_strip_no_overlap");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    app.state.ui_mode = roughcut_core::config::UiMode::Master;
    app.state.stems_drawer_open = true;
    attach_dummy_session(&mut app);
    if let Some(sess) = &mut app.state.session {
        let mut trk2 = sess.tracks[0].clone();
        trk2.track_index = 2;
        trk2.name = "Bass".to_owned();
        sess.tracks.push(trk2);
    }

    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1020.0, 640.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let out = ctx.run(raw_input, |ctx| app.update_ui(ctx));

    fn collect_text(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
        match shape {
            egui::Shape::Text(t) => out.push((t.visual_bounding_rect(), t.galley.text().to_owned())),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect_text(s, out);
                }
            }
            _ => {}
        }
    }
    let mut entries = Vec::new();
    for s in &out.shapes {
        collect_text(&s.shape, &mut entries);
    }
    let trk_y = |code: &str| {
        entries
            .iter()
            .filter(|(r, t)| r.left() < STEMS_MAX_WIDTH && t == code)
            .map(|(r, _)| r.top())
            .next()
    };
    if let (Some(y1), Some(y2)) = (trk_y("TRK 01"), trk_y("TRK 02")) {
        assert!(
            y2 - y1 >= 100.0,
            "adjacent stem strips must stay separated without vertical overlap: y1={y1}, y2={y2}"
        );
    } else {
        panic!("expected TRK 01 and TRK 02 in MASTER stems drawer");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_scope_switching_fallback_and_min_viewport_layout() {
    let dir = temp_config_dir("export_scope");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    app.state.ui_mode = roughcut_core::config::UiMode::Master;
    attach_dummy_session(&mut app);

    // Default scope is Full; setting Loop with no loop_range clamps back to Full.
    assert_eq!(app.state.effective_export_scope(), ExportScope::Full);
    assert!(!app.state.set_export_scope(ExportScope::Loop));
    assert_eq!(app.state.effective_export_scope(), ExportScope::Full);
    assert!(app.state.active_export_range().is_none());

    // Create a [4s, 12s] loop range -> Loop scope becomes selectable and produces matching range.
    if let Some(sess) = &mut app.state.session {
        sess.loop_range = Some((48_000 * 4, 48_000 * 12));
        sess.loop_enabled = true;
    }
    assert!(app.state.set_export_scope(ExportScope::Loop));
    assert_eq!(app.state.effective_export_scope(), ExportScope::Loop);
    let range = app
        .state
        .active_export_range()
        .expect("Loop scope should produce ExportRange");
    assert!((range.start_sec - 4.0).abs() < 1e-6);
    assert!((range.end_sec.expect("end_sec") - 12.0).abs() < 1e-6);

    // Headless render at minimum viewport (1020x640): FULL, LOOP, and RENDER must not overlap.
    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1020.0, 640.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let out = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));

    fn collect_text(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
        match shape {
            egui::Shape::Text(t) => out.push((t.visual_bounding_rect(), t.galley.text().to_owned())),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect_text(s, out);
                }
            }
            _ => {}
        }
    }
    let mut entries = Vec::new();
    for s in &out.shapes {
        collect_text(&s.shape, &mut entries);
    }
    let find_text = |needle: &str| -> egui::Rect {
        entries
            .iter()
            .find(|(r, t)| t == needle && r.top() > 460.0)
            .map(|(r, _)| *r)
            .unwrap_or_else(|| panic!("expected '{needle}' in bottom bar"))
    };
    let full_rect = find_text("FULL");
    let loop_rect = find_text("LOOP");
    let render_rect = find_text("RENDER");
    assert!(
        full_rect.bottom() <= loop_rect.top() + 1.0,
        "FULL ({full_rect:?}) and LOOP ({loop_rect:?}) must not overlap vertically"
    );
    assert!(
        loop_rect.right() <= render_rect.left(),
        "LOOP ({loop_rect:?}) must sit to the left of RENDER ({render_rect:?})"
    );
    assert!(
        render_rect.right() <= 1020.0,
        "RENDER ({render_rect:?}) must stay inside 1020 px minimum viewport"
    );

    // Clearing the loop falls back to Full and clears active_export_range.
    app.clear_loop();
    assert_eq!(app.state.effective_export_scope(), ExportScope::Full);
    assert!(app.state.active_export_range().is_none());

    // Clicking LOOP in the UI when a loop is active switches scope back to Loop.
    if let Some(sess) = &mut app.state.session {
        sess.loop_range = Some((48_000 * 2, 48_000 * 6));
        sess.loop_enabled = true;
    }
    let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let out = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut entries = Vec::new();
    for s in &out.shapes {
        collect_text(&s.shape, &mut entries);
    }
    let loop_pos = entries
        .iter()
        .find(|(r, t)| t == "LOOP" && r.top() > 460.0)
        .map(|(r, _)| r.center())
        .expect("LOOP button visible");
    let click_input = egui::RawInput {
        events: vec![
            egui::Event::PointerMoved(loop_pos),
            egui::Event::PointerButton {
                pos: loop_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos: loop_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        ..raw_input
    };
    let _ = ctx.run(click_input, |ctx| app.update_ui(ctx));
    assert_eq!(app.state.effective_export_scope(), ExportScope::Loop);
    let range = app
        .state
        .active_export_range()
        .expect("clicked LOOP sets active_export_range");
    assert!((range.start_sec - 2.0).abs() < 1e-6);
    assert!((range.end_sec.expect("end_sec") - 6.0).abs() < 1e-6);

    // Solo confirmation preserves Loop scope.
    if let Some(sess) = &mut app.state.session {
        sess.tracks[0].solo = true;
    }
    app.state.export_state = ExportUiState::ConfirmSolo;
    assert_eq!(app.state.effective_export_scope(), ExportScope::Loop);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn loop_scope_start_export_renders_range_wav_and_done_state() {
    let dir = temp_config_dir("loop_export_trigger");
    let out_dir = dir.join("out");
    std::fs::create_dir_all(&out_dir).expect("create out dir");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    app.state.ui_mode = roughcut_core::config::UiMode::Master;
    app.state.export_config.formats = vec![roughcut_core::config::ExportFormat::Wav];
    app.state.export_config.output_mode = roughcut_core::config::OutputDirectoryMode::Custom;
    app.state.export_config.output_dir = Some(out_dir.clone());
    attach_dummy_session(&mut app);

    if let Some(sess) = &mut app.state.session {
        sess.loop_range = Some((48_000 * 2, 48_000 * 6));
        sess.loop_enabled = true;
    }
    assert!(app.state.set_export_scope(ExportScope::Loop));

    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1020.0, 640.0),
        )),
        ..Default::default()
    };

    app.start_export(false, &ctx);
    assert!(matches!(app.state.export_state, ExportUiState::Rendering(_)));

    let mut finished_report = None;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
        if let ExportUiState::Done(report) = &app.state.export_state {
            finished_report = Some(report.clone());
            break;
        }
        if let ExportUiState::Failed(err) = &app.state.export_state {
            panic!("loop export failed unexpectedly: {err}");
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let report = finished_report.expect("loop export should reach ExportUiState::Done");
    assert_eq!(report.artifacts.len(), 1);
    let artifact = &report.artifacts[0];
    let filename = artifact
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .expect("utf8 filename");
    assert!(
        filename.contains("_00m02s-00m06s_"),
        "expected timestamp range suffix in filename, got {filename}"
    );
    assert_eq!(artifact.final_frames, 48_000 * 4);
    assert_eq!(artifact.trimmed_leading_frames, 0);

    // Rendering the Done state shows DONE — REVEAL and COPY without panicking.
    let done_out = ctx.run(raw_input, |ctx| app.update_ui(ctx));
    fn collect_done_text(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(t) => out.push(t.galley.text().to_owned()),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect_done_text(s, out);
                }
            }
            _ => {}
        }
    }
    let mut labels = Vec::new();
    for s in &done_out.shapes {
        collect_done_text(&s.shape, &mut labels);
    }
    assert!(
        labels.iter().any(|t| t == "DONE — REVEAL"),
        "expected DONE — REVEAL after loop export completion (got: {labels:?})"
    );
    assert!(
        labels.iter().any(|t| t == "COPY"),
        "expected COPY after loop export completion (got: {labels:?})"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cuts_drawer_crud_sidecar_roundtrip_scope_and_min_viewport_layout() {
    use roughcut_core::config::CutDefinition;

    let dir = temp_config_dir("cuts_drawer_e2e");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    app.state.ui_mode = roughcut_core::config::UiMode::Master;
    attach_dummy_session(&mut app);

    let sidecar_path = dir.join("cuts_test.roughcut.toml");
    if let Some(sess) = &mut app.state.session {
        sess.sidecar_path = sidecar_path.clone();
    }

    // No loop active -> add_cut_from_loop returns None; Cuts scope clamps to Full.
    assert!(app.state.add_cut_from_loop().is_none());
    assert!(!app.state.set_export_scope(ExportScope::Cuts));
    assert_eq!(app.state.effective_export_scope(), ExportScope::Full);

    // Promote two loop ranges out of chronological order -> sorted canonically.
    if let Some(sess) = &mut app.state.session {
        sess.loop_range = Some((48_000 * 10, 48_000 * 16));
        sess.loop_enabled = true;
    }
    let idx_late = app.state.add_cut_from_loop().expect("add late cut");
    assert_eq!(idx_late, 0);

    if let Some(sess) = &mut app.state.session {
        sess.loop_range = Some((48_000 * 2, 48_000 * 7));
        sess.loop_enabled = true;
    }
    let idx_early = app.state.add_cut_from_loop().expect("add early cut");
    assert_eq!(idx_early, 0, "earlier Cut must sort before later Cut");
    assert_eq!(app.state.enabled_cuts_count(), 2);

    // Inline rename.
    assert!(app.state.rename_cut(0, "Opener".to_owned()));
    assert!(app.state.rename_cut(1, "Finale".to_owned()));

    // Audition loads Cut range into player loop.
    let (aud_start, aud_end) = app.state.audition_cut(1).expect("audition Finale");
    assert_eq!((aud_start, aud_end), (48_000 * 10, 48_000 * 16));
    let sess = app.state.session.as_ref().expect("session");
    assert_eq!(sess.loop_range, Some((48_000 * 10, 48_000 * 16)));
    assert!(sess.loop_enabled);

    // Select Cuts scope, clearing the loop must keep Cuts scope active, then toggle one off, then both off -> clamps back to Full.
    assert!(app.state.set_export_scope(ExportScope::Cuts));
    assert_eq!(app.state.effective_export_scope(), ExportScope::Cuts);
    app.clear_loop();
    assert_eq!(
        app.state.effective_export_scope(),
        ExportScope::Cuts,
        "clearing [A, B] loop must not clobber active Cuts export scope"
    );
    assert!(app.state.set_cut_enabled(0, false));
    assert_eq!(app.state.enabled_cuts_count(), 1);
    assert_eq!(app.state.effective_export_scope(), ExportScope::Cuts);
    assert!(app.state.set_cut_enabled(1, false));
    assert_eq!(app.state.enabled_cuts_count(), 0);
    assert_eq!(app.state.effective_export_scope(), ExportScope::Full);

    // Re-enable both and verify ⌘S sidecar round-trip.
    assert!(app.state.set_cut_enabled(0, true));
    assert!(app.state.set_cut_enabled(1, true));
    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let cmd_mods = egui::Modifiers {
        command: true,
        ..Default::default()
    };
    let save_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1020.0, 640.0),
        )),
        modifiers: cmd_mods,
        events: vec![egui::Event::Key {
            key: egui::Key::S,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: cmd_mods,
        }],
        ..Default::default()
    };
    let _ = ctx.run(save_input, |ctx| app.update_ui(ctx));
    let reloaded = ConfigStore::load_sidecar(&sidecar_path)
        .expect("load sidecar")
        .expect("sidecar should exist");
    assert_eq!(
        reloaded.cuts,
        vec![
            CutDefinition::new("Opener", 2.0, 7.0),
            CutDefinition::new("Finale", 10.0, 16.0),
        ]
    );

    // Open CUTS drawer and render at minimum viewport (1020x640).
    app.state.cuts_drawer_open = true;
    app.state.set_export_scope(ExportScope::Cuts);
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1020.0, 640.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let out = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));

    fn collect_text(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
        match shape {
            egui::Shape::Text(t) => out.push((t.visual_bounding_rect(), t.galley.text().to_owned())),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect_text(s, out);
                }
            }
            _ => {}
        }
    }
    let mut texts = Vec::new();
    for s in &out.shapes {
        collect_text(&s.shape, &mut texts);
    }
    assert!(
        texts.iter().any(|(r, t)| t == "CUTS (2)" && r.top() < 120.0),
        "expected CUTS (2) in drawer header"
    );
    assert!(
        texts.iter().any(|(_, t)| t == "+ From Loop"),
        "expected + From Loop button"
    );

    // Check FULL, LOOP, 2 CUTS, and RENDER labels do not overlap at 1020x640.
    let find_rect = |needle: &str| {
        texts
            .iter()
            .find(|(_, t)| t == needle)
            .map(|(r, _)| *r)
            .unwrap_or_else(|| panic!("missing label '{needle}'"))
    };
    let full_r = find_rect("FULL");
    let loop_r = find_rect("LOOP");
    let cuts_r = texts
        .iter()
        .find(|(r, t)| t == "2 CUTS" && r.top() > 500.0)
        .map(|(r, _)| *r)
        .expect("missing bottom-bar 2 CUTS scope label");
    let top_cuts_r = texts
        .iter()
        .find(|(r, t)| t == "CUTS 2" && r.top() < 62.0)
        .map(|(r, _)| *r)
        .expect("missing top-bar CUTS 2 drawer toggle");
    assert!(top_cuts_r.right() <= 1020.0, "top-bar CUTS 2 overflowed: {top_cuts_r:?}");
    let render_r = find_rect("RENDER");
    let aac_r = find_rect("AAC");
    let mp4_r = find_rect("MP4");
    assert!(!full_r.intersects(loop_r), "FULL overlaps LOOP");
    assert!(!full_r.intersects(cuts_r), "FULL overlaps 2 CUTS");
    assert!(!loop_r.intersects(cuts_r), "LOOP overlaps 2 CUTS");
    assert!(!cuts_r.intersects(render_r), "2 CUTS overlaps RENDER");
    assert!(!aac_r.intersects(mp4_r), "AAC overlaps MP4");
    assert!(
        render_r.right() <= mp4_r.right() + 6.0,
        "RENDER ({render_r:?}) pushed past MP4 ({mp4_r:?})"
    );

    // Verify per-Cut progress display format during export.
    app.state.export_state = ExportUiState::Rendering(
        roughcut_core::progress::ProgressEvent::determinate(
            roughcut_core::progress::ProgressStage::Encode,
            0.33,
            "Cut 2/6 — Encoding…",
        ),
    );
    let prog_out = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut prog_texts = Vec::new();
    for s in &prog_out.shapes {
        collect_text(&s.shape, &mut prog_texts);
    }
    assert!(
        prog_texts
            .iter()
            .any(|(_, t)| t == "Cut 2/6 — Encoding…"),
        "expected 'Cut 2/6 — Encoding…' in bottom bar"
    );

    // Delete Cut removes it and updates enabled count.
    assert!(app.state.delete_cut(0));
    assert_eq!(app.state.enabled_cuts_count(), 1);
    assert_eq!(
        app.state.session.as_ref().expect("session").cuts[0].title,
        "Finale"
    );

    // Fresh egui::Context test opening CUTS drawer with 0 Cuts first (exact real user flow),
    // then adding 1st and 2nd Cut across multiple frames: drawer width must stay fixed.
    let fresh_ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&fresh_ctx);
    app.state.set_session_cuts(Vec::new());
    app.state.cuts_drawer_open = true;
    let _ = fresh_ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let empty_out = fresh_ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut empty_texts = Vec::new();
    for s in &empty_out.shapes {
        collect_text(&s.shape, &mut empty_texts);
    }
    let header_left_empty = empty_texts
        .iter()
        .find(|(r, t)| t == "CUTS (0)" && r.top() < 120.0)
        .map(|(r, _)| r.left())
        .expect("missing CUTS (0) header");

    app.state
        .set_session_cuts(vec![CutDefinition::new("Cut 1", 1.0, 4.0)]);
    let _ = fresh_ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let one_out = fresh_ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut one_texts = Vec::new();
    for s in &one_out.shapes {
        collect_text(&s.shape, &mut one_texts);
    }
    let header_left_one = one_texts
        .iter()
        .find(|(r, t)| t == "CUTS (1)" && r.top() < 120.0)
        .map(|(r, _)| r.left())
        .expect("missing CUTS (1) header");
    assert!(
        (header_left_one - header_left_empty).abs() < 0.1,
        "CUTS drawer resized when first Cut was added: empty left={header_left_empty}, one left={header_left_one}"
    );
    assert!(
        (header_left_empty - (1020.0 - 296.0)).abs() < 20.0,
        "CUTS drawer did not stay near exact 296 px width: header_left={header_left_empty}"
    );

    // Check multiple Cuts do not staircase/overflow horizontally across frames.
    app.state.set_session_cuts(vec![
        CutDefinition::new("Cut 1", 1.0, 4.0),
        CutDefinition::new("Cut 2", 5.0, 9.0),
        CutDefinition::new("Cut 3", 10.0, 15.0),
    ]);
    let mut multi_out = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    for _ in 0..3 {
        multi_out = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    }
    let mut multi_texts = Vec::new();
    for s in &multi_out.shapes {
        collect_text(&s.shape, &mut multi_texts);
    }
    let play_rects: Vec<egui::Rect> = multi_texts
        .iter()
        .filter(|(r, t)| t == "▶" && r.left() > 700.0)
        .map(|(r, _)| *r)
        .collect();
    assert_eq!(play_rects.len(), 3, "expected 3 Cut play buttons");
    let first_x = play_rects[0].center().x;
    for r in &play_rects {
        assert!(
            (r.center().x - first_x).abs() < 1.0,
            "Cut row play button drifted horizontally: {play_rects:?}"
        );
        assert!(
            r.right() <= 1020.0,
            "Cut row play button overflowed viewport: {r:?}"
        );
    }
    let del_rects: Vec<egui::Rect> = multi_texts
        .iter()
        .filter(|(r, t)| t == "×" && r.left() > 700.0 && r.top() > 100.0)
        .map(|(r, _)| *r)
        .collect();
    assert_eq!(del_rects.len(), 3, "expected 3 Cut delete buttons");
    let first_del_x = del_rects[0].center().x;
    for r in &del_rects {
        assert!(
            (r.center().x - first_del_x).abs() < 1.0,
            "Cut row delete button drifted horizontally: {del_rects:?}"
        );
        assert!(
            r.right() <= 1020.0,
            "Cut row delete button overflowed viewport: {r:?}"
        );
    }

    // Standalone Cuts TOML serialization sorts canonically and does not touch sidecar.
    let toml_out = app.state.cuts_to_toml().expect("cuts_to_toml");
    let standalone_path = dir.join("standalone.cuts.toml");
    std::fs::write(&standalone_path, &toml_out).expect("write standalone TOML");
    let parsed = ConfigStore::load_sidecar(&standalone_path)
        .expect("load standalone TOML")
        .expect("standalone TOML exists");
    assert_eq!(parsed.cuts.len(), 3);
    assert_eq!(parsed.cuts[0].title, "Cut 1");
    assert_eq!(parsed.cuts[2].title, "Cut 3");
    assert!(toml_out.contains("[[cuts]]"), "expected [[cuts]] tables");
    assert!(
        multi_texts.iter().any(|(_, t)| t == "Copy TOML"),
        "expected Copy TOML button in CUTS drawer footer"
    );
    assert!(
        multi_texts.iter().any(|(_, t)| t == "Export TOML…"),
        "expected Export TOML… button in CUTS drawer footer"
    );

    // Out-of-range Cut audition returns None instead of clamping to EOF.
    app.state
        .set_session_cuts(vec![CutDefinition::new("PastEnd", 99.0, 105.0)]);
    assert!(app.state.audition_cut(0).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cuts_waveform_overlays_detect_cuts_and_cue_markers_e2e() {
    use roughcut_core::config::CutDefinition;
    use roughcut_core::ingest::CueMarker;

    fn collect_text(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
        match shape {
            egui::Shape::Text(t) => out.push((t.visual_bounding_rect(), t.galley.text().to_owned())),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect_text(s, out);
                }
            }
            _ => {}
        }
    }

    fn click_at(
        ctx: &egui::Context,
        app: &mut RoughCutApp,
        size: egui::Vec2,
        pos: egui::Pos2,
    ) -> egui::FullOutput {
        let down = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = ctx.run(down, |ctx| app.update_ui(ctx));
        let up = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events: vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        ctx.run(up, |ctx| app.update_ui(ctx))
    }

    let dir = temp_config_dir("cuts_overlays_discover_e2e");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);

    let mut app = RoughCutApp::new_for_test(store, hub);
    app.state.ui_mode = roughcut_core::config::UiMode::Master;
    attach_dummy_session(&mut app);
    app.state.cuts_drawer_open = true;

    // Populate a 20 s Pass 1 100 ms RMS envelope (200 bins): 1.0..17.5 s active (>= 15 s min Cut).
    let mut env = vec![-80.0_f32; 200];
    for db in &mut env[10..175] {
        *db = -12.0;
    }
    if let Some(sess) = &mut app.state.session {
        sess.analysis = Some(roughcut_core::dsp::SessionAnalysis {
            stems: Vec::new(),
            raw_sum_lufs: -14.0,
            raw_sum_rms_dbfs: -14.0,
            raw_sum_peak_dbfs: -1.0,
            raw_sum_crest_factor_db: 13.0,
            top_energy_timestamps_sec: Vec::new(),
            sum_rms_envelope_dbfs: env,
        });
    }

    let size = egui::vec2(1020.0, 640.0);
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };
    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);

    // 1. Without native Cue Markers, "From Cue Markers" must NOT render; "Detect Cuts" must render.
    let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let out = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut texts = Vec::new();
    for s in &out.shapes {
        collect_text(&s.shape, &mut texts);
    }
    let detect_rect = texts
        .iter()
        .find(|(_, t)| t == "Detect Cuts")
        .map(|(r, _)| *r)
        .expect("expected Detect Cuts button");
    assert!(
        !texts.iter().any(|(_, t)| t == "From Cue Markers"),
        "From Cue Markers must stay hidden when Session has no Cue Markers"
    );

    // 2. With 0 Cuts, clicking Detect Cuts runs immediately without confirmation.
    let _ = click_at(&ctx, &mut app, size, detect_rect.center());
    let sess = app.state.session.as_ref().expect("session");
    assert_eq!(sess.cuts.len(), 1, "expected 1 detected Cut");
    assert_eq!(sess.cuts[0].title, "Cut 01");
    assert!((sess.cuts[0].start_sec - 0.5).abs() < 0.05);
    assert!((sess.cuts[0].end_sec - 18.0).abs() < 0.05);
    assert!(app.pending_cut_replace.is_none());

    // 3. With Cuts already existing, clicking Detect Cuts prompts for confirmation.
    let out2 = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut texts2 = Vec::new();
    for s in &out2.shapes {
        collect_text(&s.shape, &mut texts2);
    }
    let detect_rect2 = texts2
        .iter()
        .find(|(_, t)| t == "Detect Cuts")
        .map(|(r, _)| *r)
        .expect("Detect Cuts button");
    let _ = click_at(&ctx, &mut app, size, detect_rect2.center());
    let prompt_frame = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut prompt_texts = Vec::new();
    for s in &prompt_frame.shapes {
        collect_text(&s.shape, &mut prompt_texts);
    }
    assert!(
        prompt_texts.iter().any(|(_, t)| t == "Replace 1 Cut?"),
        "expected replace confirmation prompt when Cuts already exist"
    );
    let cancel_rect = prompt_texts
        .iter()
        .find(|(_, t)| t == "Cancel")
        .map(|(r, _)| *r)
        .expect("Cancel button");
    let _ = click_at(&ctx, &mut app, size, cancel_rect.center());
    assert!(app.pending_cut_replace.is_none());
    assert_eq!(app.state.session.as_ref().expect("session").cuts.len(), 1);

    // 4. Add native Cue Markers -> "From Cue Markers" appears, prompts when Cuts exist,
    //    and confirming replaces Cuts with titled Cuts from markers.
    if let Some(sess) = &mut app.state.session {
        sess.probe.metadata.cue_markers = vec![
            CueMarker {
                cue_id: 1,
                sample_offset: 48_000,
                time_seconds: 1.0,
                label: "Intro".to_owned(),
            },
            CueMarker {
                cue_id: 2,
                sample_offset: 48_000 * 8,
                time_seconds: 8.0,
                label: "Chorus".to_owned(),
            },
        ];
        if let Some(arc_sess) = sess.session.as_mut() {
            Arc::make_mut(arc_sess).metadata.cue_markers =
                sess.probe.metadata.cue_markers.clone();
        }
    }
    let cue_frame = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut cue_texts = Vec::new();
    for s in &cue_frame.shapes {
        collect_text(&s.shape, &mut cue_texts);
    }
    let cue_btn_rect = cue_texts
        .iter()
        .find(|(_, t)| t == "From Cue Markers")
        .map(|(r, _)| *r)
        .expect("expected From Cue Markers button when Session has Cue Markers");
    assert!(
        cue_btn_rect.right() <= size.x && cue_btn_rect.left() >= size.x - 296.0,
        "From Cue Markers button overflowed 1020x640 CUTS drawer: {cue_btn_rect:?}"
    );
    assert!(
        detect_rect.right() <= size.x && detect_rect.left() >= size.x - 296.0,
        "Detect Cuts button overflowed 1020x640 CUTS drawer: {detect_rect:?}"
    );
    let _ = click_at(&ctx, &mut app, size, cue_btn_rect.center());
    let confirm_frame = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut confirm_texts = Vec::new();
    for s in &confirm_frame.shapes {
        collect_text(&s.shape, &mut confirm_texts);
    }
    let replace_rect = confirm_texts
        .iter()
        .find(|(_, t)| t == "Replace")
        .map(|(r, _)| *r)
        .expect("expected Replace confirmation button");
    let _ = click_at(&ctx, &mut app, size, replace_rect.center());
    let cuts_after_cue = app.state.session.as_ref().expect("session").cuts.clone();
    assert_eq!(
        cuts_after_cue,
        vec![
            CutDefinition::new("Intro", 1.0, 8.0),
            CutDefinition::new("Chorus", 8.0, 20.0),
        ]
    );

    // 5. Waveform overlay renders Cut labels & clicking a Cut label selects it and loads its loop.
    let overlay_frame = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let mut overlay_texts = Vec::new();
    for s in &overlay_frame.shapes {
        collect_text(&s.shape, &mut overlay_texts);
    }
    let intro_overlay_rect = overlay_texts
        .iter()
        .find(|(r, t)| t == "Intro" && r.left() < 700.0)
        .map(|(r, _)| *r)
        .expect("expected Intro Cut overlay label on waveform");
    assert!(
        overlay_texts
            .iter()
            .any(|(r, t)| t == "Chorus" && r.left() < 700.0),
        "expected Chorus Cut overlay label on waveform"
    );
    let _ = click_at(&ctx, &mut app, size, intro_overlay_rect.center());
    assert_eq!(app.state.selected_cut_index, Some(0));
    let sess_after_click = app.state.session.as_ref().expect("session");
    assert_eq!(sess_after_click.loop_range, Some((48_000, 48_000 * 8)));
    assert!(sess_after_click.loop_enabled);

    // 6. Real pointer drag on Intro's right handle adjusts its end boundary (clear loop first
    //    so active [B] handle doesn't intercept the drag).
    app.clear_loop();
    let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let chorus_label_rect = overlay_texts
        .iter()
        .find(|(r, t)| t == "Chorus" && r.left() < 700.0)
        .map(|(r, _)| *r)
        .expect("expected Chorus overlay label on waveform");
    let handle_x = chorus_label_rect.left() - 8.0;
    let handle_y = chorus_label_rect.center().y + 30.0;
    let start_pos = egui::pos2(handle_x, handle_y);
    let drag_target = egui::pos2(handle_x + 40.0, handle_y);
    let drag_down = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        events: vec![
            egui::Event::PointerMoved(start_pos),
            egui::Event::PointerButton {
                pos: start_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        ..Default::default()
    };
    let _ = ctx.run(drag_down, |ctx| app.update_ui(ctx));
    let drag_move = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        events: vec![egui::Event::PointerMoved(drag_target)],
        ..Default::default()
    };
    let _ = ctx.run(drag_move, |ctx| app.update_ui(ctx));
    let drag_up = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        events: vec![egui::Event::PointerButton {
            pos: drag_target,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    let _ = ctx.run(drag_up, |ctx| app.update_ui(ctx));
    let after_drag = &app.state.session.as_ref().expect("session").cuts;
    let intro_after = after_drag
        .iter()
        .find(|c| c.title == "Intro")
        .expect("Intro cut should still exist");
    assert!(
        intro_after.end_sec > 8.1,
        "expected dragging Intro's right handle to increase end_sec past 8.1, got {intro_after:?}"
    );

    // 7. From Cue Markers with 0 Cuts runs immediately without confirmation.
    app.state.set_session_cuts(Vec::new());
    let _ = click_at(&ctx, &mut app, size, cue_btn_rect.center());
    assert!(app.pending_cut_replace.is_none());
    assert_eq!(app.state.session.as_ref().expect("session").cuts.len(), 2);

    // 8. Clamping invariant on update_cut_bounds: [0, duration] with end > start.
    assert_eq!(app.state.update_cut_bounds(0, -5.0, 0.0), Some(0));
    let clamped = &app.state.session.as_ref().expect("session").cuts[0];
    assert_eq!(clamped.start_sec, 0.0);
    assert!(clamped.end_sec > clamped.start_sec);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mp4_pill_popover_persists_settings_and_shows_diagnostics() {
    use roughcut_core::config::{ExportFormat, VideoAspect, VideoFps, VideoStyle};

    let dir = temp_config_dir("mp4_popover");
    let store = ConfigStore::from_dir(&dir);
    store.init().expect("init store");
    let hub = FileOpenHub::new_with_cli_arg(None);
    let mut app = RoughCutApp::new_for_test(store, hub);
    app.state.ui_mode = roughcut_core::config::UiMode::Master;
    app.ffmpeg_available = true;
    attach_dummy_session(&mut app);

    let ctx = egui::Context::default();
    crate::theme::apply_industrial_theme(&ctx);
    let size = egui::vec2(1020.0, 640.0);
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };

    fn collect_text(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
        match shape {
            egui::Shape::Text(t) => out.push((t.visual_bounding_rect(), t.galley.text().to_owned())),
            egui::Shape::Vec(v) => {
                for child in v {
                    collect_text(child, out);
                }
            }
            _ => {}
        }
    }
    fn click_at(
        ctx: &egui::Context,
        app: &mut RoughCutApp,
        size: egui::Vec2,
        pos: egui::Pos2,
    ) -> egui::FullOutput {
        let down = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = ctx.run(down, |ctx| app.update_ui(ctx));
        let up = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events: vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        ctx.run(up, |ctx| app.update_ui(ctx))
    }

    let texts_of = |out: &egui::FullOutput| {
        let mut texts = Vec::new();
        for s in &out.shapes {
            collect_text(&s.shape, &mut texts);
        }
        texts
    };
    let find_text = |texts: &[(egui::Rect, String)], needle: &str| {
        texts
            .iter()
            .find(|(_, t)| t == needle)
            .map(|(r, _)| *r)
            .unwrap_or_else(|| panic!("missing text '{needle}'"))
    };

    // Warm up layout so TopBottomPanel heights settle before inspecting text rects.
    let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    // 1. Toggle MP4 active via its micro-pill.
    let out1 = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let t1 = texts_of(&out1);
    let mp4_rect = find_text(&t1, "MP4");
    let _ = click_at(&ctx, &mut app, size, mp4_rect.center());
    assert!(app.state.export_config.formats.contains(&ExportFormat::Mp4));

    // 2. Click the active gear trigger to open the inline popover.
    let out2 = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let t2 = texts_of(&out2);
    let gear_rect = find_text(&t2, "⚙");
    let _ = click_at(&ctx, &mut app, size, gear_rect.center());
    assert!(app.mp4_popover_open);

    // 3. Select 16:9, Goniometer, and 24 fps; verify persistence to GlobalConfig.
    let out3 = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let t3 = texts_of(&out3);
    assert!(t3.iter().any(|(_, t)| t == "MP4 clip settings"));
    let aspect_rect = find_text(&t3, "16:9");
    let _ = click_at(&ctx, &mut app, size, aspect_rect.center());
    let out4 = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let style_rect = find_text(&texts_of(&out4), "Goniometer");
    let _ = click_at(&ctx, &mut app, size, style_rect.center());
    let out5 = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let fps_rect = find_text(&texts_of(&out5), "24");
    let _ = click_at(&ctx, &mut app, size, fps_rect.center());

    let reloaded = ConfigStore::from_dir(&dir)
        .load_global()
        .expect("reload global config");
    assert_eq!(reloaded.export.video.aspect, VideoAspect::Landscape16x9);
    assert_eq!(reloaded.export.video.style, VideoStyle::Goniometer);
    assert_eq!(reloaded.export.video.fps, VideoFps::Fps24);

    // 4. Missing ffmpeg surfaces actionable diagnostic in popover and guard helper.
    app.ffmpeg_available = false;
    let out_missing = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    assert!(
        texts_of(&out_missing)
            .iter()
            .any(|(_, t)| t.contains("ffmpeg is required")),
        "expected missing-ffmpeg diagnostic in MP4 popover"
    );
    assert!(mp4_export_guard(false, None).is_err_and(|m| m.contains("ffmpeg") && m.contains("Windows")));

    // 5. > 90 s scope shows actionable warning when ffmpeg is available.
    app.ffmpeg_available = true;
    app.state.export_state = ExportUiState::Idle;
    if let Some(sess) = &mut app.state.session {
        sess.probe.metadata.num_frames = 48_000 * 125;
        sess.session = None;
    }
    let out_long = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let long_texts = texts_of(&out_long);
    assert!(
        long_texts
            .iter()
            .any(|(_, t)| t.contains("Clip is 2:05 (max 1:30)")),
        "expected human mm:ss > 90 s warning in MP4 popover"
    );
    app.start_export(false, &ctx);
    assert!(matches!(
        &app.state.export_state,
        ExportUiState::Failed(msg) if msg.contains("max 1:30")
    ));

    // Clicking "Set 1:30 Loop" drops a 90 s loop bracket, switches scope to Loop, and clears the warning.
    let set_loop_rect = find_text(&long_texts, "Set 1:30 Loop");
    let _ = click_at(&ctx, &mut app, size, set_loop_rect.center());
    assert_eq!(app.state.effective_export_scope(), ExportScope::Loop);
    let (loop_a, loop_b) = app
        .state
        .valid_loop_range_secs()
        .expect("90 s loop should be set");
    assert!(((loop_b - loop_a) - 90.0).abs() < 0.05);
    assert!(app.state.mp4_scope_duration_exceeds_limit().is_none());

    // Verify the transport loop readout chip renders start–end (1:30).
    let out_chip = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    assert!(
        texts_of(&out_chip)
            .iter()
            .any(|(_, t)| t.contains('–') && t.contains("(1:30)")),
        "expected loop readout chip with start–end (1:30)"
    );

    // Switching back to Full and enabling "Allow long MP4" persists allow_long_video = true.
    app.state.set_export_scope(ExportScope::Full);
    let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
    let out_full_again = ctx.run(raw_input, |ctx| app.update_ui(ctx));
    let allow_rect = find_text(&texts_of(&out_full_again), "Allow long MP4");
    let _ = click_at(&ctx, &mut app, size, allow_rect.center());
    let reloaded_allow = ConfigStore::from_dir(&dir)
        .load_global()
        .expect("reload global config after allow_long_video");
    assert!(reloaded_allow.export.video.allow_long_video);

    let _ = std::fs::remove_dir_all(&dir);
}
