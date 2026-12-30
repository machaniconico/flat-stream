use super::{
    evaluate_preflight, OutputPipeline, PreflightReport, PreflightSeverity, StreamSpawner,
    StreamTargetRequest, StreamTargetStatus,
};
use crate::{engine::StudioEngine, multistream::StreamEncoder};
use flat_core::{
    AudioCodec, OutputConfig, PresetKind, Project, RateControlMode, RecordFormat,
    RecordingEncoderConfig, VideoCodec, VideoEncoderKind,
};
use flat_output::{FfmpegConfig, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use std::sync::{Arc, Mutex};

use RateControlMode::{Cbr, Cqp, Vbr};

const STREAM_URL: &str = "rtmps://example.test/live/acceptance";

fn assert_svt_error(error: &str) {
    assert!(
        error.contains("video_bitrate_kbps") && error.contains("libsvtav1"),
        "{error}"
    );
}

#[test]
fn recording_config_uses_effective_profile_and_rejects_explicit_webm_defaults() {
    let inherited = OutputConfig {
        record_format: RecordFormat::Webm,
        encoder: VideoEncoderKind::X264,
        video_codec: VideoCodec::H264,
        audio_codec: AudioCodec::Aac,
        record_audio_tracks: 0x20,
        width: 320,
        height: 180,
        fps: 30,
        ..Default::default()
    };
    let resolved = OutputPipeline::recording_config(&inherited).unwrap();
    assert_eq!(
        (resolved.video_codec, resolved.audio_codec),
        (VideoCodec::Vp9, AudioCodec::Opus)
    );
    assert_eq!(
        (inherited.video_codec, inherited.audio_codec),
        (VideoCodec::H264, AudioCodec::Aac)
    );
    assert!(!resolved.legacy_webm_codec_fallback);

    let invalid = OutputConfig {
        recording_encoder: Some(RecordingEncoderConfig::default()),
        ..inherited.clone()
    };
    let incompatible = OutputPipeline::recording_config(&invalid).unwrap_err();
    assert!(
        incompatible.contains("WebM")
            && incompatible.contains("VP9")
            && incompatible.contains("Opus"),
        "{incompatible}"
    );

    let explicit = OutputConfig {
        recording_encoder: Some(RecordingEncoderConfig {
            video_codec: VideoCodec::Vp9,
            audio_codec: AudioCodec::Opus,
            rate_control: Cqp,
            crf_or_qp: Some(17),
            audio_bitrate_kbps: 112,
            keyframe_interval_secs: 5,
            ..Default::default()
        }),
        ..inherited.clone()
    };
    let resolved = OutputPipeline::recording_config(&explicit).unwrap();
    assert_eq!(
        (resolved.video_codec, resolved.audio_codec),
        (VideoCodec::Vp9, AudioCodec::Opus)
    );
    assert_eq!((resolved.rate_control, resolved.crf_or_qp), (Cqp, Some(17)));
    assert_eq!(
        (resolved.audio_bitrate_kbps, resolved.keyframe_interval_secs),
        (112, 5)
    );
    assert_eq!(resolved.record_audio_tracks, 0x20);
    assert_eq!(
        (resolved.width, resolved.height, resolved.fps),
        (320, 180, 30)
    );
    assert_eq!(resolved.record_format, RecordFormat::Webm);
    assert!(!resolved.legacy_webm_codec_fallback);

    // Isolate PATH for the start check without changing it for other tests.
    const NO_FFMPEG_CHILD: &str = "FLAT_STREAM_RATE_ACCEPTANCE_WITHOUT_FFMPEG";
    let dir = tempfile::tempdir().unwrap();
    if std::env::var_os(NO_FFMPEG_CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("output::rate_control_acceptance::recording_config_uses_effective_profile_and_rejects_explicit_webm_defaults")
            .arg("--nocapture")
            .current_dir(dir.path())
            .env("PATH", dir.path())
            .env(NO_FFMPEG_CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&child.stderr),
        );
        return;
    }
    assert!(std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_err());
    let engine = StudioEngine::new();
    let saved = engine.update_output_config(invalid.clone()).unwrap();
    assert_eq!(saved.recording_encoder, invalid.recording_encoder);
    let path = dir.path().join("must not exist.webm");
    assert_eq!(
        engine.start_recording(Some(path.clone())).unwrap_err(),
        incompatible
    );
    assert!(!path.exists());
    assert!(!engine.get_output_stats().recording.live);

    for mode in [Cbr, Vbr] {
        let stream_too_high = OutputConfig {
            video_codec: VideoCodec::Av1,
            rate_control: mode,
            video_bitrate_kbps: 100_001,
            ..inherited.clone()
        };
        assert_svt_error(&engine.update_output_config(stream_too_high).unwrap_err());

        let recording_too_high = OutputConfig {
            recording_encoder: Some(RecordingEncoderConfig {
                encoder: VideoEncoderKind::X264,
                video_codec: VideoCodec::Av1,
                audio_codec: AudioCodec::Opus,
                rate_control: mode,
                video_bitrate_kbps: 100_001,
                ..Default::default()
            }),
            ..inherited.clone()
        };
        assert_svt_error(
            &engine
                .update_output_config(recording_too_high.clone())
                .unwrap_err(),
        );
        assert_eq!(engine.get_project().output, saved);

        let mut project = engine.get_project();
        project.output = recording_too_high.clone();
        engine
            .import_project_json(&project.to_json().unwrap())
            .unwrap();
        assert_eq!(engine.get_project().output, recording_too_high);
        assert_svt_error(&engine.start_recording(Some(path.clone())).unwrap_err());
        assert!(!path.exists());

        engine.update_output_config(invalid.clone()).unwrap();
    }
}

