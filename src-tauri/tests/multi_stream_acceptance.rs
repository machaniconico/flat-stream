//! A1 Multi-RTMP / Dual Output: flat-studio 受け入れテスト(仕様書のみに基づく独立テスト)。
//!
//! 偽 `StreamEncoder` を `start_multi_stream_with` / `start_streaming_with` に注入して決定的に検証する。
//! 使うのは仕様書が定義する次の契約だけ。
//!
//! - `flat_studio::{StreamTargetRequest, StreamTargetStatus}`(crate root の `pub use`)
//! - `flat_studio::multistream::{StreamEncoder, StreamSpawner}`
//! - `StudioEngine::{start_multi_stream_with, start_streaming_with, stop_stream_target, set_stream_targets}`
//! - `OutputStatus.stream_targets`(`streamTargets` として直列化)
//!
//! 注意: 仕様書では上記のテスト用シームは `pub(crate)`。この統合テスト(別 crate)から使うには、
//! 実装側で `pub` + `#[doc(hidden)]` として公開する必要がある。
//!
//! 偽エンコーダはターゲットごとの映像ビットレート(`1000 + n`)で識別する。

use flat_core::{StreamOrientation, StreamPlatform, StreamTarget};
use flat_output::{FfmpegConfig, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use flat_studio::engine::StudioEngine;
use flat_studio::multistream::{StreamEncoder, StreamSpawner};
use flat_studio::{StreamTargetRequest, StreamTargetStatus};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, Barrier, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

// ---------------------------------------------------------------------------
// 仕様書のエラー文字列(完全一致)
// ---------------------------------------------------------------------------

const E1: &str = "At least one stream target is required";
const E2: &str = "At least one enabled stream target is required";
const E3: &str = "At most 4 stream targets are supported";
const E4: &str = "Stream target id must be 1-64 characters of A-Z, a-z, 0-9, '-' or '_'";
const E13: &str = "Output is already running";
const E14_PREFIX: &str = "No stream target could be started";
const ALL_FAILED: &str = "All stream targets failed";

fn e5(id: &str) -> String {
    format!("Duplicate stream target id '{id}'")
}
fn e6(id: &str) -> String {
    format!("Stream target '{id}' must use either url or url_base with stream_key")
}
fn e7(id: &str) -> String {
    format!("Stream target '{id}' requires a stream URL")
}
fn e8(id: &str) -> String {
    format!("Stream target '{id}' requires a stream key")
}
fn e9(id: &str) -> String {
    format!("Stream target '{id}' has an invalid stream URL")
}
fn e10(id: &str, platform: StreamPlatform, orientation: StreamOrientation) -> String {
    format!(
        "Stream target '{id}': {} does not support {} output",
        serde_name(platform),
        serde_name(orientation)
    )
}
fn e11(id: &str) -> String {
    format!("Stream target '{id}' video bitrate must be between 100 and 200000 kbps")
}
fn e12(id: &str, orientation: &str, w: u32, h: u32) -> String {
    format!("Stream target '{id}': {orientation} canvas {w}x{h} is not a supported output size")
}
fn e15(id: &str) -> String {
    format!("Unknown stream target '{id}'")
}

fn serde_name<T: serde::Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

// ---------------------------------------------------------------------------
// 偽エンコーダ
// ---------------------------------------------------------------------------

fn lk<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// テストが開けるまで `finish` をブロックするゲート
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn closed() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            cv: Condvar::new(),
        })
    }
    fn release(&self) {
        *lk(&self.open) = true;
        self.cv.notify_all();
    }
    fn wait(&self) {
        let mut open = lk(&self.open);
        while !*open {
            open = self
                .cv
                .wait(open)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

#[derive(Clone, Default)]
struct Plan {
    spawn_error: Option<String>,
    spawn_delay: Duration,
    /// N 回目(1 始まり)の write を失敗させる
    fail_on_write: Option<u64>,
    write_error: String,
    reported_drops: u64,
    finish_delay: Duration,
    finish_gate: Option<Arc<Gate>>,
}

#[derive(Default)]
struct Probe {
    attempts: AtomicU64,
    /// 成功した write の (width, height, data.len())
    frames: Mutex<Vec<(u32, u32, usize)>>,
    /// 成功した write ごとの音声トラックの長さ
    audio: Mutex<Vec<Vec<usize>>>,
    finish_calls: AtomicUsize,
}

impl Probe {
    fn frame_count(&self) -> usize {
        lk(&self.frames).len()
    }
}

struct Fake {
    plan: Plan,
    probe: Arc<Probe>,
}

impl StreamEncoder for Fake {
    fn write(&mut self, frame: &Frame, audio: &[&[f32]]) -> Result<(), OutputError> {
        let attempt = self.probe.attempts.fetch_add(1, SeqCst) + 1;
        if self.plan.fail_on_write == Some(attempt) {
            return Err(OutputError::FfmpegFailed {
                status: "1".into(),
                stderr: self.plan.write_error.clone(),
            });
        }
        lk(&self.probe.frames).push((frame.width, frame.height, frame.data.len()));
        lk(&self.probe.audio).push(audio.iter().map(|track| track.len()).collect());
        Ok(())
    }

    fn stats(&self) -> OutputStats {
        let frames = self.probe.frame_count() as u64;
        OutputStats {
            video_frames: frames,
            audio_blocks: frames,
            dropped_frames: self.plan.reported_drops,
            started_at_ms: 1,
            live: true,
            ..OutputStats::default()
        }
    }

    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        self.probe.finish_calls.fetch_add(1, SeqCst);
        if let Some(gate) = &self.plan.finish_gate {
            gate.wait();
        }
        thread::sleep(self.plan.finish_delay);
        let mut stats = self.stats();
        stats.live = false;
        Ok(stats)
    }
}

struct Harness {
    plans: Mutex<HashMap<u32, Plan>>,
    probes: Mutex<HashMap<u32, Arc<Probe>>>,
    configs: Mutex<Vec<FfmpegConfig>>,
    spawns: AtomicUsize,
}

impl Harness {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            plans: Mutex::default(),
            probes: Mutex::default(),
            configs: Mutex::default(),
            spawns: AtomicUsize::new(0),
        })
    }

    /// ターゲット `t{n}` の挙動を設定する
    fn plan(&self, n: u32, edit: impl FnOnce(&mut Plan)) {
        edit(lk(&self.plans).entry(key(n)).or_default());
    }

    fn spawner(self: &Arc<Self>) -> Arc<StreamSpawner> {
        let harness = Arc::clone(self);
        Arc::new(move |config: &FfmpegConfig, _url: &StreamUrl| {
            harness.spawns.fetch_add(1, SeqCst);
            lk(&harness.configs).push(config.clone());
            let plan = lk(&harness.plans)
                .get(&config.video_bitrate_kbps)
                .cloned()
                .unwrap_or_default();
            thread::sleep(plan.spawn_delay);
            if let Some(reason) = &plan.spawn_error {
                return Err(OutputError::InvalidRtmpUrl(reason.clone()));
            }
            let probe = Arc::new(Probe::default());
            lk(&harness.probes).insert(config.video_bitrate_kbps, Arc::clone(&probe));
            Ok(Box::new(Fake { plan, probe }) as Box<dyn StreamEncoder>)
        })
    }

    fn probe(&self, n: u32) -> Arc<Probe> {
        lk(&self.probes)
            .get(&key(n))
            .cloned()
            .unwrap_or_else(|| panic!("target t{n} was never spawned"))
    }

    fn spawn_count(&self) -> usize {
        self.spawns.load(SeqCst)
    }
}

