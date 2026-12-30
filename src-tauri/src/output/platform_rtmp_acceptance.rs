use super::{evaluate_preflight, OutputPipeline, StreamSpawner, StreamTargetRequest};
use crate::{
    engine::StudioEngine,
    multistream::{ReconnectClock, ReconnectPolicy, StreamEncoder, StreamResilience},
};
use flat_core::{
    AudioCodec, H264Profile, OutputConfig, PresetKind, Project, RateControlMode, RecordFormat,
    RecordingEncoderConfig, StreamOrientation, StreamTarget, VideoCodec, VideoEncoderKind,
};
use flat_output::{FfmpegConfig, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc, Arc, Barrier, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const WATCHDOG: Duration = Duration::from_secs(5);
const KEY: &str = "synthetic-stream-key";
const QUERY: &str = "synthetic-query-value";
const PRIVATE: &str = "synthetic-private-name";
const RTMP: &str = "rtmp://127.0.0.1/live/synthetic-stream-key";
const RTMPS: &str = "rtmps://127.0.0.1/live/synthetic-stream-key";
const TWITCH: &str = "rtmps://ingest.global-contribute.live-video.net/live/synthetic-stream-key?token=synthetic-query-value";
const YOUTUBE: &str = "rtmps://a.rtmps.youtube.com/live2/synthetic-stream-key";
const KICK: &str = "rtmps://edge.kick.com/live/synthetic-stream-key";
const SRT: &str =
    "srt://127.0.0.1:9000?mode=caller&passphrase=synthetic-passphrase&streamid=synthetic-streamid";
const LATCHED: &str =
    "動的ビットレートの調整に連続して失敗したため、この配信では調整を停止しました。";
const ENHANCED: &str = "Enhanced RTMP は H.264、H.265、AV1 のいずれかと AAC を選択してください。";

fn settings() -> OutputConfig {
    OutputConfig {
        width: 320,
        height: 180,
        fps: 30,
        encoder: VideoEncoderKind::X264,
        encoder_preset: "veryfast".into(),
        video_codec: VideoCodec::H264,
        audio_codec: AudioCodec::Aac,
        rate_control: RateControlMode::Cbr,
        video_bitrate_kbps: 6000,
        audio_bitrate_kbps: 160,
        keyframe_interval_secs: 2,
        ..Default::default()
    }
}

fn definition(
    id: &str,
    platform: &str,
    base: &str,
    enabled: bool,
    rate: Option<u32>,
) -> StreamTarget {
    let orientation = if platform == "youtube_shorts" {
        "portrait"
    } else {
        "landscape"
    };
    serde_json::from_value(json!({
        "id": id, "name": PRIVATE, "platform": platform, "orientation": orientation,
        "url_base": base, "enabled": enabled, "video_bitrate_kbps": rate,
    }))
    .unwrap()
}

fn request(id: &str, url: &str, rate: Option<u32>) -> StreamTargetRequest {
    StreamTargetRequest {
        id: id.into(),
        name: PRIVATE.into(),
        orientation: StreamOrientation::Landscape,
        platform: Default::default(),
        enabled: true,
        url: Some(url.into()),
        url_base: None,
        stream_key: None,
        video_bitrate_kbps: rate,
    }
}

fn preflight(project: &Project, url: Option<&str>) -> Value {
    serde_json::to_value(evaluate_preflight(
        project,
        project.slides.first(),
        url,
        true,
        true,
        true,
        &[VideoEncoderKind::X264],
    ))
    .unwrap()
}

fn platform_row(report: &Value) -> &Value {
    let checks = report["checks"].as_array().unwrap();
    let mut rows = checks.iter().filter(|row| row["id"] == "platform_limits");
    let row = rows.next().expect("platform_limits check missing");
    assert!(rows.next().is_none());
    assert_eq!(checks.last(), Some(row));
    assert_eq!(row["label"], "配信先プラットフォーム");
    assert_counts(report);
    row
}

fn assert_counts(report: &Value) {
    let checks = report["checks"].as_array().unwrap();
    let count = |severity| {
        checks
            .iter()
            .filter(|row| row["severity"] == severity)
            .count()
    };
    let (pass, warn, fail) = (count("pass"), count("warn"), count("fail"));
    assert_eq!(report["passCount"], pass);
    assert_eq!(report["warnCount"], warn);
    assert_eq!(report["failCount"], fail);
    assert_eq!(
        report["overall"],
        if fail > 0 {
            "fail"
        } else if warn > 0 {
            "warn"
        } else {
            "pass"
        }
    );
}

fn safe(text: &str) {
    for secret in [
        KEY,
        QUERY,
        PRIVATE,
        "synthetic-passphrase",
        "synthetic-streamid",
    ] {
        assert!(!text.contains(secret), "diagnostic exposed {secret}");
    }
}

#[test]
fn platform_preflight_infers_single_and_aggregates_enabled_targets() {
    let mut project = Project::from_preset(PresetKind::GameStream);
    project.output = OutputConfig {
        rtmp_url: Some(RTMPS.into()),
        ..settings()
    };
    let baseline = preflight(&project, None);
    let checks = baseline["checks"].as_array().unwrap();
    assert_eq!(
        checks
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "ffmpeg",
            "encoder",
            "stream_url",
            "audio_stream_bus",
            "active_scene",
            "bitrate_fps"
        ],
    );
    assert_eq!(
        (
            &baseline["passCount"],
            &baseline["warnCount"],
            &baseline["failCount"]
        ),
        (&json!(5), &json!(1), &json!(0))
    );
    assert!(!checks.iter().any(|row| row["id"] == "platform_limits"));
    assert_counts(&baseline);

    project.output.rtmp_url = Some(TWITCH.into());
    let saved = preflight(&project, Some("  "));
    let row = platform_row(&saved);
    assert_eq!(row["severity"], "pass");
    assert!(row["hint"].is_null());
    assert!(row["detail"].as_str().unwrap().contains("Twitch"));
    assert_eq!(&saved["checks"].as_array().unwrap()[..6], checks);
    assert_eq!(
        saved["passCount"].as_u64(),
        baseline["passCount"].as_u64().map(|n| n + 1)
    );
    assert_eq!(preflight(&project, Some(RTMPS)), baseline);
    assert_eq!(
        preflight(&project, Some("rtmp://"))["checks"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let explicit = preflight(&project, Some(YOUTUBE));
    assert!(platform_row(&explicit)["detail"]
        .as_str()
        .unwrap()
        .contains("YouTube"));

    project.stream_targets = vec![
        definition("private-disabled-id", "kick", "", false, Some(9000)),
        definition(
            "private-shorts-id",
            "youtube_shorts",
            "rtmps://relay.example.test/live",
            true,
            None,
        ),
        definition(
            "private-inferred-id",
            "custom",
            "rtmps://edge.twitch.tv/live",
            true,
            None,
        ),
        definition("private-draft-id", "kick", "", true, None),
    ];
    let passing = preflight(&project, None);
    let row = platform_row(&passing);
    assert_eq!(row["severity"], "pass");
    assert!(row["hint"].is_null());
    let detail = row["detail"].as_str().unwrap();
    for label in ["Twitch", "YouTube Shorts", "Kick"] {
        assert!(detail.contains(label), "{detail}");
    }
    let positions: Vec<_> = ["単一配信", "ターゲット 2", "ターゲット 3", "ターゲット 4"]
        .iter()
        .map(|token| detail.find(token).unwrap())
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]));
    assert!(!detail.contains("ターゲット 1"), "{detail}");

    project.output.video_bitrate_kbps = 8001;
    project.stream_targets[1].video_bitrate_kbps = Some(51001);
    project.stream_targets[2].video_bitrate_kbps = Some(6001);
    let combined = preflight(&project, None);
    let row = platform_row(&combined);
    assert_eq!(row["severity"], "fail");
    assert_eq!(combined["overall"], "fail");
    let text = format!("{} {}", row["detail"], row["hint"]);
    for finding in ["単一配信", "ターゲット 2", "ターゲット 3", "ターゲット 4"] {
        assert!(text.contains(finding), "{text}");
    }
    for rate in [8001, 51001, 6001] {
        assert!(text.replace(',', "").contains(&rate.to_string()), "{text}");
    }
    let ordered = ["単一配信", "ターゲット 2", "ターゲット 3", "ターゲット 4"]
        .map(|label| text.find(label).unwrap());
    assert!(ordered.windows(2).all(|w| w[0] < w[1]));
    let wire = combined.to_string();
    safe(&wire);
    for fragment in [
        "relay.example.test",
        "edge.twitch.tv",
        "private-shorts-id",
        "private-inferred-id",
        TWITCH,
    ] {
        assert!(!wire.contains(fragment), "{fragment}");
    }
    project.output = OutputConfig {
        rtmp_url: Some(TWITCH.into()),
        ..settings()
    };
    project.stream_targets = vec![
        definition("private-srt-id", "facebook", SRT, true, None),
        definition("private-malformed-id", "bilibili", "rtmp://", true, None),
        definition("private-disabled-id", "kick", "", false, None),
    ];
    assert_eq!(preflight(&project, Some(RTMPS)), baseline);
}

