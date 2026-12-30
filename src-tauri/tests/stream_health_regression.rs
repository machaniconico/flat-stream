use flat_core::{StreamOrientation, StreamPlatform};
use flat_output::{OutputError, OutputStats};
use flat_render::Frame;
use flat_studio::{
    engine::StudioEngine,
    multistream::{
        ReconnectClock, ReconnectPolicy, StreamEncoder, StreamResilience, StreamSpawner,
    },
    StreamTargetRequest,
};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        Arc,
    },
    time::{Duration, Instant},
};

struct FrozenClock;
impl ReconnectClock for FrozenClock {
    fn now_ms(&self) -> u64 {
        0
    }
}

struct Publisher(Arc<AtomicBool>);
impl StreamEncoder for Publisher {
    fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
        if self.0.load(SeqCst) {
            Err(OutputError::TimedOut)
        } else {
            Ok(())
        }
    }
    fn stats(&self) -> OutputStats {
        OutputStats {
            live: true,
            ..Default::default()
        }
    }
    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        Ok(self.stats())
    }
}

fn target(id: &str) -> StreamTargetRequest {
    StreamTargetRequest {
        id: id.into(),
        name: id.into(),
        platform: StreamPlatform::Custom,
        orientation: StreamOrientation::Landscape,
        enabled: true,
        url_base: None,
        stream_key: None,
        url: Some(format!("rtmp://example.com/live/{id}")),
        video_bitrate_kbps: None,
    }
}

