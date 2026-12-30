use flat_core::{OutputConfig, StreamOrientation, StreamPlatform, StreamTarget, VideoEncoderKind};
use flat_output::{FfmpegConfig, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use flat_studio::{
    diagnostics::{build_diagnostic_bundle, DiagnosticBundleInput, OutputErrorCode},
    engine::StudioEngine,
    multistream::{
        ReconnectClock, ReconnectPolicy, StreamEncoder, StreamResilience, StreamSpawner,
    },
    OutputStatus, StreamTargetRequest,
};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const BASE: &str = "srt://relay-s7.example:9000";
const URL: &str = "srt://relay-s7.example:9000/publish?latency=20001&passphrase=NativeS7+pass%22with%5cslash&streamid=%23%21%3a%3ar%3dNativeS7%26m%3dpublish";
const RAW_PASS: &str = "NativeS7+pass%22with%5cslash";
const PASS: &str = "NativeS7 pass\"with\\slash";
const RAW_ID: &str = "%23%21%3a%3ar%3dNativeS7%26m%3dpublish";
const ID: &str = "#!::r=NativeS7&m=publish";
const KEY: &str = "NativeS7-key\"with\\slash";
const DETACHED: &str = "DetachedS7 value\"with\\slash";
const RTMPS: &str = "rtmps://control.example/live/control-key?x=%2f";

fn assert_no_leaks(text: &str, extra: &[&str]) {
    for secret in [URL, RAW_PASS, PASS, RAW_ID, ID, KEY, DETACHED]
        .into_iter()
        .chain(extra.iter().copied())
    {
        let escaped = serde_json::to_string(secret).unwrap();
        let mut upper = String::new();
        let mut lower = String::new();
        for byte in secret.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                upper.push(char::from(byte));
                lower.push(char::from(byte));
            } else {
                upper.push_str(&format!("%{byte:02X}"));
                lower.push_str(&format!("%{byte:02x}"));
            }
        }
        for form in [secret, &escaped[1..escaped.len() - 1], &upper, &lower] {
            assert!(!text.contains(form), "synthetic SRT data leaked");
        }
    }
}

fn checked_status(engine: &StudioEngine) -> OutputStatus {
    let status = engine.get_output_stats();
    assert_no_leaks(&serde_json::to_string(&status).unwrap(), &[]);
    status
}

fn mixed_url() -> String {
    URL.replacen("srt://", "SrT://", 1)
}

fn engine() -> StudioEngine {
    let engine = StudioEngine::new_with_manual_output_ticks_for_test();
    let mut project = engine.get_project();
    project.dual_canvas.landscape.width = 160;
    project.dual_canvas.landscape.height = 90;
    project.dual_canvas.landscape.fps = 20;
    engine.update_dual_canvas(project.dual_canvas);
    engine
        .update_output_config(OutputConfig {
            width: 160,
            height: 90,
            fps: 20,
            encoder: VideoEncoderKind::X264,
            rtmp_url: None,
            dynamic_bitrate: false,
            ..project.output
        })
        .unwrap();
    engine
}

fn request(id: &str, url: &str) -> StreamTargetRequest {
    StreamTargetRequest {
        id: id.into(),
        name: "S7 target".into(),
        platform: StreamPlatform::Custom,
        orientation: StreamOrientation::Landscape,
        enabled: true,
        url: Some(url.into()),
        url_base: None,
        stream_key: None,
        video_bitrate_kbps: None,
    }
}

fn definition(id: &str, url: &str) -> StreamTarget {
    StreamTarget {
        id: id.into(),
        name: "S7 target".into(),
        platform: StreamPlatform::Custom,
        orientation: StreamOrientation::Landscape,
        enabled: true,
        url_base: url.into(),
        video_bitrate_kbps: None,
    }
}

#[cfg(unix)]
mod probe {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