// ---------------------------------------------------------------------------
// ヘルパー
// ---------------------------------------------------------------------------

const GLOBAL_KBPS: u32 = 3000;
const LANDSCAPE: (u32, u32) = (320, 180);
const PORTRAIT: (u32, u32) = (180, 320);

/// ターゲット t{n} を識別するための映像ビットレート
fn key(n: u32) -> u32 {
    1000 + n
}

fn req(n: u32, orientation: StreamOrientation) -> StreamTargetRequest {
    StreamTargetRequest {
        id: format!("t{n}"),
        platform: StreamPlatform::Custom,
        name: format!("Target {n}"),
        orientation,
        enabled: true,
        url_base: Some("rtmp://127.0.0.1/live".into()),
        stream_key: Some(format!("KEY_t{n}")),
        url: None,
        video_bitrate_kbps: Some(key(n)),
    }
}

fn land(n: u32) -> StreamTargetRequest {
    req(n, StreamOrientation::Landscape)
}

fn port(n: u32) -> StreamTargetRequest {
    req(n, StreamOrientation::Portrait)
}

fn engine() -> Arc<StudioEngine> {
    let engine = StudioEngine::new();
    let project = engine.get_project();
    let mut dual = project.dual_canvas.clone();
    (dual.landscape.width, dual.landscape.height) = LANDSCAPE;
    (dual.portrait.width, dual.portrait.height) = PORTRAIT;
    engine.update_dual_canvas(dual);
    let mut output = project.output.clone();
    output.width = 160;
    output.height = 90;
    output.fps = 20;
    output.video_bitrate_kbps = GLOBAL_KBPS;
    engine
        .update_output_config(output)
        .expect("small output config must be accepted");
    Arc::new(engine)
}

fn start(
    engine: &StudioEngine,
    harness: &Arc<Harness>,
    requests: Vec<StreamTargetRequest>,
) -> Vec<StreamTargetStatus> {
    let spawner = harness.spawner();
    engine
        .start_multi_stream_with(requests, &*spawner)
        .expect("multi stream must start")
}

fn start_err(
    engine: &StudioEngine,
    harness: &Arc<Harness>,
    requests: Vec<StreamTargetRequest>,
) -> String {
    let spawner = harness.spawner();
    engine
        .start_multi_stream_with(requests, &*spawner)
        .expect_err("start must be rejected")
}

fn statuses(engine: &StudioEngine) -> Vec<StreamTargetStatus> {
    engine.get_output_stats().stream_targets
}

fn status(engine: &StudioEngine, id: &str) -> StreamTargetStatus {
    statuses(engine)
        .into_iter()
        .find(|status| status.id == id)
        .unwrap_or_else(|| panic!("no status for {id}"))
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for: {what}");
}

fn wait_frames(engine: &StudioEngine, id: &str, at_least: u64) {
    wait_for(&format!("{id} frames_written >= {at_least}"), || {
        statuses(engine)
            .iter()
            .any(|status| status.id == id && status.frames_written >= at_least)
    });
}

/// デッドロック検出: 5 秒以内に終わらなければ失敗
fn within<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(work());
    });
    rx.recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("{what} did not finish within 5s (deadlock?)"))
}

fn ids(statuses: &[StreamTargetStatus]) -> Vec<String> {
    let mut ids: Vec<String> = statuses.iter().map(|status| status.id.clone()).collect();
    ids.sort();
    ids
}

fn assert_idle(engine: &StudioEngine) {
    let output = engine.get_output_stats();
    assert!(output.stream_targets.is_empty());
    assert!(!output.streaming.live);
    assert!(!engine.get_project().output.stream_enabled);
}

fn stop_all(engine: &StudioEngine) {
    let _ = engine.stop_streaming();
}

// ---------------------------------------------------------------------------
// 検証
// ---------------------------------------------------------------------------

#[test]
fn rejects_empty_target_list() {
    let (engine, harness) = (engine(), Harness::new());
    assert_eq!(start_err(&engine, &harness, vec![]), E1);
    assert_eq!(harness.spawn_count(), 0);
}

#[test]
fn rejects_when_no_target_is_enabled() {
    let (engine, harness) = (engine(), Harness::new());
    let mut a = land(1);
    a.enabled = false;
    let mut b = port(2);
    b.enabled = false;
    assert_eq!(start_err(&engine, &harness, vec![a, b]), E2);
    assert_eq!(harness.spawn_count(), 0);
}

#[test]
fn rejects_more_than_four_targets() {
    let (engine, harness) = (engine(), Harness::new());
    assert_eq!(
        start_err(&engine, &harness, (1..=5).map(land).collect()),
        E3
    );
    // disabled を含めても総数で数える
    let mut requests: Vec<_> = (1..=5).map(land).collect();
    requests[4].enabled = false;
    assert_eq!(start_err(&engine, &harness, requests), E3);
    assert_eq!(harness.spawn_count(), 0);
}

#[test]
fn rejects_invalid_target_ids() {
    let (engine, harness) = (engine(), Harness::new());
    let long = "x".repeat(65);
    for bad in ["", "a b", "a/b", "あ", "a.b", long.as_str()] {
        let mut request = land(1);
        request.id = bad.into();
        let error = start_err(&engine, &harness, vec![request]);
        assert_eq!(error, E4, "id {bad:?}");
        if !bad.is_empty() {
            assert!(!error.contains(bad));
        }
    }
    // disabled でも id は検証する
    let mut disabled = land(2);
    disabled.id = "bad id".into();
    disabled.enabled = false;
    assert_eq!(start_err(&engine, &harness, vec![land(1), disabled]), E4);
    assert_eq!(harness.spawn_count(), 0);
}

#[test]
fn rejects_duplicate_target_ids() {
    let (engine, harness) = (engine(), Harness::new());
    let mut dup = port(2);
    dup.id = "t1".into();
    assert_eq!(start_err(&engine, &harness, vec![land(1), dup.clone()]), e5("t1"));
    // 片方が disabled でも重複
    dup.enabled = false;
    assert_eq!(start_err(&engine, &harness, vec![land(1), dup]), e5("t1"));
    assert_eq!(harness.spawn_count(), 0);
}