#[test]
fn manual_install_resumes_automatic_backoff_on_probation_write_failure() {
    let engine = StudioEngine::new_with_manual_output_ticks_for_test();
    let mut canvas = engine.get_project().dual_canvas;
    canvas.landscape.width = 160;
    canvas.landscape.height = 90;
    engine.update_dual_canvas(canvas);
    let fail_write = Arc::new(AtomicBool::new(false));
    let first_replacement = fail_write.clone();
    let attempts = AtomicUsize::new(0);
    let spawn: Arc<StreamSpawner> = Arc::new(move |_, url| {
        if url.as_str().ends_with("/t1") {
            match attempts.fetch_add(1, SeqCst) {
                0 => return Err(OutputError::TimedOut),
                1 => return Ok(Box::new(Publisher(first_replacement.clone()))),
                _ => {}
            }
        }
        Ok(Box::new(Publisher(Arc::default())))
    });
    engine
        .start_multi_stream_resilient(
            vec![target("t1"), target("t2")],
            spawn,
            StreamResilience::new(ReconnectPolicy::default(), Arc::new(FrozenClock)),
        )
        .unwrap();
    let row = |id: &str| {
        engine
            .get_output_stats()
            .stream_targets
            .into_iter()
            .find(|r| r.id == id)
            .unwrap()
    };
    assert!(!row("t1").live && row("t2").live);
    engine.retry_stream_reconnect(Some("t1".into())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !row("t1").live {
        assert!(Instant::now() < deadline, "manual install timed out");
        engine.tick_output_health_for_test(0, None);
        std::thread::yield_now();
    }
    fail_write.store(true, SeqCst);
    engine.tick_output_health_for_test(0, None);
    let r = row("t1");
    assert_eq!(
        (
            r.reconnecting,
            r.reconnect_attempts,
            r.next_retry_in_ms,
            r.retry_available
        ),
        (true, 2, Some(2000), true)
    );
    assert!(row("t2").live);
    engine.stop_streaming().unwrap();
}

fn small_engine() -> StudioEngine {
    let engine = StudioEngine::new_with_manual_output_ticks_for_test();
    let mut project = engine.get_project();
    project.dual_canvas.landscape.width = 160;
    project.dual_canvas.landscape.height = 90;
    engine.update_dual_canvas(project.dual_canvas);
    engine
        .update_output_config(flat_core::OutputConfig {
            width: 160,
            height: 90,
            video_bitrate_kbps: 6000,
            dynamic_bitrate: false,
            encoder: flat_core::VideoEncoderKind::X264,
            ..project.output
        })
        .unwrap();
    engine
}

#[test]
fn non_adaptive_single_has_no_effective_bitrate() {
    let engine = small_engine();
    engine
        .start_streaming_resilient(
            Some("rtmp://example.com/live/regression".into()),
            Arc::new(|_, _| Ok(Box::new(Publisher(Arc::default())))),
            StreamResilience::default(),
        )
        .unwrap();
    engine.tick_output_health_for_test(0, None);
    let status = engine.get_output_stats();
    assert!(status.single_stream_live);
    assert_eq!(status.effective_video_bitrate_kbps, None);
    engine.stop_streaming().unwrap();
}

#[test]
fn diagnostic_authority_and_secret_boundaries() {
    use flat_studio::diagnostics::{build_diagnostic_bundle, DiagnosticBundleInput};
    let engine = small_engine();
    let settings = engine.get_project().output;
    let mut status = engine.get_output_stats();
    let export = |status: &flat_studio::OutputStatus, url: &str| {
        build_diagnostic_bundle(DiagnosticBundleInput {
            mode: "desktop",
            os: "linux",
            app_version: Some("1.0.0-sk-Flat.AIzaFlat"),
            exported_at_ms: 0.,
            output_settings: &settings,
            output_status: status,
            capabilities: None,
            renderer: None,
            single_stream_url: Some(url),
            stream_target_urls: &[],
            secret_candidates: &[],
        })
    };
    let baseline = export(&status, "").unwrap();
    status.recording_interrupted = true;
    assert_eq!(export(&status, "").unwrap(), baseline);

    for (url, expected) in [
        (
            "RTMP://example.com:1/live/private92",
            Some("rtmp://[REDACTED]"),
        ),
        (
            "RtMpS://alice:secret92@[::1]:65535/live/private92",
            Some("rtmps://[REDACTED]"),
        ),
        ("SRT://[::ffff:192.0.2.1]:9000", Some("srt://[REDACTED]")),
        ("https://example.com", None),
        ("rtmp://:1", None),
        ("rtmp://bad!host", None),
        ("rtmp://host:", None),
        ("rtmp://host:0", None),
        ("rtmp://host:99999", None),
        ("rtmp://host:abc", None),
        ("rtmp://host:+1", None),
        ("rtmp://[:::bad]", None),
        ("srt://[::1]:65536", None),
    ] {
        let bundle: serde_json::Value =
            serde_json::from_str(&export(&status, url).unwrap()).unwrap();
        assert_eq!(
            bundle["output_status"]["single_stream_endpoint"],
            serde_json::json!(expected),
            "{url}"
        );
    }
    for text in [r#"bad key "sk-Flat""#, "AIzaFlat."] {
        status.recording_error = Some(text.into());
        assert!(export(&status, "").is_err(), "{text}");
    }
    for recording in [true, false] {
        let mut snapshot = engine.get_output_stats();
        let stats = if recording {
            &mut snapshot.recording
        } else {
            &mut snapshot.streaming
        };
        stats.warning = Some("api_key=Flat".into());
        assert!(export(&snapshot, "").is_err());
    }
}

#[cfg(unix)]
mod recording {
    use super::*;
    use flat_studio::{diagnostics::OutputErrorCode, OutputTickFault, RecordingProbe};
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    struct Probe {
        bin: String,
        reject: bool,
    }
    impl RecordingProbe for Probe {
        fn ffmpeg_bin(&self) -> &str {
            &self.bin
        }
        fn segment_elapsed(&self, index: u32, _: Duration) -> Duration {
            if index == 1 {
                Duration::from_secs(60)
            } else {
                Duration::ZERO
            }
        }
        fn before_rollover_spawn(&self, _: u32, _: &Path) -> Result<(), String> {
            if self.reject {
                Err("vendor sk-Private92".into())
            } else {
                Ok(())
            }
        }
    }

    fn start(dir: &Path, reject: bool, fail_first: bool) -> StudioEngine {
        let bin = dir.join("encoder");
        fs::write(
            &bin,
            r#"#!/bin/bash
for out do
    case "$out" in
        -encoders) echo ' V..... libx264'; exit 0 ;;
        -version) echo 'ffmpeg version 8.0.1'; exit 0 ;;
        # Drain audio too, so a clean exit cannot race the audio writer.
        pipe:0|pipe:1) ;;
        pipe:*) cat <&"${out#pipe:}" >/dev/null & ;;
    esac