#[test]
fn platform_preflight_scores_bitrate_audio_keyframes_cbr_and_enhanced_codecs() {
    use RateControlMode::{Cbr, Cqp, Vbr};
    let mut project = Project::from_preset(PresetKind::GameStream);
    for (url, mode, video, audio, seconds, expected) in [
        (TWITCH, Cbr, 6000, 160, 2, "pass"),
        (TWITCH, Cbr, 6001, 160, 2, "warn"),
        (TWITCH, Cbr, 8000, 160, 2, "warn"),
        (TWITCH, Cbr, 8001, 160, 2, "fail"),
        (TWITCH, Cbr, 6000, 320, 2, "pass"),
        (TWITCH, Cbr, 6000, 321, 2, "warn"),
        (YOUTUBE, Cbr, 51000, 128, 2, "pass"),
        (YOUTUBE, Cbr, 51001, 384, 4, "fail"),
        (YOUTUBE, Cbr, 51000, 384, 4, "pass"),
        (YOUTUBE, Cbr, 6000, 127, 2, "warn"),
        (YOUTUBE, Cbr, 6000, 385, 4, "warn"),
        (YOUTUBE, Cbr, 6000, 160, 1, "warn"),
        (YOUTUBE, Cbr, 6000, 160, 5, "warn"),
        (KICK, Vbr, 6000, 160, 2, "fail"),
        (KICK, Cqp, 200000, 160, 2, "fail"),
        (TWITCH, Vbr, 6000, 160, 2, "warn"),
        (TWITCH, Cqp, 200000, 160, 2, "warn"),
        ("rtmp://x.com/live/fake", Cbr, 9000, 128, 2, "pass"),
        ("rtmp://x.com/live/fake", Cbr, 9000, 128, 3, "pass"),
        ("rtmp://x.com/live/fake", Cbr, 9000, 128, 4, "warn"),
    ] {
        project.output = OutputConfig {
            rate_control: mode,
            video_bitrate_kbps: video,
            audio_bitrate_kbps: audio,
            keyframe_interval_secs: seconds,
            max_bitrate_kbps: (mode == Vbr).then_some(200000),
            ..settings()
        };
        let report = preflight(&project, Some(url));
        let row = platform_row(&report);
        assert_eq!(
            row["severity"], expected,
            "{mode:?} {video}/{audio} {seconds}s: {row}"
        );
        if mode == Cqp {
            let checks = report["checks"].as_array().unwrap();
            assert_eq!(checks[checks.len() - 2]["id"], "stream_rate_control");
            assert!(!row.to_string().replace(',', "").contains("200000"));
        }
    }
    project.output = OutputConfig {
        video_bitrate_kbps: 9000,
        ..settings()
    };
    project.stream_targets = vec![definition(
        "low",
        "twitch",
        "rtmps://relay.example.test/live",
        true,
        Some(6000),
    )];
    assert_eq!(
        platform_row(&preflight(&project, Some(RTMP)))["severity"],
        "pass"
    );
    assert_eq!(
        platform_row(&preflight(&project, Some(TWITCH)))["severity"],
        "fail"
    );
    project.stream_targets.clear();

    for video_codec in [VideoCodec::H265, VideoCodec::Av1] {
        for (url, enabled, severity, guidance) in [
            (TWITCH, false, "fail", "Enhanced RTMP"),
            (YOUTUBE, false, "fail", "Enhanced RTMP"),
            (KICK, false, "fail", "H.264"),
            (TWITCH, true, "warn", "H.264"),
            (YOUTUBE, true, "pass", "YouTube"),
            (KICK, true, "fail", "H.264"),
        ] {
            project.output = OutputConfig {
                video_codec,
                enhanced_rtmp: enabled,
                ..settings()
            };
            let report = preflight(&project, Some(url));
            let row = platform_row(&report);
            assert_eq!(row["severity"], severity, "{row}");
            assert!(row.to_string().contains(guidance), "{row}");
            safe(&row.to_string());
        }
    }

    let engine = engine(OutputConfig {
        video_codec: VideoCodec::H265,
        enhanced_rtmp: true,
        rtmp_url: Some(KICK.into()),
        ..settings()
    });
    let fake = PublisherHarness::default();
    assert!(
        engine
            .start_streaming_with(None, &*fake.spawner())
            .unwrap()
            .live
    );
    engine.stop_streaming().unwrap();
    assert_eq!(fake.rates(), [6000]);
}