    pub(super) fn fixture(test: &str, modes: &[&str]) -> Option<String> {
        const CHILD: &str = "FLAT_SRT_NATIVE_FIXTURE";
        if let Ok(mode) = std::env::var(CHILD) {
            return Some(mode);
        }
        for mode in modes {
            let dir = tempfile::tempdir().unwrap();
            fn shim(path: &Path, content: &str) {
                fs::write(path, content).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            shim(
                &dir.path().join("ffprobe"),
                "#!/bin/sh\nprintf 'ffprobe version 8.0.1\\n'\n",
            );
            if *mode != "missing" {
                let listing = if *mode == "output" {
                    "Input:\\n  tcp\\nOutput:\\n  srt\\n"
                } else {
                    "Input:\\n  srt\\nOutput:\\n  tcp\\n"
                };
                shim(
                    &dir.path().join("ffmpeg"),
                    &format!(
                        r#"#!/bin/sh
case " $* " in
    *' -version '*) printf 'ffmpeg version 8.0.1\n' ;;
    *' -encoders '*) printf ' V..... libx264\n A..... aac\n' ;;
    *' -protocols '*)
        printf '%s\n' '{RAW_PASS} {RAW_ID}' >&2
        printf '{listing}' ;;
    *' -f null '*) exit 0 ;;
    *) exit 1 ;;
esac
"#
                    ),
                );
            }
            let outcome = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env("PATH", dir.path())
                .env(CHILD, mode)
                .output()
                .unwrap();
            assert!(
                outcome.status.success(),
                "native fixture {mode} failed\n{}",
                String::from_utf8_lossy(&outcome.stdout)
            );
        }
        None
    }

    pub(super) fn report(engine: &StudioEngine, override_url: Option<&str>) -> Value {
        let report = engine.run_preflight_check(override_url);
        let wire = serde_json::to_value(&report).unwrap();
        assert_no_leaks(
            &wire.to_string(),
            &["relay-s7.example", "publish", "s7-private-target"],
        );
        let checks = wire["checks"].as_array().unwrap();
        let fails = checks
            .iter()
            .filter(|row| row["severity"] == "fail")
            .count();
        assert_eq!(wire["failCount"], fails);
        if fails > 0 {
            assert_eq!(wire["overall"], "fail");
        }
        wire
    }

    pub(super) fn check<'a>(report: &'a Value, id: &str) -> &'a Value {
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap()
    }

    pub(super) fn assert_srt(report: &Value, expected: bool) {
        let checks = report["checks"].as_array().unwrap();
        let rows: Vec<_> = checks
            .iter()
            .enumerate()
            .filter(|(_, row)| row["id"] == "srt_support")
            .collect();
        assert_eq!(rows.len(), usize::from(expected));
        if let Some(&(index, row)) = rows.first() {
            assert!(index > 0);
            assert_eq!(checks[index - 1]["id"], "stream_url");
            assert_eq!(
                *row,
                json!({
                    "id": "srt_support", "label": "SRT 出力", "severity": "fail",
                    "detail": "この FFmpeg は SRT 出力に対応していません。",
                    "hint": "libsrt に対応した FFmpeg をインストールし、PATH を確認してください。",
                })
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn srt_capability_wire_reports_output_protocol_support() {
    let Some(mode) = probe::fixture(
        "srt_capability_wire_reports_output_protocol_support",
        &["output", "input", "missing"],
    ) else {
        return;
    };
    let caps = StudioEngine::new().get_system_capabilities();
    let wire = serde_json::to_value(&caps).unwrap();
    assert_no_leaks(&wire.to_string(), &[]);
    assert_eq!(
        wire.get("srtAvailable").and_then(Value::as_bool),
        Some(mode == "output")
    );
    assert!(wire.get("srt_available").is_none());
    let available = mode != "missing";
    for key in [
        "ffmpegAvailable",
        "recordingAvailable",
        "streamingAvailable",
    ] {
        assert_eq!(wire[key], available, "unexpected general capability {key}");
    }
    assert_eq!(wire["ffprobeAvailable"], true);
}

#[cfg(unix)]
#[test]
fn srt_preflight_fails_for_explicit_and_saved_single_urls() {
    use probe::{assert_srt, check, report};
    let Some(mode) = probe::fixture(
        "srt_preflight_fails_for_explicit_and_saved_single_urls",
        &["output", "input", "missing"],
    ) else {
        return;
    };
    let engine = engine();
    let unsupported = mode != "output";
    let control = report(&engine, Some(RTMPS));
    assert_srt(&control, false);
    let mixed = format!("  {}  ", mixed_url());
    let explicit = report(&engine, Some(&mixed));
    assert_srt(&explicit, unsupported);
    assert_eq!(check(&explicit, "stream_url")["severity"], "pass");
    assert_eq!(check(&explicit, "ffmpeg"), check(&control, "ffmpeg"));
    assert_eq!(
        explicit["failCount"].as_u64().unwrap(),
        control["failCount"].as_u64().unwrap() + u64::from(unsupported)
    );

    let malformed = mixed.replace("relay-s7.example:9000", "relay-s7.example:65536");
    let invalid = report(&engine, Some(&malformed));
    assert_srt(&invalid, unsupported);
    assert_eq!(check(&invalid, "stream_url")["severity"], "fail");
    assert_eq!(
        invalid["failCount"].as_u64().unwrap(),
        explicit["failCount"].as_u64().unwrap() + 1
    );

    engine
        .update_output_config(OutputConfig {
            rtmp_url: Some(mixed),
            ..engine.get_project().output
        })
        .unwrap();
    for arg in [None, Some(" \t ")] {
        let saved = report(&engine, arg);
        assert_srt(&saved, unsupported);
        assert_eq!(check(&saved, "stream_url")["severity"], "pass");
        assert_eq!(saved["failCount"], explicit["failCount"]);
    }
    assert_eq!(report(&engine, Some(RTMPS)), control);
}

#[cfg(unix)]
#[test]
fn srt_preflight_fails_for_enabled_multistream_even_with_rtmp_override() {
    use probe::{assert_srt, check, report};
    let Some(mode) = probe::fixture(
        "srt_preflight_fails_for_enabled_multistream_even_with_rtmp_override",
        &["output", "input"],
    ) else {
        return;
    };
    let engine = engine();
    let unsupported = mode != "output";
    let control = report(&engine, Some(RTMPS));
    let mut srt = definition("s7-private-target", &format!(" {} ", mixed_url()));
    srt.platform = StreamPlatform::Youtube;
    engine.set_stream_targets(vec![srt.clone()]).unwrap();
    let multi = report(&engine, Some(RTMPS));
    assert_srt(&multi, unsupported);
    assert_eq!(check(&multi, "stream_url"), check(&control, "stream_url"));
    assert_eq!(
        multi["failCount"].as_u64().unwrap(),
        control["failCount"].as_u64().unwrap() + u64::from(unsupported)
    );
    let both = report(&engine, Some(URL));
    assert_srt(&both, unsupported);
    assert_eq!(both["failCount"], multi["failCount"]);

    srt.enabled = false;
    engine.set_stream_targets(vec![srt]).unwrap();
    assert_srt(&report(&engine, Some(RTMPS)), false);
    engine
        .set_stream_targets(vec![definition("rtmps-control", RTMPS)])
        .unwrap();
    assert_srt(&report(&engine, Some(RTMPS)), false);
}

struct Sink {
    disconnect: Arc<AtomicBool>,
    stats: OutputStats,
}

impl StreamEncoder for Sink {
    fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
        if self.disconnect.swap(false, SeqCst) {
            return Err(OutputError::FfmpegFailed {
                status: "exit 71".into(),
                stderr: format!("{URL} {PASS} {ID}"),
            });
        }
        self.stats.video_frames += 1;
        Ok(())
    }

    fn stats(&self) -> OutputStats {
        self.stats.clone()
    }
    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        Ok(self.stats)
    }
}

#[derive(Default)]
struct Clock(AtomicU64);
impl ReconnectClock for Clock {
    fn now_ms(&self) -> u64 {
        self.0.load(SeqCst)
    }
}

#[derive(Default)]
struct Publishers {
    urls: Arc<Mutex<Vec<String>>>,
    disconnect: Arc<AtomicBool>,
}

impl Publishers {
    fn spawner(&self, measured: bool) -> Arc<StreamSpawner> {
        let urls = self.urls.clone();
        let disconnect = self.disconnect.clone();
        Arc::new(move |_: &FfmpegConfig, url: &StreamUrl| {
            let mut urls = urls.lock().unwrap();
            let first = urls.is_empty();
            urls.push(url.as_str().into());
            let mut stats = OutputStats {
                live: true,
                started_at_ms: 100,
                ..Default::default()
            };
            if measured && first {
                stats.dropped_frames = 7;
                stats.encode_dropped_frames = Some(5);
                stats.network_dropped_frames = Some(2);
                stats.actual_bitrate_kbps = Some(1275.5);
                stats.actual_fps = Some(19.5);
            }
            Ok(Box::new(Sink {
                disconnect: disconnect.clone(),
                stats,
            }) as Box<dyn StreamEncoder>)
        })
    }

    fn assert_urls(&self, expected: &[&str]) {
        let urls = self.urls.lock().unwrap();
        assert!(
            urls.iter().map(String::as_str).eq(expected.iter().copied()),
            "unexpected publisher runtime URLs or count"
        );
    }
}

#[test]
fn srt_native_request_resolves_and_rejects_before_spawn() {
    let engine = engine();
    let publishers = Publishers::default();
    let spawn = publishers.spawner(false);
    engine
        .start_streaming_with(Some(URL.into()), &*spawn)
        .unwrap();
    publishers.assert_urls(&[URL]);
    assert!(checked_status(&engine).single_stream_live);
    engine.stop_streaming().unwrap();

    let mut via_base = request("using-base", URL);
    via_base.url_base = via_base.url.take();
    for accepted in [request("using-url", URL), via_base.clone()] {
        for debug in [format!("{accepted:?}"), format!("{accepted:#?}")] {
            assert_no_leaks(&debug, &[BASE]);
        }
        publishers.urls.lock().unwrap().clear();
        engine
            .start_multi_stream_with(vec![accepted], &*spawn)
            .unwrap();
        publishers.assert_urls(&[URL]);
        let status = checked_status(&engine);
        assert_eq!(status.stream_targets.len(), 1);
        assert_eq!(status.stream_targets[0].endpoint, BASE);
        assert!(status.stream_targets[0].live);
        engine.stop_streaming().unwrap();
    }
    publishers.urls.lock().unwrap().clear();
    let invalid_url = format!("{}&latency=invalid", mixed_url());
    let legacy_invalid = engine
        .start_streaming_with(Some("srt://".into()), &*spawn)
        .unwrap_err();
    let error = engine
        .start_streaming_with(Some(invalid_url.clone()), &*spawn)
        .unwrap_err();
    for message in [&legacy_invalid, &error] {
        assert_no_leaks(message, &[BASE, &invalid_url]);
        assert_no_leaks(&format!("{message:#?}"), &[BASE, &invalid_url]);
    }
    assert_eq!(error, legacy_invalid);
    publishers.assert_urls(&[]);
    checked_status(&engine);

    let valid = request("valid", URL);
    let mut invalid = request("invalid", &format!("  {invalid_url}  "));
    for use_base in [false, true] {
        let mut rejected = invalid.clone();
        if use_base {
            rejected.url_base = rejected.url.take();
        }
        let error = engine
            .start_multi_stream_with(vec![valid.clone(), rejected.clone()], &*spawn)
            .unwrap_err();
        for text in [
            error.clone(),
            format!("{error:#?}"),
            format!("{rejected:?}"),
            format!("{rejected:#?}"),
        ] {
            assert_no_leaks(&text, &[BASE, "relay-s7.example", &invalid_url]);
        }
        assert_eq!(error, "Stream target 'invalid' has an invalid stream URL");
        publishers.assert_urls(&[]);
        assert!(checked_status(&engine).stream_targets.is_empty());
    }
    via_base.stream_key = Some(KEY.into());
    let error = engine
        .start_multi_stream_with(vec![valid.clone(), via_base.clone()], &*spawn)
        .unwrap_err();
    for text in [
        error.clone(),
        format!("{error:#?}"),
        format!("{via_base:?}"),
        format!("{via_base:#?}"),
    ] {
        assert_no_leaks(&text, &[BASE]);
    }
    assert_eq!(
        error,
        "Stream target 'using-base' must use either url or url_base with stream_key"
    );
    publishers.assert_urls(&[]);
    assert!(checked_status(&engine).stream_targets.is_empty());

    invalid.enabled = false;
    engine
        .start_multi_stream_with(vec![invalid, valid], &*spawn)
        .unwrap();
    publishers.assert_urls(&[URL]);
    let status = checked_status(&engine);
    assert_eq!(status.stream_targets.len(), 1);
    assert_eq!(status.stream_targets[0].endpoint, BASE);
    engine.stop_streaming().unwrap();
}

#[test]
fn srt_runtime_health_reuses_status_and_reconnect_paths() {
    let engine = engine();
    let publishers = Publishers::default();
    let clock = Arc::new(Clock::default());
    engine
        .start_multi_stream_resilient(
            vec![request("srt-health", URL)],
            publishers.spawner(true),
            StreamResilience::new(ReconnectPolicy::default(), clock.clone()),
        )
        .unwrap();
    engine.tick_output_health_for_test(0, None);
    let status = checked_status(&engine);
    let row = &status.stream_targets[0];
    assert_eq!(row.endpoint, BASE);
    assert!(row.live);
    assert_eq!(row.actual_bitrate_kbps, Some(1275.5));
    assert_eq!(row.actual_fps, Some(19.5));
    assert_eq!(row.dropped_frames, 7);
    assert_eq!(row.encode_dropped_frames, Some(5));
    assert_eq!(row.network_dropped_frames, Some(2));
    publishers.assert_urls(&[URL]);

    publishers.disconnect.store(true, SeqCst);
    engine.tick_output_health_for_test(0, None);
    let status = checked_status(&engine);
    let row = &status.stream_targets[0];
    assert!(!row.live && row.reconnecting && row.retry_available);
    assert_eq!(row.reconnect_attempts, 1);
    assert_eq!(row.next_retry_in_ms, Some(1000));
    assert_eq!(row.actual_bitrate_kbps, None);
    assert_eq!(row.last_error.as_deref(), Some("Connection failed"));
    assert_no_leaks(&format!("{:#?}", row.last_error), &[]);
    publishers.assert_urls(&[URL]);

    clock.0.store(1000, SeqCst);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        engine.tick_output_health_for_test(0, None);
        if checked_status(&engine).stream_targets[0].live {
            break;
        }
        assert!(Instant::now() < deadline, "SRT target did not reconnect");
        thread::park_timeout(Duration::from_millis(2));
    }
    publishers.assert_urls(&[URL, URL]);
    let status = checked_status(&engine);
    let row = &status.stream_targets[0];
    assert_eq!(row.endpoint, BASE);
    assert!(!row.reconnecting && row.last_error.is_none());
    assert_eq!(row.actual_bitrate_kbps, None);
    assert_eq!(row.actual_fps, None);
    engine.stop_streaming().unwrap();
    checked_status(&engine);
}

