use super::*;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(label: &str) -> Self {
        let seq = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "roughcut-config-test-{}-{}-{}",
            label,
            std::process::id(),
            seq
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn defaults_match_frozen_specs() {
    let cfg = GlobalConfig::default();
    cfg.validate().expect("default GlobalConfig must be valid");

    assert_eq!(cfg.version, CONFIG_SCHEMA_VERSION);
    assert_eq!(cfg.defaults.flavor, "swiss-71");
    assert_eq!(cfg.defaults.setup, None);
    assert!((cfg.defaults.auto_gain_target_dbfs - (-18.0)).abs() < f32::EPSILON);
    assert!((cfg.defaults.subsonic_hpf_hz - 35.0).abs() < f32::EPSILON);
    assert!((cfg.defaults.tame_crest_threshold_db - 16.0).abs() < f32::EPSILON);
    assert!(!cfg.defaults.include_silent_tracks);

    assert!((cfg.defaults.macros.drive - 0.5).abs() < f32::EPSILON);
    assert!((cfg.defaults.macros.glue - 0.5).abs() < f32::EPSILON);
    assert!((cfg.defaults.macros.tone - 0.0).abs() < f32::EPSILON);
    assert!((cfg.defaults.macros.width - 1.0).abs() < f32::EPSILON);

    assert_eq!(
        cfg.export.formats,
        vec![ExportFormat::Wav, ExportFormat::Mp3Chat]
    );
    assert!((cfg.export.target_lufs - (-14.0)).abs() < f32::EPSILON);
    assert!((cfg.export.lossless_true_peak_dbtp - (-1.0)).abs() < f32::EPSILON);
    assert!((cfg.export.lossy_true_peak_dbtp - (-1.5)).abs() < f32::EPSILON);
    assert_eq!(cfg.export.wav_bit_depth, WavBitDepth::Pcm24);
    assert_eq!(cfg.export.output_mode, OutputDirectoryMode::Subfolder);
    assert_eq!(cfg.export.output_subfolder, "RoughCut");
    assert_eq!(cfg.export.output_dir, None);
    assert_eq!(cfg.export.trim_silence, None);
    assert!((cfg.export.silence_threshold_dbfs - (-55.0)).abs() < f32::EPSILON);
    assert!((cfg.export.silence_preroll_sec - 1.0).abs() < f32::EPSILON);
    assert!((cfg.export.silence_fade_ms - 100.0).abs() < f32::EPSILON);
    assert_eq!(cfg.export.max_size_mb, None);
    assert!(cfg.export.embed_cover_art);
    assert!(cfg.metadata.preserve_riff_chunks);
    assert!(cfg.ui.stems_drawer_open);
    assert_eq!(cfg.ui.mode, UiMode::Master);
    assert!(cfg.ui.recent_sessions.is_empty());
}

#[test]
fn ui_mode_round_trips_and_defaults_to_master() {
    let mut cfg = GlobalConfig::default();
    assert_eq!(cfg.ui.mode, UiMode::Master);

    cfg.ui.mode = UiMode::Player;
    let toml_player = toml::to_string(&cfg).expect("serialize player mode");
    assert!(toml_player.contains("mode = \"player\""), "{toml_player}");
    let decoded_player: GlobalConfig =
        toml::from_str(&toml_player).expect("deserialize player mode");
    assert_eq!(decoded_player.ui.mode, UiMode::Player);

    cfg.ui.mode = UiMode::Master;
    let toml_master = toml::to_string(&cfg).expect("serialize master mode");
    assert!(toml_master.contains("mode = \"master\""), "{toml_master}");
    let decoded_master: GlobalConfig =
        toml::from_str(&toml_master).expect("deserialize master mode");
    assert_eq!(decoded_master.ui.mode, UiMode::Master);

    let legacy_toml = "[ui]\nstems_drawer_open = false\n";
    let decoded_legacy: GlobalConfig =
        toml::from_str(legacy_toml).expect("deserialize legacy config without mode");
    assert!(!decoded_legacy.ui.stems_drawer_open);
    assert_eq!(decoded_legacy.ui.mode, UiMode::Master);
}

#[test]
fn flavor_engine_and_export_format_contracts() {
    let expected_flavors = [
        (FlavorEngine::Swiss71, "swiss-71", "SWISS 71", "SWISS-71"),
        (FlavorEngine::Tube60, "tube-60", "TUBE 60", "TUBE-60"),
        (FlavorEngine::Brit70, "brit-70", "BRIT 70", "BRIT-70"),
        (FlavorEngine::Us2520, "us-2520", "US 2520", "US-2520"),
        (FlavorEngine::VcaBus, "vca-bus", "VCA BUS", "VCA-BUS"),
    ];
    assert_eq!(FlavorEngine::all().len(), expected_flavors.len());

    for (engine, id, label, tag) in expected_flavors {
        assert_eq!(engine.id(), id);
        assert_eq!(engine.to_string(), id);
        assert_eq!(engine.display_name(), label);
        assert_eq!(engine.filename_tag(), tag);
        assert_eq!(FlavorEngine::from_str(id).expect("parse id"), engine);
        assert_eq!(
            FlavorEngine::from_str(&id.to_ascii_uppercase()).expect("case-insensitive"),
            engine
        );
    }
    assert!(FlavorEngine::from_str("unknown-flavor").is_err());

    let expected_formats = [
        (ExportFormat::Wav, "wav", "wav", false, -1.0, false),
        (ExportFormat::Flac, "flac", "flac", false, -1.0, false),
        (ExportFormat::Mp3Hq, "mp3-hq", "mp3", true, -1.5, true),
        (ExportFormat::Mp3Chat, "mp3-chat", "mp3", true, -1.5, true),
        (ExportFormat::Mp3Light, "mp3-light", "mp3", true, -1.5, true),
        (ExportFormat::Aac, "aac", "m4a", true, -1.5, true),
        (ExportFormat::Mp4, "mp4", "mp4", true, -1.5, true),
    ];

    let export_cfg = ExportConfig::default();
    for (fmt, id, ext, lossy, tp, trim) in expected_formats {
        assert_eq!(fmt.id(), id);
        assert_eq!(fmt.to_string(), id);
        assert_eq!(fmt.extension(), ext);
        assert_eq!(fmt.is_lossy(), lossy);
        assert!((fmt.true_peak_ceiling_dbtp() - tp).abs() < f32::EPSILON);
        assert_eq!(fmt.default_trim_silence(), trim);
        assert_eq!(export_cfg.should_trim_silence(fmt), trim);
        assert!((export_cfg.true_peak_ceiling_for(fmt) - tp).abs() < f32::EPSILON);
        assert_eq!(ExportFormat::from_str(id).expect("parse format"), fmt);
    }
    assert!(ExportFormat::from_str("ogg").is_err());
}

#[test]
fn video_export_config_defaults_parsing_and_overrides() {
    let default_cfg = ExportConfig::default().video;
    assert_eq!(default_cfg.aspect, VideoAspect::Vertical9x16);
    assert_eq!(default_cfg.style, VideoStyle::Auto);
    assert_eq!(default_cfg.fps, VideoFps::Fps30);
    assert!(!default_cfg.allow_long_video);

    assert_eq!(VideoAspect::Vertical9x16.dimensions_1080p(), (1080, 1920));
    assert_eq!(VideoAspect::Square1x1.dimensions_1080p(), (1080, 1080));
    assert_eq!(VideoAspect::Landscape16x9.dimensions_1080p(), (1920, 1080));
    assert_eq!(VideoAspect::Vertical9x16.dimensions_720p(), (720, 1280));
    assert_eq!(VideoAspect::Square1x1.dimensions_720p(), (720, 720));
    assert_eq!(VideoAspect::Landscape16x9.dimensions_720p(), (1280, 720));

    let raw_toml = r#"
[export]
formats = ["mp4"]

[export.video]
aspect = "1:1"
style = "terrain"
fps = 24
allow_long_video = true
"#;
    let parsed: GlobalConfig = toml::from_str(raw_toml).expect("parse video config TOML");
    assert_eq!(parsed.export.formats, vec![ExportFormat::Mp4]);
    assert_eq!(parsed.export.video.aspect, VideoAspect::Square1x1);
    assert_eq!(parsed.export.video.style, VideoStyle::Terrain);
    assert_eq!(parsed.export.video.fps, VideoFps::Fps24);
    assert!(parsed.export.video.allow_long_video);

    let roundtrip = toml::to_string(&parsed).expect("serialize video config TOML");
    let reparsed: GlobalConfig = toml::from_str(&roundtrip).expect("reparse video config TOML");
    assert_eq!(reparsed.export.video, parsed.export.video);

    // Invalid values must be rejected.
    let bad_fps = "[export.video]\nfps = 60\n";
    assert!(toml::from_str::<GlobalConfig>(bad_fps).is_err());
    let bad_aspect = "[export.video]\naspect = \"4:3\"\n";
    assert!(toml::from_str::<GlobalConfig>(bad_aspect).is_err());
    let bad_style = "[export.video]\nstyle = \"waterfall\"\n";
    assert!(toml::from_str::<GlobalConfig>(bad_style).is_err());

    // Sidecar / runtime override precedence.
    let mut cfg = ExportConfig::default();
    let ov = ExportOverrides {
        video: VideoExportOverrides {
            aspect: Some(VideoAspect::Landscape16x9),
            style: Some(VideoStyle::Goniometer),
            fps: Some(VideoFps::Fps24),
            allow_long_video: Some(true),
        },
        ..ExportOverrides::default()
    };
    cfg.apply_overrides(&ov);
    assert_eq!(cfg.video.aspect, VideoAspect::Landscape16x9);
    assert_eq!(cfg.video.style, VideoStyle::Goniometer);
    assert_eq!(cfg.video.fps, VideoFps::Fps24);
    assert!(cfg.video.allow_long_video);
}

#[test]
fn global_config_partial_toml_and_roundtrip() {
    let partial_toml = r#"
[defaults]
flavor = "brit-70"

[export]
max_size_mb = 95.0
"#;
    let parsed: GlobalConfig = toml::from_str(partial_toml).expect("parse partial config");
    parsed.validate().expect("partial config must validate");
    assert_eq!(parsed.version, 1);
    assert_eq!(parsed.defaults.flavor, "brit-70");
    assert!((parsed.defaults.auto_gain_target_dbfs - (-18.0)).abs() < f32::EPSILON);
    assert!((parsed.defaults.macros.width - 1.0).abs() < f32::EPSILON);
    assert_eq!(parsed.export.max_size_mb, Some(95.0));
    assert_eq!(
        parsed.export.formats,
        vec![ExportFormat::Wav, ExportFormat::Mp3Chat]
    );

    let encoded = toml::to_string_pretty(&parsed).expect("serialize GlobalConfig");
    let roundtrip: GlobalConfig = toml::from_str(&encoded).expect("roundtrip GlobalConfig");
    assert_eq!(parsed, roundtrip);
}

#[test]
fn setup_flavor_and_sidecar_toml_roundtrip() {
    let mut setup = SetupProfile::new("field-rig");
    setup.description = Some("4-stem stereo synth + drum rig".to_owned());
    setup.auto_gain_target_dbfs = Some(-16.5);
    setup.subsonic_hpf_hz = Some(40.0);
    setup.tame_crest_threshold_db = Some(14.5);
    setup.include_silent_tracks = Some(true);
    setup.tracks.push(TrackOverride {
        track_index: 1,
        label: Some("Drums".to_owned()),
        trim_db: Some(-1.5),
        pan: Some(0.0),
        tame: Some(true),
        mute: Some(false),
        solo: Some(false),
        polarity_invert: Some(true),
        rumble_cut: Some(true),
    });
    setup.tracks.push(TrackOverride {
        track_index: 2,
        label: Some("Bass Synth".to_owned()),
        trim_db: Some(2.0),
        pan: Some(-0.25),
        tame: Some(false),
        mute: None,
        solo: None,
        polarity_invert: None,
        rumble_cut: None,
    });
    setup.validate().expect("valid setup");

    let setup_toml = toml::to_string_pretty(&setup).expect("serialize SetupProfile");
    let setup_rt: SetupProfile = toml::from_str(&setup_toml).expect("deserialize SetupProfile");
    assert_eq!(setup, setup_rt);

    let flavor_full = FlavorProfile {
        name: "warm-cassette".to_owned(),
        description: Some("Driven portable tape preset".to_owned()),
        engine: FlavorEngine::Swiss71,
        macros: MacroOverrides {
            drive: Some(0.75),
            glue: Some(0.60),
            tone: Some(-0.2),
            width: Some(1.15),
        },
    };
    flavor_full.validate().expect("valid flavor");
    let flavor_toml = toml::to_string_pretty(&flavor_full).expect("serialize FlavorProfile");
    let flavor_rt: FlavorProfile =
        toml::from_str(&flavor_toml).expect("deserialize FlavorProfile");
    assert_eq!(flavor_full, flavor_rt);

    let flavor_empty_macros = FlavorProfile::new("clean-vca", FlavorEngine::VcaBus);
    let flavor_empty_toml =
        toml::to_string_pretty(&flavor_empty_macros).expect("serialize bare FlavorProfile");
    let flavor_empty_rt: FlavorProfile =
        toml::from_str(&flavor_empty_toml).expect("deserialize bare FlavorProfile");
    assert_eq!(flavor_empty_macros, flavor_empty_rt);

    let sidecar = SessionSidecar {
        version: 1,
        setup: Some("field-rig".to_owned()),
        flavor: Some("tube-60".to_owned()),
        macros: MacroOverrides {
            drive: Some(0.65),
            glue: None,
            tone: Some(0.15),
            width: None,
        },
        auto_gain_target_dbfs: None,
        auto_trim_mode: None,
        subsonic_hpf_hz: None,
        tame_crest_threshold_db: None,
        include_silent_tracks: None,
        export: ExportOverrides {
            formats: Some(vec![ExportFormat::Flac, ExportFormat::Aac]),
            trim_silence: Some(true),
            max_size_mb: Some(50.0),
            ..ExportOverrides::default()
        },
        metadata: MetadataOverrides {
            title: Some("Midnight Jam".to_owned()),
            artist: Some("Studio A".to_owned()),
            bpm: Some(124.5),
            ..MetadataOverrides::default()
        },
        tracks: vec![TrackOverride {
            track_index: 1,
            label: None,
            trim_db: Some(1.0),
            pan: None,
            tame: None,
            mute: Some(true),
            solo: Some(false),
            polarity_invert: None,
            rumble_cut: None,
        }],
        cuts: Vec::new(),
    };
    sidecar.validate().expect("valid sidecar");
    let sidecar_toml = toml::to_string_pretty(&sidecar).expect("serialize sidecar");
    let sidecar_rt: SessionSidecar = toml::from_str(&sidecar_toml).expect("deserialize sidecar");
    assert_eq!(sidecar, sidecar_rt);
}

#[test]
fn sidecar_cuts_roundtrip_canonical_order_and_validation() {
    let tmp = TempTestDir::new("sidecar_cuts");
    let sidecar_path = tmp.path().join("jam.roughcut.toml");

    // Existing v1 sidecar without [[cuts]] loads unchanged.
    std::fs::write(&sidecar_path, "version = 1\nflavor = \"tube-60\"\n")
        .expect("write legacy sidecar");
    let legacy = ConfigStore::load_sidecar(&sidecar_path)
        .expect("load legacy sidecar")
        .expect("sidecar present");
    assert_eq!(legacy.version, CONFIG_SCHEMA_VERSION);
    assert!(legacy.cuts.is_empty());

    // Saving unordered cuts canonically sorts by start_sec asc, tie-break end_sec asc.
    let sidecar = SessionSidecar {
        cuts: vec![
            CutDefinition {
                title: "Late Song".to_owned(),
                start_sec: 120.0,
                end_sec: 180.0,
                enabled: false,
                fade_in_ms: Some(25.0),
                fade_out_ms: Some(0.0),
            },
            CutDefinition::new("First Long", 10.0, 60.0),
            CutDefinition::new("First Short", 10.0, 40.0),
        ],
        ..SessionSidecar::default()
    };
    ConfigStore::save_sidecar(&sidecar_path, &sidecar).expect("save sidecar with cuts");
    let loaded = ConfigStore::load_sidecar(&sidecar_path)
        .expect("load sidecar with cuts")
        .expect("sidecar present");
    assert_eq!(loaded.version, CONFIG_SCHEMA_VERSION);
    let titles: Vec<&str> = loaded.cuts.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, vec!["First Short", "First Long", "Late Song"]);
    assert!(loaded.cuts[0].enabled);
    assert!(!loaded.cuts[2].enabled);
    assert_eq!(loaded.cuts[2].fade_in_ms, Some(25.0));
    assert_eq!(loaded.cuts[2].fade_out_ms, Some(0.0));

    // Default `enabled = true` when omitted in TOML.
    let raw_toml = r#"
version = 1

[[cuts]]
title = "Opener"
start_sec = 0.0
end_sec = 30.5
"#;
    std::fs::write(&sidecar_path, raw_toml).expect("write raw cuts toml");
    let parsed = ConfigStore::load_sidecar(&sidecar_path)
        .expect("load raw cuts")
        .expect("present");
    assert_eq!(parsed.cuts.len(), 1);
    assert!(parsed.cuts[0].enabled);

    // Invalid cuts are rejected.
    let invalid_cases = [
        CutDefinition::new("Equal bounds", 10.0, 10.0),
        CutDefinition::new("Reversed", 20.0, 10.0),
        CutDefinition::new("Negative start", -1.0, 5.0),
        CutDefinition::new("NaN start", f64::NAN, 5.0),
        CutDefinition::new("Inf end", 0.0, f64::INFINITY),
        CutDefinition {
            title: "Neg fade in".to_owned(),
            start_sec: 0.0,
            end_sec: 5.0,
            enabled: true,
            fade_in_ms: Some(-1.0),
            fade_out_ms: None,
        },
        CutDefinition {
            title: "NaN fade out".to_owned(),
            start_sec: 0.0,
            end_sec: 5.0,
            enabled: true,
            fade_in_ms: None,
            fade_out_ms: Some(f32::NAN),
        },
        CutDefinition::new("   ", 0.0, 5.0),
    ];
    for bad in invalid_cases {
        let err = bad.validate().expect_err(&format!("expected error for {bad:?}"));
        assert!(matches!(err, ConfigError::Validation(_)));
    }
}