#[test]
fn stream_codec_save_and_start_validate_the_same_resolved_transport() {
    let hevc = OutputConfig {
        video_codec: VideoCodec::H265,
        ..settings()
    };
    let engine = engine(hevc.clone());
    let fake = PublisherHarness::default();
    let spawn = fake.spawner();
    for url in [RTMP, RTMPS, TWITCH] {
        let before = engine.get_project().output;
        let proposed = OutputConfig {
            rtmp_url: Some(url.into()),
            audio_bitrate_kbps: 192,
            ..hevc.clone()
        };
        let error = engine.update_output_config(proposed).unwrap_err();
        assert!(error.contains("H.264") && error.contains("AAC"));
        assert_eq!(engine.get_project().output, before);
        assert!(engine
            .start_streaming_with(Some(url.into()), &*spawn)
            .is_err());
        assert!(fake.rates().is_empty());
        safe(&error);
    }
    engine
        .update_output_config(OutputConfig {
            rtmp_url: Some("draft".into()),
            ..hevc.clone()
        })
        .unwrap();
    assert!(engine.start_streaming_with(None, &*spawn).is_err());
    engine
        .update_output_config(OutputConfig {
            rtmp_url: Some(SRT.into()),
            ..hevc.clone()
        })
        .unwrap();
    assert!(engine
        .start_streaming_with(Some(RTMP.into()), &*spawn)
        .is_err());
    assert!(fake.rates().is_empty());
    assert!(engine.start_streaming_with(None, &*spawn).unwrap().live);
    engine.stop_streaming().unwrap();
    let attempted = fake.rates().len();
    assert!(engine
        .start_multi_stream_with(
            vec![request("valid", SRT, None), request("invalid", RTMPS, None)],
            &*spawn
        )
        .is_err());
    assert_eq!(fake.rates().len(), attempted);
    assert!(engine.get_output_stats().stream_targets.is_empty());

    let base = definition("private-id", "custom", "rtmps://127.0.0.1/live", true, None);
    let disabled = StreamTarget {
        enabled: false,
        ..base.clone()
    };
    engine
        .set_stream_targets(vec![
            disabled.clone(),
            definition("draft", "twitch", "draft", true, None),
        ])
        .unwrap();
    let old_targets = serde_json::to_value(engine.get_project().stream_targets).unwrap();
    assert!(engine
        .set_stream_targets(vec![base.clone()])
        .unwrap_err()
        .contains("AAC"));
    assert_eq!(
        serde_json::to_value(engine.get_project().stream_targets).unwrap(),
        old_targets
    );

    for repair in ["codec", "enhanced", "clear", "disable"] {
        let historical = Project {
            output: OutputConfig {
                rtmp_url: (repair != "disable").then(|| TWITCH.to_owned()),
                record_enabled: true,
                stream_enabled: true,
                ..hevc.clone()
            },
            stream_targets: if repair == "disable" {
                vec![base.clone()]
            } else {
                vec![]
            },
            ..engine.get_project()
        };
        engine
            .import_project_json(&historical.to_json().unwrap())
            .unwrap();
        let loaded = engine.get_project();
        assert_eq!(loaded.output.video_codec, VideoCodec::H265);
        assert_eq!(loaded.output.rtmp_url, historical.output.rtmp_url);
        assert!(!loaded.output.stream_enabled && !loaded.output.record_enabled);
        assert!(engine.update_output_config(loaded.output.clone()).is_err());
        assert_eq!(engine.get_project().output, loaded.output);
        let mut fixed = loaded.output;
        match repair {
            "codec" => fixed.video_codec = VideoCodec::H264,
            "enhanced" => fixed.enhanced_rtmp = true,
            "clear" => fixed.rtmp_url = None,
            "disable" => {
                engine.set_stream_targets(vec![disabled.clone()]).unwrap();
            }
            _ => unreachable!(),
        }
        engine.update_output_config(fixed).unwrap();
    }

    for video_codec in [VideoCodec::H265, VideoCodec::Av1] {
        for url in [RTMP, RTMPS, TWITCH] {
            let mut proposed = OutputConfig {
                video_codec,
                rtmp_url: Some(url.into()),
                ..settings()
            };
            assert!(engine
                .update_output_config(proposed.clone())
                .unwrap_err()
                .contains("AAC"));
            proposed.enhanced_rtmp = true;
            engine.update_output_config(proposed).unwrap();
            assert!(engine.start_streaming_with(None, &*spawn).unwrap().live);
            engine.stop_streaming().unwrap();
        }
    }
    let before = engine.get_project().output;
    for proposed in [
        OutputConfig {
            video_codec: VideoCodec::Vp9,
            ..before.clone()
        },
        OutputConfig {
            audio_codec: AudioCodec::Opus,
            ..before.clone()
        },
    ] {
        let error = engine.update_output_config(proposed).unwrap_err();
        assert!(error.contains(ENHANCED), "{error}");
        assert_eq!(engine.get_project().output, before);
        safe(&error);
    }
    let invalid_svt = OutputConfig {
        enhanced_rtmp: false,
        video_bitrate_kbps: 100001,
        ..before.clone()
    };
    assert!(engine
        .update_output_config(invalid_svt)
        .unwrap_err()
        .contains("libsvtav1"));
    let flv = OutputConfig {
        record_format: RecordFormat::Flv,
        ..before
    };
    assert!(engine.update_output_config(flv.clone()).is_ok());
    assert!(OutputPipeline::recording_config(&flv)
        .unwrap_err()
        .contains("AAC"));
    let independent = OutputConfig {
        recording_encoder: Some(RecordingEncoderConfig {
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::Aac,
            ..Default::default()
        }),
        ..flv
    };
    assert!(OutputPipeline::recording_config(&independent).is_ok());

    // Both proposed settings are valid against the initial state, but the
    // two commits together would create an incompatible RTMP destination.
    let engine = &engine;
    for _ in 0..8 {
        engine.set_stream_targets(vec![]).unwrap();
        engine.update_output_config(settings()).unwrap();
        let ready = Barrier::new(2);
        let (output, targets) = thread::scope(|scope| {
            let output = scope.spawn(|| {
                ready.wait();
                engine.update_output_config(hevc.clone())
            });
            let targets = scope.spawn(|| {
                ready.wait();
                engine.set_stream_targets(vec![base.clone()])
            });
            (output.join().unwrap(), targets.join().unwrap())
        });
        assert_ne!(output.is_ok(), targets.is_ok());
        let committed = engine.get_project();
        if output.is_ok() {
            assert_eq!(committed.output.video_codec, VideoCodec::H265);
            assert!(committed.stream_targets.is_empty());
        } else {
            assert_eq!(committed.output.video_codec, VideoCodec::H264);
            assert_eq!(committed.stream_targets.len(), 1);
        }
    }
}