#[test]
fn srt_native_project_export_strips_runtime_and_legacy_credentials() {
    let engine = engine();
    let publishers = Publishers::default();
    let spawn = publishers.spawner(false);
    let export = || {
        let raw = engine.export_project_json().unwrap();
        assert_no_leaks(&raw, &["passphrase", "streamid", "?latency=", "/publish", "NativeS7User", "NativeS7%22Userinfo"]);
        serde_json::from_str::<Value>(&raw).unwrap()
    };
    let before = export();
    engine
        .start_streaming_with(Some(URL.into()), &*spawn)
        .unwrap();
    publishers.assert_urls(&[URL]);
    assert_eq!(export()["output"], before["output"]);
    engine.stop_streaming().unwrap();

    let pasted = URL.replace("srt://", "srt://NativeS7User:NativeS7%22Userinfo@");
    engine.set_stream_targets(vec![definition("saved-srt", &pasted)]).unwrap();
    assert_eq!(export()["stream_targets"][0]["url_base"], BASE);

    let legacy = format!("  {}  ", mixed_url().replace("relay-s7.example", "[::1]"));
    let mut json = export();
    json["output"]["rtmp_url"] = json!(legacy);
    let imported = engine.import_project_json(&json.to_string()).unwrap();
    assert_eq!(imported.output.rtmp_url.as_deref().map(str::trim), Some(legacy.trim()));
    assert_eq!(export()["output"]["rtmp_url"], "srt://[::1]:9000");
    assert_eq!(
        engine.get_project().output.rtmp_url,
        imported.output.rtmp_url
    );

    let mut output = OutputConfig {
        rtmp_url: Some(legacy.clone()),
        ..Default::default()
    };
    let wire = serde_json::to_value(&output).unwrap();
    assert_no_leaks(
        &wire.to_string(),
        &["passphrase", "streamid", "?latency=", "/publish"],
    );
    assert_eq!(wire["rtmp_url"], "srt://[::1]:9000");
    assert_eq!(output.rtmp_url.as_deref(), Some(legacy.as_str()));
    output.rtmp_url = Some(format!(" SRT://?passphrase={RAW_PASS}&streamid={RAW_ID} "));
    let wire = serde_json::to_value(&output).unwrap();
    assert_no_leaks(&wire.to_string(), &[]);
    assert_eq!(wire.get("rtmp_url"), Some(&Value::Null));

    for control in [RTMPS, "RTMP://control.example/live/CaseSensitiveKey?x=%2F"] {
        json["output"]["rtmp_url"] = json!(control);
        engine.import_project_json(&json.to_string()).unwrap();
        assert_eq!(export()["output"]["rtmp_url"], control);
    }
}

