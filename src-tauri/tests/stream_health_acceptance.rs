use flat_core::{OutputConfig, StreamOrientation, StreamPlatform, VideoEncoderKind};
use flat_output::{ffmpeg::FfmpegProgress, FfmpegConfig, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use flat_studio::{
    diagnostics::{build_diagnostic_bundle, DiagnosticBundleInput, OutputErrorCode},
    engine::StudioEngine,
    multistream::{
        ReconnectClock, ReconnectPolicy, StreamEncoder, StreamResilience, StreamSpawner,
    },
    OutputStatus, OutputTickFault, RendererStatus, StreamTargetRequest, StreamTargetStatus,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering::SeqCst},
        mpsc, Arc, Barrier, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(2);
const HOUR: u64 = 3_600_000;
const SINGLE: &str = "srt://runHost.example:9000/?passphrase=SRT_PASS_92&streamid=SRT_ID_92";
const CONFIG: &str = "rtmp://confHost.example/protected-app/CONF_KEY_92";
const TARGET: &str =
    "rtmps://user92:pw92@targetHost.example/live/ROW_KEY_92?access_token=OAUTH_92#private-frag-92";
const NEEDLES: &[&str] = &[
    "CONF_KEY_92",
    "ROW_KEY_92",
    "SRT_PASS_92",
    "SRT_ID_92",
    "user92",
    "pw92",
    "OAUTH_92",
    "Bearer BEARER_92",
    "BEARER_92",
    "sk-synthetic92",
    "ghp_synthetic92",
    "AIzaSynthetic92",
    "private-frag-92",
    "Payroll Window 92",
    "Quote\"and\\slash92",
];
const OMITTED: &[&str] = &[
    "confHost.example",
    "runHost.example",
    "targetHost.example",
    "protected-app",
    "private_target_92",
    "Private target 92",
    "capture-private-92",
    "record-private-92.mp4",
    "warning-private-92",
    "adapter-private-92",
    "fallback-private-92",
];
const SAFE_EXPORT_ERROR: &str = "Could not export a safe diagnostic bundle";
const STOP_UNCONFIRMED: &str = "配信エンコーダーの停止を確認できませんでした。";

fn raw_error() -> String {
    format!("{CONFIG} {SINGLE} {TARGET} {}", NEEDLES.join(" "))
}

fn assert_no_leaks(raw: &str, needles: &[&str]) {
    fn strings<'a>(value: &'a Value, fields: &mut Vec<&'a str>) {
        match value {
            Value::String(s) => fields.push(s),
            Value::Array(values) => values.iter().for_each(|value| strings(value, fields)),
            Value::Object(values) => {
                for (key, value) in values {
                    fields.push(key);
                    strings(value, fields);
                }
            }
            _ => {}
        }
    }
    let decoded = serde_json::from_str::<Value>(raw).ok();
    let mut fields = vec![raw];
    if let Some(decoded) = &decoded {
        strings(decoded, &mut fields);
    }
    for needle in needles {
        let escaped = serde_json::to_string(needle).unwrap();
        let mut upper = String::new();
        let mut lower = String::new();
        for byte in needle.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                upper.push(char::from(byte));
                lower.push(char::from(byte));
            } else {
                upper.push_str(&format!("%{byte:02X}"));
                lower.push_str(&format!("%{byte:02x}"));
            }
        }
        for form in [*needle, &escaped[1..escaped.len() - 1], &upper, &lower] {
            assert!(
                fields.iter().all(|field| !field.contains(form)),
                "synthetic secret leaked: {form}"
            );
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

#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn wait(&self) {
        let (open, wake) = &*self.0;
        let (open, _) = wake
            .wait_timeout_while(open.lock().unwrap(), 3 * WAIT, |open| !*open)
            .unwrap();
        assert!(*open, "fake publisher gate was never released");
    }

    fn release(&self) {
        let (open, wake) = &*self.0;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }
}

struct Release(Gate);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[derive(Clone, Copy)]
enum WriteFault {
    Connection,
    Queue,
}

#[derive(Default)]
struct Publisher {
    stats: Mutex<OutputStats>,
    writes: AtomicU64,
    finishes: AtomicU64,
    write_fault: Mutex<Option<WriteFault>>,
    finish_gate: Option<Gate>,
    final_extra_encode: u64,
    finish_error: Option<fn() -> OutputError>,
    congestion: bool,
}

impl Publisher {
    fn fail_write(&self) {
        *self.write_fault.lock().unwrap() = Some(WriteFault::Connection);
    }

    fn queue_once(&self) {
        *self.write_fault.lock().unwrap() = Some(WriteFault::Queue);
    }

    fn set_stats(&self, f: impl FnOnce(&mut OutputStats)) {
        f(&mut self.stats.lock().unwrap());
    }
}

struct Fake(Arc<Publisher>);

fn vendor_error() -> OutputError {
    OutputError::FfmpegFailed {
        status: "exit 92".into(),
        stderr: raw_error(),
    }
}

impl StreamEncoder for Fake {
    fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
        self.0.writes.fetch_add(1, SeqCst);
        match self.0.write_fault.lock().unwrap().take() {
            Some(WriteFault::Connection) => return Err(vendor_error()),
            Some(WriteFault::Queue) => {
                self.0.set_stats(|s| {
                    s.dropped_frames += 1;
                    s.encode_dropped_frames = Some(s.encode_dropped_frames.unwrap_or(0) + 1);
                });
                return Ok(());
            }
            None => {}
        }
        self.0.set_stats(|s| {
            if self.0.congestion {
                s.dropped_frames = s.dropped_frames.saturating_add(1);
                s.encode_dropped_frames = s.encode_dropped_frames.map(|n| n.saturating_add(1));
            } else {
                s.video_frames += 1;
                s.audio_blocks += 1;
            }
        });
        Ok(())
    }

    fn stats(&self) -> OutputStats {
        self.0.stats.lock().unwrap().clone()
    }

    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        self.0.finishes.fetch_add(1, SeqCst);
        if let Some(gate) = &self.0.finish_gate {
            gate.wait();
        }
        if let Some(error) = self.0.finish_error {
            return Err(error());
        }
        let mut stats = self.stats();
        stats.live = false;
        stats.dropped_frames = stats
            .dropped_frames
            .saturating_add(self.0.final_extra_encode);
        stats.encode_dropped_frames = stats
            .encode_dropped_frames
            .map(|value| value.saturating_add(self.0.final_extra_encode));
        Ok(stats)
    }
}

#[derive(Clone)]
enum Spawn {
    Install(Arc<Publisher>),
    Gated(Gate, Arc<Publisher>),
    Fail,
    Panic,
}

#[derive(Default)]
struct Spawns {
    plans: Mutex<HashMap<String, Vec<Spawn>>>,
    calls: Mutex<Vec<(String, FfmpegConfig)>>,
}

impl Spawns {
    fn plan(&self, id: &str, plans: Vec<Spawn>) {
        self.plans.lock().unwrap().insert(id.into(), plans);
    }

    fn calls(&self, id: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(url, _)| destination(url) == id)
            .count()
    }

    fn owned(self: &Arc<Self>) -> Arc<StreamSpawner> {
        let spawns = self.clone();
        Arc::new(move |config: &FfmpegConfig, url: &StreamUrl| {
            let url = url.as_str().to_owned();
            let mut calls = spawns.calls.lock().unwrap();
            let id = destination(&url);
            let generation = calls
                .iter()
                .filter(|(url, _)| destination(url) == id)
                .count();
            let plan = spawns
                .plans
                .lock()
                .unwrap()
                .get(id)
                .and_then(|plans| plans.get(generation))
                .cloned()
                .unwrap_or(Spawn::Fail);
            calls.push((url, config.clone()));
            drop(calls);
            let publisher = match plan {
                Spawn::Install(publisher) => publisher,
                Spawn::Gated(gate, publisher) => {
                    gate.wait();
                    publisher
                }
                Spawn::Fail => return Err(vendor_error()),
                Spawn::Panic => std::panic::panic_any(raw_error()),
            };
            Ok(Box::new(Fake(publisher)) as Box<dyn StreamEncoder>)
        })
    }
}

fn destination(url: &str) -> &str {
    if url.ends_with("/t1") {
        "t1"
    } else if url.ends_with("/t2") {
        "t2"
    } else if url.ends_with("/t3") {
        "t3"
    } else {
        "single"
    }
}

fn publisher() -> Arc<Publisher> {
    Arc::new(Publisher {
        stats: Mutex::new(OutputStats {
            started_at_ms: 100,
            live: true,
            encode_dropped_frames: Some(0),
            ..OutputStats::default()
        }),
        ..Publisher::default()
    })
}

fn target(id: &str, orientation: StreamOrientation) -> StreamTargetRequest {
    StreamTargetRequest {
        id: id.into(),
        name: format!("Private name {id}"),
        platform: StreamPlatform::Custom,
        orientation,
        enabled: true,
        url_base: None,
        stream_key: None,
        url: Some(format!("rtmp://targetHost.example/live/{id}")),
        video_bitrate_kbps: None,
    }
}

struct Rig {
    engine: Arc<StudioEngine>,
    clock: Arc<Clock>,
    spawns: Arc<Spawns>,
}

impl Rig {
    fn new() -> Self {
        Self::configured(false)
    }

    fn configured(dynamic: bool) -> Self {
        let engine = StudioEngine::new_with_manual_output_ticks_for_test();
        let mut project = engine.get_project();
        (
            project.dual_canvas.landscape.width,
            project.dual_canvas.landscape.height,
        ) = (160, 90);
        (
            project.dual_canvas.portrait.width,
            project.dual_canvas.portrait.height,
        ) = (90, 160);
        project.dual_canvas.landscape.fps = 20;
        project.dual_canvas.portrait.fps = 20;
        engine.update_dual_canvas(project.dual_canvas);
        engine
            .update_output_config(OutputConfig {
                width: 160,
                height: 90,
                fps: 20,
                video_bitrate_kbps: 6000,
                encoder: VideoEncoderKind::X264,
                rtmp_url: Some(CONFIG.into()),
                dynamic_bitrate: dynamic,
                dynamic_bitrate_min_kbps: Some(2500),
                ..project.output
            })
            .unwrap();
        Self {
            engine: Arc::new(engine),
            clock: Arc::default(),
            spawns: Arc::default(),
        }
    }

    fn single(&self, policy: ReconnectPolicy) -> Result<OutputStats, String> {
        self.engine.start_streaming_resilient(
            Some(SINGLE.into()),
            self.spawns.owned(),
            StreamResilience::new(policy, self.clock.clone()),
        )
    }

    fn multi(&self, n: usize) {
        let requests = [
            target("t1", StreamOrientation::Landscape),
            target("t2", StreamOrientation::Portrait),
            target("t3", StreamOrientation::Landscape),
        ];
        self.engine
            .start_multi_stream_resilient(
                requests.into_iter().take(n).collect(),
                self.spawns.owned(),
                StreamResilience::new(ReconnectPolicy::default(), self.clock.clone()),
            )
            .unwrap();
    }

    fn status(&self) -> OutputStatus {
        self.engine.get_output_stats()
    }

    fn row(&self, id: &str) -> StreamTargetStatus {
        self.status()
            .stream_targets
            .into_iter()
            .find(|row| row.id == id)
            .expect("retained row")
    }