#[test]
fn rejects_url_combined_with_url_base_or_key() {
    let (engine, harness) = (engine(), Harness::new());

    // url + url_base + stream_key
    let mut both = land(1);
    both.url = Some("rtmp://127.0.0.1/live/KEY".into());
    assert_eq!(start_err(&engine, &harness, vec![both]), e6("t1"));

    // url + stream_key のみ
    let mut key_only = land(1);
    key_only.url_base = None;
    key_only.url = Some("rtmp://127.0.0.1/live/KEY".into());
    assert_eq!(start_err(&engine, &harness, vec![key_only]), e6("t1"));

    // url + url_base のみ
    let mut base_only = land(1);
    base_only.stream_key = None;
    base_only.url = Some("rtmp://127.0.0.1/live/KEY".into());
    assert_eq!(start_err(&engine, &harness, vec![base_only]), e6("t1"));

    // SRT の url_base にキーを付けた場合
    let mut srt = land(1);
    srt.url_base = Some("srt://relay.example:9000".into());
    srt.stream_key = Some("somekey".into());
    assert_eq!(start_err(&engine, &harness, vec![srt]), e6("t1"));

    assert_eq!(harness.spawn_count(), 0);
}

#[test]
fn rejects_missing_url() {
    let (engine, harness) = (engine(), Harness::new());
    for (base, url) in [(None, None), (Some(String::new()), None), (None, Some(String::new()))] {
        let mut request = land(1);
        request.url_base = base.clone();
        request.url = url.clone();
        request.stream_key = None;
        assert_eq!(
            start_err(&engine, &harness, vec![request]),
            e7("t1"),
            "base {base:?} url {url:?}"
        );
    }
    assert_eq!(harness.spawn_count(), 0);
}

#[test]
fn rejects_missing_stream_key_for_platform_presets() {
    let (engine, harness) = (engine(), Harness::new());
    let cases = [
        (StreamPlatform::Youtube, StreamOrientation::Landscape),
        (StreamPlatform::Twitch, StreamOrientation::Landscape),
        (StreamPlatform::Facebook, StreamOrientation::Landscape),
        (StreamPlatform::Tiktok, StreamOrientation::Portrait),
        (StreamPlatform::YoutubeShorts, StreamOrientation::Portrait),
    ];
    for (platform, orientation) in cases {
        for missing in [None, Some(String::new())] {
            let mut request = req(1, orientation);
            request.platform = platform;
            request.stream_key = missing.clone();
            assert_eq!(
                start_err(&engine, &harness, vec![request]),
                e8("t1"),
                "{platform:?} key {missing:?}"
            );
        }
    }
    assert_eq!(harness.spawn_count(), 0);

    // custom の rtmp://127.0.0.1/live はキー無しで開始できる
    let mut custom = land(1);
    custom.stream_key = None;
    let started = start(&engine, &harness, vec![custom]);
    assert_eq!(started.len(), 1);
    assert!(started[0].live);
    stop_all(&engine);
}

#[test]
fn rejects_invalid_urls_without_echoing_input() {
    let (engine, harness) = (engine(), Harness::new());
    let cases = [
        ("http://example.com/x", "example.com"),
        ("rtmp:///app", "app"),
        ("rtmp://host.example:0/app", "host.example"),
        ("rtmp://host.example/app#frag", "frag"),
        ("rtmp://host.example/app key", "app key"),
    ];
    for (url, fragment) in cases {
        let mut request = land(1);
        request.url_base = None;
        request.stream_key = None;
        request.url = Some(url.into());
        let error = start_err(&engine, &harness, vec![request]);
        assert_eq!(error, e9("t1"), "url {url:?}");
        assert!(!error.contains(fragment), "{error:?} echoes {fragment:?}");
    }
    assert_eq!(harness.spawn_count(), 0);
}

#[test]
fn rejects_orientation_not_supported_by_platform() {
    let (engine, harness) = (engine(), Harness::new());
    for (platform, orientation) in [
        (StreamPlatform::Twitch, StreamOrientation::Portrait),
        (StreamPlatform::YoutubeShorts, StreamOrientation::Landscape),
    ] {
        let mut request = req(1, orientation);
        request.platform = platform;
        assert_eq!(
            start_err(&engine, &harness, vec![request]),
            e10("t1", platform, orientation)
        );
    }
    assert_eq!(
        e10("t1", StreamPlatform::Twitch, StreamOrientation::Portrait),
        "Stream target 't1': twitch does not support portrait output"
    );
    assert_eq!(harness.spawn_count(), 0);

    // twitcasting と custom は両方可
    let mut requests = Vec::new();
    for (n, platform, orientation) in [
        (1, StreamPlatform::Twitcasting, StreamOrientation::Landscape),
        (2, StreamPlatform::Twitcasting, StreamOrientation::Portrait),
        (3, StreamPlatform::Custom, StreamOrientation::Landscape),
        (4, StreamPlatform::Custom, StreamOrientation::Portrait),
    ] {
        let mut request = req(n, orientation);
        request.platform = platform;
        requests.push(request);
    }
    assert_eq!(start(&engine, &harness, requests).len(), 4);
    stop_all(&engine);
}

#[test]
fn rejects_out_of_range_bitrate() {
    let (engine, harness) = (engine(), Harness::new());
    for bad in [99, 200_001] {
        let mut request = land(1);
        request.video_bitrate_kbps = Some(bad);
        assert_eq!(start_err(&engine, &harness, vec![request]), e11("t1"), "{bad}");
    }
    assert_eq!(harness.spawn_count(), 0);

    let mut low = land(1);
    low.video_bitrate_kbps = Some(100);
    let mut high = port(2);
    high.video_bitrate_kbps = Some(200_000);
    let started = start(&engine, &harness, vec![low, high]);
    assert_eq!(started[0].video_bitrate_kbps, 100);
    assert_eq!(started[1].video_bitrate_kbps, 200_000);
    stop_all(&engine);
}

#[test]
fn rejects_unsupported_or_odd_canvas_for_requested_orientation() {
    let (engine, harness) = (engine(), Harness::new());
    let mut dual = engine.get_project().dual_canvas.clone();
    dual.portrait.width = 181;
    dual.portrait.height = 320;
    engine.update_dual_canvas(dual);

    assert_eq!(
        start_err(&engine, &harness, vec![land(1), port(2)]),
        e12("t2", "portrait", 181, 320)
    );
    assert_eq!(harness.spawn_count(), 0);

    // landscape だけの要求なら通る
    let started = start(&engine, &harness, vec![land(1)]);
    assert_eq!(started.len(), 1);
    assert_eq!((started[0].width, started[0].height), LANDSCAPE);
    stop_all(&engine);
}

#[test]
fn validation_failure_spawns_nothing_and_leaves_engine_idle() {
    let (engine, harness) = (engine(), Harness::new());
    let mut broken = land(3);
    broken.platform = StreamPlatform::Twitch;
    broken.stream_key = None; // E8
    let requests = vec![land(1), port(2), broken, port(4)];
    assert_eq!(start_err(&engine, &harness, requests), e8("t3"));
    assert_eq!(harness.spawn_count(), 0);
    assert_idle(&engine);
    // 続けて正しい要求が通る(セッション状態が汚れていない)
    assert_eq!(start(&engine, &harness, vec![land(1)]).len(), 1);
    stop_all(&engine);
}