#[test]
fn validation_rejects_invalid_values() {
    let mut cfg = GlobalConfig::default();
    cfg.defaults.macros.drive = 1.2;
    assert!(matches!(cfg.validate(), Err(ConfigError::Validation(_))));

    let mut cfg = GlobalConfig::default();
    cfg.defaults.macros.tone = f32::NAN;
    assert!(matches!(cfg.validate(), Err(ConfigError::Validation(_))));

    let mut cfg = GlobalConfig::default();
    cfg.defaults.macros.width = 2.5;
    assert!(matches!(cfg.validate(), Err(ConfigError::Validation(_))));

    let mut cfg = GlobalConfig::default();
    cfg.export.formats.clear();
    assert!(matches!(cfg.validate(), Err(ConfigError::Validation(_))));

    let mut cfg = GlobalConfig::default();
    cfg.export.max_size_mb = Some(0.0);
    assert!(matches!(cfg.validate(), Err(ConfigError::Validation(_))));

    let cfg = GlobalConfig {
        version: 99,
        ..GlobalConfig::default()
    };
    assert!(matches!(cfg.validate(), Err(ConfigError::Validation(_))));

    let mut zero_idx = TrackOverride::new(0);
    zero_idx.trim_db = Some(0.0);
    assert!(matches!(
        zero_idx.validate(),
        Err(ConfigError::Validation(_))
    ));

    let mut bad_trim = TrackOverride::new(1);
    bad_trim.trim_db = Some(30.0);
    assert!(matches!(
        bad_trim.validate(),
        Err(ConfigError::Validation(_))
    ));

    let mut bad_pan = TrackOverride::new(1);
    bad_pan.pan = Some(-1.1);
    assert!(matches!(bad_pan.validate(), Err(ConfigError::Validation(_))));

    for invalid_name in ["", "   ", ".hidden", "../evil", "a/b", "a\\b", "bad:name"] {
        assert!(
            matches!(
                validate_profile_name(invalid_name),
                Err(ConfigError::InvalidProfileName(_))
            ),
            "expected '{invalid_name}' to be rejected"
        );
    }
    validate_profile_name("live-rig_01").expect("valid profile name");

    // Bad TOML syntax via ConfigStore::load_global
    let tmp = TempTestDir::new("bad-toml");
    let store = ConfigStore::from_dir(tmp.path());
    fs::write(store.config_file_path(), "defaults = [unclosed").expect("write malformed toml");
    assert!(matches!(
        store.load_global(),
        Err(ConfigError::TomlDeserialize { .. })
    ));

    // Custom output_mode without output_dir fails final resolution validation.
    let global = GlobalConfig::default();
    let runtime = RuntimeOverrides {
        export: ExportOverrides {
            output_mode: Some(OutputDirectoryMode::Custom),
            ..ExportOverrides::default()
        },
        ..RuntimeOverrides::default()
    };
    assert!(matches!(
        resolve_config(&global, None, None, None, &runtime),
        Err(ConfigError::Validation(_))
    ));
}