#[test]
fn srt_diagnostic_v1_masks_detached_and_encoded_credentials() {
    let engine = engine();
    let mut capabilities = engine.get_system_capabilities();
    capabilities.srt_available = true;
    capabilities.ffmpeg_available = true;
    capabilities.available_encoders = vec![VideoEncoderKind::X264];
    let settings = engine.get_project().output;
    let mut status = engine.get_output_stats();
    status.streaming_error_code = Some(OutputErrorCode::ConnectionFailed);
    status.streaming_error = Some(format!(
        "'PASSphrase': {} bare {PASS} {ID}",
        serde_json::to_string(DETACHED).unwrap()
    ));
    let input = || DiagnosticBundleInput {
        mode: "desktop",
        os: "linux",
        app_version: Some("0.4.0"),
        exported_at_ms: 1_700_000_000_000.0,
        output_settings: &settings,
        output_status: &status,
        capabilities: Some(&capabilities),
        renderer: None,
        single_stream_url: Some(URL),
        stream_target_urls: &[],
        secret_candidates: &[],
    };
    let raw = build_diagnostic_bundle(input()).unwrap();
    assert_no_leaks(&raw, &["relay-s7.example"]);
    let bundle: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(bundle["schema_version"], 1);
    assert_eq!(
        bundle["output_status"]["single_stream_endpoint"],
        "srt://[REDACTED]"
    );
    assert_eq!(
        bundle["output_status"]["streaming_error"],
        json!({"code": "connection_failed", "message": "Connection failed"})
    );
    let caps = bundle["capabilities"].as_object().unwrap();
    let mut keys: Vec<_> = caps.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "available_encoders",
            "ffmpeg_available",
            "ffprobe_available",
            "native_audio",
            "native_capture",
            "recording_available",
            "streaming_available"
        ]
    );
    assert_eq!(caps["ffmpeg_available"], true);
    assert_eq!(caps["available_encoders"], json!(["x264"]));

    for (raw, decoded) in [
        ("schema%5fversion", "schema_version"),
        ("Flat+Stream", "Flat Stream"),
    ] {
        let collision = format!("{BASE}?passphrase={raw}");
        let error = build_diagnostic_bundle(DiagnosticBundleInput {
            single_stream_url: Some(&collision),
            ..input()
        })
        .unwrap_err();
        for text in [error.clone(), format!("{error:#?}")] {
            assert_no_leaks(&text, &[&collision, raw, decoded]);
        }
        assert_eq!(error, "Could not export a safe diagnostic bundle");
    }
    let mut colliding_status = status.clone();
    colliding_status.streaming_error = Some("'streamid': 'schema_version'".into());
    let error = build_diagnostic_bundle(DiagnosticBundleInput {
        output_status: &colliding_status,
        ..input()
    })
    .unwrap_err();
    assert_no_leaks(&error, &["schema_version"]);
    assert_no_leaks(&format!("{error:#?}"), &["schema_version"]);
    assert_eq!(error, "Could not export a safe diagnostic bundle");
}