struct LiveSink;

impl StreamEncoder for LiveSink {
    fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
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

fn capture_spawns() -> (Arc<Mutex<Vec<FfmpegConfig>>>, Box<StreamSpawner>) {
    let configs = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&configs);
    let spawn = Box::new(move |config: &FfmpegConfig, _: &StreamUrl| {
        captured.lock().unwrap().push(config.clone());
        Ok(Box::new(LiveSink) as Box<dyn StreamEncoder>)
    });
    (configs, spawn)
}

fn target(id: &str, rate: u32) -> StreamTargetRequest {
    StreamTargetRequest {
        id: id.into(),
        name: id.into(),
        platform: Default::default(),
        orientation: Default::default(),
        enabled: true,
        url: Some(format!("{STREAM_URL}/{id}")),
        url_base: None,
        stream_key: None,
        video_bitrate_kbps: Some(rate),
    }
}

fn assert_stream_config(
    config: &FfmpegConfig,
    mode: RateControlMode,
    target: u32,
    peak: Option<u32>,
    buffer: Option<u32>,
) {
    assert_eq!(
        (config.encoder, config.video_codec, config.audio_codec),
        (VideoEncoderKind::X264, VideoCodec::H264, AudioCodec::Aac)
    );
    assert_eq!(
        (
            config.rate_control,
            config.video_bitrate_kbps,
            config.max_bitrate_kbps,
            config.bufsize_kbps
        ),
        (mode, target, peak, buffer)
    );
    assert_eq!(config.crf_or_qp, Some(28));
    assert_eq!(config.preset, "fast");
    assert_eq!(
        (config.audio_bitrate_kbps, config.keyframe_interval_secs),
        (192, 3)
    );
}

fn captured_targets(
    engine: &StudioEngine,
    requests: Vec<StreamTargetRequest>,
) -> (Vec<StreamTargetStatus>, Vec<FfmpegConfig>) {
    let (configs, spawn) = capture_spawns();
    let statuses = engine.start_multi_stream_with(requests, &*spawn).unwrap();
    assert!(statuses.iter().all(|status| status.live));
    engine.stop_streaming().unwrap();
    let mut configs = std::mem::take(&mut *configs.lock().unwrap());
    configs.sort_by_key(|config| config.video_bitrate_kbps);
    (statuses, configs)
}

#[test]
fn stream_start_and_target_resolution_ignore_recording_override() {
    let engine = StudioEngine::new();
    let base = OutputConfig {
        width: 320,
        height: 180,
        fps: 30,
        encoder: VideoEncoderKind::X264,
        video_codec: VideoCodec::H264,
        audio_codec: AudioCodec::Aac,
        encoder_preset: "fast".into(),
        rate_control: Vbr,
        video_bitrate_kbps: 6000,
        max_bitrate_kbps: Some(8000),
        bufsize_kbps: Some(7000),
        crf_or_qp: Some(28),
        audio_bitrate_kbps: 192,
        keyframe_interval_secs: 3,
        recording_encoder: Some(RecordingEncoderConfig {
            video_codec: VideoCodec::Vp9,
            audio_codec: AudioCodec::Opus,
            rate_control: Cqp,
            video_bitrate_kbps: 3333,
            crf_or_qp: Some(17),
            ..Default::default()
        }),
        ..Default::default()
    };
    engine.update_output_config(base.clone()).unwrap();
    let (configs, spawn) = capture_spawns();
    assert!(
        engine
            .start_streaming_with(Some(STREAM_URL.into()), &*spawn)
            .unwrap()
            .live
    );
    let configs = configs.lock().unwrap();
    assert_eq!(configs.len(), 1);
    assert_stream_config(&configs[0], Vbr, 6000, Some(8000), Some(7000));
    assert_eq!(
        (configs[0].width, configs[0].height, configs[0].fps),
        (320, 180, 30)
    );
    drop(configs);
    engine.stop_streaming().unwrap();

    let (statuses, configs) =
        captured_targets(&engine, vec![target("low", 4500), target("high", 9000)]);
    assert_eq!(configs.len(), 2);
    assert_stream_config(&configs[0], Vbr, 4500, Some(8000), Some(7000));
    assert_stream_config(&configs[1], Vbr, 9000, Some(9001), Some(7000));
    for (id, rate) in [("low", 4500), ("high", 9000)] {
        assert_eq!(
            statuses
                .iter()
                .find(|status| status.id == id)
                .unwrap()
                .video_bitrate_kbps,
            rate
        );
    }

    let (statuses, configs) = captured_targets(&engine, vec![target("ceiling", 200_000)]);
    assert_eq!(statuses[0].video_bitrate_kbps, 199_999);
    assert_eq!(configs.len(), 1);
    assert_stream_config(&configs[0], Vbr, 199_999, Some(200_000), Some(7000));
    assert_eq!(engine.get_project().output, base);

    let automatic = OutputConfig {
        max_bitrate_kbps: None,
        bufsize_kbps: None,
        ..base.clone()
    };
    engine.update_output_config(automatic.clone()).unwrap();
    let (_, configs) = captured_targets(&engine, vec![target("automatic", 9000)]);
    assert_eq!(configs.len(), 1);
    assert_stream_config(&configs[0], Vbr, 9000, None, None);
    assert_eq!(
        configs[0].video_rate_control_args().unwrap(),
        ["-b:v", "9000k", "-maxrate", "13500k", "-bufsize", "27000k"]
    );
    assert_eq!(engine.get_project().output, automatic);

    for mode in [Cbr, Cqp] {
        let settings = OutputConfig {
            rate_control: mode,
            ..base.clone()
        };
        engine.update_output_config(settings.clone()).unwrap();
        let (statuses, configs) = captured_targets(&engine, vec![target("reclamp", 9000)]);
        assert_eq!(statuses[0].video_bitrate_kbps, 9000);
        assert_eq!(configs.len(), 1);
        assert_stream_config(&configs[0], mode, 9000, Some(9000), Some(7000));
        assert_eq!(engine.get_project().output, settings);
    }
}