#[test]
fn config_store_resolution_precedence_and_init() {
    let cli_path = Path::new("/tmp/cli-roughcut-cfg");
    let env_path = OsStr::new("/tmp/env-roughcut-cfg");

    let resolved_cli =
        ConfigStore::resolve_with_env(Some(cli_path), Some(env_path)).expect("cli wins");
    assert_eq!(resolved_cli.root_dir(), cli_path);

    let resolved_env = ConfigStore::resolve_with_env(None, Some(env_path)).expect("env wins");
    assert_eq!(resolved_env.root_dir(), Path::new("/tmp/env-roughcut-cfg"));

    let resolved_empty_env =
        ConfigStore::resolve_with_env(None, Some(OsStr::new(""))).expect("blank env ignored");
    assert_ne!(resolved_empty_env.root_dir(), Path::new(""));

    let resolved_os = ConfigStore::resolve_with_env(None, None).expect("os default resolves");
    #[cfg(target_os = "windows")]
    assert!(resolved_os
        .root_dir()
        .ends_with(Path::new("roughcut").join("config")));
    #[cfg(not(target_os = "windows"))]
    assert!(resolved_os.root_dir().ends_with("roughcut"));

    let tmp = TempTestDir::new("store-init");
    let store = ConfigStore::from_dir(tmp.path().join("cfg"));
    let cfg_file = store.init().expect("init succeeds");
    assert!(cfg_file.is_file());
    assert!(store.setups_dir().is_dir());
    assert!(store.flavors_dir().is_dir());

    let mut custom = store.load_global().expect("load initialized config");
    custom.defaults.flavor = "vca-bus".to_owned();
    store.save_global(&custom).expect("save custom global");

    // Re-running init() must NOT overwrite user-modified config.toml.
    store.init().expect("second init is idempotent");
    let reloaded = store.load_global().expect("reload after second init");
    assert_eq!(reloaded.defaults.flavor, "vca-bus");
}