#[test]
fn disabled_targets_are_validated_for_identity_but_not_started() {
    let (engine, harness) = (engine(), Harness::new());
    let mut disabled = port(2);
    disabled.enabled = false;
    disabled.url_base = None;
    disabled.stream_key = None;
    let started = start(&engine, &harness, vec![land(1), disabled]);
    assert_eq!(ids(&started), ["t1"]);
    assert_eq!(ids(&statuses(&engine)), ["t1"]);
    assert_eq!(harness.spawn_count(), 1);
    stop_all(&engine);
}

#[test]
fn set_stream_targets_persists_sanitized_definitions() {
    let (engine, harness) = (engine(), Harness::new());
    let definition = StreamTarget {
        id: "main".into(),
        platform: StreamPlatform::Youtube,
        name: "  Main\u{7} channel  ".into(),
        url_base: "rtmp://user:pw@a.rtmp.youtube.com/live2/SECRETKEY?x=1".into(),
        orientation: StreamOrientation::Landscape,
        enabled: true,
        video_bitrate_kbps: Some(5000),
    };
    let saved = engine.set_stream_targets(vec![definition]).expect("save");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].url_base, "rtmp://a.rtmp.youtube.com/live2");
    assert_eq!(saved[0].name, "Main channel");
    assert_eq!(engine.get_project().stream_targets, saved);

    // 配信中でも呼べ、稼働中のセッションには影響しない
    start(&engine, &harness, vec![land(1)]);
    let mut other = saved[0].clone();
    other.id = "other".into();
    let resaved = engine
        .set_stream_targets(vec![saved[0].clone(), other])
        .expect("save while live");
    assert_eq!(resaved.len(), 2);
    assert_eq!(engine.get_project().stream_targets, resaved);
    assert_eq!(ids(&statuses(&engine)), ["t1"]);
    assert!(status(&engine, "t1").live);
    stop_all(&engine);
}

#[test]
fn set_stream_targets_rejects_over_limit_and_duplicates() {
    let engine = engine();
    let def = |id: &str| StreamTarget {
        id: id.into(),
        platform: StreamPlatform::Custom,
        name: id.into(),
        url_base: String::new(),
        orientation: StreamOrientation::Landscape,
        enabled: true,
        video_bitrate_kbps: None,
    };

    let five: Vec<_> = ["a", "b", "c", "d", "e"].into_iter().map(def).collect();
    assert_eq!(engine.set_stream_targets(five).unwrap_err(), E3);
    assert_eq!(engine.set_stream_targets(vec![def("bad id")]).unwrap_err(), E4);
    assert_eq!(
        engine.set_stream_targets(vec![def("a"), def("a")]).unwrap_err(),
        e5("a")
    );
    let mut wrong_orientation = def("a");
    wrong_orientation.platform = StreamPlatform::Twitch;
    wrong_orientation.orientation = StreamOrientation::Portrait;
    assert_eq!(
        engine.set_stream_targets(vec![wrong_orientation]).unwrap_err(),
        e10("a", StreamPlatform::Twitch, StreamOrientation::Portrait)
    );
    for bad in [99, 200_001] {
        let mut low = def("a");
        low.video_bitrate_kbps = Some(bad);
        assert_eq!(engine.set_stream_targets(vec![low]).unwrap_err(), e11("a"), "{bad}");
    }
    // 拒否された呼び出しはプロジェクトを変えない
    assert!(engine.get_project().stream_targets.is_empty());
}

// ---------------------------------------------------------------------------
// 開始と排他
// ---------------------------------------------------------------------------

#[test]
fn starts_mixed_landscape_and_portrait_targets() {
    let (engine, harness) = (engine(), Harness::new());
    let started = start(&engine, &harness, vec![land(1), land(2), port(3), port(4)]);
    assert_eq!(ids(&started), ["t1", "t2", "t3", "t4"]);
    for status in &started {
        assert!(status.live, "{} must be live", status.id);
        assert_eq!(status.endpoint, "rtmp://127.0.0.1/live");
        assert!(status.last_error.is_none());
        let n: u32 = status.id[1..].parse().unwrap();
        assert_eq!(status.video_bitrate_kbps, key(n));
        let expected = if n <= 2 { LANDSCAPE } else { PORTRAIT };
        assert_eq!((status.width, status.height), expected, "{}", status.id);
    }
    let output = engine.get_output_stats();
    assert!(output.streaming.live);
    assert_eq!(ids(&output.stream_targets), ["t1", "t2", "t3", "t4"]);
    assert_eq!(harness.spawn_count(), 4);
    stop_all(&engine);
}

#[test]
fn per_target_bitrate_override_and_global_default_are_applied() {
    let (engine, harness) = (engine(), Harness::new());
    let mut overridden = land(1);
    overridden.video_bitrate_kbps = Some(2500);
    let mut default = port(2);
    default.video_bitrate_kbps = None;
    let started = start(&engine, &harness, vec![overridden, default]);

    let mut seen: Vec<(u32, u32, u32)> = lk(&harness.configs)
        .iter()
        .map(|config| (config.width, config.height, config.video_bitrate_kbps))
        .collect();
    seen.sort_unstable();
    assert_eq!(
        seen,
        [
            (PORTRAIT.0, PORTRAIT.1, GLOBAL_KBPS),
            (LANDSCAPE.0, LANDSCAPE.1, 2500)
        ]
    );
    assert_eq!(started[0].video_bitrate_kbps, 2500);
    assert_eq!(started[1].video_bitrate_kbps, GLOBAL_KBPS);
    stop_all(&engine);
}

#[test]
fn spawn_failure_of_one_target_does_not_block_the_others() {
    let (engine, harness) = (engine(), Harness::new());
    harness.plan(2, |plan| plan.spawn_error = Some("boom".into()));
    let started = start(&engine, &harness, vec![land(1), land(2), port(3)]);
    let by_id = |id: &str| started.iter().find(|status| status.id == id).unwrap();
    assert!(by_id("t1").live && by_id("t3").live);
    assert!(!by_id("t2").live);
    assert!(by_id("t2").last_error.is_some());
    // セッションにも失敗が残り、他は live
    assert!(!status(&engine, "t2").live);
    assert!(status(&engine, "t1").live);
    assert!(engine.get_output_stats().streaming.live);
    stop_all(&engine);
}

#[test]
fn all_targets_failing_to_spawn_returns_error_and_clears_session() {
    let (engine, harness) = (engine(), Harness::new());
    for n in [1, 2] {
        harness.plan(n, |plan| plan.spawn_error = Some("boom".into()));
    }
    let error = start_err(&engine, &harness, vec![land(1), port(2)]);
    assert!(error.starts_with(E14_PREFIX), "{error}");
    assert_idle(&engine);
    // Worker と flags が idle: 出力設定を変更できる
    let output = engine.get_project().output.clone();
    engine.update_output_config(output).expect("engine must be idle");
}