#[derive(Default)]
struct Clock(AtomicU64);

impl ReconnectClock for Clock {
    fn now_ms(&self) -> u64 {
        self.0.load(SeqCst)
    }
}

impl Clock {
    fn at(&self, now_ms: u64) {
        self.0.store(now_ms, SeqCst);
    }
}

fn wait_for(description: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WATCHDOG;
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[derive(Default)]
struct Gate {
    entered: AtomicBool,
    released: Mutex<bool>,
    ready: Condvar,
}

impl Gate {
    fn block(&self) {
        self.entered.store(true, SeqCst);
        let (released, _) = self
            .ready
            .wait_timeout_while(self.released.lock().unwrap(), WATCHDOG, |open| !*open)
            .unwrap();
        assert!(
            *released,
            "test did not release the blocked publisher operation"
        );
    }

    fn wait(&self) {
        wait_for("the publisher operation to reach its gate", || {
            self.entered.load(SeqCst)
        });
    }

    fn open(&self) {
        *self.released.lock().unwrap() = true;
        self.ready.notify_all();
    }
}

#[derive(Default)]
struct Samples {
    written: AtomicU64,
    dropped: AtomicU64,
    snapshots: AtomicU64,
    disconnect: AtomicBool,
    reaped: AtomicBool,
}

impl Samples {
    fn pressure(&self) {
        self.dropped.fetch_add(10000, SeqCst);
    }

    fn writes(&self) -> u64 {
        self.written.load(SeqCst)
    }
}

#[derive(Default)]
struct SpawnPlan {
    fail: bool,
    spawn_gate: Option<Arc<Gate>>,
    finish_gate: Option<Arc<Gate>>,
    final_delta: u64,
}

struct SpawnRecord {
    config: FfmpegConfig,
    samples: Arc<Samples>,
    old_live: usize,
    reaped_before_spawn: usize,
}

#[derive(Default)]
struct PublisherState {
    calls: Vec<SpawnRecord>,
    plans: BTreeMap<usize, SpawnPlan>,
    live: BTreeMap<u32, usize>,
    finish_order: Vec<usize>,
}

#[derive(Clone, Default)]
struct PublisherHarness(Arc<Mutex<PublisherState>>);

fn injected_failure(url: &str) -> OutputError {
    OutputError::Io {
        stream: "video",
        source: std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            format!("injected publisher failure for {url}"),
        ),
    }
}

impl PublisherHarness {
    fn plan(&self, call: usize, plan: SpawnPlan) {
        self.0.lock().unwrap().plans.insert(call, plan);
    }

    fn spawner(&self) -> Arc<StreamSpawner> {
        let harness = self.clone();
        Arc::new(move |config: &FfmpegConfig, url: &StreamUrl| {
            // Each test assigns sibling endpoints different initial source widths.
            let route = config.width;
            let samples = Arc::new(Samples::default());
            let (call, plan) = {
                let mut state = harness.0.lock().unwrap();
                let call = state.calls.len();
                let old_live = state.live.get(&route).copied().unwrap_or(0);
                let reaped_before_spawn = state.finish_order.len();
                state.calls.push(SpawnRecord {
                    config: config.clone(),
                    samples: samples.clone(),
                    old_live,
                    reaped_before_spawn,
                });
                (call, state.plans.remove(&call).unwrap_or_default())
            };
            if let Some(gate) = &plan.spawn_gate {
                gate.block();
            }
            if plan.fail {
                return Err(injected_failure(url.as_str()));
            }
            {
                let mut state = harness.0.lock().unwrap();
                *state.live.entry(route).or_default() += 1;
            }
            Ok(Box::new(Publisher {
                harness: harness.clone(),
                call,
                route,
                samples,
                plan,
                endpoint_for_error: url.as_str().to_owned(),
            }) as Box<dyn StreamEncoder>)
        })
    }

    fn rates(&self) -> Vec<u32> {
        self.0
            .lock()
            .unwrap()
            .calls
            .iter()
            .map(|entry| entry.config.video_bitrate_kbps)
            .collect()
    }

    fn config(&self, call: usize) -> FfmpegConfig {
        self.0.lock().unwrap().calls[call].config.clone()
    }

    fn samples(&self, call: usize) -> Arc<Samples> {
        self.0.lock().unwrap().calls[call].samples.clone()
    }

    fn assert_serialized(&self) {
        assert!(self
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| call.old_live == 0));
    }

    fn assert_reaped(&self) {
        assert!(self
            .0
            .lock()
            .unwrap()
            .live
            .values()
            .all(|count| *count == 0));
    }
}

struct Publisher {
    harness: PublisherHarness,
    call: usize,
    route: u32,
    samples: Arc<Samples>,
    plan: SpawnPlan,
    endpoint_for_error: String,
}