#[test]
fn profile_crud_and_recent_sessions() {
    let tmp = TempTestDir::new("profiles");
    let store = ConfigStore::from_dir(tmp.path());

    assert!(store.list_setups().expect("empty setups").is_empty());
    assert!(store.list_flavors().expect("empty flavors").is_empty());

    let mut s2 = SetupProfile::new("zeta-rig");
    s2.tracks.push(TrackOverride::new(1));
    let mut s1 = SetupProfile::new("alpha-rig");
    s1.auto_gain_target_dbfs = Some(-20.0);
    store.save_setup(&s2).expect("save s2");
    store.save_setup(&s1).expect("save s1");

    assert_eq!(
        store.list_setups().expect("list setups"),
        vec!["alpha-rig".to_owned(), "zeta-rig".to_owned()]
    );
    assert_eq!(store.load_setup("alpha-rig").expect("load s1"), s1);
    assert!(matches!(
        store.load_setup("missing-rig"),
        Err(ConfigError::SetupNotFound { .. })
    ));

    let f1 = FlavorProfile {
        name: "tape-hot".to_owned(),
        description: None,
        engine: FlavorEngine::Swiss71,
        macros: MacroOverrides {
            drive: Some(0.8),
            ..MacroOverrides::default()
        },
    };
    let f2 = FlavorProfile::new("airy-bus", FlavorEngine::VcaBus);
    store.save_flavor(&f1).expect("save f1");
    store.save_flavor(&f2).expect("save f2");

    assert_eq!(
        store.list_flavors().expect("list flavors"),
        vec!["airy-bus".to_owned(), "tape-hot".to_owned()]
    );
    assert_eq!(store.load_flavor("tape-hot").expect("load f1"), f1);
    assert!(matches!(
        store.load_flavor("missing-flavor"),
        Err(ConfigError::FlavorNotFound { .. })
    ));

    let mut ui = UiConfig::default();
    for i in 1..=7 {
        ui.push_recent_session(PathBuf::from(format!("/sessions/jam_{i}.tp7")));
    }
    assert_eq!(ui.recent_sessions.len(), 5);
    assert_eq!(ui.recent_sessions[0], PathBuf::from("/sessions/jam_7.tp7"));
    assert_eq!(ui.recent_sessions[4], PathBuf::from("/sessions/jam_3.tp7"));

    // Pushing an existing entry moves it to front without duplicating.
    ui.push_recent_session(PathBuf::from("/sessions/jam_4.tp7"));
    assert_eq!(ui.recent_sessions.len(), 5);
    assert_eq!(ui.recent_sessions[0], PathBuf::from("/sessions/jam_4.tp7"));
    assert_eq!(ui.recent_sessions[1], PathBuf::from("/sessions/jam_7.tp7"));
}