#[test]
fn rejects_second_multi_start_while_live() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1), port(2)]);
    let spawns = harness.spawn_count();
    assert_eq!(start_err(&engine, &harness, vec![land(3)]), E13);
    assert_eq!(harness.spawn_count(), spawns);
    // 既存セッションは無傷
    assert_eq!(ids(&statuses(&engine)), ["t1", "t2"]);
    assert!(status(&engine, "t1").live && status(&engine, "t2").live);
    assert_eq!(harness.probe(1).finish_calls.load(SeqCst), 0);
    stop_all(&engine);
}

#[test]
fn single_start_streaming_is_rejected_while_multi_is_live() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1)]);
    let spawner = harness.spawner();
    let error = engine
        .start_streaming_with(Some("rtmp://127.0.0.1/live/single".into()), &*spawner)
        .unwrap_err();
    assert_eq!(error, E13);
    assert_eq!(ids(&statuses(&engine)), ["t1"]);
    stop_all(&engine);
}

#[test]
fn multi_start_is_rejected_while_single_streaming_is_live() {
    let (engine, harness) = (engine(), Harness::new());
    let spawner = harness.spawner();
    engine
        .start_streaming_with(Some("rtmp://127.0.0.1/live/single".into()), &*spawner)
        .expect("single stream starts");
    assert!(engine.get_output_stats().streaming.live);
    assert_eq!(start_err(&engine, &harness, vec![land(1)]), E13);
    assert!(statuses(&engine).is_empty());
    assert!(engine.get_output_stats().streaming.live);
    stop_all(&engine);
}

#[test]
fn dead_session_can_be_replaced_by_a_new_start() {
    let (engine, harness) = (engine(), Harness::new());
    for n in [1, 2] {
        harness.plan(n, |plan| {
            plan.fail_on_write = Some(1);
            plan.write_error = "pipe closed".into();
        });
    }
    start(&engine, &harness, vec![land(1), port(2)]);
    wait_for("both targets die", || {
        let current = statuses(&engine);
        current.len() == 2 && current.iter().all(|status| !status.live)
    });
    // 失敗したターゲットは次の開始までセッションに残る
    assert!(statuses(&engine).iter().all(|status| status.last_error.is_some()));

    let restarted = start(&engine, &harness, vec![land(3), port(4)]);
    assert_eq!(ids(&restarted), ["t3", "t4"]);
    assert_eq!(ids(&statuses(&engine)), ["t3", "t4"]);
    assert!(statuses(&engine).iter().all(|status| status.live));
    stop_all(&engine);
}

#[test]
fn concurrent_starts_admit_exactly_one_session() {
    let (engine, harness) = (engine(), Harness::new());
    for n in [1, 2] {
        harness.plan(n, |plan| plan.spawn_delay = Duration::from_millis(30));
    }
    let spawner = harness.spawner();
    let barrier = Arc::new(Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let (engine, spawner, barrier) =
                (Arc::clone(&engine), Arc::clone(&spawner), Arc::clone(&barrier));
            thread::spawn(move || {
                barrier.wait();
                engine.start_multi_stream_with(vec![land(1), port(2)], &*spawner)
            })
        })
        .collect();
    let results = within("8 concurrent starts", move || {
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    for result in results.iter().filter_map(|result| result.as_ref().err()) {
        assert_eq!(result, E13);
    }
    // spawn は 1 セッション分(2 ターゲット)だけ
    assert_eq!(harness.spawn_count(), 2);
    assert_eq!(ids(&statuses(&engine)), ["t1", "t2"]);
    stop_all(&engine);
}

#[cfg(unix)]
#[test]
fn recording_keeps_output_config_size_while_multi_stream_is_live() {
    let (engine, harness) = (engine(), Harness::new());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recording.mp4");
    engine
        .start_recording(Some(path.clone()))
        .expect("recording needs a working ffmpeg");
    start(&engine, &harness, vec![land(1), port(2)]);

    wait_for("recording frames", || {
        engine.get_output_stats().recording.video_frames >= 3
    });
    wait_frames(&engine, "t1", 2);
    wait_frames(&engine, "t2", 2);

    engine.stop_streaming().expect("stop multi stream");
    engine.stop_recording().expect("stop recording");

    // マルチは 320x180 / 180x320、録画は output 設定どおり 160x90 (F4, X1)
    for (n, expected) in [(1, LANDSCAPE), (2, PORTRAIT)] {
        let frames = lk(&harness.probe(n).frames).clone();
        assert!(frames.iter().all(|&(w, h, _)| (w, h) == expected));
    }
    let probe = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0:s=x",
        ])
        .arg(&path)
        .output()
        .expect("ffprobe should be runnable");
    assert!(probe.status.success());
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "160x90");
}

// ---------------------------------------------------------------------------
// フレームと音声
// ---------------------------------------------------------------------------

#[test]
fn landscape_targets_receive_landscape_frames_and_portrait_targets_portrait_frames() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1), land(2), port(3), port(4)]);
    for id in ["t1", "t2", "t3", "t4"] {
        wait_frames(&engine, id, 3);
    }
    stop_all(&engine);
    for n in 1..=4 {
        let expected = if n <= 2 { LANDSCAPE } else { PORTRAIT };
        let frames = lk(&harness.probe(n).frames).clone();
        assert!(frames.len() >= 3, "t{n}");
        for (w, h, len) in frames {
            assert_eq!((w, h), expected, "t{n}");
            assert_eq!(len, (w * h * 4) as usize, "t{n} data length");
        }
    }
}

/// `StudioState::render_program_dual` は crate 内部型のため、ここでは公開 API から観測できる範囲
/// (各向きの寸法契約 = `dual_canvas` の寸法、描画が必要な向きだけが消費者を持つこと)を検証する。
#[test]
fn render_program_dual_matches_render_dual_dimensions() {
    let project_dual = |engine: &StudioEngine| {
        let dual = engine.get_project().dual_canvas.clone();
        (
            (dual.landscape.width, dual.landscape.height),
            (dual.portrait.width, dual.portrait.height),
        )
    };

    // 横と縦の両方
    let (engine, harness) = (engine(), Harness::new());
    let (landscape, portrait) = project_dual(&engine);
    start(&engine, &harness, vec![land(1), port(2)]);
    wait_frames(&engine, "t1", 2);
    wait_frames(&engine, "t2", 2);
    stop_all(&engine);
    assert!(lk(&harness.probe(1).frames).iter().all(|&(w, h, _)| (w, h) == landscape));
    assert!(lk(&harness.probe(2).frames).iter().all(|&(w, h, _)| (w, h) == portrait));

    // 縦だけ: 横サイズのフレームはどのエンコーダにも渡らない
    let (engine, harness) = (engine_for_portrait_only(), Harness::new());
    let (_, portrait) = project_dual(&engine);
    start(&engine, &harness, vec![port(1)]);
    wait_frames(&engine, "t1", 3);
    stop_all(&engine);
    assert!(lk(&harness.probe(1).frames).iter().all(|&(w, h, _)| (w, h) == portrait));
}

fn engine_for_portrait_only() -> Arc<StudioEngine> {
    engine()
}

