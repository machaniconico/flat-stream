use flat_audio::{
    AudioPluginFailure, AudioPluginHostOptions, AudioPluginRecovery, AudioPluginSlotState,
    AudioPluginSlotStatus,
};
use flat_core::{
    redact_stream_secrets, redact_user_profile_paths, AudioPluginFormat, AudioPluginSlot,
    AudioSourceConfig, AudioSourceKind, BusRouting, DspPreset,
};
use flat_studio::{
    diagnostics::{build_diagnostic_bundle, redact_diagnostic_user_paths, DiagnosticBundleInput},
    engine::StudioEngine,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const FIXTURE: &[u8] = include_bytes!("../../src/test/fixtures/rust-core.json");

fn host_binary() -> PathBuf {
    static HOST: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let executable = if let Some(path) = std::env::var_os("FLAT_STREAM_S7_VST_HOST") {
        PathBuf::from(path)
    } else {
        HOST.get_or_init(|| {
            // Always ask Cargo: it rebuilds stale hosts and reports the real output path.
            let test_binary = std::env::current_exe().expect("locate the test executable");
            let profile = test_binary
                .ancestors()
                .nth(2)
                .and_then(|dir| dir.file_name())
                .and_then(|name| name.to_str());
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut command = std::process::Command::new(cargo);
            command
                .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
                .args([
                    "build",
                    "--locked",
                    "-p",
                    "flat-audio",
                    "--bin",
                    "flat_vst_host",
                    "--message-format=json-render-diagnostics",
                ]);
            match profile {
                Some("debug") => {}
                Some("release") => {
                    command.arg("--release");
                }
                Some(other) => {
                    command.args(["--profile", other]);
                }
                None => panic!("unsupported Cargo profile directory: {test_binary:?}"),
            }
            let output = command.output().expect("run Cargo to build flat_vst_host");
            assert!(
                output.status.success(),
                "building flat_vst_host failed: {}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|message| {
                    message["reason"] == "compiler-artifact"
                        && message["target"]["name"] == "flat_vst_host"
                })
                .find_map(|message| message["executable"].as_str().map(PathBuf::from))
                .expect("Cargo reported no flat_vst_host executable")
        })
        .clone()
    };
    assert!(
        executable.is_absolute() && executable.is_file(),
        "{executable:?}"
    );
    executable
}

fn engine(root: &Path, executable: PathBuf, backoff_ms: u64) -> StudioEngine {
    StudioEngine::new_with_audio_plugin_host_options(AudioPluginHostOptions {
        executable: Some(executable),
        temp_root: root.to_owned(),
        block_timeout: Duration::from_millis(100),
        initial_backoff: Duration::from_millis(backoff_ms),
        max_backoff: Duration::from_millis(backoff_ms),
        ..AudioPluginHostOptions::default()
    })
    .unwrap()
}

fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(
            start.elapsed() < WAIT,
            "studio transition did not complete in 5s"
        );
        thread::sleep(Duration::from_millis(3));
    }
}

fn slot(id: &str, plugin_id: &str) -> AudioPluginSlot {
    AudioPluginSlot {
        id: id.into(),
        plugin_id: plugin_id.into(),
        name: id.into(),
        format: AudioPluginFormat::Vst3,
        enabled: true,
        bypass_on_error: true,
        state_b64: None,
    }
}

fn tone(id: &str, plugin_chain: Vec<AudioPluginSlot>) -> AudioSourceConfig {
    AudioSourceConfig {
        kind: AudioSourceKind::Virtual,
        dsp_preset: DspPreset::Off,
        limiter_enabled: false,
        buses: BusRouting::all(),
        plugin_chain,
        ..AudioSourceConfig::new(id, id)
    }
}

fn clear_sources(engine: &StudioEngine) {
    for source in engine.get_project().audio_sources {
        engine.remove_audio_source(&source.id).unwrap();
    }
}