#[test]
fn sidecar_path_resolution_and_persistence() {
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/take01.wav")),
        PathBuf::from("/jams/take01.roughcut.toml")
    );
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/take02.WV")),
        PathBuf::from("/jams/take02.roughcut.toml")
    );
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/take03.flac")),
        PathBuf::from("/jams/take03.roughcut.toml")
    );
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/jam.rf64")),
        PathBuf::from("/jams/jam.roughcut.toml")
    );
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/session01.tp7")),
        PathBuf::from("/jams/session01.roughcut.toml")
    );
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/session01.tp7/manifest.json")),
        PathBuf::from("/jams/session01.roughcut.toml")
    );
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/session01.mka")),
        PathBuf::from("/jams/session01.roughcut.toml")
    );
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/stem_folder")),
        PathBuf::from("/jams/stem_folder.roughcut.toml")
    );
    assert_eq!(
        ConfigStore::sidecar_path_for_source(Path::new("/jams/2026.11.18_jam")),
        PathBuf::from("/jams/2026.11.18_jam.roughcut.toml")
    );

    let tmp = TempTestDir::new("sidecar");
    let source = tmp.path().join("evening_set.tp7");
    let sidecar_path = ConfigStore::sidecar_path_for_source(&source);

    assert_eq!(
        ConfigStore::load_sidecar(&sidecar_path).expect("missing sidecar ok"),
        None
    );

    let sidecar = SessionSidecar {
        flavor: Some("us-2520".to_owned()),
        macros: MacroOverrides {
            glue: Some(0.65),
            ..MacroOverrides::default()
        },
        ..SessionSidecar::default()
    };
    ConfigStore::save_sidecar(&sidecar_path, &sidecar).expect("save sidecar");
    let loaded = ConfigStore::load_sidecar(&sidecar_path)
        .expect("load saved sidecar")
        .expect("sidecar present");
    assert_eq!(loaded, sidecar);
}