#[test]
fn frame_dimensions_stay_fixed_when_dual_canvas_changes_mid_stream() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1), port(2)]);
    wait_frames(&engine, "t1", 2);
    wait_frames(&engine, "t2", 2);

    let mut dual = engine.get_project().dual_canvas.clone();
    (dual.landscape.width, dual.landscape.height) = (640, 360);
    (dual.portrait.width, dual.portrait.height) = (360, 640);
    engine.update_dual_canvas(dual);

    let before = [
        status(&engine, "t1").frames_written,
        status(&engine, "t2").frames_written,
    ];
    wait_frames(&engine, "t1", before[0] + 3);
    wait_frames(&engine, "t2", before[1] + 3);

    for id in ["t1", "t2"] {
        let current = status(&engine, id);
        assert!(current.live, "{id} must stay live");
        assert!(current.last_error.is_none(), "{id}: {:?}", current.last_error);
    }
    stop_all(&engine);
    assert!(lk(&harness.probe(1).frames).iter().all(|&(w, h, _)| (w, h) == LANDSCAPE));
    assert!(lk(&harness.probe(2).frames).iter().all(|&(w, h, _)| (w, h) == PORTRAIT));
}

#[test]
fn stream_bus_audio_is_delivered_to_every_live_target() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1), land(2), port(3)]);
    for id in ["t1", "t2", "t3"] {
        wait_frames(&engine, id, 4);
    }
    stop_all(&engine);

    let audio: Vec<Vec<Vec<usize>>> = (1..=3).map(|n| lk(&harness.probe(n).audio).clone()).collect();
    for (index, tracks) in audio.iter().enumerate() {
        assert!(tracks.len() >= 4, "t{}", index + 1);
        // 各 tick で音声トラックは stream バスの 1 本だけ
        assert!(tracks.iter().all(|tick| tick.len() == 1), "t{}", index + 1);
        assert!(tracks.iter().all(|tick| tick[0] > 0));
    }
    // 同じ tick で全ターゲットが同じ長さの音声を受ける
    let common = audio.iter().map(Vec::len).min().unwrap();
    for tick in 0..common {
        let lengths: Vec<usize> = audio.iter().map(|tracks| tracks[tick][0]).collect();
        assert!(lengths.windows(2).all(|pair| pair[0] == pair[1]), "tick {tick}: {lengths:?}");
    }
}

// ---------------------------------------------------------------------------
// 隔離とステータス
// ---------------------------------------------------------------------------

#[test]
fn write_failure_of_one_target_keeps_other_targets_live() {
    let (engine, harness) = (engine(), Harness::new());
    harness.plan(1, |plan| {
        plan.fail_on_write = Some(3);
        plan.write_error = "broken pipe".into();
    });
    start(&engine, &harness, vec![land(1), land(2), port(3)]);
    wait_for("t1 fails", || !status(&engine, "t1").live);

    let before = [
        status(&engine, "t2").frames_written,
        status(&engine, "t3").frames_written,
    ];
    wait_frames(&engine, "t2", before[0] + 2);
    wait_frames(&engine, "t3", before[1] + 2);
    assert!(status(&engine, "t2").live && status(&engine, "t3").live);
    assert!(status(&engine, "t1").last_error.is_some());
    assert!(engine.get_output_stats().streaming.live);
    stop_all(&engine);
}

#[test]
fn failed_target_reports_redacted_last_error_and_frozen_counters() {
    let (engine, harness) = (engine(), Harness::new());
    harness.plan(1, |plan| {
        plan.fail_on_write = Some(3);
        plan.write_error =
            "Connection to rtmp://127.0.0.1/live/KEY_t1 failed (key KEY_t1)".into();
    });
    start(&engine, &harness, vec![land(1), land(2)]);
    wait_for("t1 fails", || !status(&engine, "t1").live);

    let first = status(&engine, "t1");
    let error = first.last_error.clone().expect("last_error is set");
    assert!(!error.contains("KEY_t1"), "{error}");

    let sibling = status(&engine, "t2").frames_written;
    wait_frames(&engine, "t2", sibling + 2);
    let second = status(&engine, "t1");
    assert_eq!(second.frames_written, first.frames_written, "frames frozen");
    assert_eq!(second.dropped_frames, first.dropped_frames, "drops frozen");
    assert!(!second.live);
    // 失敗したターゲットもセッションに残る
    assert_eq!(ids(&statuses(&engine)), ["t1", "t2"]);
    stop_all(&engine);
}

#[test]
fn encoder_reported_drops_surface_in_target_status() {
    let (engine, harness) = (engine(), Harness::new());
    harness.plan(1, |plan| plan.reported_drops = 7);
    start(&engine, &harness, vec![land(1), land(2)]);
    wait_frames(&engine, "t1", 2);
    wait_frames(&engine, "t2", 2);
    // 同一スナップショット内で比較する
    let snapshot = statuses(&engine);
    let drops = |id: &str| snapshot.iter().find(|s| s.id == id).unwrap().dropped_frames;
    assert!(drops("t1") >= 7);
    assert!(
        drops("t1") >= drops("t2") + 7,
        "t1={} t2={}",
        drops("t1"),
        drops("t2")
    );
    stop_all(&engine);
}

#[test]
fn aggregate_streaming_stats_reflect_live_targets() {
    let (engine, harness) = (engine(), Harness::new());
    harness.plan(3, |plan| {
        plan.fail_on_write = Some(2);
        plan.write_error = "pipe closed".into();
    });
    harness.plan(1, |plan| plan.reported_drops = 5);
    start(&engine, &harness, vec![land(1), land(2), port(3)]);
    wait_for("t3 fails", || !status(&engine, "t3").live);
    wait_frames(&engine, "t1", 3);
    wait_frames(&engine, "t2", 3);

    let snapshot = engine.get_output_stats();
    let targets = &snapshot.stream_targets;
    assert_eq!(targets.len(), 3);
    assert!(snapshot.streaming.live, "any live target keeps streaming live");
    assert!(snapshot.streaming_error.is_none());
    assert_eq!(
        snapshot.streaming.video_frames,
        targets.iter().map(|t| t.frames_written).sum::<u64>()
    );
    assert_eq!(
        snapshot.streaming.dropped_frames,
        targets.iter().map(|t| t.dropped_frames).sum::<u64>()
    );
    let max_elapsed = targets.iter().map(|t| t.elapsed_ms).max().unwrap();
    assert!(
        snapshot.streaming.elapsed_ms.abs_diff(max_elapsed) <= 200,
        "elapsed {} vs max {}",
        snapshot.streaming.elapsed_ms,
        max_elapsed
    );
    stop_all(&engine);

    // 全滅したときだけ streamingError
    let (engine, harness) = (self::engine(), Harness::new());
    for n in [1, 2] {
        harness.plan(n, |plan| {
            plan.fail_on_write = Some(1);
            plan.write_error = "pipe closed".into();
        });
    }
    start(&engine, &harness, vec![land(1), port(2)]);
    wait_for("all targets fail", || {
        let current = statuses(&engine);
        current.len() == 2 && current.iter().all(|status| !status.live)
    });
    let snapshot = engine.get_output_stats();
    assert!(!snapshot.streaming.live);
    assert_eq!(snapshot.streaming_error.as_deref(), Some(ALL_FAILED));
    stop_all(&engine);
}