#[test]
fn preflight_warns_for_stream_cqp_and_ignores_recording_mode() {
    use PreflightSeverity::{Pass, Warn};

    let mut project = Project::from_preset(PresetKind::GameStream);
    project.output.rtmp_url = Some(STREAM_URL.into());
    let report = |project: &Project| -> PreflightReport {
        evaluate_preflight(
            project,
            project.slides.first(),
            None,
            true,
            true,
            true,
            &[VideoEncoderKind::Nvenc],
        )
    };
    let baseline = report(&project);
    assert_eq!(
        (baseline.overall, baseline.warn_count, baseline.fail_count),
        (Pass, 0, 0)
    );

    project.output.rate_control = Cqp;
    // This would trigger bitrate advice in a bitrate-based mode.
    project.output.video_bitrate_kbps = 100;
    let checked = report(&project);
    assert_eq!(
        (
            checked.overall,
            checked.pass_count,
            checked.warn_count,
            checked.fail_count
        ),
        (Warn, baseline.pass_count, 1, 0)
    );
    let bitrate_index = checked
        .checks
        .iter()
        .position(|check| check.id == "bitrate_fps")
        .unwrap();
    let bitrate = &checked.checks[bitrate_index];
    assert_eq!(
        bitrate.detail,
        format!("{} fps / CQP / CRF", project.output.fps)
    );
    assert_eq!(bitrate.severity, Pass);
    assert_eq!(bitrate.hint, None);
    assert_eq!(
        checked
            .checks
            .iter()
            .filter(|check| check.id == "stream_rate_control")
            .count(),
        1
    );
    let warning = &checked.checks[bitrate_index + 1];
    assert_eq!(warning.id, "stream_rate_control");
    assert_eq!(warning.label, "配信レート制御");
    assert_eq!(warning.severity, Warn);
    assert_eq!(warning.detail, "配信に CQP / CRF が設定されています");
    assert_eq!(
        warning.hint.as_deref(),
        Some("配信先が固定ビットレートを要求する場合は CBR を選択してください")
    );

    project.output.fps = 121;
    let invalid_fps = report(&project);
    let bitrate = &invalid_fps.checks[bitrate_index];
    assert_eq!(bitrate.severity, Warn);
    assert_eq!(
        bitrate.hint.as_deref(),
        Some("出力設定を 1〜120 fps に調整してください")
    );

    let engine = StudioEngine::new();
    let config = OutputConfig {
        width: 320,
        height: 180,
        fps: 30,
        encoder: VideoEncoderKind::X264,
        rate_control: Cqp,
        ..Default::default()
    };
    engine.update_output_config(config).unwrap();
    let (configs, spawn) = capture_spawns();
    assert!(
        engine
            .start_streaming_with(Some(STREAM_URL.into()), &*spawn)
            .unwrap()
            .live
    );
    assert_eq!(
        configs
            .lock()
            .unwrap()
            .as_slice()
            .iter()
            .map(|config| config.rate_control)
            .collect::<Vec<_>>(),
        [Cqp]
    );
    engine.stop_streaming().unwrap();

    project.output.fps = 60;
    project.output.video_bitrate_kbps = 6000;
    project.output.recording_encoder = Some(RecordingEncoderConfig {
        rate_control: Cqp,
        ..Default::default()
    });
    for mode in [Cbr, Vbr] {
        project.output.rate_control = mode;
        let checked = report(&project);
        assert!(!checked
            .checks
            .iter()
            .any(|check| check.id == "stream_rate_control"));
        assert_eq!(
            (checked.overall, checked.warn_count, checked.fail_count),
            (Pass, 0, 0)
        );
    }
}