#[test]
fn five_tier_precedence_and_track_merging() {
    let tmp = TempTestDir::new("precedence");
    let store = ConfigStore::from_dir(tmp.path());
    store.init().expect("init store");

    // Tier 2: config.toml overrides built-in defaults.
    let mut global = store.load_global().expect("load default global");
    global.defaults.flavor = "warm-tape".to_owned();
    global.defaults.setup = Some("live-rig".to_owned());
    global.defaults.auto_gain_target_dbfs = -19.0;
    global.defaults.macros = MacroSettings {
        drive: 0.40,
        glue: 0.45,
        tone: -0.10,
        width: 1.05,
    };
    global.export.formats = vec![ExportFormat::Flac];
    global.metadata.artist = Some("Global Artist".to_owned());
    store.save_global(&global).expect("save global");

    // Tier 3a: setup profile overrides Tier 2 processing & sets per-track defaults.
    let setup = SetupProfile {
        name: "live-rig".to_owned(),
        description: None,
        auto_gain_target_dbfs: Some(-17.0),
        auto_trim_mode: None,
        subsonic_hpf_hz: Some(38.0),
        tame_crest_threshold_db: None,
        include_silent_tracks: Some(true),
        tracks: vec![
            TrackOverride {
                track_index: 1,
                label: Some("Kick & Snare".to_owned()),
                trim_db: Some(-1.0),
                pan: Some(0.0),
                tame: Some(true),
                mute: Some(false),
                solo: Some(false),
                polarity_invert: Some(false),
                rumble_cut: Some(true),
            },
            TrackOverride {
                track_index: 2,
                label: Some("Keys".to_owned()),
                trim_db: Some(0.5),
                pan: Some(-0.2),
                tame: None,
                mute: None,
                solo: None,
                polarity_invert: None,
                rumble_cut: None,
            },
        ],
    };
    store.save_setup(&setup).expect("save setup");

    // Tier 3b: custom flavor profile ("warm-tape") overrides config.toml macros.
    let flavor = FlavorProfile {
        name: "warm-tape".to_owned(),
        description: None,
        engine: FlavorEngine::Tube60,
        macros: MacroOverrides {
            drive: Some(0.70),
            glue: Some(0.60),
            tone: None, // keeps global -0.10
            width: None,
        },
    };
    store.save_flavor(&flavor).expect("save custom flavor");

    // Tier 4: session sidecar overrides flavor preset/macros/export/metadata & partial track fields.
    let sidecar = SessionSidecar {
        version: 1,
        setup: None, // inherits "live-rig" from global
        flavor: None,
        macros: MacroOverrides {
            drive: None,      // inherits 0.70 from warm-tape flavor preset
            glue: Some(0.72), // overrides warm-tape 0.60
            tone: Some(0.25), // overrides global -0.10
            width: None,      // inherits global 1.05
        },
        auto_gain_target_dbfs: Some(-16.0), // overrides setup -17.0
        auto_trim_mode: None,
        subsonic_hpf_hz: None,              // inherits setup 38.0
        tame_crest_threshold_db: None,      // inherits global 16.0
        include_silent_tracks: None,        // inherits setup true
        export: ExportOverrides {
            formats: Some(vec![ExportFormat::Wav, ExportFormat::Mp3Hq]),
            max_size_mb: Some(80.0),
            ..ExportOverrides::default()
        },
        metadata: MetadataOverrides {
            title: Some("Roof Jam".to_owned()),
            artist: None, // inherits "Global Artist"
            bpm: Some(118.0),
            ..MetadataOverrides::default()
        },
        tracks: vec![TrackOverride {
            track_index: 1,
            label: None,         // preserves "Kick & Snare" from setup
            trim_db: Some(-2.5), // overrides setup -1.0
            pan: None,           // preserves 0.0 from setup
            tame: None,          // preserves Some(true) from setup
            mute: Some(true),    // overridden here, then overridden again by runtime
            solo: None,
            polarity_invert: Some(true),
            rumble_cut: None,
        }],
        cuts: Vec::new(),
    };

    // Tier 5: CLI / live GUI runtime overrides beat all lower tiers.
    let runtime = RuntimeOverrides {
        flavor: Some("us-2520".to_owned()), // built-in engine ID overrides config/sidecar flavor
        macros: MacroOverrides {
            width: Some(1.35), // overrides global 1.05
            ..MacroOverrides::default()
        },
        export: ExportOverrides {
            trim_silence: Some(false),
            ..ExportOverrides::default()
        },
        metadata: MetadataOverrides {
            artist: Some("CLI Override Artist".to_owned()),
            ..MetadataOverrides::default()
        },
        tracks: vec![TrackOverride {
            track_index: 1,
            label: None,
            trim_db: None,
            pan: None,
            tame: None,
            mute: Some(false), // overrides sidecar mute=true
            solo: Some(true),
            polarity_invert: None,
            rumble_cut: None,
        }],
        ..RuntimeOverrides::default()
    };

    let resolved = store
        .resolve_effective(Some(&sidecar), &runtime)
        .expect("resolve effective config");

    assert_eq!(resolved.flavor_name, "us-2520");
    assert_eq!(resolved.flavor_engine, FlavorEngine::Us2520);
    assert_eq!(resolved.setup_name.as_deref(), Some("live-rig"));

    // Macros: drive from global config (0.40, since runtime switched flavor to built-in "us-2520"),
    // glue from sidecar (0.72), tone from sidecar (0.25), width from runtime (1.35)
    assert!((resolved.macros.drive - 0.40).abs() < f32::EPSILON);
    assert!((resolved.macros.glue - 0.72).abs() < f32::EPSILON);
    assert!((resolved.macros.tone - 0.25).abs() < f32::EPSILON);
    assert!((resolved.macros.width - 1.35).abs() < f32::EPSILON);

    // Processing: sidecar (-16.0), setup (38.0), global/default (16.0), setup (true)
    assert!((resolved.auto_gain_target_dbfs - (-16.0)).abs() < f32::EPSILON);
    assert!((resolved.subsonic_hpf_hz - 38.0).abs() < f32::EPSILON);
    assert!((resolved.tame_crest_threshold_db - 16.0).abs() < f32::EPSILON);
    assert!(resolved.include_silent_tracks);

    // Export & Metadata
    assert_eq!(
        resolved.export.formats,
        vec![ExportFormat::Wav, ExportFormat::Mp3Hq]
    );
    assert_eq!(resolved.export.max_size_mb, Some(80.0));
    assert_eq!(resolved.export.trim_silence, Some(false));
    assert_eq!(resolved.metadata.title.as_deref(), Some("Roof Jam"));
    assert_eq!(
        resolved.metadata.artist.as_deref(),
        Some("CLI Override Artist")
    );
    assert_eq!(resolved.metadata.bpm, Some(118.0));

    // Per-track field-level merge across setup -> sidecar -> runtime
    let trk1 = resolved.tracks.get(&1).expect("track 1 present");
    assert_eq!(trk1.label.as_deref(), Some("Kick & Snare"));
    assert!((trk1.trim_db - (-2.5)).abs() < f32::EPSILON);
    assert!((trk1.pan - 0.0).abs() < f32::EPSILON);
    assert_eq!(trk1.tame, Some(true));
    assert!(!trk1.mute);
    assert!(trk1.solo);

    let trk2 = resolved.tracks.get(&2).expect("track 2 present");
    assert_eq!(trk2.label.as_deref(), Some("Keys"));
    assert!((trk2.trim_db - 0.5).abs() < f32::EPSILON);
    assert!((trk2.pan - (-0.2)).abs() < f32::EPSILON);

    // Custom flavor selected via config.toml when runtime doesn't override flavor:
    let resolved_custom_flavor = store
        .resolve_effective(Some(&sidecar), &RuntimeOverrides::default())
        .expect("custom flavor resolves to its underlying FlavorEngine");
    assert_eq!(resolved_custom_flavor.flavor_name, "warm-tape");
    assert_eq!(resolved_custom_flavor.flavor_engine, FlavorEngine::Tube60);
    assert!((resolved_custom_flavor.macros.drive - 0.70).abs() < f32::EPSILON);

    // Error propagation for missing setup / flavor
    let missing_setup_rt = RuntimeOverrides {
        setup: Some("nonexistent-setup".to_owned()),
        ..RuntimeOverrides::default()
    };
    assert!(matches!(
        store.resolve_effective(None, &missing_setup_rt),
        Err(ConfigError::SetupNotFound { .. })
    ));

    let missing_flavor_rt = RuntimeOverrides {
        flavor: Some("nonexistent-flavor".to_owned()),
        ..RuntimeOverrides::default()
    };
    assert!(matches!(
        store.resolve_effective(None, &missing_flavor_rt),
        Err(ConfigError::FlavorNotFound { .. })
    ));
}