fn row(engine: &StudioEngine, source_id: &str, slot_id: &str) -> AudioPluginSlotStatus {
    engine
        .get_audio_plugin_status()
        .slots
        .into_iter()
        .find(|row| row.source_id == source_id && row.slot_id == slot_id)
        .expect("expected configured slot")
}

#[test]
fn native_host_capability_is_additive_and_probed() {
    let dir = tempfile::tempdir().unwrap();
    let binary = host_binary();
    // The test executable rejects --stdio and cannot complete a v1 Hello.
    let incompatible = std::env::current_exe().unwrap();
    let mut baseline = None;
    for (path, available) in [
        (binary, true),
        (dir.path().join("missing"), false),
        (dir.path().to_owned(), false),
        (incompatible, false),
    ] {
        let engine = engine(dir.path(), path, 100);
        clear_sources(&engine);
        engine
            .add_audio_source(tone("tone", vec![slot("gain", "mock.gain")]))
            .unwrap();
        let capabilities = engine.get_system_capabilities();
        assert_eq!(capabilities.vst_host_available, available);
        let mut wire = serde_json::to_value(capabilities).unwrap();
        let fields = wire.as_object_mut().unwrap();
        assert_eq!(fields.remove("vstHostAvailable"), Some(json!(available)));
        assert!(fields.remove("gameCaptureAvailable").unwrap().is_boolean());
        assert_eq!(fields.len(), 17);
        for key in [
            "availableEncoders",
            "encodersByCodec",
            "os",
            "whisperCliAvailable",
            "ffmpegAvailable",
            "ffprobeAvailable",
            "srtAvailable",
            "whipAvailable",
            "recordingAvailable",
            "streamingAvailable",
            "videoSources",
            "audioBuses",
            "capture",
            "renderer",
            "nativeCapture",
            "nativeAudio",
            "backgroundRemoval",
        ] {
            assert!(fields.contains_key(key), "missing capability {key}");
        }
        let preflight = serde_json::to_value(engine.run_preflight_check(None)).unwrap();
        if let Some(expected) = &baseline {
            assert_eq!(&preflight, expected);
        } else {
            assert!(preflight["checks"].is_array());
            baseline = Some(preflight);
        }
        let status = engine.get_audio_plugin_status();
        assert_eq!(status.available, available);
        if !available {
            let row = row(&engine, "tone", "gain");
            assert_eq!(row.state, AudioPluginSlotState::Unavailable);
            assert_eq!(row.failure, Some(AudioPluginFailure::HostUnavailable));
            assert_eq!(row.recovery, AudioPluginRecovery::Idle);
            assert_eq!(row.retry_in_ms, None);
            assert_eq!(row.auto_restart_attempts, 0);
            assert!(!row.can_restart);
        }
    }
}

