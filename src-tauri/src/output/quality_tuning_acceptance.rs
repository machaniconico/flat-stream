use super::{
    evaluate_preflight, OutputPipeline, PreflightSeverity, StreamSpawner, StreamTargetRequest,
    StreamTargetStatus,
};
use crate::{
    engine::StudioEngine,
    multistream::{ReconnectClock, ReconnectPolicy, StreamEncoder, StreamResilience},
};
use flat_core::{
    AudioCodec, ColorMetadataMode, H264Profile, NvencMultipass, OutputConfig, PresetKind, Project,
    RateControlMode, RecordFormat, RecordingEncoderConfig, StreamOrientation, VideoCodec,
    VideoEncoderKind,
};
use flat_output::{FfmpegConfig, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const URL: &str = "rtmps://example.test/live/quality";

fn profiles() -> OutputConfig {
    OutputConfig {
        width: 320,
        height: 180,
        fps: 30,
        record_format: RecordFormat::Mp4,
        encoder: VideoEncoderKind::X264,
        video_codec: VideoCodec::H264,
        audio_codec: AudioCodec::Aac,
        h264_profile: Some(H264Profile::High),
        b_frames: Some(3),
        nvenc_multipass: Some(NvencMultipass::Fullres),
        nvenc_lookahead: Some(24),
        nvenc_spatial_aq: true,
        nvenc_temporal_aq: false,
        color_metadata: ColorMetadataMode::Auto,
        output_width: Some(160),
        output_height: Some(90),
        recording_encoder: Some(RecordingEncoderConfig {
            encoder: VideoEncoderKind::X264,
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::Aac,
            h264_profile: Some(H264Profile::Main),
            b_frames: Some(2),
            nvenc_multipass: Some(NvencMultipass::Qres),
            nvenc_lookahead: Some(8),
            nvenc_spatial_aq: false,
            nvenc_temporal_aq: true,
            color_metadata: ColorMetadataMode::Bt709,
            output_width: Some(256),
            output_height: Some(144),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn assert_mapping(
    config: &FfmpegConfig,
    profile: &RecordingEncoderConfig,
    source: (u32, u32),
    fixed: (Option<u32>, Option<u32>),
) {
    assert_eq!((config.width, config.height), source);
    assert_eq!(
        (config.encoder, config.video_codec, config.audio_codec),
        (profile.encoder, profile.video_codec, profile.audio_codec)
    );
    assert_eq!(config.h264_profile, profile.h264_profile);
    assert_eq!(config.b_frames, profile.b_frames);
    assert_eq!(config.nvenc_multipass, profile.nvenc_multipass);
    assert_eq!(config.nvenc_lookahead, profile.nvenc_lookahead);
    assert_eq!(config.nvenc_spatial_aq, profile.nvenc_spatial_aq);
    assert_eq!(config.nvenc_temporal_aq, profile.nvenc_temporal_aq);
    assert_eq!(config.color_metadata, profile.color_metadata);
    assert_eq!((config.output_width, config.output_height), fixed);
    assert_eq!(
        config.encoded_dimensions().unwrap(),
        fixed.0.zip(fixed.1).unwrap_or(source)
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubmittedFrame {
    width: u32,
    height: u32,
    rgba_bytes: usize,
}

struct Sink {
    first_frame: Arc<Mutex<Option<SubmittedFrame>>>,
    fail_once: bool,
}

impl StreamEncoder for Sink {
    fn write(&mut self, frame: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
        self.first_frame
            .lock()
            .unwrap()
            .get_or_insert(SubmittedFrame {
                width: frame.width,
                height: frame.height,
                rgba_bytes: frame.data.len(),
            });
        if std::mem::take(&mut self.fail_once) {
            return Err(OutputError::Io {
                stream: "video",
                source: std::io::Error::new(std::io::ErrorKind::BrokenPipe, "injected disconnect"),
            });
        }
        Ok(())
    }

    fn stats(&self) -> OutputStats {
        OutputStats {
            live: true,
            ..Default::default()
        }
    }

    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        Ok(OutputStats::default())
    }
}

struct Spawn {
    config: FfmpegConfig,
    first_frame: Arc<Mutex<Option<SubmittedFrame>>>,
}

type Spawns = Arc<Mutex<Vec<Spawn>>>;

fn capture(fail_landscape_once: bool) -> (Spawns, Arc<StreamSpawner>) {
    let spawns: Spawns = Arc::new(Mutex::new(Vec::new()));
    let records = spawns.clone();
    let spawn: Arc<StreamSpawner> = Arc::new(move |config: &FfmpegConfig, _: &StreamUrl| {
        let first_frame = Arc::new(Mutex::new(None));
        let mut records = records.lock().unwrap();
        let fail_once = fail_landscape_once
            && (config.width, config.height) == (320, 180)
            && !records
                .iter()
                .any(|entry| (entry.config.width, entry.config.height) == (320, 180));
        records.push(Spawn {
            config: config.clone(),
            first_frame: first_frame.clone(),
        });
        Ok(Box::new(Sink {
            first_frame,
            fail_once,
        }) as Box<dyn StreamEncoder>)
    });
    (spawns, spawn)
}

#[test]
fn recording_and_single_stream_route_independent_quality_and_size() {
    let settings = profiles();
    let record = OutputPipeline::recording_config(&settings).unwrap();
    assert_mapping(
        &record,
        settings.recording_encoder.as_ref().unwrap(),
        (320, 180),
        (Some(256), Some(144)),
    );
    let stream_profile = RecordingEncoderConfig::from(&settings);
    let inherited = OutputConfig {
        recording_encoder: None,
        ..settings.clone()
    };
    let inherited_recording = OutputPipeline::recording_config(&inherited).unwrap();
    assert_mapping(
        &inherited_recording,
        &stream_profile,
        (320, 180),
        (Some(160), Some(90)),
    );

    #[cfg(unix)]
    if std::env::var_os(RECORD_CHILD).is_some() {
        assert_recording_process(settings, inherited);
        return;
    }

    let engine = StudioEngine::new();
    engine.update_output_config(settings).unwrap();
    let (spawns, spawn) = capture(false);
    assert!(
        engine
            .start_streaming_with(Some(URL.into()), &*spawn)
            .unwrap()
            .live
    );
    engine.stop_streaming().unwrap();
    let spawns = spawns.lock().unwrap();
    assert_eq!(spawns.len(), 1);
    assert_mapping(
        &spawns[0].config,
        &stream_profile,
        (320, 180),
        (Some(160), Some(90)),
    );

    #[cfg(unix)]
    run_recording_child();
}

#[cfg(unix)]
const RECORD_CHILD: &str = "FLAT_STREAM_QUALITY_RECORD_CHILD";

#[cfg(unix)]
fn run_recording_child() {
    use std::{env, fs, os::unix::fs::PermissionsExt, process::Command};

    let dir = tempfile::tempdir().unwrap();
    let ffmpeg = dir.path().join("ffmpeg");
    fs::write(
        &ffmpeg,
        r#"#!/bin/bash
for token do
    case "$token" in
        -encoders) printf '%s\n' ' V..... libx264'; exit 0 ;;
        -version) printf '%s\n' 'ffmpeg version 8.0.1'; exit 0 ;;
    esac
    last="$token"
done
printf '%s\0' "$@" > "$0.argv" || exit 1
: > "$last" || exit 1
for token do
    case "$token" in
        pipe:[3-9]|pipe:[1-9][0-9]*)
            fd="${token#pipe:}"
            /bin/cat <&"$fd" >/dev/null &
            ;;
    esac
done
/bin/cat >/dev/null
wait
"#,
    )
    .unwrap();
    fs::set_permissions(&ffmpeg, fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", "output::quality_tuning_acceptance::recording_and_single_stream_route_independent_quality_and_size", "--nocapture"])
        .current_dir(dir.path())
        .env("PATH", dir.path())
        .env(RECORD_CHILD, "1")
        .output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
fn assert_recording_process(settings: OutputConfig, inherited: OutputConfig) {
    use std::{env, fs};

    let dir = env::current_dir().unwrap();
    let engine = StudioEngine::new();
    for (settings, size, expected_profile, color) in [
        (settings, "256:144", "main", true),
        (inherited, "160:90", "high", false),
    ] {
        engine.update_output_config(settings).unwrap();
        let path = dir.join(format!("{expected_profile} recording.mp4"));
        assert!(engine.start_recording(Some(path.clone())).unwrap().live);
        engine.stop_recording().unwrap();
        assert!(!engine.get_output_stats().recording.live);
        let capture = dir.join("ffmpeg.argv");
        let raw = fs::read_to_string(&capture).unwrap();
        assert!(raw.ends_with('\0'));
        let args: Vec<_> = raw.split_terminator('\0').collect();
        let values = |name| {
            args.windows(2)
                .filter(|pair| pair[0] == name)
                .map(|pair| pair[1])
                .collect::<Vec<_>>()
        };
        assert_eq!(values("-s"), ["320x180"]);
        assert_eq!(values("-profile:v"), [expected_profile]);
        let expected_graph = if color {
            format!("scale={size}:out_color_matrix=bt709:out_range=tv,setsar=1,setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709")
        } else {
            format!("scale={size},setsar=1")
        };
        assert_eq!(values("-vf"), [expected_graph.as_str()]);
        assert_eq!(args.last().copied(), path.to_str());
        fs::remove_file(capture).unwrap();
    }
}

#[derive(Default)]
struct Clock(AtomicU64);

impl ReconnectClock for Clock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

fn wait_for(description: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn target(id: &str, orientation: StreamOrientation, bitrate: Option<u32>) -> StreamTargetRequest {
    StreamTargetRequest {
        id: id.into(),
        name: id.into(),
        platform: Default::default(),
        orientation,
        enabled: true,
        url: Some(format!("{URL}/{id}")),
        url_base: None,
        stream_key: None,
        video_bitrate_kbps: bitrate,
    }
}

fn target_status<'a>(statuses: &'a [StreamTargetStatus], id: &str) -> &'a StreamTargetStatus {
    statuses.iter().find(|status| status.id == id).unwrap()
}

fn assert_frame(spawn: &Spawn, size: (u32, u32)) {
    assert_eq!(
        *spawn.first_frame.lock().unwrap(),
        Some(SubmittedFrame {
            width: size.0,
            height: size.1,
            rgba_bytes: (size.0 * size.1 * 4) as usize,
        })
    );
}

#[test]
fn multistream_orients_fixed_edges_and_keeps_source_frames_and_retry_config() {
    use StreamOrientation::{Landscape, Portrait};

    let engine = StudioEngine::new();
    let mut canvas = engine.get_project().dual_canvas;
    (
        canvas.landscape.width,
        canvas.landscape.height,
        canvas.landscape.enabled,
    ) = (320, 180, true);
    (
        canvas.portrait.width,
        canvas.portrait.height,
        canvas.portrait.enabled,
    ) = (180, 320, true);
    engine.update_dual_canvas(canvas.clone());

    let base = OutputConfig {
        rate_control: RateControlMode::Vbr,
        video_bitrate_kbps: 6000,
        max_bitrate_kbps: Some(8000),
        bufsize_kbps: Some(7000),
        output_width: Some(90),
        output_height: Some(160),
        ..profiles()
    };
    engine.update_output_config(base.clone()).unwrap();
    let profile = RecordingEncoderConfig::from(&base);
    let requests = || {
        vec![
            target("landscape", Landscape, Some(9000)),
            target("portrait", Portrait, None),
        ]
    };
    let clock = Arc::new(Clock::default());
    let (spawns, spawn) = capture(true);
    let statuses = engine
        .start_multi_stream_resilient(
            requests(),
            spawn,
            StreamResilience::new(
                ReconnectPolicy {
                    enabled: true,
                    initial_delay_ms: 50,
                    max_delay_ms: 50,
                    max_attempts: 2,
                    stable_after_ms: 1000,
                },
                clock.clone(),
            ),
        )
        .unwrap();
    let landscape = target_status(&statuses, "landscape");
    let portrait = target_status(&statuses, "portrait");
    assert_eq!(
        (
            landscape.width,
            landscape.height,
            landscape.video_bitrate_kbps
        ),
        (160, 90, 9000)
    );
    assert_eq!(
        (portrait.width, portrait.height, portrait.video_bitrate_kbps),
        (90, 160, 6000)
    );

    wait_for("first frames and landscape reconnect backoff", || {
        let statuses = engine.get_output_stats().stream_targets;
        let records = spawns.lock().unwrap();
        target_status(&statuses, "landscape").reconnecting
            && records
                .iter()
                .all(|spawn| spawn.first_frame.lock().unwrap().is_some())
    });
    {
        let statuses = engine.get_output_stats().stream_targets;
        let waiting = target_status(&statuses, "landscape");
        assert_eq!((waiting.width, waiting.height), (160, 90));
        let records = spawns.lock().unwrap();
        assert_eq!(records.len(), 2);
        for (source, output, rate, peak) in [
            ((320, 180), (160, 90), 9000, 9001),
            ((180, 320), (90, 160), 6000, 8000),
        ] {
            let entry = records
                .iter()
                .find(|entry| (entry.config.width, entry.config.height) == source)
                .unwrap();
            let config = &entry.config;
            assert_mapping(config, &profile, source, (Some(output.0), Some(output.1)));
            assert_eq!(
                (
                    config.fps,
                    config.rate_control,
                    config.video_bitrate_kbps,
                    config.max_bitrate_kbps,
                    config.bufsize_kbps
                ),
                (30, RateControlMode::Vbr, rate, Some(peak), Some(7000))
            );
            assert_frame(entry, source);
        }
    }
    clock.0.store(50, Ordering::SeqCst);
    wait_for("retry receiving a source frame", || {
        let records = spawns.lock().unwrap();
        records
            .get(2)
            .is_some_and(|spawn| spawn.first_frame.lock().unwrap().is_some())
    });
    {
        let records = spawns.lock().unwrap();
        assert_eq!(records.len(), 3);
        let retry = &records[2];
        assert_mapping(&retry.config, &profile, (320, 180), (Some(160), Some(90)));
        assert_eq!(
            (
                retry.config.fps,
                retry.config.rate_control,
                retry.config.video_bitrate_kbps,
                retry.config.max_bitrate_kbps,
                retry.config.bufsize_kbps
            ),
            (30, RateControlMode::Vbr, 9000, Some(9001), Some(7000))
        );
        assert_frame(retry, (320, 180));
    }
    engine.stop_streaming().unwrap();
    assert_eq!(engine.get_project().output, base);

    let native = OutputConfig {
        output_width: None,
        output_height: None,
        ..base.clone()
    };
    engine.update_output_config(native.clone()).unwrap();
    let (spawns, spawn) = capture(false);
    let statuses = engine.start_multi_stream_with(requests(), &*spawn).unwrap();
    for (id, source) in [("landscape", (320, 180)), ("portrait", (180, 320))] {
        let status = target_status(&statuses, id);
        assert_eq!((status.width, status.height), source);
        let records = spawns.lock().unwrap();
        let entry = records
            .iter()
            .find(|entry| (entry.config.width, entry.config.height) == source)
            .unwrap();
        assert_mapping(&entry.config, &profile, source, (None, None));
    }
    engine.stop_streaming().unwrap();

    for (source, fixed, output) in [
        ((180, 320), (160, 90), (90, 160)),
        ((256, 256), (90, 160), (160, 90)),
    ] {
        (canvas.landscape.width, canvas.landscape.height) = source;
        engine.update_dual_canvas(canvas.clone());
        let settings = OutputConfig {
            output_width: Some(fixed.0),
            output_height: Some(fixed.1),
            ..base.clone()
        };
        engine.update_output_config(settings.clone()).unwrap();
        let (spawns, spawn) = capture(false);
        let statuses = engine
            .start_multi_stream_with(vec![target("landscape", Landscape, None)], &*spawn)
            .unwrap();
        assert_eq!((statuses[0].width, statuses[0].height), output);
        assert_mapping(
            &spawns.lock().unwrap()[0].config,
            &profile,
            source,
            (Some(output.0), Some(output.1)),
        );
        engine.stop_streaming().unwrap();
        assert_eq!(engine.get_project().output, settings);
    }

    // The valid first request may not spawn if a later enabled request is invalid.
    canvas.portrait.width = 181;
    engine.update_dual_canvas(canvas);
    let (spawns, spawn) = capture(false);
    assert!(engine.start_multi_stream_with(requests(), &*spawn).is_err());
    assert!(spawns.lock().unwrap().is_empty());
    assert!(engine.get_output_stats().stream_targets.is_empty());
}

#[test]
fn save_and_preflight_validate_the_right_profiles() {
    use PreflightSeverity::{Fail, Pass, Warn};

    let engine = StudioEngine::new();
    let mut submitted = profiles();
    submitted.width = 3840;
    submitted.height = 2160;
    submitted.fps = 60;
    submitted.video_bitrate_kbps = 6000;
    submitted.rtmp_url = Some(URL.into());
    submitted.record_enabled = true;
    submitted.stream_enabled = true;
    submitted.output_width = Some(1921);
    submitted.output_height = Some(1081);
    submitted.b_frames = Some(255);
    submitted.nvenc_lookahead = Some(42);
    let recording = submitted.recording_encoder.as_mut().unwrap();
    recording.output_width = Some(3841);
    recording.output_height = Some(2161);
    recording.b_frames = Some(4);
    recording.nvenc_lookahead = Some(255);

    let saved = engine.update_output_config(submitted.clone()).unwrap();
    let mut expected = submitted;
    expected.record_enabled = false;
    expected.stream_enabled = false;
    expected.output_width = Some(1920);
    expected.output_height = Some(1080);
    expected.b_frames = Some(3);
    expected.nvenc_lookahead = Some(32);
    let recording = expected.recording_encoder.as_mut().unwrap();
    recording.output_width = Some(3840);
    recording.output_height = Some(2160);
    recording.b_frames = Some(3);
    recording.nvenc_lookahead = Some(32);
    assert_eq!(saved, expected);
    assert_eq!(engine.get_project().output, expected);

    let odd = OutputConfig {
        width: 3839,
        ..saved.clone()
    };
    assert!(engine.update_output_config(odd).is_err());
    assert_eq!(engine.get_project().output, saved);
    let invalid = OutputConfig {
        recording_encoder: Some(RecordingEncoderConfig {
            encoder: VideoEncoderKind::X264,
            video_codec: VideoCodec::Av1,
            rate_control: RateControlMode::Cbr,
            video_bitrate_kbps: 100_001,
            ..saved.recording_encoder.clone().unwrap()
        }),
        ..saved.clone()
    };
    let start_error = OutputPipeline::recording_config(&invalid).unwrap_err();
    let error = engine.update_output_config(invalid).unwrap_err();
    for message in [start_error, error] {
        assert!(
            message.contains("libsvtav1") && message.contains("video_bitrate_kbps"),
            "{message}"
        );
    }
    assert_eq!(engine.get_project().output, saved);
    let webm = OutputConfig {
        record_format: RecordFormat::Webm,
        record_path: "validation timing.webm".into(),
        ..saved.clone()
    };
    assert_eq!(engine.update_output_config(webm.clone()).unwrap(), webm);
    let error = OutputPipeline::recording_config(&webm).unwrap_err();
    assert!(
        error.contains("WebM") && error.contains("VP9") && error.contains("Opus"),
        "{error}"
    );

    let mut project = Project::from_preset(PresetKind::GameStream);
    let report = |project: &Project| {
        evaluate_preflight(
            project,
            project.slides.first(),
            None,
            true,
            true,
            true,
            &[VideoEncoderKind::X264],
        )
    };
    project.output = saved;
    let scaled = report(&project);
    let index = scaled
        .checks
        .iter()
        .position(|check| check.id == "bitrate_fps")
        .unwrap();
    assert_eq!(scaled.checks[index].severity, Pass);
    project
        .output
        .recording_encoder
        .as_mut()
        .unwrap()
        .output_width = Some(2560);
    project
        .output
        .recording_encoder
        .as_mut()
        .unwrap()
        .output_height = Some(1440);
    assert_eq!(report(&project).checks[index].severity, Pass);

    project.output.output_width = None;
    project.output.output_height = None;
    let native = report(&project);
    assert_eq!(native.checks[index].severity, Warn);
    assert!(native
        .checks
        .iter()
        .zip(&scaled.checks)
        .enumerate()
        .any(|(i, (native, scaled))| i != index
            && native.severity == Warn
            && (native.severity != scaled.severity || native.hint != scaled.hint)));

    for pair in [(Some(1921), Some(1080)), (Some(1920), None)] {
        // Bypass save/import normalization to exercise the preflight failure itself.
        (project.output.output_width, project.output.output_height) = pair;
        let malformed = report(&project);
        assert_eq!(malformed.checks.len(), scaled.checks.len());
        for (i, (actual, baseline)) in malformed.checks.iter().zip(&scaled.checks).enumerate() {
            assert_eq!(
                (actual.id.as_str(), actual.label.as_str()),
                (baseline.id.as_str(), baseline.label.as_str())
            );
            if i == index {
                assert_eq!(actual.severity, Fail);
                assert_eq!(actual.detail, "配信出力の解像度が無効です");
                assert_eq!(
                    actual.hint.as_deref(),
                    Some("キャンバス解像度と配信の出力解像度を確認してください")
                );
            } else {
                assert_eq!(
                    (&actual.severity, &actual.detail, &actual.hint),
                    (&baseline.severity, &baseline.detail, &baseline.hint)
                );
            }
        }
    }
}