impl StreamEncoder for Publisher {
    fn write(&mut self, frame: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
        let config = self.harness.config(self.call);
        assert_eq!((frame.width, frame.height), (config.width, config.height));
        if self.samples.disconnect.load(SeqCst) {
            return Err(injected_failure(&self.endpoint_for_error));
        }
        self.samples.written.fetch_add(1, SeqCst);
        Ok(())
    }

    fn stats(&self) -> OutputStats {
        self.samples.snapshots.fetch_add(1, SeqCst);
        let video_frames = self.samples.writes();
        OutputStats {
            live: true,
            video_frames,
            dropped_frames: self.samples.dropped.load(SeqCst),
            bytes_written: video_frames * 64,
            audio_blocks: video_frames * 2,
            elapsed_ms: video_frames * 10,
            started_at_ms: 100 + self.call as u64,
            ..Default::default()
        }
    }

    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        if let Some(gate) = &self.plan.finish_gate {
            gate.block();
        }
        let mut final_stats = self.stats();
        final_stats.live = false;
        final_stats.video_frames += self.plan.final_delta;
        final_stats.bytes_written += self.plan.final_delta * 64;
        final_stats.audio_blocks += self.plan.final_delta * 2;
        final_stats.elapsed_ms += self.plan.final_delta * 10;
        {
            let mut state = self.harness.0.lock().unwrap();
            *state.live.get_mut(&self.route).unwrap() -= 1;
            state.finish_order.push(self.call);
        }
        self.samples.reaped.store(true, SeqCst);
        Ok(final_stats)
    }
}

fn engine(output: OutputConfig) -> StudioEngine {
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
    engine.update_dual_canvas(canvas);
    engine.update_output_config(output).unwrap();
    engine
}

fn adaptive() -> OutputConfig {
    OutputConfig {
        dynamic_bitrate: true,
        dynamic_bitrate_min_kbps: Some(1000),
        ..settings()
    }
}

fn resilient(clock: Arc<Clock>, enabled: bool) -> StreamResilience {
    StreamResilience::new(
        ReconnectPolicy {
            enabled,
            initial_delay_ms: 50,
            max_delay_ms: 100,
            max_attempts: 3,
            stable_after_ms: 1000,
        },
        clock,
    )
}

fn multi(engine: &StudioEngine, fake: &PublisherHarness, clock: &Arc<Clock>, enabled: bool) {
    let statuses = engine
        .start_multi_stream_resilient(
            vec![request("primary", RTMPS, None)],
            fake.spawner(),
            resilient(clock.clone(), enabled),
        )
        .unwrap();
    assert_eq!(statuses.len(), 1);
    assert!(statuses[0].live);
}

fn status(engine: &StudioEngine) -> Value {
    serde_json::to_value(engine.get_output_stats()).unwrap()
}