#[test]
fn studio_import_update_and_export_preserve_sparse_plugin_chain() {
    let fixture_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/test/fixtures/rust-core.json");
    assert_eq!(fs::read(&fixture_path).unwrap(), FIXTURE);
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path(), host_binary(), 100);
    let mut project: Value = serde_json::from_str(&engine.export_project_json().unwrap()).unwrap();
    project["audio_sources"] = json!([tone("tone", vec![]), tone("other", vec![])]);
    for chain in [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!([])),
        Some(json!([true, {}])),
    ] {
        if let Some(chain) = chain {
            project["audio_sources"][0]["plugin_chain"] = chain;
        }
        let imported = engine.import_project_json(&project.to_string()).unwrap();
        assert!(imported.audio_sources[0].plugin_chain.is_empty());
        let output: Value = serde_json::from_str(&engine.export_project_json().unwrap()).unwrap();
        assert!(output["audio_sources"][0].get("plugin_chain").is_none());
    }
    let mut chain = vec![
        json!({"id":"state", "plugin_id":"mock.stateful", "format":"Vst3"}),
        json!({"id":"state", "plugin_id":"mock.stateful", "name":"  State  ", "format":"vst3", "enabled":true, "bypass_on_error":false, "state_b64":"Zg==", "runtime":"omit"}),
        json!({"id":"state", "plugin_id":"mock.gain", "format":"clap"}),
        json!({"id":"invert", "plugin_id":"mock.invert", "name":"bad\u{0085}", "format":"clap", "enabled":"false", "bypass_on_error":null, "state_b64":"Zh=="}),
        json!({"id":"old", "plugin_id":"mock.stateful", "format":"vst2", "enabled":false, "state_b64":"YWJj"}),
        json!({"id":"../invalid", "plugin_id":"mock.gain", "format":"vst3"}),
    ];
    chain.extend((0..7).map(|index| {
        json!({
            "id": format!("extra-{index}"), "plugin_id": "catalog.unknown", "format": "vst3",
        })
    }));
    project["audio_sources"][0]["plugin_chain"] = json!(chain);
    project["audio_sources"][1]["plugin_chain"] = json!([slot("state", "mock.gain")]);
    let imported = engine.import_project_json(&project.to_string()).unwrap();
    let saved: Value = serde_json::from_str(&engine.export_project_json().unwrap()).unwrap();
    let entries = saved["audio_sources"][0]["plugin_chain"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 8);
    assert_eq!(
        entries[0],
        json!({
            "id":"state", "plugin_id":"mock.stateful", "name":"State", "format":"vst3",
            "enabled":true, "bypass_on_error":false, "state_b64":"Zg==",
        })
    );
    assert_eq!(
        entries[1],
        json!({
            "id":"invert", "plugin_id":"mock.invert", "name":"mock.invert", "format":"clap",
            "enabled":true, "bypass_on_error":true,
        })
    );
    assert_eq!(
        entries[2],
        json!({
            "id":"old", "plugin_id":"mock.stateful", "name":"mock.stateful", "format":"vst2",
            "enabled":false, "bypass_on_error":true, "state_b64":"YWJj",
        })
    );
    for (index, entry) in entries[3..].iter().enumerate() {
        assert_eq!(entry["id"], format!("extra-{index}"));
        assert_eq!(entry["plugin_id"], "catalog.unknown");
    }
    assert_eq!(
        saved["audio_sources"][1]["plugin_chain"],
        json!([slot("state", "mock.gain")])
    );
    let raw = engine.export_project_json().unwrap();
    let keys = [
        r#""id": "state""#,
        r#""plugin_id": "mock.stateful""#,
        r#""name": "State""#,
        r#""format": "vst3""#,
        r#""enabled": true"#,
        r#""bypass_on_error": false"#,
        r#""state_b64": "Zg==""#,
    ];
    let mut tail = raw.as_str();
    for key in keys {
        // Project JSON may choose compact or pretty formatting.
        let (name, value) = key.split_once(": ").unwrap();
        let (_, after) = tail.split_once(&format!("{name}:")).unwrap();
        assert!(after.trim_start().starts_with(value), "{key}");
        tail = after.trim_start().strip_prefix(value).unwrap();
    }

    until(|| {
        engine.poll_audio_meters().unwrap();
        (row(&engine, "tone", "invert").state == AudioPluginSlotState::Active
            && row(&engine, "other", "state").state == AudioPluginSlotState::Active)
            .then_some(())
    });
    let unchanged = row(&engine, "tone", "invert");
    let other = row(&engine, "other", "state");
    let mut updated = imported.audio_sources[0].clone();
    updated.plugin_chain[0].enabled = false;
    updated.plugin_chain[0].state_b64 = Some("Zh==".into());
    let updated = engine.update_audio_source(updated).unwrap();
    assert!(!updated.plugin_chain[0].enabled);
    assert_eq!(updated.plugin_chain[0].state_b64, None);
    assert_eq!(
        row(&engine, "tone", "state").state,
        AudioPluginSlotState::Disabled
    );
    assert_eq!(row(&engine, "tone", "invert"), unchanged);
    assert_eq!(row(&engine, "other", "state"), other);
    let saved: Value = serde_json::from_str(&engine.export_project_json().unwrap()).unwrap();
    assert_eq!(
        saved["audio_sources"][0]["plugin_chain"][0],
        json!(updated.plugin_chain[0])
    );
    assert_eq!(fs::read(&fixture_path).unwrap(), FIXTURE);
}