    fn tick(&self) {
        self.engine.tick_output_health_for_test(0, None);
    }

    fn advance(&self, ms: u64) {
        self.clock.0.fetch_add(ms, SeqCst);
        self.tick();
    }

    fn until(&self, description: &str, mut ready: impl FnMut() -> bool) {
        wait_for(description, || {
            if ready() {
                return true;
            }
            self.tick();
            false
        });
    }

    fn retry(&self, id: Option<&str>) -> Result<OutputStatus, String> {
        self.engine.retry_stream_reconnect(id.map(str::to_owned))
    }
}

fn wait_for(description: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < end, "timed out waiting for {description}");
        thread::park_timeout(Duration::from_millis(2));
    }
}

fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(work());
    });
    receive
}

fn snapshot(status: &OutputStatus) -> Value {
    serde_json::to_value(status).unwrap()
}

fn stats_drops(stats: &OutputStats) -> (u64, Option<u64>, Option<u64>, Option<u64>) {
    (
        stats.dropped_frames,
        stats.render_dropped_frames,
        stats.encode_dropped_frames,
        stats.network_dropped_frames,
    )
}

fn row_drops(row: &StreamTargetStatus) -> (u64, Option<u64>, Option<u64>, Option<u64>) {
    (
        row.dropped_frames,
        row.render_dropped_frames,
        row.encode_dropped_frames,
        row.network_dropped_frames,
    )
}

fn rates(stats: &OutputStats) -> (Option<f64>, Option<f64>) {
    (stats.actual_fps, stats.actual_bitrate_kbps)
}

fn assert_bounded((total, render, encode, network): (u64, Option<u64>, Option<u64>, Option<u64>)) {
    let known: u128 = [render, encode, network]
        .into_iter()
        .flatten()
        .map(u128::from)
        .sum();
    assert!(known <= u128::from(total));
}

#[test]
fn legacy_output_stats_decode_with_unavailable_health_fields() {
    let legacy = json!({
        "video_frames": 12, "audio_blocks": 8, "video_bytes": 1200, "audio_bytes": 800,
        "bytes_written": 2000, "dropped_frames": 2, "started_at_ms": 123,
        "elapsed_ms": 456, "live": true
    });
    let mut stats: OutputStats = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(stats_drops(&stats), (2, None, None, None));
    assert_eq!(rates(&stats), (None, None));
    let wire = serde_json::to_value(&stats).unwrap();
    for (key, value) in legacy.as_object().unwrap() {
        assert_eq!(&wire[key], value);
    }
    stats.render_dropped_frames = Some(0);
    stats.encode_dropped_frames = Some(0);
    stats.network_dropped_frames = Some(0);
    stats.actual_fps = Some(0.0);
    stats.actual_bitrate_kbps = Some(0.0);
    let wire = serde_json::to_value(&stats).unwrap();
    for field in [
        "render_dropped_frames",
        "encode_dropped_frames",
        "network_dropped_frames",
    ] {
        assert_eq!(wire[field], 0);
    }
    for field in ["actual_fps", "actual_bitrate_kbps"] {
        assert_eq!(wire[field], 0.0);
    }
    let decoded: OutputStats = serde_json::from_value(wire).unwrap();
    assert_eq!(stats_drops(&decoded), (2, Some(0), Some(0), Some(0)));
    assert_eq!(rates(&decoded), (Some(0.0), Some(0.0)));

    let idle = snapshot(&Rig::new().status());
    for (key, value) in [
        ("reconnecting", json!(false)),
        ("reconnectAttempts", json!(0)),
        ("nextRetryInMs", Value::Null),
        ("retryAvailable", json!(false)),
        ("singleStreamLive", json!(false)),
    ] {
        assert_eq!(idle.get(key), Some(&value), "{key}");
    }
    for key in [
        "reconnect_attempts",
        "next_retry_in_ms",
        "single_stream_live",
        "retry_available",
    ] {
        assert!(idle.get(key).is_none(), "{key}");
    }
    for key in ["streamingErrorCode", "recordingErrorCode"] {
        assert!(idle.get(key).is_none_or(Value::is_null));
    }
}

#[test]
fn counts_scheduler_render_queue_and_transport_drops_once() {
    let rig = Rig::new();
    let (first, second) = (publisher(), publisher());
    first.set_stats(|s| s.network_dropped_frames = Some(0));
    rig.spawns.plan("t1", vec![Spawn::Install(first.clone())]);
    rig.spawns.plan("t2", vec![Spawn::Install(second.clone())]);
    rig.multi(2);
    first.queue_once();
    rig.engine.tick_output_health_for_test(2, None);
    first.set_stats(|s| {
        s.network_dropped_frames = Some(2);
        s.dropped_frames += 2;
    });
    rig.tick();
    let sibling_before = second.writes.load(SeqCst);
    rig.engine.tick_output_health_for_test(
        0,
        Some(OutputTickFault::Render {
            width: 160,
            height: 90,
            message: raw_error(),
        }),
    );

    let (t1, t2) = (rig.row("t1"), rig.row("t2"));
    assert_eq!(row_drops(&t1), (6, Some(3), Some(1), Some(2)));
    assert_eq!(row_drops(&t2), (2, Some(2), Some(0), None));
    let aggregate = stats_drops(&rig.status().streaming);
    assert_eq!(aggregate, (8, Some(5), Some(1), None));
    for drops in [row_drops(&t1), row_drops(&t2), aggregate] {
        assert_bounded(drops);
    }
    assert!(t2.live);
    assert_eq!(second.writes.load(SeqCst), sibling_before + 1);
    assert_eq!(t2.frames_written, 3);
    assert_no_leaks(&snapshot(&rig.status()).to_string(), NEEDLES);
    rig.engine.stop_streaming().unwrap();

    let mix = Rig::new();
    let fresh = publisher();
    mix.spawns
        .plan("single", vec![Spawn::Install(fresh.clone())]);
    mix.single(ReconnectPolicy::default()).unwrap();
    mix.engine.tick_output_health_for_test(
        0,
        Some(OutputTickFault::Mix {
            message: raw_error(),
        }),
    );
    assert_eq!(mix.status().streaming.dropped_frames, 0);
    assert_eq!(mix.status().streaming.render_dropped_frames, Some(0));
    assert_eq!(fresh.writes.load(SeqCst), 0);
}