fn target_status(engine: &StudioEngine, id: &str) -> Value {
    let value = status(engine);
    value["streamTargets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

fn primary(engine: &StudioEngine) -> Value {
    target_status(engine, "primary")
}

fn installed(engine: &StudioEngine, rate: u32) -> Value {
    wait_for("the committed target generation", || {
        let entry = primary(engine);
        entry["live"] == true
            && entry["effective_video_bitrate_kbps"] == rate
            && entry.get("adjusting").is_none()
    });
    primary(engine)
}

fn written(fake: &PublisherHarness, generation: usize) -> Arc<Samples> {
    wait_for("publisher receiving a frame", || {
        fake.0
            .lock()
            .unwrap()
            .calls
            .get(generation)
            .is_some_and(|call| call.samples.writes() > 0)
    });
    fake.samples(generation)
}

fn congest(fake: &PublisherHarness, generation: usize, clock: &Clock, at: u64) {
    written(fake, generation).pressure();
    clock.at(at);
}

fn counter(value: &Value, key: &str) -> u64 {
    value[key]
        .as_u64()
        .unwrap_or_else(|| panic!("missing counter {key} in {value}"))
}

#[test]
fn adaptive_targets_adjust_independently_and_rebuild_valid_rate_arguments() {
    for (mode, max, buffer, scaled_max, scaled_buffer) in [
        (
            RateControlMode::Vbr,
            Some(9001),
            Some(10001),
            Some(6751),
            Some(7501),
        ),
        (RateControlMode::Vbr, None, None, None, None),
        (
            RateControlMode::Cbr,
            Some(6000),
            Some(10001),
            Some(4500),
            Some(7501),
        ),
    ] {
        let output = OutputConfig {
            rate_control: mode,
            max_bitrate_kbps: max,
            bufsize_kbps: buffer,
            h264_profile: Some(H264Profile::High),
            b_frames: Some(2),
            output_width: Some(160),
            output_height: Some(90),
            dynamic_bitrate_min_kbps: Some(2500),
            ..adaptive()
        };
        let engine = engine(output.clone());
        let fake = PublisherHarness::default();
        let clock = Arc::new(Clock::default());
        let blocked = Arc::new(Gate::default());
        fake.plan(
            0,
            SpawnPlan {
                final_delta: 7,
                ..Default::default()
            },
        );
        fake.plan(
            2,
            SpawnPlan {
                spawn_gate: Some(blocked.clone()),
                ..Default::default()
            },
        );
        let mut second = request("sibling", RTMP, Some(1800));
        second.orientation = StreamOrientation::Portrait;
        let initial = engine
            .start_multi_stream_resilient(
                vec![request("primary", RTMPS, None), second],
                fake.spawner(),
                resilient(clock.clone(), true),
            )
            .unwrap();
        let initial = serde_json::to_value(initial).unwrap();
        assert_eq!(initial[0]["effective_video_bitrate_kbps"], 6000);
        assert_eq!(initial[1]["effective_video_bitrate_kbps"], 1800);
        let sibling = written(&fake, 1);
        let before = status(&engine)["streaming"].clone();
        congest(&fake, 0, &clock, 5000);
        blocked.wait();
        let during = primary(&engine);
        assert_eq!(during["adjusting"], true);
        assert_eq!(during["live"], false);
        assert_eq!(during["effective_video_bitrate_kbps"], 6000);
        assert_eq!(status(&engine)["streaming"]["live"], true);
        let during_totals = status(&engine)["streaming"].clone();
        let while_blocked = sibling.writes();
        wait_for("sibling receiving frames during handover", || {
            sibling.writes() >= while_blocked + 2
        });
        assert_eq!(fake.rates(), [6000, 1800, 4500]);
        let candidate = fake.config(2);
        let initial = fake.config(0);
        assert_eq!(
            (candidate.max_bitrate_kbps, candidate.bufsize_kbps),
            (scaled_max, scaled_buffer)
        );
        assert_eq!(
            (candidate.width, candidate.height, candidate.fps),
            (320, 180, 30)
        );
        assert_eq!(candidate.encoded_dimensions().unwrap(), (160, 90));
        assert_eq!(candidate.h264_profile, initial.h264_profile);
        assert_eq!(candidate.b_frames, initial.b_frames);
        assert_eq!(candidate.preset, initial.preset);
        assert_eq!(candidate.audio_codec, initial.audio_codec);
        candidate
            .validate_stream(&StreamUrl::parse(RTMPS).unwrap())
            .unwrap();
        blocked.open();
        let _after = written(&fake, 2);
        let after = installed(&engine, 4500);
        assert_eq!(after["video_bitrate_kbps"], 6000);
        let totals = status(&engine)["streaming"].clone();
        assert_eq!(totals["started_at_ms"], before["started_at_ms"]);
        for key in [
            "video_frames",
            "dropped_frames",
            "bytes_written",
            "audio_blocks",
            "elapsed_ms",
        ] {
            assert!(
                counter(&totals, key) >= counter(&during_totals, key),
                "{key}"
            );
        }
        assert!(counter(&totals, "video_frames") >= counter(&before, "video_frames") + 7);
        congest(&fake, 1, &clock, 15000);
        let current = sibling.writes();
        wait_for("sibling observing pressure at its floor", || {
            sibling.writes() >= current + 2
        });
        assert_eq!(
            target_status(&engine, "sibling")["effective_video_bitrate_kbps"],
            1800
        );
        assert_eq!(fake.rates(), [6000, 1800, 4500]);
        assert!(status(&engine).get("effectiveVideoBitrateKbps").is_none());
        engine.stop_streaming().unwrap();
        fake.assert_serialized();
        fake.assert_reaped();
        assert_eq!(engine.get_project().output, output);
    }
}

#[test]
fn adaptive_single_uses_owned_spawner_and_preserves_legacy_route_and_counters() {
    for url in [RTMP, RTMPS, SRT] {
        let engine = engine(OutputConfig {
            dynamic_bitrate_min_kbps: None,
            ..adaptive()
        });
        let clock = Arc::new(Clock::default());
        let fake = PublisherHarness::default();
        let block = Arc::new(Gate::default());
        fake.plan(
            1,
            SpawnPlan {
                spawn_gate: Some(block.clone()),
                ..Default::default()
            },
        );
        assert!(engine
            .start_streaming_with(Some(url.into()), &*fake.spawner())
            .is_err());
        assert!(fake.rates().is_empty());
        let initial = engine
            .start_streaming_adaptive_with(Some(url.into()), fake.spawner(), clock.clone())
            .unwrap();
        assert!(initial.live);
        let before = status(&engine);
        assert_eq!(before["effectiveVideoBitrateKbps"], 6000);
        assert!(before.get("streamingAdjusting").is_none());
        assert!(engine.get_output_stats().stream_targets.is_empty());
        congest(&fake, 0, &clock, 5000);
        block.wait();
        let gap = status(&engine);
        assert_eq!(gap["streaming"]["live"], true);
        assert_eq!(gap["effectiveVideoBitrateKbps"], 6000);
        assert_eq!(gap["streamingAdjusting"], true);
        assert!(engine.get_output_stats().stream_targets.is_empty());
        assert!(
            engine.update_output_config(settings()).is_err(),
            "logical on-air lock lost"
        );
        wait_for("single gap attempts counted", || {
            counter(&status(&engine)["streaming"], "dropped_frames")
                > counter(&gap["streaming"], "dropped_frames")
        });
        block.open();
        let _new = written(&fake, 1);
        let after = status(&engine);
        assert_eq!(after["effectiveVideoBitrateKbps"], 4500);
        assert!(after.get("streamingAdjusting").is_none());
        let c = fake.config(1);
        assert_eq!(
            (c.width, c.height, c.fps, c.audio_codec),
            (320, 180, 30, AudioCodec::Aac)
        );
        let stopped = engine.stop_streaming().unwrap();
        assert!(!stopped.live);
        assert!(stopped.video_frames > initial.video_frames);
        assert!(stopped.dropped_frames > initial.dropped_frames);
        let end = status(&engine);
        assert!(end.get("effectiveVideoBitrateKbps").is_none());
        assert!(end.get("streamingAdjusting").is_none());
        fake.assert_serialized();
        fake.assert_reaped();
    }
}

#[test]
fn adaptive_restart_rolls_back_then_reconnects_at_last_committed_rate_on_failure() {
    let engine = engine(adaptive());
    let clock = Arc::new(Clock::default());
    let fake = PublisherHarness::default();
    for call in [2, 5, 6, 9, 11] {
        fake.plan(
            call,
            SpawnPlan {
                fail: true,
                ..Default::default()
            },
        );
    }
    multi(&engine, &fake, &clock, true);
    congest(&fake, 0, &clock, 5000);
    installed(&engine, 4500);
    congest(&fake, 1, &clock, 15000);
    let _rollback = written(&fake, 3);
    let rolled = installed(&engine, 4500);
    assert_eq!(fake.rates(), [6000, 4500, 3375, 4500]);
    assert_eq!(rolled["reconnect_attempts"], 0);
    let warning = rolled["last_error"].as_str().unwrap();
    assert!(!warning.is_empty() && warning != LATCHED);
    safe(warning);
    congest(&fake, 3, &clock, 25000);
    let fresh = installed(&engine, 3375);
    assert!(fresh["last_error"].is_null());

    congest(&fake, 4, &clock, 35000);
    wait_for("transport reconnect backoff after rollback failure", || {
        primary(&engine)["reconnecting"] == true
    });
    assert_eq!(fake.rates(), [6000, 4500, 3375, 4500, 3375, 2531, 3375]);
    let waiting = primary(&engine);
    assert_eq!(waiting["effective_video_bitrate_kbps"], 3375);
    safe(waiting["last_error"].as_str().unwrap());
    clock.at(35100);
    let probation = written(&fake, 7);
    assert_eq!(fake.rates().last(), Some(&3375));
    probation.pressure();
    clock.at(36099);
    let current = probation.writes();
    wait_for("probation frames", || probation.writes() >= current + 2);
    assert_eq!(fake.rates().len(), 8);
    clock.at(36100);
    wait_for("stable target", || {
        primary(&engine)["live"] == true && primary(&engine)["reconnecting"] == false
    });
    // An installed encoder that exits gets an ordinary retry at the committed rate.
    probation.disconnect.store(true, SeqCst);
    wait_for("transport retry after installed generation exits", || {
        primary(&engine)["reconnecting"] == true
    });
    clock.at(36300);
    let _retried = written(&fake, 8);
    installed(&engine, 3375);
    assert_eq!(fake.rates().last(), Some(&3375));

    clock.at(38000);
    let current = fake.samples(8).writes();
    wait_for("sampling resumes after probation", || {
        fake.samples(8).writes() >= current + 2
    });
    congest(&fake, 8, &clock, 45000);
    let _first = written(&fake, 10);
    let first = installed(&engine, 3375);
    assert_ne!(
        first["last_error"], LATCHED,
        "successful candidate installation must reset the failure streak"
    );
    congest(&fake, 10, &clock, 55000);
    let latched_generation = written(&fake, 12);
    let latched = installed(&engine, 3375);
    assert_eq!(latched["last_error"], LATCHED);
    assert_eq!(latched["reconnect_attempts"], 0);
    for time in [65000, 75000, 85000] {
        let before = latched_generation.writes();
        latched_generation.pressure();
        clock.at(time);
        wait_for("latched generation stays live", || {
            latched_generation.writes() >= before + 2
        });
        assert_eq!(fake.rates().len(), 13);
        assert_eq!(primary(&engine)["effective_video_bitrate_kbps"], 3375);
        assert_eq!(primary(&engine)["last_error"], LATCHED);
    }
    engine.stop_streaming().unwrap();
    multi(&engine, &fake, &clock, false);
    congest(&fake, 13, &clock, 90000);
    installed(&engine, 4500);
    engine.stop_streaming().unwrap();
    fake.assert_serialized();
    fake.assert_reaped();

    for (fail_rollback, url) in [(true, SRT), (false, RTMPS)] {
        let clock = Arc::new(Clock::default());
        let fake = PublisherHarness::default();
        if fail_rollback {
            for call in [1, 2] {
                fake.plan(
                    call,
                    SpawnPlan {
                        fail: true,
                        ..Default::default()
                    },
                );
            }
        }
        assert!(
            engine
                .start_streaming_adaptive_with(Some(url.into()), fake.spawner(), clock.clone())
                .unwrap()
                .live
        );
        congest(&fake, 0, &clock, 5000);
        if !fail_rollback {
            let candidate = written(&fake, 1);
            assert_eq!(status(&engine)["effectiveVideoBitrateKbps"], 4500);
            candidate.disconnect.store(true, SeqCst);
        }
        wait_for("terminal single failure", || {
            status(&engine)["streaming"]["live"] == false
        });
        let terminal = status(&engine);
        assert!(terminal.get("effectiveVideoBitrateKbps").is_none());
        safe(terminal["streamingError"].as_str().unwrap());
        assert_eq!(
            fake.rates(),
            if fail_rollback {
                vec![6000, 4500, 6000]
            } else {
                vec![6000, 4500]
            }
        );
        wait_for("failed publisher reaped", || {
            fake.0.lock().unwrap().live.values().all(|count| *count == 0)
        });
        fake.assert_reaped();
    }
}

#[test]
fn adaptive_handover_is_serialized_and_stop_reaps_late_encoder_without_installing() {
    for stop in ["target", "all", "drop"] {
        let engine = Arc::new(engine(adaptive()));
        let clock = Arc::new(Clock::default());
        let fake = PublisherHarness::default();
        let finish = Arc::new(Gate::default());
        let spawn = Arc::new(Gate::default());
        fake.plan(
            0,
            SpawnPlan {
                finish_gate: Some(finish.clone()),
                ..Default::default()
            },
        );
        fake.plan(
            1,
            SpawnPlan {
                spawn_gate: Some(spawn.clone()),
                ..Default::default()
            },
        );
        multi(&engine, &fake, &clock, true);
        congest(&fake, 0, &clock, 5000);
        finish.wait();
        assert_eq!(fake.rates(), [6000]);
        let (tx, rx) = mpsc::channel();
        let polling = engine.clone();
        let poll = thread::spawn(move || tx.send(primary(&polling)).unwrap());
        let while_finishing = rx
            .recv_timeout(WATCHDOG)
            .expect("finish blocked status polling");
        assert_eq!(while_finishing["adjusting"], true);
        let drops = counter(&while_finishing, "dropped_frames");
        wait_for("output ticks during blocked finish", || {
            counter(&primary(&engine), "dropped_frames") > drops
        });
        finish.open();
        poll.join().unwrap();
        spawn.wait();
        assert!(fake.samples(0).reaped.load(SeqCst));
        assert_eq!(fake.rates(), [6000, 4500]);
        let (tx, rx) = mpsc::channel();
        let (ready, entered) = mpsc::channel();
        let started = fake.clone();
        let time = clock.clone();
        let poll_engine = (stop != "drop").then(|| engine.clone());
        let shutdown = thread::spawn(move || {
            ready.send(()).unwrap();
            match stop {
                "target" => {
                    engine.stop_stream_target("primary").unwrap();
                }
                "all" => {
                    engine.stop_streaming().unwrap();
                }
                "drop" => {
                    drop(engine);
                    tx.send(Value::Null).unwrap();
                    return;
                }
                _ => unreachable!(),
            }
            multi(&engine, &started, &time, true);
            let next = primary(&engine);
            engine.stop_streaming().unwrap();
            tx.send(next).unwrap();
        });
        entered.recv_timeout(WATCHDOG).unwrap();
        if let Some(poll_engine) = poll_engine {
            wait_for(
                "the old session to be invalidated while its candidate is blocked",
                || {
                    let entry = primary(&poll_engine);
                    entry["live"] != true && entry["adjusting"] != true
                },
            );
            assert_eq!(fake.rates(), [6000, 4500]);
        }
        spawn.open();
        let restarted = rx
            .recv_timeout(WATCHDOG)
            .expect("stop/restart did not complete");
        shutdown.join().unwrap();
        if stop != "drop" {
            assert_eq!(restarted["live"], true);
            assert_eq!(restarted["effective_video_bitrate_kbps"], 6000);
            assert_eq!(restarted["reconnect_attempts"], 0);
            assert!(restarted["last_error"].is_null());
            assert_eq!(fake.rates(), [6000, 4500, 6000]);
            assert_eq!(fake.0.lock().unwrap().calls[2].reaped_before_spawn, 2);
            assert_eq!(
                fake.samples(1).writes(),
                0,
                "canceled candidate received a frame"
            );
        } else {
            assert_eq!(fake.rates(), [6000, 4500]);
        }
        assert!(fake.samples(1).reaped.load(SeqCst));
        assert_eq!(fake.0.lock().unwrap().finish_order[..2], [0, 1]);
        fake.assert_serialized();
        fake.assert_reaped();
        safe(restarted["last_error"].as_str().unwrap_or_default());
    }
    let engine = engine(adaptive());
    let clock = Arc::new(Clock::default());
    let fake = PublisherHarness::default();
    let spawn = Arc::new(Gate::default());
    fake.plan(
        1,
        SpawnPlan {
            spawn_gate: Some(spawn.clone()),
            ..Default::default()
        },
    );
    engine
        .start_streaming_adaptive_with(Some(RTMPS.into()), fake.spawner(), clock.clone())
        .unwrap();
    congest(&fake, 0, &clock, 5000);
    spawn.wait();
    assert_eq!(status(&engine)["streamingAdjusting"], true);
    {
        // Introduce invalid source geometry after start so the next render
        // fails independently of either publisher.
        let mut scene = engine.scene.lock().unwrap();
        scene.project.canvas_width = 0;
        scene.project.canvas_height = 0;
        scene.project.output.width = 0;
        scene.project.output.height = 0;
    }
    wait_for("render failure invalidating the pending adjustment", || {
        let terminal = status(&engine);
        terminal["streaming"]["live"] == false && terminal["streamingError"].is_string()
    });
    let terminal = status(&engine);
    assert!(terminal.get("effectiveVideoBitrateKbps").is_none());
    assert!(terminal.get("streamingAdjusting").is_none());
    safe(terminal["streamingError"].as_str().unwrap());
    spawn.open();
    wait_for("reap after terminal render failure", || {
        fake.samples(1).reaped.load(SeqCst)
    });
    assert_eq!(fake.samples(1).writes(), 0);
    assert_eq!(fake.rates(), [6000, 4500]);
    fake.assert_serialized();
    fake.assert_reaped();
}

#[test]
fn adaptive_opt_out_cqp_and_disabled_reconnect_keep_their_contracts() {
    for (mode, enabled) in [(RateControlMode::Cbr, false), (RateControlMode::Cqp, true)] {
        let output = OutputConfig {
            rate_control: mode,
            dynamic_bitrate: enabled,
            ..adaptive()
        };
        let engine = engine(output.clone());
        let clock = Arc::new(Clock::default());
        let fake = PublisherHarness::default();
        multi(&engine, &fake, &clock, false);
        let sample = written(&fake, 0);
        let initial = primary(&engine);
        for time in [5000, 15000, 75000] {
            let frames = sample.writes();
            sample.pressure();
            clock.at(time);
            wait_for("unchanged dormant frame ticks", || {
                sample.writes() >= frames + 2
            });
            let current = primary(&engine);
            for key in ["effective_video_bitrate_kbps", "adjusting"] {
                assert!(current.get(key).is_none(), "{current}");
            }
            assert_eq!(current["video_bitrate_kbps"], 6000);
            assert_eq!(current["reconnect_attempts"], initial["reconnect_attempts"]);
            assert!(counter(&current, "frames_written") >= counter(&initial, "frames_written"));
            assert_eq!(fake.rates(), [6000]);
        }
        let wire = status(&engine);
        assert!(wire.get("effectiveVideoBitrateKbps").is_none());
        assert!(wire.get("streamingAdjusting").is_none());
        engine.stop_streaming().unwrap();
        fake.assert_reaped();
        assert_eq!(engine.get_project().output, output);
    }
    for mode in [RateControlMode::Cbr, RateControlMode::Vbr] {
        let engine = engine(OutputConfig {
            rate_control: mode,
            ..adaptive()
        });
        let clock = Arc::new(Clock::default());
        let fake = PublisherHarness::default();
        fake.plan(
            2,
            SpawnPlan {
                fail: true,
                ..Default::default()
            },
        );
        multi(&engine, &fake, &clock, false);
        congest(&fake, 0, &clock, 5000);
        let committed = installed(&engine, 4500);
        congest(&fake, 1, &clock, 15000);
        let rollback = written(&fake, 3);
        let restored = installed(&engine, 4500);
        assert_eq!(fake.rates(), [6000, 4500, 3375, 4500]);
        assert_eq!(restored["reconnect_attempts"], 0);
        assert!(restored["last_error"].is_string());
        let accepted: u64 = [0, 1, 3]
            .iter()
            .map(|&call| fake.samples(call).writes())
            .sum();
        assert!(counter(&restored, "frames_written") <= accepted);
        assert!(counter(&restored, "frames_written") >= counter(&committed, "frames_written"));
        rollback.disconnect.store(true, SeqCst);
        wait_for("terminal transport failure with retries disabled", || {
            let target = primary(&engine);
            target["live"] != true && target.get("effective_video_bitrate_kbps").is_none()
        });
        assert_eq!(fake.rates().len(), 4);
        engine.stop_streaming().unwrap();
        fake.assert_reaped();
    }

    let engine = engine(OutputConfig {
        dynamic_bitrate_min_kbps: None,
        ..adaptive()
    });
    let clock = Arc::new(Clock::default());
    let fake = PublisherHarness::default();
    let statuses = engine
        .start_multi_stream_resilient(
            vec![request("primary", RTMPS, Some(300))],
            fake.spawner(),
            resilient(clock.clone(), false),
        )
        .unwrap();
    assert!(statuses[0].live);
    congest(&fake, 0, &clock, 5000);
    let generation = fake.samples(0);
    let before = generation.writes();
    wait_for("low target remains at its automatic floor", || {
        generation.writes() >= before + 2
    });
    assert_eq!(fake.rates(), [300]);
    assert_eq!(primary(&engine)["effective_video_bitrate_kbps"], 300);
    engine.stop_streaming().unwrap();
}