#[test]
fn studio_meters_exercise_live_fault_and_restart_status() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path(), host_binary(), 2000);
    clear_sources(&engine);
    let mut hang = slot("fault", "mock.delay_hang");
    hang.bypass_on_error = false;
    engine.add_audio_source(tone("live", vec![hang])).unwrap();
    engine
        .add_audio_source(tone("other", vec![slot("healthy", "mock.invert")]))
        .unwrap();
    let mut disabled = slot("disabled", "mock.gain");
    disabled.enabled = false;
    engine
        .add_audio_source(tone("disabled", vec![disabled]))
        .unwrap();

    let first = until(|| {
        let start = Instant::now();
        let meters = engine.poll_audio_meters().unwrap();
        assert!(start.elapsed() < Duration::from_millis(500));
        for id in ["live", "other"] {
            let level = &meters.sources[id];
            assert!(
                level.rms_db.is_finite() && level.rms_db > -60.0,
                "{id}: {level:?}"
            );
            assert!(
                level.peak_db.is_finite() && level.peak_db > -60.0,
                "{id}: {level:?}"
            );
        }
        let fault = row(&engine, "live", "fault");
        (fault.state == AudioPluginSlotState::BypassedTimeout).then_some(fault)
    });
    assert_eq!(first.recovery, AudioPluginRecovery::Scheduled);
    assert_eq!(first.failure, Some(AudioPluginFailure::Timeout));
    assert_eq!(first.auto_restart_attempts, 0);
    let retry = first.retry_in_ms.unwrap();
    assert!((1..=2000).contains(&retry));
    assert!(first.can_restart);
    let snapshot = serde_json::to_value(engine.get_audio_plugin_status()).unwrap();
    assert!(snapshot["available"].as_bool().unwrap());
    assert_eq!(snapshot.as_object().unwrap().len(), 2);
    let rows = snapshot["slots"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["sourceId"], "live");
    assert_eq!(rows[0]["slotId"], "fault");
    let retry = rows[0]["retryInMs"].as_u64().unwrap();
    assert_eq!(
        rows[0],
        json!({
            "sourceId":"live", "slotId":"fault", "state":"bypassed_timeout", "failure":"timeout",
            "recovery":"scheduled", "autoRestartAttempts":0, "retryInMs":retry, "canRestart":true,
        })
    );
    assert_eq!(
        rows[2],
        json!({
            "sourceId":"disabled", "slotId":"disabled", "state":"disabled", "failure":null,
            "recovery":"idle", "autoRestartAttempts":0, "retryInMs":null, "canRestart":false,
        })
    );
    let start = Instant::now();
    let restarted = engine.restart_audio_plugin_host("live", "fault").unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    let queued = &restarted.slots[0];
    assert_eq!(queued.state, AudioPluginSlotState::BypassedTimeout);
    assert_eq!(queued.recovery, AudioPluginRecovery::Starting);
    assert_eq!(queued.failure, Some(AudioPluginFailure::Timeout));
    assert_eq!(queued.auto_restart_attempts, 0);
    assert_eq!(queued.retry_in_ms, None);
    assert!(!queued.can_restart);
    assert_eq!(
        engine.restart_audio_plugin_host("live", "fault").unwrap(),
        restarted
    );
    assert_eq!(
        engine
            .restart_audio_plugin_host("other", "fault")
            .unwrap_err(),
        "Audio plugin slot not found"
    );
    assert_eq!(
        engine
            .restart_audio_plugin_host("disabled", "disabled")
            .unwrap_err(),
        "Audio plugin host restart unavailable"
    );

    // Replace the same key while the timed-out generation may still be retiring.
    let updated = engine
        .update_audio_source(tone("live", vec![slot("fault", "mock.gain")]))
        .unwrap();
    assert_eq!(updated.plugin_chain[0].plugin_id, "mock.gain");
    until(|| {
        let meters = engine.poll_audio_meters().unwrap();
        assert!(meters.sources["live"].rms_db > -60.0);
        assert!(meters.sources["other"].rms_db > -60.0);
        (row(&engine, "live", "fault").state == AudioPluginSlotState::Active
            && row(&engine, "other", "healthy").state == AudioPluginSlotState::Active)
            .then_some(())
    });
    assert_eq!(row(&engine, "live", "fault").failure, None);
    engine.remove_audio_source("live").unwrap();
    until(|| {
        engine.poll_audio_meters().unwrap();
        let status = engine.get_audio_plugin_status();
        assert!(status.slots.iter().all(|slot| slot.source_id != "live"));
        assert_eq!(
            row(&engine, "other", "healthy").state,
            AudioPluginSlotState::Active
        );
        // Normal reap and removal leave only the other source's one live generation.
        let sessions = fs::read_dir(dir.path()).unwrap();
        let rings = sessions
            .filter_map(Result::ok)
            .map(|entry| fs::read_dir(entry.path()).map_or(0, |files| files.count()))
            .sum::<usize>();
        (rings <= 1).then_some(())
    });
    assert_eq!(
        engine
            .restart_audio_plugin_host("live", "fault")
            .unwrap_err(),
        "Audio plugin slot not found"
    );
}