#[test]
fn output_status_omits_stream_targets_when_no_session() {
    let (engine, harness) = (engine(), Harness::new());
    let idle = serde_json::to_value(engine.get_output_stats()).unwrap();
    assert!(idle.get("streamTargets").is_none(), "{idle}");

    start(&engine, &harness, vec![land(1)]);
    wait_frames(&engine, "t1", 1);
    let live = serde_json::to_value(engine.get_output_stats()).unwrap();
    let targets = live["streamTargets"].as_array().expect("camelCase key");
    assert_eq!(targets.len(), 1);
    let element = targets[0].as_object().unwrap();
    for field in [
        "id",
        "name",
        "platform",
        "orientation",
        "endpoint",
        "width",
        "height",
        "video_bitrate_kbps",
        "live",
        "frames_written",
        "dropped_frames",
        "elapsed_ms",
        "last_error",
    ] {
        assert!(element.contains_key(field), "missing snake_case field {field}");
    }
    assert!(!element.contains_key("framesWritten"));
    stop_all(&engine);
    let stopped = serde_json::to_value(engine.get_output_stats()).unwrap();
    assert!(stopped.get("streamTargets").is_none());
}

#[test]
fn project_changes_are_refused_while_multi_stream_is_live() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1)]);
    let output = engine.get_project().output.clone();
    let error = engine.update_output_config(output.clone()).unwrap_err();
    assert!(error.contains("Stop recording, streaming"), "{error}");
    stop_all(&engine);
    engine.update_output_config(output).expect("allowed once idle");
}

// ---------------------------------------------------------------------------
// 停止
// ---------------------------------------------------------------------------

#[test]
fn stop_stream_target_stops_only_that_target() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1), port(2)]);
    wait_frames(&engine, "t1", 2);
    wait_frames(&engine, "t2", 2);

    let stopped = engine.stop_stream_target("t1").expect("stop t1");
    assert_eq!(stopped.id, "t1");
    assert!(!stopped.live);
    assert_eq!(harness.probe(1).finish_calls.load(SeqCst), 1);
    assert_eq!(ids(&statuses(&engine)), ["t2"]);

    let frames = status(&engine, "t2").frames_written;
    wait_frames(&engine, "t2", frames + 2);
    assert!(status(&engine, "t2").live);
    assert_eq!(harness.probe(2).finish_calls.load(SeqCst), 0);
    stop_all(&engine);
}

#[test]
fn stop_stream_target_rejects_unknown_id() {
    let (engine, harness) = (engine(), Harness::new());
    assert_eq!(engine.stop_stream_target("nope").unwrap_err(), e15("nope"));
    start(&engine, &harness, vec![land(1), port(2)]);
    assert_eq!(engine.stop_stream_target("nope").unwrap_err(), e15("nope"));
    engine.stop_stream_target("t1").expect("first stop");
    // 停止済み id の再指定も不明扱い
    assert_eq!(engine.stop_stream_target("t1").unwrap_err(), e15("t1"));
    assert_eq!(harness.probe(1).finish_calls.load(SeqCst), 1);
    stop_all(&engine);
}

#[test]
fn stopping_the_last_target_returns_engine_to_idle() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1)]);
    wait_frames(&engine, "t1", 1);
    engine.stop_stream_target("t1").expect("stop last target");
    assert_idle(&engine);
    let output = engine.get_project().output.clone();
    engine
        .update_output_config(output)
        .expect("engine is idle after the last target stops");
}

#[test]
fn stop_streaming_stops_all_targets_and_clears_session() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1), land(2), port(3)]);
    for id in ["t1", "t2", "t3"] {
        wait_frames(&engine, id, 2);
    }
    let stats = engine.stop_streaming().expect("stop all");
    assert!(stats.video_frames > 0, "aggregate stats are returned");
    for n in 1..=3 {
        assert_eq!(harness.probe(n).finish_calls.load(SeqCst), 1, "t{n}");
    }
    assert_idle(&engine);
}

#[test]
fn stop_streaming_finishes_targets_in_parallel() {
    let (engine, harness) = (engine(), Harness::new());
    for n in 1..=4 {
        harness.plan(n, |plan| plan.finish_delay = Duration::from_millis(400));
    }
    start(&engine, &harness, vec![land(1), land(2), port(3), port(4)]);
    for id in ["t1", "t2", "t3", "t4"] {
        wait_frames(&engine, id, 1);
    }
    let started = Instant::now();
    engine.stop_streaming().expect("stop all");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(1200),
        "finish ran serially: {elapsed:?}"
    );
    for n in 1..=4 {
        assert_eq!(harness.probe(n).finish_calls.load(SeqCst), 1);
    }
}

#[test]
fn slow_finish_does_not_block_status_or_sibling_frames() {
    let (engine, harness) = (engine(), Harness::new());
    let gate = Gate::closed();
    harness.plan(1, |plan| plan.finish_gate = Some(Arc::clone(&gate)));
    start(&engine, &harness, vec![land(1), land(2)]);
    wait_frames(&engine, "t2", 2);

    let stopper = {
        let engine = Arc::clone(&engine);
        thread::spawn(move || engine.stop_stream_target("t1"))
    };
    wait_for("t1 finish is in flight", || {
        harness.probe(1).finish_calls.load(SeqCst) == 1
    });

    let read = {
        let engine = Arc::clone(&engine);
        move || {
            let engine = Arc::clone(&engine);
            within("get_output_stats while finish is blocked", move || {
                engine.get_output_stats()
            })
        }
    };
    let baseline = read()
        .stream_targets
        .iter()
        .find(|s| s.id == "t2")
        .map_or(0, |s| s.frames_written);
    wait_for("sibling frames keep growing during slow finish", || {
        read()
            .stream_targets
            .iter()
            .any(|s| s.id == "t2" && s.frames_written >= baseline + 2)
    });

    gate.release();
    let result = within("stop_stream_target", move || stopper.join().unwrap());
    assert!(result.is_ok());
    assert_eq!(harness.probe(1).finish_calls.load(SeqCst), 1);
    stop_all(&engine);
}