done
echo data > "$out"
dir=${0%/*}
if test -f "$dir/control-write"; then
    while test ! -f "$dir/close-input"; do
        test "$(dd bs=16384 count=1 2>/dev/null | wc -c)" -gt 0 || exit 1
    done
    exec 0<&-
    for i in $(seq 1 200); do
        test -f "$dir/exit" && break
        sleep 0.02
    done
    exit 9
fi
cat >/dev/null
wait
if test -f "${0%/*}/fail" && test "$out" -ef "${0%/*}/test_part001.mp4"; then
    echo 'vendor sk-Private92' >&2
    exit 9
fi
exit 0
"#,
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        if fail_first {
            fs::write(dir.join("fail"), []).unwrap();
        }
        let engine = small_engine();
        let mut config = engine.get_project().output;
        config.split_minutes = 1;
        engine.update_output_config(config).unwrap();
        engine
            .start_recording_with_probe(
                Some(dir.join("test.mp4")),
                true,
                Arc::new(Probe {
                    bin: bin.to_string_lossy().into_owned(),
                    reject,
                }),
            )
            .unwrap();
        engine.tick_output_health_for_test(2, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            engine.tick_output_health_for_test(0, None);
            let stats = engine.get_output_stats().recording;
            if stats.warning.is_some() || stats.recording_files.len() == 2 {
                break;
            }
            assert!(Instant::now() < deadline, "rollover timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
        engine
    }

    #[test]
    fn retained_rollover_warning_distinguishes_clean_stop_from_write_failure() {
        for fail_write in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path();
            if fail_write {
                fs::write(path.join("control-write"), []).unwrap();
            }
            let engine = start(path, true, false);
            let live = engine.get_output_stats();
            assert!(live.recording.live);
            assert!(!live.recording_interrupted);
            assert_eq!(live.recording_error.as_deref(), Some("Encoder failed"));

            if fail_write {
                fs::write(path.join("close-input"), []).unwrap();
                let deadline = Instant::now() + Duration::from_secs(3);
                while engine.get_output_stats().recording.live {
                    assert!(Instant::now() < deadline, "write failure timed out");
                    engine.tick_output_health_for_test(0, None);
                    std::thread::sleep(Duration::from_millis(2));
                }
                fs::write(path.join("exit"), []).unwrap();
            } else {
                engine.stop_recording().unwrap();
            }
            let stopped = engine.get_output_stats();
            assert!(!stopped.recording.live);
            assert_eq!(stopped.recording_error, live.recording_error);
            assert_eq!(stopped.recording_interrupted, fail_write);
            let wire = serde_json::to_value(stopped).unwrap();
            assert_eq!(
                wire.get("recordingInterrupted"),
                fail_write.then_some(&serde_json::Value::Bool(true))
            );
        }
    }

    #[test]
    fn rollover_freezes_render_drops_on_stop_and_render_failure() {
        for fault in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let engine = start(dir.path(), false, false);
            let live = engine.get_output_stats().recording;
            assert_eq!(live.recording_files.len(), 2);
            assert_eq!(live.render_dropped_frames, Some(2));
            engine.tick_output_health_for_test(
                1,
                fault.then(|| OutputTickFault::Render {
                    width: 160,
                    height: 90,
                    message: "vendor sk-Private92".into(),
                }),
            );
            let stopped = engine.stop_recording();
            if fault {
                assert!(stopped.is_err());
            } else {
                assert_eq!(stopped.unwrap().render_dropped_frames, Some(3));
            }
            for _ in 0..2 {
                let frozen = engine.get_output_stats().recording;
                assert!(!frozen.live);
                assert_eq!(
                    frozen.render_dropped_frames,
                    Some(if fault { 4 } else { 3 })
                );
                assert_eq!(
                    frozen.dropped_frames,
                    frozen.render_dropped_frames.unwrap() + frozen.encode_dropped_frames.unwrap()
                );
            }
        }
    }

    #[test]
    fn rollover_warning_and_old_segment_exit_are_safe_typed_errors() {
        for reject in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let engine = start(dir.path(), reject, !reject);
            if !reject {
                assert_eq!(engine.stop_recording().unwrap_err(), "Encoder failed");
            }
            let status = engine.get_output_stats();
            assert_eq!(status.recording.live, reject);
            assert_eq!(
                status.recording_error_code,
                Some(OutputErrorCode::EncoderFailed)
            );
            assert_eq!(status.recording_error.as_deref(), Some("Encoder failed"));
            assert!(!serde_json::to_string(&status)
                .unwrap()
                .contains("sk-Private92"));
            if reject {
                engine.stop_recording().unwrap();
            }
        }
    }
}