#[test]
fn profile_path_redaction_is_fail_closed_in_native_diagnostics() {
    let cases = [
        (
            "plugin failed at /home/ren/.vst3/a.vst3",
            "plugin failed at /home/[REDACTED]/.vst3/a.vst3",
        ),
        (
            r#""/Users/名 前/Library/Plug-Ins/p" /opt/vst"#,
            r#""/Users/[REDACTED]/Library/Plug-Ins/p" /opt/vst"#,
        ),
        (
            r"C:\\Users\\Ren\\AppData\\p.clap",
            r"C:\\Users\\[REDACTED]\\AppData\\p.clap",
        ),
        ("d:/uSeRs/Ren/AppData", "d:/uSeRs/[REDACTED]/AppData"),
        (
            "file:///home/M%20K/.vst3/p",
            "file:///home/[REDACTED]/.vst3/p",
        ),
        ("%2Fhome%2Fren%2Fp", "%2Fhome%2F[REDACTED]%2Fp"),
        ("/home/ren%2Fp", "/home/[REDACTED]%2Fp"),
        ("failed at /Users/ren", "failed at /Users/[REDACTED]"),
        (
            r#"checked "/Users/ren" and /usr/lib/vst3"#,
            r#"checked "/Users/[REDACTED]" and /usr/lib/vst3"#,
        ),
        (
            "/Users/ren, /usr/lib/vst3",
            "/Users/[REDACTED], /usr/lib/vst3",
        ),
        (
            "/Users/ren /usr/lib/vst3",
            "/Users/[REDACTED] /usr/lib/vst3",
        ),
        (r#""/home/""#, r#""/home/""#),
        ("/Users/[REDACTED])", "/Users/[REDACTED])"),
        ("/home/[REDACTED]extra/p", "/home/[REDACTED]/p"),
        (r"\/Users\/\u540D\u0020\u524D\/p", r"\/Users\/[REDACTED]\/p"),
        ("%252Fhome%252Fren%252Fp", "%252Fhome%252F[REDACTED]%252Fp"),
        (r"/home/r\u00ZZ/p tail", "/home/[REDACTED]"),
        ("/home/r%0Aen/p tail\nnext", "/home/[REDACTED]\nnext"),
        (
            "FILE://localhost/d:\\uSeRs//Ren\\p",
            "FILE://localhost/d:\\uSeRs//[REDACTED]\\p",
        ),
        (
            "/usr/lib/vst3 /Library/Audio/Plug-Ins/VST3",
            "/usr/lib/vst3 /Library/Audio/Plug-Ins/VST3",
        ),
        (
            r"C:\Program Files\Common Files\VST3 /srv/home/service/plugin",
            r"C:\Program Files\Common Files\VST3 /srv/home/service/plugin",
        ),
        (
            "https://example.invalid/home/ren/plugin",
            "https://example.invalid/home/ren/plugin",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(redact_user_profile_paths(input), expected, "{input}");
        assert_eq!(redact_diagnostic_user_paths(input), expected, "{input}");
        assert_eq!(
            redact_diagnostic_user_paths(expected),
            expected,
            "{expected}"
        );
    }
    assert_eq!(
        redact_stream_secrets(
            "failed at /Users/ren\nAuthorization: Bearer profileToken92",
            &[]
        ),
        "failed at /Users/[REDACTED]\nAuthorization: Bearer [REDACTED]"
    );

    let unredacted = r#"{"failed at /Users/ren":["failed at %2Fhome%2Fren","failed at /Users/ren"],"last":"failed at /Users/ren"}"#;
    let expected = r#"{"failed at /Users/[REDACTED]":["failed at %2Fhome%2F[REDACTED]","failed at /Users/[REDACTED]"],"last":"failed at /Users/[REDACTED]"}"#;
    let sanitized = redact_diagnostic_user_paths(unredacted);
    assert_eq!(sanitized.as_bytes(), expected.as_bytes());
    assert_eq!(
        serde_json::from_str::<Value>(&sanitized).unwrap(),
        json!({
            "failed at /Users/[REDACTED]": ["failed at %2Fhome%2F[REDACTED]", "failed at /Users/[REDACTED]"],
            "last": "failed at /Users/[REDACTED]",
        })
    );
    assert_eq!(redact_diagnostic_user_paths(&sanitized), sanitized);

    let engine = StudioEngine::new();
    let settings = engine.get_project().output;
    let mut status = engine.get_output_stats();
    status.recording_error =
        Some("vendor-error-92 /Users/privateUser92/p state=UFJJVkFURTky".into());
    status.streaming_error = Some("failed at %2Fhome%2FprivateUser92".into());
    let input = || DiagnosticBundleInput {
        mode: "desktop",
        os: "linux",
        app_version: None,
        exported_at_ms: 1.0,
        output_settings: &settings,
        output_status: &status,
        capabilities: None,
        renderer: None,
        single_stream_url: Some("srt://example.invalid:9000?passphrase=privatePass92"),
        stream_target_urls: &[],
        secret_candidates: &[],
    };
    let raw = build_diagnostic_bundle(input()).unwrap();
    let parsed: Value = serde_json::from_slice(raw.as_bytes()).unwrap();
    for error in ["recording_error", "streaming_error"] {
        assert_eq!(parsed["output_status"][error]["message"], "[REDACTED]");
    }
    assert_eq!(
        parsed["output_status"]["single_stream_endpoint"],
        "srt://[REDACTED]"
    );
    for private in [
        "vendor-error-92",
        "privateUser92",
        "%2Fhome%2FprivateUser92",
        "UFJJVkFURTky",
        "privatePass92",
    ] {
        assert!(!raw.contains(private));
    }
    for collision in ["schema_version", "Flat%20Stream"] {
        assert_eq!(
            build_diagnostic_bundle(DiagnosticBundleInput {
                secret_candidates: &[collision],
                ..input()
            })
            .unwrap_err(),
            "Could not export a safe diagnostic bundle"
        );
    }
}