#[test]
fn concurrent_stop_all_and_stop_target_finish_each_encoder_exactly_once() {
    let (engine, harness) = (engine(), Harness::new());
    for n in 1..=3 {
        harness.plan(n, |plan| plan.finish_delay = Duration::from_millis(200));
    }
    start(&engine, &harness, vec![land(1), land(2), port(3)]);
    for id in ["t1", "t2", "t3"] {
        wait_frames(&engine, id, 1);
    }
    let barrier = Arc::new(Barrier::new(2));
    let all = {
        let (engine, barrier) = (Arc::clone(&engine), Arc::clone(&barrier));
        thread::spawn(move || {
            barrier.wait();
            engine.stop_streaming()
        })
    };
    let one = {
        let (engine, barrier) = (Arc::clone(&engine), Arc::clone(&barrier));
        thread::spawn(move || {
            barrier.wait();
            engine.stop_stream_target("t1")
        })
    };
    let (all, one) = within("concurrent stop", move || {
        (all.join().unwrap(), one.join().unwrap())
    });
    assert!(all.is_ok(), "{all:?}");
    match one {
        Ok(status) => assert_eq!(status.id, "t1"),
        Err(error) => assert_eq!(error, e15("t1")),
    }
    for n in 1..=3 {
        assert_eq!(harness.probe(n).finish_calls.load(SeqCst), 1, "t{n}");
    }
    assert_idle(&engine);
}

#[test]
fn dropping_engine_finishes_live_targets() {
    let (engine, harness) = (engine(), Harness::new());
    start(&engine, &harness, vec![land(1), port(2)]);
    wait_frames(&engine, "t1", 1);
    wait_frames(&engine, "t2", 1);
    drop(engine);
    for n in 1..=2 {
        assert_eq!(harness.probe(n).finish_calls.load(SeqCst), 1, "t{n}");
    }
}

// ---------------------------------------------------------------------------
// 秘密保護
// ---------------------------------------------------------------------------

#[test]
fn status_errors_and_endpoints_never_contain_stream_keys() {
    let (engine, harness) = (engine(), Harness::new());
    harness.plan(1, |plan| {
        plan.fail_on_write = Some(2);
        plan.write_error =
            "Connection to rtmp://127.0.0.1/live/KEY_t1 failed (KEY_t1) tail=KEY_t1?sign=SIGN_t1".into();
    });
    harness.plan(2, |plan| {
        plan.fail_on_write = Some(2);
        plan.write_error =
            "srt://relay.example:9000?streamid=SID_SECRET&passphrase=PASS_SECRET refused PASS_SECRET"
                .into();
    });
    let mut srt = port(2);
    srt.url_base = None;
    srt.stream_key = None;
    srt.url = Some("srt://relay.example:9000?streamid=SID_SECRET&passphrase=PASS_SECRET".into());
    start(&engine, &harness, vec![land(1), srt]);
    wait_for("both fail", || {
        let current = statuses(&engine);
        current.len() == 2 && current.iter().all(|status| !status.live)
    });

    let output = engine.get_output_stats();
    let rendered = serde_json::to_string(&output).unwrap();
    let targets = serde_json::to_string(&output.stream_targets).unwrap();
    for secret in ["KEY_t1", "SIGN_t1", "SID_SECRET", "PASS_SECRET", "streamid=", "passphrase="] {
        assert!(!rendered.contains(secret), "{secret} leaked: {rendered}");
        assert!(!targets.contains(secret), "{secret} leaked: {targets}");
    }
    assert_eq!(status(&engine, "t2").endpoint, "srt://relay.example:9000");
    assert_eq!(status(&engine, "t1").endpoint, "rtmp://127.0.0.1/live");
    stop_all(&engine);
}

#[test]
fn start_errors_never_contain_stream_keys() {
    let (engine, harness) = (engine(), Harness::new());

    // E9: 不正 URL の本文を返さない
    let mut invalid = land(1);
    invalid.url_base = None;
    invalid.stream_key = None;
    invalid.url = Some("rtmp://user:pw@host.example:0/app/KEYSECRET?token=TOK".into());
    let error = start_err(&engine, &harness, vec![invalid]);
    assert_eq!(error, e9("t1"));
    for secret in ["KEYSECRET", "TOK", "user:pw", "host.example"] {
        assert!(!error.contains(secret), "{error}");
    }

    // E14: 全件 spawn 失敗でも理由は redact 済み
    for n in [1, 2] {
        harness.plan(n, |plan| {
            plan.spawn_error = Some(format!(
                "rtmp://127.0.0.1/live/KEY_t{n}?sign=SPAWNSIGN refused (KEY_t{n})"
            ));
        });
    }
    let error = start_err(&engine, &harness, vec![land(1), port(2)]);
    assert!(error.starts_with(E14_PREFIX), "{error}");
    for secret in ["KEY_t1", "KEY_t2", "SPAWNSIGN", "sign="] {
        assert!(!error.contains(secret), "{error}");
    }

    // 一部だけ spawn 失敗: ステータスの last_error も redact 済み
    harness.plan(3, |plan| {
        plan.spawn_error = Some("rtmp://127.0.0.1/live/KEY_t3?sign=SPAWNSIGN".into());
    });
    let started = start(&engine, &harness, vec![land(3), land(4)]);
    let failed = started.iter().find(|status| status.id == "t3").unwrap();
    assert!(!failed.live);
    let reason = failed.last_error.clone().expect("last_error");
    assert!(!reason.contains("KEY_t3") && !reason.contains("SPAWNSIGN"), "{reason}");
    stop_all(&engine);
}

#[test]
fn request_debug_output_redacts_secrets() {
    let request = StreamTargetRequest {
        id: "t1".into(),
        platform: StreamPlatform::Custom,
        name: "n".into(),
        orientation: StreamOrientation::Landscape,
        enabled: true,
        url_base: Some("rtmp://h/app/BASETAIL".into()),
        stream_key: Some("DEBUGKEY123".into()),
        url: Some("rtmp://h/app/TAILSECRET?x=USERQUERY".into()),
        video_bitrate_kbps: None,
    };
    let debug = format!("{request:?}");
    for secret in ["DEBUGKEY123", "TAILSECRET", "BASETAIL", "USERQUERY"] {
        assert!(!debug.contains(secret), "{secret} leaked: {debug}");
    }
    assert!(debug.contains("***"), "{debug}");
    assert!(debug.contains("rtmp://h/app"), "{debug}");
}

#[test]
fn project_json_never_contains_stream_keys_after_multi_stream() {
    let (engine, harness) = (engine(), Harness::new());
    engine
        .set_stream_targets(vec![StreamTarget {
            id: "t1".into(),
            platform: StreamPlatform::Custom,
            name: "Main".into(),
            url_base: "rtmp://127.0.0.1/live".into(),
            orientation: StreamOrientation::Landscape,
            enabled: true,
            video_bitrate_kbps: None,
        }])
        .expect("save definitions");

    let mut request = land(1);
    request.stream_key = Some("PROJSECRET_KEY_9".into());
    let mut with_url = port(2);
    with_url.url_base = None;
    with_url.stream_key = None;
    with_url.url = Some("srt://relay.example:9000?passphrase=PROJSECRET_PASS_9".into());
    start(&engine, &harness, vec![request, with_url]);
    wait_frames(&engine, "t1", 1);
    engine.stop_streaming().expect("stop");

    let json = engine.get_project().to_json().unwrap();
    assert!(json.contains("stream_targets"), "definitions are persisted");
    assert!(!json.contains("PROJSECRET"), "{json}");
    let exported = engine.export_project_json().unwrap();
    assert!(!exported.contains("PROJSECRET"));
}