#[cfg(unix)]
fn fake_ffmpeg(dir: &std::path::Path, body: &str) -> String {
    use std::{fs, os::unix::fs::PermissionsExt};
    let path = dir.join("fake-ffmpeg");
    fs::write(
        &path,
        format!(
            r#"#!/bin/sh
dir=${{0%/*}}
for arg do
    case "$arg" in
        -encoders) printf '%s\n' ' V..... libx264'; exit 0 ;;
        -version) printf '%s\n' 'ffmpeg version 8.0.1'; exit 0 ;;
    esac
    out="$arg"
done
{body}
"#
        ),
    )
    .unwrap();
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(&path, permissions).unwrap();
    path.to_str().unwrap().into()
}

#[test]
fn ffmpeg_queue_rejection_counts_one_video_drop_without_network_attribution() {
    #[cfg(unix)]
    {
        use flat_output::FfmpegOutput;
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let binary = fake_ffmpeg(
            dir.path(),
            r#"
printf 'frame=100\ntotal_size=100000\nprogress=continue\n'
: > "$dir/ready"
for i in $(seq 1 500); do
    if test -f "$dir/close"; then exit 1; fi
    sleep 0.01
done
exit 1
"#,
        );
        let config = FfmpegConfig {
            ffmpeg_bin: binary,
            encoder: VideoEncoderKind::X264,
            ..FfmpegConfig::new(160, 90, 20)
        };
        let mut output = FfmpegOutput::stream_rtmp(config, CONFIG).unwrap();
        wait_for("held FFmpeg stdin", || dir.path().join("ready").exists());
        let frame = Frame::new(160, 90);
        let audio = vec![0.125; 4800];
        let zero = output.stats();
        assert_eq!(
            (
                zero.dropped_frames,
                zero.encode_dropped_frames,
                zero.network_dropped_frames
            ),
            (0, Some(0), None)
        );
        wait_for("first realtime queue rejection", || {
            let before = output.stats();
            let _ = output.write_frame_with_audio(&frame, &audio);
            let after = output.stats();
            if after.dropped_frames == before.dropped_frames {
                return false;
            }
            assert_eq!(after.dropped_frames, before.dropped_frames + 1);
            assert_eq!(
                after.encode_dropped_frames,
                Some(before.encode_dropped_frames.unwrap() + 1)
            );
            assert_eq!(after.network_dropped_frames, None);
            true
        });
        fs::write(dir.path().join("close"), []).unwrap();
        wait_for("FFmpeg pipe break", || {
            let failed = output.write_frame_with_audio(&frame, &audio).is_err();
            assert_eq!(output.stats().network_dropped_frames, None);
            failed
        });
        let _ = output.finish();
    }
}

#[test]
fn stream_generation_merges_final_counters_once_and_saturates() {
    for through_adaptation in [false, true] {
        let rig = Rig::configured(through_adaptation);
        let first = publisher();
        let first = Arc::new(Publisher {
            stats: Mutex::new(first.stats.lock().unwrap().clone()),
            final_extra_encode: 2,
            ..Publisher::default()
        });
        first.set_stats(|s| {
            s.dropped_frames = 3;
            s.encode_dropped_frames = Some(2);
            s.network_dropped_frames = Some(0);
        });
        let second = publisher();
        second.set_stats(|s| s.dropped_frames = 2);
        let restarted = publisher();
        rig.spawns.plan(
            "single",
            vec![
                Spawn::Install(first.clone()),
                Spawn::Install(second.clone()),
                Spawn::Install(restarted),
            ],
        );
        rig.single(ReconnectPolicy::default()).unwrap();
        rig.engine.tick_output_health_for_test(1, None);
        let before = rig.status().streaming;
        assert_eq!(stats_drops(&before), (4, Some(1), Some(2), Some(0)));
        assert!(before.started_at_ms > 0);
        if through_adaptation {
            // Feed congestion through the public encoder counter while advancing the output clock.
            for _ in 0..120 {
                if rig.status().streaming_adjusting || rig.spawns.calls("single") == 2 {
                    break;
                }
                rig.advance(50);
            }
            rig.until("bitrate handover", || {
                rig.spawns.calls("single") == 2 && rig.status().single_stream_live
            });
            assert!(rig.status().effective_video_bitrate_kbps.unwrap() < 6000);
        } else {
            first.fail_write();
            rig.tick();
            rig.until("retry backoff", || rig.status().reconnecting);
            rig.advance(1000);
            rig.until("replacement encoder", || {
                rig.spawns.calls("single") == 2 && rig.status().single_stream_live
            });
        }
        rig.engine.tick_output_health_for_test(1, None);
        for _ in 0..3 {
            let session = rig.status().streaming;
            assert_eq!(stats_drops(&session), (9, Some(2), Some(4), None));
            assert_eq!(session.started_at_ms, before.started_at_ms);
        }
        assert_eq!(first.finishes.load(SeqCst), 1);
        rig.engine.stop_streaming().unwrap();
        rig.single(ReconnectPolicy::default()).unwrap();
        rig.tick();
        assert_eq!(
            stats_drops(&rig.status().streaming),
            (0, Some(0), Some(0), None)
        );
        rig.engine.stop_streaming().unwrap();
    }

    let rig = Rig::new();
    let (first, second) = (publisher(), publisher());
    for (generation, count) in [(&first, u64::MAX - 1), (&second, 10)] {
        generation.set_stats(|s| {
            s.dropped_frames = count;
            s.encode_dropped_frames = Some(count);
        });
    }
    rig.spawns.plan(
        "single",
        vec![Spawn::Install(first.clone()), Spawn::Install(second)],
    );
    rig.single(ReconnectPolicy::default()).unwrap();
    rig.tick();
    first.fail_write();
    rig.tick();
    rig.advance(1000);
    rig.until("saturating replacement", || rig.status().single_stream_live);
    let counts = stats_drops(&rig.status().streaming);
    assert_eq!(counts, (u64::MAX, Some(0), Some(u64::MAX), None));
    assert_bounded(counts);
    rig.engine.stop_streaming().unwrap();
}

#[cfg(unix)]
struct Recording {
    ffmpeg: String,
    elapsed: AtomicU64,
    rollovers: AtomicU64,
    reject_rollover: bool,
}

#[cfg(unix)]
impl flat_studio::RecordingProbe for Recording {
    fn segment_elapsed(&self, _: u32, _: Duration) -> Duration {
        Duration::from_millis(self.elapsed.load(SeqCst))
    }

    fn before_rollover_spawn(&self, _: u32, _: &std::path::Path) -> Result<(), String> {
        self.rollovers.fetch_add(1, SeqCst);
        if self.reject_rollover {
            Err(raw_error())
        } else {
            Ok(())
        }
    }

    fn ffmpeg_bin(&self) -> &str {
        &self.ffmpeg
    }
}

#[cfg(unix)]
fn start_recording(
    rig: &Rig,
    dir: &std::path::Path,
    ffmpeg: String,
    reject_rollover: bool,
) -> Arc<Recording> {
    let mut config = rig.engine.get_project().output;
    config.record_path = dir.join("record-private-92.mp4").to_str().unwrap().into();
    config.split_minutes = 1;
    rig.engine.update_output_config(config).unwrap();
    let probe = Arc::new(Recording {
        ffmpeg,
        elapsed: AtomicU64::new(0),
        rollovers: AtomicU64::new(0),
        reject_rollover,
    });
    rig.engine
        .start_recording_with_probe(None, true, probe.clone())
        .unwrap();
    probe
}

#[test]
fn recording_rollover_preserves_drop_attribution_and_final_increment() {
    #[cfg(unix)]
    {
        let rig = Rig::new();
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(
            dir.path(),
            r#"
printf 'stub muxed bytes' > "$out"
cat >/dev/null
"#,
        );
        let recording = start_recording(&rig, dir.path(), ffmpeg, false);
        let idle_stream = snapshot(&rig.status())["streaming"].clone();
        rig.engine.tick_output_health_for_test(2, None);
        let first = rig.status().recording;
        assert_eq!(first.dropped_frames, 2);
        assert_eq!(first.render_dropped_frames, Some(2));
        assert!(first.started_at_ms > 0);
        recording.elapsed.store(60_000, SeqCst);
        rig.until("second recording segment", || {
            let stats = rig.status().recording;
            if recording.rollovers.load(SeqCst) > 0 {
                recording.elapsed.store(0, SeqCst);
            }
            stats.recording_files.len() == 2
        });
        rig.engine.tick_output_health_for_test(1, None);
        let final_stats = rig.engine.stop_recording().unwrap();
        assert_eq!(final_stats.dropped_frames, 3);
        assert_eq!(final_stats.render_dropped_frames, Some(3));
        assert_eq!(final_stats.network_dropped_frames, None);
        assert_eq!(final_stats.started_at_ms, first.started_at_ms);
        assert_eq!(recording.rollovers.load(SeqCst), 1);
        for _ in 0..3 {
            let status = rig.status();
            assert_eq!(stats_drops(&status.recording), stats_drops(&final_stats));
            assert_eq!(snapshot(&status)["streaming"], idle_stream);
        }
    }
}

fn progress(reader: &mut FfmpegProgress, frame: u64, bytes: u64, at: u64) {
    reader.ingest(
        format!("frame={frame}\ntotal_size={bytes}\nprogress=continue\n").as_bytes(),
        at,
    );
}

#[test]
fn ffmpeg_progress_uses_muxed_rate_with_exact_staleness_boundary() {
    let mut reader = FfmpegProgress::default();
    progress(&mut reader, 100, 100000, 1_000_000);
    assert_eq!(reader.rates(1_000_000), (None, None));
    progress(&mut reader, 115, 200000, 1_500_000);
    let measured = reader.rates(1_500_000);
    assert_eq!(measured, (Some(30.0), Some(1600.0)));
    assert_eq!(reader.rates(3_499_999), measured);
    assert_eq!(reader.rates(3_500_000), (None, None));
    progress(&mut reader, 150, 300000, 3_500_000);
    assert_eq!(reader.rates(3_500_000), (None, None));
    progress(&mut reader, 165, 400000, 4_000_000);
    assert_eq!(reader.rates(4_000_000), measured);

    let rig = Rig::new();
    let encoder = publisher();
    encoder.set_stats(|s| {
        s.video_bytes = 999999;
        (s.actual_fps, s.actual_bitrate_kbps) = measured;
    });
    rig.spawns.plan("single", vec![Spawn::Install(encoder)]);
    rig.single(ReconnectPolicy::default()).unwrap();
    rig.tick();
    let output = rig.status();
    assert_eq!(output.effective_video_bitrate_kbps, Some(6000));
    assert_eq!(output.streaming.video_bytes, 999999);
    assert_eq!(rates(&output.streaming), measured);
    rig.engine.stop_streaming().unwrap();
}

#[test]
fn ffmpeg_progress_rejects_submillisecond_and_invalid_metric_pairs() {
    let mut reader = FfmpegProgress::default();
    for (frame, size, at, expected) in [
        (10, 100, 1_000_000, (None, None)),
        (11, 110, 1_000_999, (None, None)),
        (11, 110, 1_001_999, (Some(0.0), Some(0.0))),
        (10, 210, 1_002_999, (None, Some(800.0))),
    ] {
        progress(&mut reader, frame, size, at);
        assert_eq!(reader.rates(at), expected);
    }
    for malformed in [
        "frame=11\nframe=12",
        "frame=N/A",
        "frame=-1",
        "frame=garbage",
        "frame=18446744073709551616",
        "other=11",
    ] {
        let mut reader = FfmpegProgress::default();
        progress(&mut reader, 10, 100, 1_000);
        reader.ingest(
            format!("{malformed}\ntotal_size=110\nprogress=end\n").as_bytes(),
            2_000,
        );
        assert_eq!(reader.rates(2_000), (None, Some(80.0)), "{malformed}");
        progress(&mut reader, 12, 120, 3_000);
        assert_eq!(reader.rates(3_000), (None, Some(80.0)));
        progress(&mut reader, 13, 130, 4_000);
        assert_eq!(reader.rates(4_000), (Some(1000.0), Some(80.0)));
    }

    let mut reader = FfmpegProgress::default();
    reader.ingest(b"fra", 500);
    reader.ingest(b"me= \t1\r\ntotal_", 600);
    reader.ingest(b"size= \t2\r\nprogress=continue\r", 700);
    assert_eq!(reader.rates(700), (None, None));
    reader.ingest(b"\n", 1000);
    progress(&mut reader, 2, 12, 2000);
    let valid = (Some(1000.0), Some(80.0));
    assert_eq!(reader.rates(2000), valid);
    assert_eq!(reader.rates(1999), (None, None));
    reader.ingest(b"frame=3\ntotal_size=22\nprogress=end", 2_001_999);
    assert_eq!(reader.rates(2_001_999), valid);
    assert_eq!(reader.rates(2_002_000), (None, None));
    reader.ingest(b"\n", 2_002_000);
    assert_eq!(reader.rates(2_002_000), (None, None));
    progress(&mut reader, 4, 32, 2_003_000);
    assert_eq!(reader.rates(2_003_000), valid);
    progress(&mut reader, 5, 42, 2_002_500);
    assert_eq!(reader.rates(2_002_500), (None, None));

    let line = format!("unknown={}\n", "x".repeat(1017));
    let report = format!("{}\n", format!("unknown={}\n", "x".repeat(1015)).repeat(9));
    for overflow in [&line, &report] {
        let mut reader = FfmpegProgress::default();
        progress(&mut reader, 1, 10, 1_000);
        reader.ingest(
            format!("frame=2\ntotal_size=20\n{overflow}progress=end\n").as_bytes(),
            2_000,
        );
        assert_eq!(reader.rates(2_000), (None, None));
        progress(&mut reader, 3, 30, 3_000);
        assert_eq!(reader.rates(3_000), (None, None));
        progress(&mut reader, 4, 40, 4_000);
        assert_eq!(reader.rates(4_000), valid);
    }

    let mut maximum = FfmpegProgress::default();
    progress(&mut maximum, 0, 0, 1000);
    assert_eq!(maximum.rates(1000), (None, None));
    progress(&mut maximum, u64::MAX, u64::MAX, 2000);
    let (fps, bitrate) = maximum.rates(2000);
    assert_eq!(fps, Some(1000.0 * u64::MAX as f64));
    assert_eq!(bitrate, Some(8.0 * u64::MAX as f64));
    assert!(fps.unwrap().is_finite() && bitrate.unwrap().is_finite());
    let mut replacement = FfmpegProgress::default();
    progress(&mut replacement, u64::MAX, u64::MAX, 2000);
    assert_eq!(replacement.rates(2000), (None, None));
}

type RetryState = (bool, u32, Option<u64>, bool);

fn single_retry(status: &OutputStatus) -> RetryState {
    (
        status.reconnecting,
        status.reconnect_attempts,
        status.next_retry_in_ms,
        status.retry_available,
    )
}

fn target_retry(row: &StreamTargetStatus) -> RetryState {
    (
        row.reconnecting,
        row.reconnect_attempts,
        row.next_retry_in_ms,
        row.retry_available,
    )
}

fn target_status<'a>(status: &'a OutputStatus, id: &str) -> &'a StreamTargetStatus {
    status
        .stream_targets
        .iter()
        .find(|row| row.id == id)
        .unwrap()
}

fn target_rates(row: &StreamTargetStatus) -> (Option<f64>, Option<f64>) {
    (row.actual_fps, row.actual_bitrate_kbps)
}

fn congested_publisher(fps: f64, bitrate: f64) -> Arc<Publisher> {
    let encoder = publisher();
    encoder.set_stats(|s| {
        s.actual_fps = Some(fps);
        s.actual_bitrate_kbps = Some(bitrate);
    });
    let stats = encoder.stats.lock().unwrap().clone();
    Arc::new(Publisher {
        stats: Mutex::new(stats),
        congestion: true,
        ..Publisher::default()
    })
}

fn trigger_adjustment(rig: &Rig, mut adjusting: impl FnMut() -> bool) {
    for _ in 0..120 {
        if adjusting() {
            return;
        }
        rig.advance(50);
    }
    assert!(
        adjusting(),
        "persistent encoder congestion never triggered adjustment"
    );
}

#[test]
fn aggregates_live_rates_without_using_waiting_or_missing_values() {
    let rig = Rig::configured(true);
    let (first, second, third, replacement) = (
        publisher(),
        congested_publisher(20.0, 800.0),
        publisher(),
        publisher(),
    );
    let gate = Gate::default();
    let _release = Release(gate.clone());
    first.set_stats(|s| {
        s.actual_fps = Some(30.0);
        s.actual_bitrate_kbps = Some(1200.0);
    });
    third.set_stats(|s| {
        s.actual_fps = Some(12.0);
        s.actual_bitrate_kbps = Some(4000.0);
    });
    rig.spawns.plan("t1", vec![Spawn::Install(first.clone())]);
    rig.spawns.plan(
        "t2",
        vec![
            Spawn::Install(second.clone()),
            Spawn::Gated(gate.clone(), replacement.clone()),
        ],
    );
    rig.spawns.plan("t3", vec![Spawn::Install(third.clone())]);
    rig.multi(3);
    rig.tick();
    assert_eq!(rates(&rig.status().streaming), (Some(12.0), Some(6000.0)));
    third.fail_write();
    rig.tick();
    let status = rig.status();
    let waiting = target_status(&status, "t3");
    assert!(waiting.reconnecting && !waiting.live);
    assert_eq!(target_rates(waiting), (None, None));
    assert_eq!(rates(&status.streaming), (Some(20.0), Some(2000.0)));

    second.set_stats(|s| s.actual_bitrate_kbps = None);
    assert_eq!(target_rates(&rig.row("t2")), (Some(20.0), None));
    assert_eq!(rates(&rig.status().streaming), (Some(20.0), None));

    second.set_stats(|s| {
        s.actual_fps = Some(f64::NAN);
        s.actual_bitrate_kbps = Some(f64::INFINITY);
    });
    assert_eq!(target_rates(&rig.row("t2")), (None, None));
    assert_eq!(rates(&rig.status().streaming), (None, None));
    first.set_stats(|s| s.actual_bitrate_kbps = Some(f64::MAX));
    second.set_stats(|s| {
        s.actual_fps = Some(20.0);
        s.actual_bitrate_kbps = Some(f64::MAX);
    });
    assert_eq!(rates(&rig.status().streaming), (Some(20.0), None));
    first.set_stats(|s| s.actual_bitrate_kbps = Some(1200.0));
    second.set_stats(|s| s.actual_bitrate_kbps = Some(800.0));

    trigger_adjustment(&rig, || rig.row("t2").adjusting);
    rig.until("gated bitrate handover", || rig.spawns.calls("t2") == 2);
    let status = rig.status();
    assert!(target_status(&status, "t2").adjusting);
    assert_eq!(target_rates(target_status(&status, "t2")), (None, None));
    assert_eq!(rates(&status.streaming), (Some(30.0), Some(1200.0)));

    gate.release();
    rig.until("second target installs its new encoder", || {
        let row = rig.row("t2");
        row.live && !row.adjusting
    });
    first.fail_write();
    replacement.fail_write();
    rig.tick();
    let status = rig.status();
    assert!(status.stream_targets.iter().all(|row| !row.live));
    assert_eq!(rates(&status.streaming), (None, None));
    assert_no_leaks(&snapshot(&status).to_string(), NEEDLES);
    rig.engine.stop_streaming().unwrap();
}

#[test]
fn single_waiting_retry_brings_forward_attempt_and_resets_after_probation() {
    let rig = Rig::new();
    let (first, replacement) = (publisher(), publisher());
    let gate = Gate::default();
    let _release = Release(gate.clone());
    rig.spawns.plan(
        "single",
        vec![
            Spawn::Install(first.clone()),
            Spawn::Gated(gate.clone(), replacement.clone()),
        ],
    );
    rig.single(ReconnectPolicy::default()).unwrap();
    first.fail_write();
    rig.tick();
    assert_eq!(single_retry(&rig.status()), (true, 1, Some(1000), true));
    rig.clock.0.store(250, SeqCst);
    for _ in 0..3 {
        let waiting = rig.status();
        assert_eq!(single_retry(&waiting), (true, 1, Some(750), true));
        assert!(waiting.streaming.live);
        assert!(!waiting.single_stream_live);
        assert_no_leaks(&snapshot(&waiting).to_string(), NEEDLES);
    }
    assert_eq!(rig.spawns.calls("single"), 1);
    let requested = rig.retry(None).unwrap();
    assert_eq!(single_retry(&requested), (true, 1, Some(0), false));
    assert!(!requested.single_stream_live);
    rig.until("early single respawn", || rig.spawns.calls("single") == 2);
    assert_eq!(
        single_retry(&rig.retry(None).unwrap()),
        (true, 1, Some(0), false)
    );
    assert_eq!(rig.spawns.calls("single"), 2);

    gate.release();
    rig.until("single installation and first successful write", || {
        rig.status().single_stream_live && replacement.writes.load(SeqCst) > 0
    });
    let installed = rig.status();
    assert!(installed.single_stream_live && installed.streaming.live);
    assert_eq!(single_retry(&installed), (false, 1, None, false));
    assert!(installed.streaming_error.is_none() && installed.streaming_error_code.is_none());
    rig.advance(9_999);
    assert_eq!(single_retry(&rig.status()), (false, 1, None, false));
    rig.advance(1);
    assert_eq!(single_retry(&rig.status()), (false, 0, None, false));
    assert_eq!(rig.spawns.calls("single"), 2);
    rig.engine.stop_streaming().unwrap();
}

#[test]
fn manual_waiting_failure_continues_original_exponential_budget() {
    let rig = Rig::new();
    let first = publisher();
    let mut plan = vec![Spawn::Install(first.clone())];
    plan.extend([
        Spawn::Fail,
        Spawn::Fail,
        Spawn::Fail,
        Spawn::Fail,
        Spawn::Fail,
    ]);
    rig.spawns.plan("t1", plan);
    rig.spawns.plan("t2", vec![Spawn::Install(publisher())]);
    rig.multi(2);
    first.fail_write();
    rig.tick();
    assert_eq!(target_retry(&rig.row("t1")), (true, 1, Some(1000), true));

    let early = rig.retry(Some("t1")).unwrap();
    assert_eq!(
        target_retry(target_status(&early, "t1")),
        (true, 1, Some(0), false)
    );
    for (ordinal, delay) in [(2, 2000), (3, 4000), (4, 8000), (5, 16000)] {
        let expected = (true, ordinal, Some(delay), true);
        rig.until("next exponential backoff", || {
            target_retry(&rig.row("t1")) == expected
        });
        assert_eq!(rig.spawns.calls("t1"), ordinal as usize);
        rig.advance(delay - 1);
        assert_eq!(target_retry(&rig.row("t1")), (true, ordinal, Some(1), true));
        assert_eq!(rig.spawns.calls("t1"), ordinal as usize);
        rig.advance(1);
    }
    rig.until("five-attempt budget exhausted", || {
        !rig.row("t1").reconnecting
    });
    assert_eq!(target_retry(&rig.row("t1")), (false, 5, None, true));
    rig.advance(HOUR);
    for _ in 0..3 {
        rig.tick();
        assert_eq!(target_retry(&rig.row("t1")), (false, 5, None, true));
        assert_eq!(rig.spawns.calls("t1"), 6);
    }
    assert_eq!(rig.spawns.calls("t2"), 1);
    assert!(rig.row("t2").live);
    assert_no_leaks(&snapshot(&rig.status()).to_string(), NEEDLES);
    rig.engine.stop_streaming().unwrap();
}

#[test]
fn initial_multi_failure_can_retry_without_touching_live_siblings() {
    let rig = Rig::new();
    let (replacement, sibling) = (publisher(), publisher());
    let gate = Gate::default();
    let _release = Release(gate.clone());
    rig.spawns.plan(
        "t1",
        vec![Spawn::Fail, Spawn::Gated(gate.clone(), replacement)],
    );
    rig.spawns.plan("t2", vec![Spawn::Install(sibling.clone())]);
    rig.multi(2);
    rig.tick();
    let failed = rig.row("t1");
    assert!(!failed.live);
    assert_eq!(target_retry(&failed), (false, 0, None, true));
    assert_row_error(&failed, "connection_failed", &["Connection failed"]);
    let peer = rig.row("t2");
    let writes = sibling.writes.load(SeqCst);
    assert!(peer.live && peer.frames_written > 0);

    let requested = rig.retry(Some("t1")).unwrap();
    assert_eq!(
        target_retry(target_status(&requested, "t1")),
        (true, 1, Some(0), false)
    );
    rig.until("retry of initially failed row", || {
        rig.spawns.calls("t1") == 2
    });
    rig.tick();
    assert!(rig.row("t2").live);
    assert!(sibling.writes.load(SeqCst) > writes);
    assert_eq!(rig.spawns.calls("t2"), 1);
    gate.release();
    rig.until("recovered target", || rig.row("t1").live);
    let recovered = rig.row("t1");
    assert_eq!(target_retry(&recovered), (false, 1, None, false));
    assert!(recovered.last_error.is_none() && recovered.last_error_code.is_none());
    let current_peer = rig.row("t2");
    assert_eq!(target_retry(&current_peer), target_retry(&peer));
    assert_eq!(row_drops(&current_peer), row_drops(&peer));
    assert!(current_peer.frames_written > peer.frames_written);
    assert_eq!(sibling.finishes.load(SeqCst), 0);
    rig.engine.stop_streaming().unwrap();

    let idle = Rig::new();
    idle.spawns.plan("single", vec![Spawn::Fail]);
    let error = idle.single(ReconnectPolicy::default()).unwrap_err();
    assert_eq!(error, "Connection failed");
    assert_no_leaks(&error, NEEDLES);
    let before = idle.status();
    assert!(!before.streaming.live && !before.single_stream_live);
    assert_eq!(single_retry(&before), (false, 0, None, false));
    assert_eq!(snapshot(&idle.retry(None).unwrap()), snapshot(&before));
    idle.advance(HOUR);
    assert_eq!(idle.spawns.calls("single"), 1);
}

#[test]
fn exhausted_manual_retry_is_one_attempt_with_no_new_auto_budget() {
    let rig = Rig::new();
    let (first, recovered) = (publisher(), publisher());
    let mut plan = vec![Spawn::Install(first.clone())];
    plan.extend((0..6).map(|_| Spawn::Fail));
    plan.push(Spawn::Install(recovered.clone()));
    rig.spawns.plan("single", plan);
    rig.single(ReconnectPolicy::default()).unwrap();
    first.fail_write();
    rig.tick();
    for (ordinal, delay) in [(1, 1000), (2, 2000), (3, 4000), (4, 8000), (5, 16000)] {
        let expected = (true, ordinal, Some(delay), true);
        rig.until("scheduled single backoff", || {
            single_retry(&rig.status()) == expected
        });
        rig.advance(delay);
    }
    rig.until("single budget exhausted", || !rig.status().reconnecting);
    assert_eq!(single_retry(&rig.status()), (false, 5, None, true));
    assert_eq!(rig.spawns.calls("single"), 6);

    rig.retry(None).unwrap();
    rig.until("failed manual attempt six", || {
        single_retry(&rig.status()) == (false, 6, None, true)
    });
    assert_eq!(rig.spawns.calls("single"), 7);
    rig.advance(HOUR);
    assert_eq!(single_retry(&rig.status()), (false, 6, None, true));
    assert_eq!(rig.spawns.calls("single"), 7);
    assert_no_leaks(&snapshot(&rig.status()).to_string(), NEEDLES);

    rig.retry(None).unwrap();
    rig.until("manual attempt seven installed", || {
        rig.status().single_stream_live
    });
    assert_eq!(single_retry(&rig.status()), (false, 7, None, false));
    assert_eq!(rig.spawns.calls("single"), 8);
    rig.tick();
    assert!(recovered.writes.load(SeqCst) > 0);
    rig.engine.stop_streaming().unwrap();
}

#[test]
fn manual_retry_remains_available_when_the_auto_policy_is_disabled() {
    let rig = Rig::new();
    let first = publisher();
    rig.spawns
        .plan("single", vec![Spawn::Install(first.clone()), Spawn::Fail]);
    rig.single(ReconnectPolicy::disabled()).unwrap();
    first.fail_write();
    rig.tick();
    rig.until("terminal single without automatic retry", || {
        rig.status().retry_available
    });
    assert_eq!(single_retry(&rig.status()), (false, 0, None, true));
    assert!(!rig.status().single_stream_live);
    assert_eq!(rig.spawns.calls("single"), 1);

    rig.retry(None).unwrap();
    rig.until("failed manual attempt with auto disabled", || {
        single_retry(&rig.status()) == (false, 1, None, true)
    });
    rig.advance(HOUR);
    assert_eq!(single_retry(&rig.status()), (false, 1, None, true));
    assert_eq!(rig.spawns.calls("single"), 2);
    {
        let calls = rig.spawns.calls.lock().unwrap();
        let [(original_url, original), (retry_url, retry)] = calls.as_slice() else {
            panic!("expected one launch and one manual retry");
        };
        assert!(
            original_url == SINGLE && retry_url == original_url,
            "retry changed the resolved endpoint"
        );
        assert_eq!(original.video_bitrate_kbps, 6000);
        assert_eq!(format!("{retry:?}"), format!("{original:?}"));
    }
    assert_no_leaks(&snapshot(&rig.status()).to_string(), NEEDLES);
}

fn assert_selection_error(rig: &Rig, selection: Option<&str>, expected: &str) {
    let before = rig.status();
    let calls = rig.spawns.calls.lock().unwrap().len();
    let error = rig
        .retry(selection)
        .err()
        .expect("selection must be rejected");
    assert_eq!(error, expected);
    assert_no_leaks(&error, &["opaque-selection-secret"]);
    let after = rig.status();
    assert_eq!(single_retry(&after), single_retry(&before));
    assert_eq!(after.single_stream_live, before.single_stream_live);
    assert_eq!(after.stream_targets.len(), before.stream_targets.len());
    for (current, previous) in after.stream_targets.iter().zip(&before.stream_targets) {
        assert_eq!(current.id, previous.id);
        assert_eq!(current.live, previous.live);
        assert_eq!(target_retry(current), target_retry(previous));
    }
    assert_eq!(rig.spawns.calls.lock().unwrap().len(), calls);
}

fn assert_single_retry_noop(rig: &Rig, expected: RetryState) {
    let before = rig.status();
    let calls = rig.spawns.calls("single");
    assert_eq!(single_retry(&before), expected);
    let result = rig.retry(None).unwrap();
    assert_eq!(single_retry(&result), expected);
    assert_eq!(result.single_stream_live, before.single_stream_live);
    assert_eq!(result.streaming_adjusting, before.streaming_adjusting);
    assert_eq!(result.streaming_error, before.streaming_error);
    assert_eq!(single_retry(&rig.status()), expected);
    assert_eq!(rig.spawns.calls("single"), calls);
}

#[test]
fn retry_selection_errors_and_ineligible_states_do_not_mutate() {
    let rig = Rig::new();
    let (first, second) = (publisher(), publisher());
    let gate = Gate::default();
    let cleanup = Gate::default();
    let _release_spawn = Release(gate.clone());
    let _release_cleanup = Release(cleanup.clone());
    let first_stats = first.stats.lock().unwrap().clone();
    let first = Arc::new(Publisher {
        stats: Mutex::new(first_stats),
        finish_gate: Some(cleanup.clone()),
        ..Publisher::default()
    });
    rig.spawns.plan(
        "single",
        vec![
            Spawn::Install(first.clone()),
            Spawn::Gated(gate.clone(), second.clone()),
        ],
    );
    assert_selection_error(
        &rig,
        Some("opaque-selection-secret"),
        "Unknown stream target",
    );
    rig.single(ReconnectPolicy::default()).unwrap();
    assert_selection_error(
        &rig,
        Some("opaque-selection-secret"),
        "Unknown stream target",
    );
    assert!(rig.status().single_stream_live);
    assert_single_retry_noop(&rig, (false, 0, None, false));
    assert_eq!(first.finishes.load(SeqCst), 0);

    first.fail_write();
    rig.tick();
    wait_for("single cleanup held for due retry", || {
        first.finishes.load(SeqCst) == 1
    });
    rig.clock.0.store(1000, SeqCst);
    // The logical deadline is already due while cleanup still prevents spawning.
    let due = rig.status();
    assert_eq!(
        (
            due.reconnecting,
            due.reconnect_attempts,
            due.next_retry_in_ms
        ),
        (true, 1, Some(0))
    );
    let requested = rig.retry(None).unwrap();
    let due_state = single_retry(&requested);
    assert!(requested.reconnecting);
    assert_eq!(requested.reconnect_attempts, 1);
    assert_eq!(requested.next_retry_in_ms, Some(0));
    assert_single_retry_noop(&rig, due_state);
    assert_eq!(rig.spawns.calls("single"), 1);

    cleanup.release();
    rig.until("gated single respawn", || rig.spawns.calls("single") == 2);
    assert_single_retry_noop(&rig, (true, 1, Some(0), false));
    gate.release();
    rig.until("single probation", || {
        rig.status().single_stream_live && second.writes.load(SeqCst) > 0
    });
    assert_single_retry_noop(&rig, (false, 1, None, false));
    assert_eq!(second.finishes.load(SeqCst), 0);
    rig.engine.stop_streaming().unwrap();
    assert_single_retry_noop(&rig, (false, 0, None, false));
    assert_eq!(second.finishes.load(SeqCst), 1);

    let multi = Rig::new();
    let (kept, removed) = (publisher(), publisher());
    multi.spawns.plan("t1", vec![Spawn::Install(kept.clone())]);
    multi
        .spawns
        .plan("t2", vec![Spawn::Install(removed.clone())]);
    multi.multi(2);
    multi.engine.stop_stream_target("t2").unwrap();
    assert_selection_error(&multi, None, "A stream target is required");
    for id in ["", "opaque-selection-secret", "t2"] {
        assert_selection_error(&multi, Some(id), "Unknown stream target");
    }
    assert_eq!(multi.spawns.calls("t1"), 1);
    assert_eq!(multi.spawns.calls("t2"), 1);
    assert_eq!(removed.finishes.load(SeqCst), 1);
    assert_eq!(kept.finishes.load(SeqCst), 0);
    assert!(multi.row("t1").live);

    let adjusting = Rig::configured(true);
    let handover = Gate::default();
    let _release_handover = Release(handover.clone());
    adjusting.spawns.plan(
        "single",
        vec![
            Spawn::Install(congested_publisher(30.0, 1200.0)),
            Spawn::Gated(handover.clone(), publisher()),
        ],
    );
    adjusting.single(ReconnectPolicy::default()).unwrap();
    trigger_adjustment(&adjusting, || adjusting.status().streaming_adjusting);
    adjusting.until("gated adjustment and no competing reconnect", || {
        adjusting.spawns.calls("single") == 2
    });
    assert!(adjusting.status().streaming_adjusting);
    assert_single_retry_noop(&adjusting, (false, 0, None, false));
    handover.release();
    adjusting.until("adjustment installs", || {
        adjusting.status().single_stream_live
    });
    adjusting.engine.stop_streaming().unwrap();

    for fault in [
        OutputTickFault::Render {
            width: 160,
            height: 90,
            message: raw_error(),
        },
        OutputTickFault::Mix {
            message: raw_error(),
        },
    ] {
        let terminal = Rig::new();
        let failed = publisher();
        terminal
            .spawns
            .plan("single", vec![Spawn::Install(failed.clone())]);
        terminal.single(ReconnectPolicy::default()).unwrap();
        terminal.engine.tick_output_health_for_test(0, Some(fault));
        let status = terminal.status();
        assert!(!status.single_stream_live);
        assert!(status.streaming_error.is_some());
        assert_no_leaks(&snapshot(&status).to_string(), NEEDLES);
        assert_single_retry_noop(&terminal, (false, 0, None, false));
        terminal.advance(HOUR);
        assert_eq!(terminal.spawns.calls("single"), 1);
        wait_for("terminal encoder cleanup", || {
            failed.finishes.load(SeqCst) == 1
        });
    }
}

#[test]
fn retry_during_draining_cleanup_waits_without_blocking_status_or_siblings() {
    let rig = Rig::new();
    let finish_gate = Gate::default();
    let _release = Release(finish_gate.clone());
    let initial = publisher();
    let initial_stats = initial.stats.lock().unwrap().clone();
    let first = Arc::new(Publisher {
        stats: Mutex::new(initial_stats),
        finish_gate: Some(finish_gate.clone()),
        ..Publisher::default()
    });
    let (replacement, sibling) = (publisher(), publisher());
    rig.spawns.plan(
        "t1",
        vec![
            Spawn::Install(first.clone()),
            Spawn::Install(replacement.clone()),
        ],
    );
    rig.spawns.plan("t2", vec![Spawn::Install(sibling.clone())]);
    rig.multi(2);
    first.fail_write();
    rig.tick();
    wait_for("t1 is draining", || first.finishes.load(SeqCst) == 1);

    let engine = rig.engine.clone();
    let requested = background(move || engine.retry_stream_reconnect(Some("t1".into())))
        .recv_timeout(WAIT)
        .expect("retry blocked on publisher cleanup")
        .unwrap();
    assert_eq!(
        target_retry(target_status(&requested, "t1")),
        (true, 1, Some(0), false)
    );
    let before = sibling.writes.load(SeqCst);
    let engine = rig.engine.clone();
    let status = background(move || {
        for _ in 0..3 {
            engine.tick_output_health_for_test(0, None);
        }
        engine.get_output_stats()
    })
    .recv_timeout(WAIT)
    .expect("ticks or status blocked on publisher cleanup");
    assert_eq!(
        target_retry(target_status(&status, "t1")),
        (true, 1, Some(0), false)
    );
    assert!(target_status(&status, "t2").live);
    assert!(sibling.writes.load(SeqCst) >= before + 3);
    assert_eq!(rig.spawns.calls("t1"), 1);
    assert_eq!(replacement.writes.load(SeqCst), 0);
    assert_no_leaks(&snapshot(&status).to_string(), NEEDLES);

    finish_gate.release();
    rig.until("t1 respawn after confirmed cleanup", || rig.row("t1").live);
    assert_eq!(rig.spawns.calls("t1"), 2);
    assert_eq!(first.finishes.load(SeqCst), 1);
    assert_eq!(rig.spawns.calls("t2"), 1);
    rig.engine.stop_streaming().unwrap();
}

#[test]
fn retry_refuses_unconfirmed_cleanup_before_or_after_acceptance() {
    for accept_before_reap in [false, true] {
        let rig = Rig::new();
        let finish_gate = Gate::default();
        let _release = Release(finish_gate.clone());
        let original = publisher();
        let stats = original.stats.lock().unwrap().clone();
        let first = Arc::new(Publisher {
            stats: Mutex::new(stats),
            finish_gate: accept_before_reap.then(|| finish_gate.clone()),
            finish_error: Some(|| OutputError::ReapFailed),
            ..Publisher::default()
        });
        rig.spawns.plan(
            "t1",
            vec![Spawn::Install(first.clone()), Spawn::Install(publisher())],
        );
        rig.spawns.plan("t2", vec![Spawn::Install(publisher())]);
        rig.multi(2);
        first.fail_write();
        rig.tick();
        wait_for("unconfirmed cleanup entered", || {
            first.finishes.load(SeqCst) == 1
        });
        if accept_before_reap {
            let engine = rig.engine.clone();
            let accepted = background(move || engine.retry_stream_reconnect(Some("t1".into())))
                .recv_timeout(WAIT)
                .expect("retry blocked before cleanup completed")
                .unwrap();
            assert_eq!(
                target_retry(target_status(&accepted, "t1")),
                (true, 1, Some(0), false)
            );
            assert_eq!(rig.spawns.calls("t1"), 1);
            finish_gate.release();
        }
        rig.until("terminal unconfirmed cleanup", || {
            let row = rig.row("t1");
            !row.reconnecting && row.last_error.as_deref() == Some(STOP_UNCONFIRMED)
        });
        let before = rig.row("t1");
        assert!(!before.live && !before.retry_available);
        assert_eq!(before.next_retry_in_ms, None);
        assert_row_error(&before, "stop_unconfirmed", &[STOP_UNCONFIRMED]);
        let error = rig
            .retry(Some("t1"))
            .err()
            .expect("unsafe restart accepted");
        assert_eq!(error, STOP_UNCONFIRMED);
        assert_no_leaks(&error, NEEDLES);
        assert_eq!(target_retry(&rig.row("t1")), target_retry(&before));
        rig.advance(HOUR);
        assert_eq!(target_retry(&rig.row("t1")), target_retry(&before));
        assert_eq!(rig.spawns.calls("t1"), 1);
        assert_eq!(first.finishes.load(SeqCst), 1);
        assert!(rig.row("t2").live);
    }
}

#[test]
fn retry_worker_provision_failure_preserves_previous_state() {
    let rig = Rig::new();
    let (first, replacement) = (publisher(), publisher());
    rig.spawns.plan(
        "single",
        vec![Spawn::Install(first.clone()), Spawn::Install(replacement)],
    );
    rig.single(ReconnectPolicy::disabled()).unwrap();
    first.fail_write();
    rig.tick();
    rig.until("terminal single with completed cleanup", || {
        rig.status().retry_available && first.finishes.load(SeqCst) == 1
    });
    let before = rig.status();
    assert_eq!(single_retry(&before), (false, 0, None, true));
    assert!(!before.single_stream_live);
    rig.engine.fail_next_retry_worker_start_for_test();
    let error = rig
        .retry(None)
        .err()
        .expect("injected provisioning failure was ignored");
    assert_eq!(error, "Could not schedule stream retry");
    assert_no_leaks(&error, NEEDLES);
    let after = rig.status();
    assert_eq!(single_retry(&after), single_retry(&before));
    assert_eq!(after.single_stream_live, before.single_stream_live);
    assert_eq!(after.streaming_error, before.streaming_error);
    assert_eq!(rig.spawns.calls("single"), 1);

    rig.retry(None).unwrap();
    rig.until("replacement after provisioning rollback", || {
        rig.status().single_stream_live
    });
    assert_eq!(single_retry(&rig.status()), (false, 1, None, false));
    assert_eq!(rig.spawns.calls("single"), 2);
    assert_eq!(first.finishes.load(SeqCst), 1);
    rig.engine.stop_streaming().unwrap();
}

#[test]
fn stop_and_retry_serialize_and_reap_detached_spawn_once() {
    for remove_target in [false, true] {
        for race in [true, false] {
            let rig = Rig::new();
            let (first, orphan, sibling) = (publisher(), publisher(), publisher());
            let gate = Gate::default();
            let _release = Release(gate.clone());
            let (destination, selection) = if remove_target {
                ("t1", Some("t1"))
            } else {
                ("single", None)
            };
            rig.spawns.plan(
                destination,
                vec![
                    Spawn::Install(first.clone()),
                    Spawn::Gated(gate.clone(), orphan.clone()),
                ],
            );
            if remove_target {
                rig.spawns.plan("t2", vec![Spawn::Install(sibling.clone())]);
                rig.multi(2);
            } else {
                rig.single(ReconnectPolicy::default()).unwrap();
            }
            rig.tick();
            first.fail_write();
            rig.tick();

            let barrier = Arc::new(Barrier::new(if race { 3 } else { 2 }));
            let retry = if race {
                let (engine, barrier) = (rig.engine.clone(), barrier.clone());
                Some(background(move || -> Result<OutputStatus, String> {
                    barrier.wait();
                    engine.retry_stream_reconnect(selection.map(str::to_owned))
                }))
            } else {
                let accepted = rig.retry(selection).unwrap();
                let retry_state = match selection {
                    Some(id) => target_retry(target_status(&accepted, id)),
                    None => single_retry(&accepted),
                };
                assert_eq!(retry_state, (true, 1, Some(0), false));
                rig.until("respawn entered before detach", || {
                    rig.spawns.calls(destination) == 2
                });
                None
            };

            let engine = rig.engine.clone();
            let start_stop = barrier.clone();
            let stop = background(move || {
                start_stop.wait();
                if remove_target {
                    engine.stop_stream_target("t1").map(|_| ())
                } else {
                    engine.stop_streaming().map(|_| ())
                }
            });
            barrier.wait();

            let engine = rig.engine.clone();
            let detached = background(move || {
                wait_for("selected output detached while spawn was gated", || {
                    let status = engine.get_output_stats();
                    if remove_target {
                        status.stream_targets.iter().all(|row| row.id != "t1")
                    } else {
                        !status.streaming.live && !status.single_stream_live && !status.reconnecting
                    }
                });
            });
            detached
                .recv_timeout(WAIT)
                .expect("detaching waited for the gated spawn");
            assert_eq!(orphan.writes.load(SeqCst), 0);
            gate.release();

            if let Some(retry) = retry {
                if let Err(error) = retry.recv_timeout(WAIT).expect("retry did not complete") {
                    assert!(remove_target);
                    assert_eq!(error, "Unknown stream target");
                    assert_no_leaks(&error, NEEDLES);
                }
            }
            let stopped = stop.recv_timeout(WAIT).expect("stop did not complete");
            if let Err(error) = stopped {
                assert!(!remove_target);
                assert_eq!(error, "Connection failed");
                assert_no_leaks(&error, NEEDLES);
            }
            let created = rig.spawns.calls(destination);
            if race {
                assert!((1..=2).contains(&created));
            } else {
                assert_eq!(created, 2);
            }
            assert_eq!(first.finishes.load(SeqCst), 1);
            if created == 2 {
                wait_for("detached encoder reaped", || {
                    orphan.finishes.load(SeqCst) == 1
                });
            }

            let before = sibling.writes.load(SeqCst);
            rig.advance(HOUR);
            for _ in 0..3 {
                rig.tick();
            }
            assert_eq!(rig.spawns.calls(destination), created);
            assert_eq!(orphan.writes.load(SeqCst), 0);
            assert_eq!(orphan.finishes.load(SeqCst), (created - 1) as u64);
            assert_eq!(first.finishes.load(SeqCst), 1);
            let status = rig.status();
            assert!(!status.single_stream_live);
            assert_eq!(single_retry(&status), (false, 0, None, false));
            if remove_target {
                assert_eq!(status.stream_targets.len(), 1);
                assert!(target_status(&status, "t2").live);
                assert!(sibling.writes.load(SeqCst) >= before + 3);
                assert_eq!(rig.spawns.calls("t2"), 1);
                assert_eq!(sibling.finishes.load(SeqCst), 0);
                rig.engine.stop_streaming().unwrap();
                assert_eq!(sibling.finishes.load(SeqCst), 1);
            } else {
                assert!(!status.streaming.live);
                assert!(status.stream_targets.is_empty());
            }
        }
    }
}

fn assert_safe_error(code: &Value, message: Option<&str>, expected_code: &str, allowed: &[&str]) {
    assert_eq!(code, expected_code);
    let message = message.expect("expected a visible error for this failure origin");
    assert_no_leaks(message, NEEDLES);
    assert!(
        allowed.contains(&message),
        "error message must be selected from the approved vocabulary"
    );
}

fn assert_row_error(row: &StreamTargetStatus, code: &str, allowed: &[&str]) {
    let wire = serde_json::to_value(row).unwrap();
    assert_safe_error(
        &wire["last_error_code"],
        row.last_error.as_deref(),
        code,
        allowed,
    );
    assert_no_leaks(&wire.to_string(), NEEDLES);
}

fn assert_stream_error(status: &OutputStatus, code: &str, allowed: &[&str]) {
    let wire = snapshot(status);
    assert_safe_error(
        &wire["streamingErrorCode"],
        status.streaming_error.as_deref(),
        code,
        allowed,
    );
    assert_no_leaks(&wire.to_string(), NEEDLES);
}

#[cfg(unix)]
fn assert_recording_error(status: &OutputStatus) {
    let wire = snapshot(status);
    assert_safe_error(
        &wire["recordingErrorCode"],
        status.recording_error.as_deref(),
        "encoder_failed",
        &["Encoder failed"],
    );
    assert_no_leaks(&wire.to_string(), NEEDLES);
}

fn private_rig() -> Rig {
    let rig = Rig::new();
    let mut project = rig.engine.get_project();
    project.privacy_guard.enabled = true;
    project.privacy_guard.sensitive_window_keywords = vec!["Payroll".into()];
    let imported = rig
        .engine
        .import_project_json(&project.to_json().unwrap())
        .unwrap();
    assert!(flat_core::should_mask_window_title(
        "Payroll Window 92",
        &imported.privacy_guard,
    ));
    rig
}

#[test]
fn all_live_output_error_origins_use_safe_typed_messages() {
    const CONNECTION: &[&str] = &["Connection failed"];
    const RENDER: &[&str] = &["Render failed", "render failed"];
    const UNKNOWN: &[&str] = &["[REDACTED]"];

    let multi = private_rig();
    let sibling = publisher();
    multi.spawns.plan("t1", vec![Spawn::Fail]);
    multi
        .spawns
        .plan("t2", vec![Spawn::Install(sibling.clone())]);
    multi.multi(2);
    assert_row_error(&multi.row("t1"), "connection_failed", CONNECTION);
    assert!(multi.row("t2").live);
    sibling.fail_write();
    multi.tick();
    assert_row_error(&multi.row("t2"), "connection_failed", CONNECTION);
    for (ordinal, delay) in [(1, 1000), (2, 2000), (3, 4000), (4, 8000), (5, 16000)] {
        multi.until("sibling retry backoff", || {
            target_retry(&multi.row("t2")) == (true, ordinal, Some(delay), true)
        });
        multi.advance(delay);
    }
    multi.until("all targets are terminal", || !multi.row("t2").reconnecting);
    assert_stream_error(
        &multi.status(),
        "all_targets_failed",
        &["All stream targets failed"],
    );

    for spawn_fault in [Spawn::Fail, Spawn::Panic] {
        let single = private_rig();
        let encoder = publisher();
        single
            .spawns
            .plan("single", vec![Spawn::Install(encoder.clone()), spawn_fault]);
        single.single(ReconnectPolicy::disabled()).unwrap();
        encoder.fail_write();
        single.tick();
        assert_stream_error(&single.status(), "connection_failed", CONNECTION);
        single.retry(None).unwrap();
        single.until("retry spawn or panic made a visible terminal error", || {
            single_retry(&single.status()) == (false, 1, None, true)
        });
        assert_eq!(single.spawns.calls("single"), 2);
        assert_stream_error(&single.status(), "connection_failed", CONNECTION);
    }

    let finalize = private_rig();
    let initial = publisher();
    let stats = initial.stats.lock().unwrap().clone();
    let encoder = Arc::new(Publisher {
        stats: Mutex::new(stats),
        finish_error: Some(vendor_error),
        ..Publisher::default()
    });
    finalize
        .spawns
        .plan("single", vec![Spawn::Install(encoder.clone())]);
    finalize.single(ReconnectPolicy::default()).unwrap();
    finalize.tick();
    assert!(finalize.status().streaming_error.is_none());
    let stop_error = finalize.engine.stop_streaming().unwrap_err();
    assert_eq!(stop_error, "Connection failed");
    assert_no_leaks(&stop_error, NEEDLES);
    assert_eq!(encoder.finishes.load(SeqCst), 1);
    assert_stream_error(&finalize.status(), "connection_failed", CONNECTION);

    for (fault, code, allowed) in [
        (
            OutputTickFault::Render {
                width: 160,
                height: 90,
                message: raw_error(),
            },
            "render_failed",
            RENDER,
        ),
        (
            OutputTickFault::Mix {
                message: raw_error(),
            },
            "output_error",
            UNKNOWN,
        ),
    ] {
        let rig = private_rig();
        rig.spawns.plan("single", vec![Spawn::Install(publisher())]);
        rig.single(ReconnectPolicy::default()).unwrap();
        rig.engine.tick_output_health_for_test(0, Some(fault));
        assert_stream_error(&rig.status(), code, allowed);
        assert!(!rig.status().single_stream_live);
    }

    #[cfg(unix)]
    {
        let rollover = private_rig();
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(
            dir.path(),
            r#"
printf 'stub muxed bytes' > "$out"
cat >/dev/null
"#,
        );
        let probe = start_recording(&rollover, dir.path(), ffmpeg, true);
        rollover.tick();
        assert!(rollover.status().recording_error.is_none());
        probe.elapsed.store(60_000, SeqCst);
        rollover.until("recording rollover error", || {
            rollover.status().recording_error.is_some()
        });
        assert_eq!(probe.rollovers.load(SeqCst), 1);
        assert_recording_error(&rollover.status());

        let write = private_rig();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("vendor"), raw_error()).unwrap();
        let ffmpeg = fake_ffmpeg(
            dir.path(),
            r#"
printf 'stub muxed bytes' > "$out"
cat "$dir/vendor" >&2
exec 0<&-
: > "$dir/closed"
for i in $(seq 1 200); do
    if test -f "$dir/exit"; then exit 92; fi
    sleep 0.02
done
exit 92
"#,
        );
        let _probe = start_recording(&write, dir.path(), ffmpeg, false);
        wait_for("recording process closed its input pipe", || {
            dir.path().join("closed").exists()
        });
        write.until("recording write failure before process exit", || {
            write.status().recording_error.is_some()
        });
        assert_recording_error(&write.status());
        std::fs::write(dir.path().join("exit"), []).unwrap();
        let _ = write.engine.stop_recording();

        let exit = private_rig();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("vendor"), raw_error()).unwrap();
        let ffmpeg = fake_ffmpeg(
            dir.path(),
            r#"
printf 'stub muxed bytes' > "$out"
cat >/dev/null
cat "$dir/vendor" >&2
exit 92
"#,
        );
        let _probe = start_recording(&exit, dir.path(), ffmpeg, false);
        exit.tick();
        assert!(exit.status().recording_error.is_none());
        let error = exit.engine.stop_recording().unwrap_err();
        assert_no_leaks(&error, NEEDLES);
        assert_recording_error(&exit.status());
    }
}

fn diagnostic_vector() -> (OutputConfig, OutputStatus, RendererStatus) {
    let settings = OutputConfig {
        width: 160,
        height: 90,
        fps: 30,
        video_bitrate_kbps: 6000,
        audio_bitrate_kbps: 128,
        video_codec: flat_core::VideoCodec::H264,
        audio_codec: flat_core::AudioCodec::Aac,
        encoder: VideoEncoderKind::X264,
        rate_control: flat_core::RateControlMode::Cbr,
        record_format: flat_core::RecordFormat::Mp4,
        dynamic_bitrate: true,
        rtmp_url: Some(CONFIG.into()),
        record_path: "record-private-92.mp4".into(),
        ..OutputConfig::default()
    };
    let mut status = Rig::new().status();
    status.texture_share_live = false;
    status.texture_share_name = Some("texture-private-92".into());
    status.virtual_camera_live = false;
    status.virtual_camera_device = Some("camera-private-92".into());
    status.recording_paused = false;
    status.replay_buffer_active = false;
    status.active_encoder = VideoEncoderKind::X264;
    status.effective_video_bitrate_kbps = Some(5000);
    status.streaming_adjusting = false;
    status.single_stream_live = false;
    status.reconnecting = false;
    status.reconnect_attempts = 0;
    status.next_retry_in_ms = None;
    status.retry_available = false;
    status.recording_error = Some(raw_error());
    status.recording_error_code = None;
    status.streaming_error = Some(raw_error());
    status.streaming_error_code = Some(OutputErrorCode::ConnectionFailed);
    status.recording = OutputStats {
        recording_files: vec![flat_output::RecordingFileResult {
            path: "record-private-92.mp4".into(),
            warning: Some("warning-private-92".into()),
            ..flat_output::RecordingFileResult::default()
        }],
        warning: Some("warning-private-92".into()),
        ..OutputStats::default()
    };
    status.streaming = OutputStats {
        video_frames: 90,
        audio_blocks: 90,
        video_bytes: 100_000,
        audio_bytes: 5000,
        bytes_written: 105_000,
        dropped_frames: 10,
        started_at_ms: 1_699_999_999_999,
        elapsed_ms: 3000,
        live: true,
        render_dropped_frames: Some(2),
        encode_dropped_frames: Some(3),
        network_dropped_frames: Some(1),
        actual_fps: Some(29.5),
        actual_bitrate_kbps: Some(1600.0),
        ..OutputStats::default()
    };
    status.capture.window.insert(
        "capture-private-92".into(),
        flat_studio::engine::CaptureMode::Fallback,
    );
    status.capture.window.insert(
        "Payroll Window 92".into(),
        flat_studio::engine::CaptureMode::Fallback,
    );
    status.stream_targets = vec![StreamTargetStatus {
        id: "private_target_92".into(),
        name: "Private target 92".into(),
        platform: StreamPlatform::Custom,
        orientation: StreamOrientation::Landscape,
        endpoint: TARGET.into(),
        width: 160,
        height: 90,
        video_bitrate_kbps: 6000,
        effective_video_bitrate_kbps: Some(5000),
        adjusting: false,
        live: true,
        frames_written: 90,
        dropped_frames: 10,
        elapsed_ms: 3000,
        last_error: Some(raw_error()),
        last_error_code: Some(OutputErrorCode::ConnectionFailed),
        reconnecting: false,
        reconnect_attempts: 0,
        next_retry_in_ms: None,
        retry_available: false,
        render_dropped_frames: Some(2),
        encode_dropped_frames: Some(3),
        network_dropped_frames: Some(1),
        actual_fps: Some(29.5),
        actual_bitrate_kbps: Some(1600.0),
        rtt_ms: None,
        packet_loss_pct: None,
    }];
    let renderer = RendererStatus {
        preference: "software".into(),
        backend: "software".into(),
        adapter_name: Some("adapter-private-92".into()),
        adapter_backend: None,
        device_type: None,
        fallback_reason: Some("fallback-private-92".into()),
        gpu_error_count: 0,
    };
    (settings, status, renderer)
}

fn diagnostic_input<'a>(
    settings: &'a OutputConfig,
    status: &'a OutputStatus,
    renderer: &'a RendererStatus,
) -> DiagnosticBundleInput<'a> {
    DiagnosticBundleInput {
        mode: "desktop",
        os: "linux",
        app_version: Some("0.4.0"),
        exported_at_ms: 1_700_000_000_000.0,
        output_settings: settings,
        output_status: status,
        capabilities: None,
        renderer: Some(Some(renderer)),
        single_stream_url: Some(SINGLE),
        stream_target_urls: &[Some(TARGET)],
        secret_candidates: NEEDLES,
    }
}

fn diagnostic_fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../src/test/fixtures/stream-health-diagnostic-v1.json"
    ))
    .unwrap()
}

fn assert_browser_projection(mut actual: Value) {
    fn normalize_rate_numbers(stats: &mut Value) {
        for field in ["actual_fps", "actual_bitrate_kbps"] {
            if let Some(value) = stats.get_mut(field) {
                if let Some(rate) = value.as_f64() {
                    *value = json!(rate);
                }
            }
        }
    }

    let mut expected = diagnostic_fixture();
    // Browser JSON represents integral and fractional rates with the same type.
    for bundle in [&mut actual, &mut expected] {
        normalize_rate_numbers(&mut bundle["output_status"]["recording"]);
        normalize_rate_numbers(&mut bundle["output_status"]["streaming"]);
        for row in bundle["stream_targets"].as_array_mut().unwrap() {
            normalize_rate_numbers(row);
        }
    }
    assert_eq!(actual, expected);
}

fn diagnostic_json(raw: &str) -> Value {
    assert_no_leaks(raw, NEEDLES);
    assert_no_leaks(raw, OMITTED);
    assert_no_leaks(raw, &["texture-private-92", "camera-private-92"]);
    let bundle: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(bundle["schema_version"], 1);
    assert!(bundle["exported_at_ms"].as_u64().is_some());
    bundle
}

fn assert_exact_keys(actual: &Value, expected: &Value, path: &str) {
    match expected {
        Value::Object(expected) => {
            let actual = actual.as_object().expect("expected a diagnostic object");
            let expected_keys: std::collections::BTreeSet<_> = expected.keys().collect();
            let actual_keys: std::collections::BTreeSet<_> = actual.keys().collect();
            assert_eq!(actual_keys, expected_keys, "{path}");
            for (key, value) in expected {
                assert_exact_keys(&actual[key], value, &format!("{path}.{key}"));
            }
        }
        Value::Array(expected) => {
            let actual = actual.as_array().expect("expected a diagnostic array");
            assert_eq!(actual.len(), expected.len(), "{path}");
            for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                assert_exact_keys(actual, expected, &format!("{path}[{index}]"));
            }
        }
        _ => assert!(
            !actual.is_object() && !actual.is_array(),
            "{path}: expected a scalar"
        ),
    }
}

#[test]
fn diagnostic_bundle_allowlist_omits_raw_secrets_titles_and_urls() {
    let (mut settings, mut status, renderer) = diagnostic_vector();
    let raw = build_diagnostic_bundle(diagnostic_input(&settings, &status, &renderer)).unwrap();
    let bundle = diagnostic_json(&raw);
    let expected = diagnostic_fixture();
    assert_exact_keys(&bundle, &expected, "$");
    assert_eq!(bundle["exported_at_ms"], 1_700_000_000_000u64);
    assert_eq!(bundle["output_settings"]["endpoint"], "rtmp://[REDACTED]");
    assert_eq!(
        bundle["output_status"]["single_stream_endpoint"],
        "srt://[REDACTED]"
    );
    assert_eq!(
        bundle["stream_targets"][0]["endpoint"],
        "rtmps://[REDACTED]"
    );
    assert_eq!(
        bundle["output_status"]["recording_error"],
        json!({"code": "output_error", "message": "[REDACTED]"}),
    );

    let mut waiting = status.stream_targets[0].clone();
    waiting.id.push_str("_waiting");
    waiting.live = false;
    waiting.reconnecting = true;
    waiting.reconnect_attempts = 2;
    waiting.next_retry_in_ms = Some(500);
    waiting.retry_available = true;
    waiting.actual_fps = None;
    waiting.actual_bitrate_kbps = None;
    let mut terminal = waiting.clone();
    terminal.id.push_str("_terminal");
    terminal.reconnecting = false;
    terminal.next_retry_in_ms = None;
    status.stream_targets.extend([waiting, terminal]);
    settings.rtmp_url = Some("https://targetHost.example/protected-app/CONF_KEY_92".into());
    let raw = build_diagnostic_bundle(DiagnosticBundleInput {
        single_stream_url: Some("srt://runHost.example:65536/?passphrase=SRT_PASS_92"),
        stream_target_urls: &[Some(TARGET), Some("rtmp:///protected-app/ROW_KEY_92"), None],
        ..diagnostic_input(&settings, &status, &renderer)
    })
    .unwrap();
    let malformed = diagnostic_json(&raw);
    assert_eq!(
        malformed["output_settings"].get("endpoint"),
        Some(&Value::Null)
    );
    assert_eq!(
        malformed["output_status"].get("single_stream_endpoint"),
        Some(&Value::Null)
    );
    let rows = malformed["stream_targets"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for (index, row) in rows.iter().enumerate() {
        assert_exact_keys(row, &expected["stream_targets"][0], "$.stream_targets[]");
        assert_eq!(row["target_index"], index + 1);
        assert_eq!(row["live"], index == 0);
        assert_eq!(row["reconnecting"], index == 1);
    }
    assert_eq!(rows[0]["endpoint"], "rtmps://[REDACTED]");
    assert_eq!(rows[1].get("endpoint"), Some(&Value::Null));
    assert_eq!(rows[2].get("endpoint"), Some(&Value::Null));

    let raw = build_diagnostic_bundle(DiagnosticBundleInput {
        stream_target_urls: &[],
        ..diagnostic_input(&settings, &status, &renderer)
    })
    .unwrap();
    let fallback = diagnostic_json(&raw);
    assert_eq!(
        fallback["stream_targets"][2]["endpoint"],
        "rtmps://[REDACTED]"
    );
}

fn assert_export_rejected(input: DiagnosticBundleInput<'_>) {
    let error = build_diagnostic_bundle(input).unwrap_err();
    assert_eq!(error, SAFE_EXPORT_ERROR);
    assert_no_leaks(&error, NEEDLES);
}

#[test]
fn diagnostic_bundle_rejects_secret_collisions_and_invalid_required_numbers() {
    let (settings, mut status, renderer) = diagnostic_vector();
    for candidate in ["schema_version", "Flat%20Stream", "  Flat Stream  "] {
        assert_export_rejected(DiagnosticBundleInput {
            secret_candidates: &[candidate],
            ..diagnostic_input(&settings, &status, &renderer)
        });
    }
    let blanks = build_diagnostic_bundle(DiagnosticBundleInput {
        secret_candidates: &["", " ", "\u{00a0}", "\u{feff}", " \u{00a0}\u{feff} "],
        ..diagnostic_input(&settings, &status, &renderer)
    })
    .unwrap();
    assert_browser_projection(diagnostic_json(&blanks));

    const OVER_SAFE: u64 = 9_007_199_254_740_992;
    for exported_at_ms in [
        -1.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1.5,
        OVER_SAFE as f64,
    ] {
        assert_export_rejected(DiagnosticBundleInput {
            exported_at_ms,
            ..diagnostic_input(&settings, &status, &renderer)
        });
    }
    status.streaming.video_frames = OVER_SAFE;
    assert_export_rejected(diagnostic_input(&settings, &status, &renderer));
    status.streaming.video_frames = 90;
    status.stream_targets[0].frames_written = OVER_SAFE;
    assert_export_rejected(diagnostic_input(&settings, &status, &renderer));
    status.stream_targets[0].frames_written = 90;

    status.streaming.encode_dropped_frames = Some(u64::MAX);
    status.stream_targets[0].network_dropped_frames = Some(u64::MAX);
    for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
        status.streaming.actual_fps = Some(invalid);
        status.streaming.actual_bitrate_kbps = Some(invalid);
        status.recording.actual_fps = Some(invalid);
        status.recording.actual_bitrate_kbps = Some(invalid);
        status.stream_targets[0].actual_fps = Some(invalid);
        status.stream_targets[0].actual_bitrate_kbps = Some(invalid);
        let raw = build_diagnostic_bundle(diagnostic_input(&settings, &status, &renderer)).unwrap();
        let valid = diagnostic_json(&raw);
        for output in [
            &valid["output_status"]["streaming"],
            &valid["output_status"]["recording"],
            &valid["stream_targets"][0],
        ] {
            assert_eq!(output.get("actual_fps"), Some(&Value::Null));
            assert_eq!(output.get("actual_bitrate_kbps"), Some(&Value::Null));
        }
        assert_eq!(
            valid["output_status"]["streaming"].get("encode_dropped_frames"),
            Some(&Value::Null)
        );
        assert_eq!(
            valid["stream_targets"][0].get("network_dropped_frames"),
            Some(&Value::Null)
        );
    }

    status.streaming.actual_fps = Some(0.0);
    status.streaming.actual_bitrate_kbps = Some(0.0);
    let zero = build_diagnostic_bundle(DiagnosticBundleInput {
        exported_at_ms: 0.0,
        ..diagnostic_input(&settings, &status, &renderer)
    })
    .unwrap();
    let zero = diagnostic_json(&zero);
    assert_eq!(zero["exported_at_ms"].as_u64(), Some(0));
    assert_eq!(
        zero["output_status"]["streaming"]["actual_fps"].as_f64(),
        Some(0.0)
    );
    assert_eq!(
        zero["output_status"]["streaming"]["actual_bitrate_kbps"].as_f64(),
        Some(0.0)
    );
}

#[test]
fn diagnostic_bundle_matches_browser_projection_fixture() {
    let (settings, status, renderer) = diagnostic_vector();
    let raw = build_diagnostic_bundle(diagnostic_input(&settings, &status, &renderer)).unwrap();
    assert_browser_projection(diagnostic_json(&raw));

    let rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let persisted = dir.path().join("project.json");
    rig.engine.get_project().save_to_file(&persisted).unwrap();
    let disk_before = std::fs::read(&persisted).unwrap();
    let project_before = rig.engine.export_project_json().unwrap();
    let output_before = serde_json::to_value(rig.engine.get_project().output).unwrap();
    let idle_before = rig.status();
    let idle = diagnostic_json(&rig.engine.export_diagnostic_bundle().unwrap());
    assert_eq!(idle["output_settings"]["endpoint"], "rtmp://[REDACTED]");
    assert_eq!(
        idle["output_status"].get("single_stream_endpoint"),
        Some(&Value::Null)
    );
    assert_eq!(idle["output_status"]["streaming"]["live"], false);
    assert_eq!(idle["stream_targets"], json!([]));
    assert_eq!(single_retry(&rig.status()), single_retry(&idle_before));
    assert!(rig.spawns.calls.lock().unwrap().is_empty());
    assert_eq!(rig.engine.export_project_json().unwrap(), project_before);

    let encoder = publisher();
    rig.spawns
        .plan("single", vec![Spawn::Install(encoder.clone()), Spawn::Fail]);
    rig.single(ReconnectPolicy::default()).unwrap();
    rig.tick();
    let active_before = rig.status();
    let writes = encoder.writes.load(SeqCst);
    let active = diagnostic_json(&rig.engine.export_diagnostic_bundle().unwrap());
    assert_eq!(active["output_settings"], idle["output_settings"]);
    assert_eq!(
        active["output_status"]["single_stream_endpoint"],
        "srt://[REDACTED]"
    );
    assert_eq!(active["output_status"]["single_stream_live"], true);
    assert_eq!(
        active["output_status"]["streaming"]["video_frames"],
        active_before.streaming.video_frames
    );
    assert_eq!(single_retry(&rig.status()), single_retry(&active_before));
    assert_eq!(encoder.writes.load(SeqCst), writes);
    assert_eq!(encoder.finishes.load(SeqCst), 0);
    assert_eq!(rig.spawns.calls("single"), 1);

    encoder.fail_write();
    rig.tick();
    // Make retry due without ticking: export must report it without spawning.
    rig.clock.0.store(1000, SeqCst);
    let waiting_before = rig.status();
    assert!(waiting_before.reconnecting && !waiting_before.single_stream_live);
    assert_eq!(waiting_before.next_retry_in_ms, Some(0));
    let project_waiting = rig.engine.export_project_json().unwrap();
    let due = diagnostic_json(&rig.engine.export_diagnostic_bundle().unwrap());
    assert_eq!(due["output_status"]["reconnect_attempts"], 1);
    assert_eq!(due["output_status"]["next_retry_in_ms"], 0);
    assert_eq!(
        due["output_status"]["retry_available"],
        waiting_before.retry_available
    );
    assert_eq!(
        due["output_status"]["single_stream_endpoint"],
        "srt://[REDACTED]"
    );
    assert_eq!(single_retry(&rig.status()), single_retry(&waiting_before));
    assert_eq!(rig.spawns.calls("single"), 1);
    let output_after = serde_json::to_value(rig.engine.get_project().output).unwrap();
    // Runtime streaming flags may change when output starts or fails.
    let mut expected_output = output_before;
    expected_output["stream_enabled"] = output_after["stream_enabled"].clone();
    assert_eq!(output_after, expected_output);
    assert_eq!(rig.engine.export_project_json().unwrap(), project_waiting);
    assert_eq!(std::fs::read(&persisted).unwrap(), disk_before);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}
