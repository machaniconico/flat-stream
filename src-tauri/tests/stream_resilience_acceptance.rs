//! E2 配信安定化: Multi-RTMP 独立自動再接続の受け入れテスト(R01〜R40、仕様書のみに基づく)。
//!
//! 偽 `StreamEncoder` と手動 `ReconnectClock` を `start_multi_stream_resilient` に注入して決定的に検証する。
//! 実時間では再 spawn しない(I-7)ので、期限はクロックを進めて到達させる。
//! 書き込み失敗はテスト側のフラグで任意のタイミングに起こす。
//! ターゲット `t{n}` は映像ビットレート `1000 + n` で識別する。

use flat_core::{StreamOrientation, StreamPlatform};
use flat_output::{FfmpegConfig, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use flat_studio::engine::StudioEngine;
use flat_studio::multistream::{
    ReconnectClock, ReconnectPolicy, StreamEncoder, StreamResilience, StreamSpawner,
    SystemReconnectClock,
};
use flat_studio::{StreamTargetRequest, StreamTargetStatus};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, Barrier, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

const E13: &str = "Output is already running";
const E14_PREFIX: &str = "No stream target could be started";
const ALL_FAILED: &str = "All stream targets failed";
const HOUR_MS: u64 = 3_600_000;

fn e15(id: &str) -> String {
    format!("Unknown stream target '{id}'")
}

// ---------------------------------------------------------------------------
// 偽エンコーダとハーネス
// ---------------------------------------------------------------------------

fn lk<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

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

type Flag = Arc<AtomicBool>;

#[derive(Clone, Default)]
struct Plan {
    spawn_error: Option<String>,
    spawn_panic: Option<String>,
    spawn_delay: Duration,
    spawn_gate: Option<Arc<Gate>>,
    /// true になると以後の write が失敗する
    fail_when: Option<Flag>,
    write_error: String,
    reported_drops: u64,
    finish_gate: Option<Arc<Gate>>,
}

#[derive(Default)]
struct Probe {
    attempts: AtomicU64,
    frames: Mutex<Vec<(u32, u32, usize)>>,
    audio: Mutex<Vec<Vec<usize>>>,
    finish_calls: AtomicUsize,
}

impl Probe {
    fn frame_count(&self) -> usize {
        lk(&self.frames).len()
    }
    fn finishes(&self) -> usize {
        self.finish_calls.load(SeqCst)
    }
}

struct Fake {
    plan: Plan,
    probe: Arc<Probe>,
}

impl StreamEncoder for Fake {
    fn write(&mut self, frame: &Frame, audio: &[&[f32]]) -> Result<(), OutputError> {
        self.probe.attempts.fetch_add(1, SeqCst);
        if self.plan.fail_when.as_ref().is_some_and(|flag| flag.load(SeqCst)) {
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
        let mut stats = self.stats();
        stats.live = false;
        Ok(stats)
    }
}

#[derive(Default)]
struct Harness {
    /// ターゲットごとの既定プラン(全世代)
    plans: Mutex<HashMap<u32, Plan>>,
    /// (ターゲット, 世代)ごとのプラン。既定より優先する。世代 0 が初回 spawn
    gen_plans: Mutex<HashMap<(u32, usize), Plan>>,
    gens: Mutex<HashMap<u32, usize>>,
    probes: Mutex<HashMap<u32, Vec<Arc<Probe>>>>,
    configs: Mutex<Vec<FfmpegConfig>>,
    urls: Mutex<Vec<(u32, String)>>,
    spawns: AtomicUsize,
}

impl Harness {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn plan(&self, n: u32, edit: impl FnOnce(&mut Plan)) {
        edit(lk(&self.plans).entry(key(n)).or_default());
    }

    fn plan_gen(&self, n: u32, generation: usize, edit: impl FnOnce(&mut Plan)) {
        edit(lk(&self.gen_plans).entry((key(n), generation)).or_default());
    }

    /// 世代 `generation` の write を、返したフラグが立った時点から失敗させる
    fn flaky(&self, n: u32, generation: usize) -> Flag {
        let flag: Flag = Arc::default();
        let shared = Arc::clone(&flag);
        self.plan_gen(n, generation, |plan| {
            plan.fail_when = Some(shared);
            plan.write_error = "pipe closed".into();
        });
        flag
    }

    /// 世代 1 以降の再 spawn をすべて失敗させる
    fn doom(&self, n: u32) {
        for generation in 1..=8 {
            self.plan_gen(n, generation, |plan| plan.spawn_error = Some("relay down".into()));
        }
    }

    fn plan_of(&self, k: u32, generation: usize) -> Plan {
        lk(&self.gen_plans)
            .get(&(k, generation))
            .cloned()
            .or_else(|| lk(&self.plans).get(&k).cloned())
            .unwrap_or_default()
    }

    fn spawner(self: &Arc<Self>) -> Arc<StreamSpawner> {
        let harness = Arc::clone(self);
        Arc::new(move |config: &FfmpegConfig, url: &StreamUrl| {
            let k = config.video_bitrate_kbps;
            let generation = {
                let mut gens = lk(&harness.gens);
                let slot = gens.entry(k).or_insert(0);
                *slot += 1;
                *slot - 1
            };
            harness.spawns.fetch_add(1, SeqCst);
            lk(&harness.configs).push(config.clone());
            lk(&harness.urls).push((k - 1000, url.as_str().to_string()));
            let plan = harness.plan_of(k, generation);
            if let Some(gate) = &plan.spawn_gate {
                gate.wait();
            }
            thread::sleep(plan.spawn_delay);
            if let Some(message) = &plan.spawn_panic {
                panic!("{message}");
            }
            if let Some(reason) = &plan.spawn_error {
                return Err(OutputError::InvalidRtmpUrl(reason.clone()));
            }
            let probe = Arc::new(Probe::default());
            lk(&harness.probes)
                .entry(k)
                .or_default()
                .push(Arc::clone(&probe));
            Ok(Box::new(Fake { plan, probe }) as Box<dyn StreamEncoder>)
        })
    }

    fn probe_gen(&self, n: u32, generation: usize) -> Arc<Probe> {
        lk(&self.probes)
            .get(&key(n))
            .and_then(|list| list.get(generation))
            .cloned()
            .unwrap_or_else(|| panic!("t{n} generation {generation} was never created"))
    }

    fn all_probes(&self) -> Vec<Arc<Probe>> {
        lk(&self.probes).values().flatten().cloned().collect()
    }

    fn spawn_count(&self) -> usize {
        self.spawns.load(SeqCst)
    }

    fn spawns_of(&self, n: u32) -> usize {
        lk(&self.gens).get(&key(n)).copied().unwrap_or(0)
    }
}

#[derive(Default)]
struct ManualClock(AtomicU64);

impl ReconnectClock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(SeqCst)
    }
}

// ---------------------------------------------------------------------------
// ヘルパー
// ---------------------------------------------------------------------------

const GLOBAL_KBPS: u32 = 3000;
const LANDSCAPE: (u32, u32) = (320, 180);
const PORTRAIT: (u32, u32) = (180, 320);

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

fn within<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(work());
    });
    rx.recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("{what} did not finish within 5s (deadlock?)"))
}

fn settle() {
    thread::sleep(Duration::from_millis(200));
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

/// 再接続せずに終端した状態(R06/R07/R08)
fn assert_dead(status: &StreamTargetStatus) {
    assert!(!status.live, "{}", status.id);
    assert!(!status.reconnecting, "{}", status.id);
    assert_eq!(status.reconnect_attempts, 0, "{}", status.id);
    assert_eq!(status.next_retry_in_ms, None, "{}", status.id);
    assert!(status.last_error.is_some(), "{}", status.id);
}

struct Rig {
    engine: Arc<StudioEngine>,
    h: Arc<Harness>,
    clock: Arc<ManualClock>,
    /// 観測した `OutputStatus` の JSON(秘密の漏洩検査用)
    samples: Mutex<Vec<String>>,
}

impl Rig {
    fn new() -> Self {
        Self {
            engine: engine(),
            h: Harness::new(),
            clock: Arc::default(),
            samples: Mutex::default(),
        }
    }

    fn res(&self, policy: ReconnectPolicy) -> StreamResilience {
        StreamResilience::new(policy, self.clock.clone())
    }

    fn start_with(
        &self,
        resilience: StreamResilience,
        requests: Vec<StreamTargetRequest>,
    ) -> Result<Vec<StreamTargetStatus>, String> {
        self.engine
            .start_multi_stream_resilient(requests, self.h.spawner(), resilience)
    }

    fn start(&self, requests: Vec<StreamTargetRequest>) -> Vec<StreamTargetStatus> {
        self.start_with(self.res(ReconnectPolicy::default()), requests)
            .expect("multi stream must start")
    }

    fn start_err(&self, requests: Vec<StreamTargetRequest>) -> String {
        self.start_with(self.res(ReconnectPolicy::default()), requests)
            .expect_err("start must be rejected")
    }

    fn legacy_start(&self, requests: Vec<StreamTargetRequest>) -> Vec<StreamTargetStatus> {
        let spawner = self.h.spawner();
        self.engine
            .start_multi_stream_with(requests, &*spawner)
            .expect("legacy multi stream must start")
    }

    fn adv(&self, ms: u64) {
        self.clock.0.fetch_add(ms, SeqCst);
    }

    fn record(&self, json: String) {
        lk(&self.samples).push(json);
    }

    fn snap(&self) -> Vec<StreamTargetStatus> {
        let output = self.engine.get_output_stats();
        self.record(serde_json::to_string(&output).unwrap());
        output.stream_targets
    }

    fn st(&self, id: &str) -> StreamTargetStatus {
        self.snap()
            .into_iter()
            .find(|status| status.id == id)
            .unwrap_or_else(|| panic!("no status for {id}"))
    }

    fn wait_st(
        &self,
        id: &str,
        what: &str,
        pred: impl Fn(&StreamTargetStatus) -> bool,
    ) -> StreamTargetStatus {
        let mut hit = None;
        wait_for(&format!("{id}: {what}"), || {
            match self.snap().into_iter().find(|status| status.id == id) {
                Some(status) if pred(&status) => {
                    hit = Some(status);
                    true
                }
                _ => false,
            }
        });
        hit.unwrap()
    }

    fn wait_frames(&self, id: &str, at_least: u64) {
        self.wait_st(id, "frames", |s| s.frames_written >= at_least);
    }

    fn progress(&self, id: &str, frames: u64) {
        let base = self.st(id).frames_written;
        self.wait_frames(id, base + frames);
    }

    fn wait_reconnecting(&self, id: &str) -> StreamTargetStatus {
        self.wait_st(id, "reconnecting", |s| s.reconnecting)
    }

    fn wait_live(&self, id: &str) -> StreamTargetStatus {
        self.wait_st(id, "live again", |s| s.live && !s.reconnecting)
    }

    fn trip(&self, id: &str, flag: &Flag) -> StreamTargetStatus {
        flag.store(true, SeqCst);
        self.wait_reconnecting(id)
    }

    fn assert_no_secrets(&self, secrets: &[&str]) {
        for sample in lk(&self.samples).iter() {
            for secret in secrets {
                assert!(!sample.contains(secret), "{secret} leaked: {sample}");
            }
        }
    }
}

/// 全 `ids` を指数バックオフで使い切らせ、各ラウンドの待ち時間を返す。
/// 事前に `doom` で再 spawn を失敗させ、書き込みを失敗させておくこと。
fn drive_all(rig: &Rig, ids: &[&str]) -> Vec<u64> {
    let mut delays = Vec::new();
    for round in 1..=5u32 {
        let mut delay = 0;
        for id in ids {
            let status = rig.wait_st(id, "scheduled retry", |s| {
                s.reconnecting
                    && s.reconnect_attempts == round
                    && s.next_retry_in_ms.is_some_and(|ms| ms > 0)
            });
            delay = status.next_retry_in_ms.unwrap();
        }
        delays.push(delay);
        rig.adv(delay);
    }
    for id in ids {
        rig.wait_st(id, "exhausted", |s| !s.reconnecting && !s.live);
    }
    delays
}

fn trio(rig: &Rig, id: &str) -> (u64, u64, u64) {
    let status = rig.st(id);
    (status.frames_written, status.dropped_frames, status.elapsed_ms)
}

// ---------------------------------------------------------------------------
// A. ポリシー・型
// ---------------------------------------------------------------------------

#[test]
fn default_policy_backoff_is_1_2_4_8_16_seconds_then_none() {
    let policy = ReconnectPolicy::default();
    assert!(policy.enabled);
    let delays: Vec<_> = (1..=5).map(|attempt| policy.delay_ms(attempt)).collect();
    assert_eq!(
        delays,
        [Some(1000), Some(2000), Some(4000), Some(8000), Some(16000)]
    );
    assert_eq!(policy.delay_ms(0), None);
    assert_eq!(policy.delay_ms(6), None);
}

#[test]
fn delay_caps_at_max_delay_and_never_overflows() {
    let huge_initial = ReconnectPolicy {
        enabled: true,
        initial_delay_ms: u64::MAX,
        max_delay_ms: 5000,
        max_attempts: u32::MAX,
        stable_after_ms: 1,
    };
    for attempt in [1, 2, 63, 64, 65, 1000, u32::MAX] {
        assert_eq!(huge_initial.delay_ms(attempt), Some(5000), "attempt {attempt}");
    }
    let huge_attempts = ReconnectPolicy {
        initial_delay_ms: 1,
        max_delay_ms: u64::MAX,
        ..huge_initial
    };
    assert_eq!(huge_attempts.delay_ms(u32::MAX), Some(u64::MAX));
    assert_eq!(huge_attempts.delay_ms(1), Some(1));
    let inverted = ReconnectPolicy {
        initial_delay_ms: 10_000,
        max_delay_ms: 500,
        ..huge_initial
    };
    assert_eq!(inverted.delay_ms(1), Some(500));
    assert_eq!(inverted.delay_ms(3), Some(500));
}

#[test]
fn disabled_or_zero_attempt_policy_yields_no_delay() {
    let disabled = ReconnectPolicy::disabled();
    let default = ReconnectPolicy::default();
    assert!(!disabled.enabled);
    assert_eq!(
        (
            disabled.initial_delay_ms,
            disabled.max_delay_ms,
            disabled.max_attempts,
            disabled.stable_after_ms
        ),
        (
            default.initial_delay_ms,
            default.max_delay_ms,
            default.max_attempts,
            default.stable_after_ms
        )
    );
    let zero = ReconnectPolicy {
        max_attempts: 0,
        ..default
    };
    for attempt in [0, 1, 2, 5, 6, u32::MAX] {
        assert_eq!(disabled.delay_ms(attempt), None, "disabled {attempt}");
        assert_eq!(zero.delay_ms(attempt), None, "zero {attempt}");
    }
}

#[test]
fn status_serializes_reconnect_fields_as_snake_case_with_defaults() {
    let rig = Rig::new();
    let started = rig.start(vec![land(1)]);
    rig.wait_frames("t1", 1);
    let value = serde_json::to_value(&started[0]).unwrap();
    let object = value.as_object().unwrap();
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
        "reconnecting",
        "reconnect_attempts",
        "next_retry_in_ms",
    ] {
        assert!(object.contains_key(field), "missing {field}: {value}");
    }
    assert_eq!(object["reconnecting"], serde_json::json!(false));
    assert_eq!(object["reconnect_attempts"], serde_json::json!(0));
    assert!(object["next_retry_in_ms"].is_null());
    assert!(!object.contains_key("reconnectAttempts"));
    assert!(!object.contains_key("nextRetryInMs"));
    stop_all(&rig.engine);
}

#[test]
fn resilience_types_are_send_sync_and_clock_is_object_safe() {
    fn assert_traits<T: Send + Sync + Clone>() {}
    assert_traits::<StreamResilience>();
    let manual: Arc<dyn ReconnectClock> = Arc::new(ManualClock::default());
    let custom = StreamResilience::new(ReconnectPolicy::disabled(), manual);
    assert!(!custom.policy.enabled);
    assert!(!StreamResilience::disabled().policy.enabled);
    let default = StreamResilience::default();
    assert!(default.policy.enabled);
    assert_eq!(default.policy, ReconnectPolicy::default());
    let system: Arc<dyn ReconnectClock> = Arc::new(SystemReconnectClock::new());
    let first = system.now_ms();
    assert!(system.now_ms() >= first);
}

// ---------------------------------------------------------------------------
// B. 後方互換
// ---------------------------------------------------------------------------

#[test]
fn legacy_seam_never_reconnects_after_write_failure() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.legacy_start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    flag.store(true, SeqCst);
    rig.wait_st("t1", "dead", |s| !s.live);
    rig.adv(HOUR_MS);
    rig.progress("t2", 5);
    assert_eq!(rig.h.spawn_count(), 2);
    assert_dead(&rig.st("t1"));
    stop_all(&rig.engine);
}

#[test]
fn disabled_resilience_behaves_like_legacy_seam() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start_with(StreamResilience::disabled(), vec![land(1), land(2)])
        .expect("start");
    rig.wait_frames("t1", 1);
    flag.store(true, SeqCst);
    rig.wait_st("t1", "dead", |s| !s.live);
    rig.adv(HOUR_MS);
    rig.progress("t2", 5);
    assert_eq!(rig.h.spawn_count(), 2);
    assert_dead(&rig.st("t1"));
    stop_all(&rig.engine);
}

#[test]
fn initial_spawn_failure_is_terminal_and_not_retried() {
    let rig = Rig::new();
    rig.h.plan(2, |plan| plan.spawn_error = Some("boom".into()));
    let started = rig.start(vec![land(1), land(2)]);
    let failed = started.iter().find(|s| s.id == "t2").unwrap();
    assert_dead(failed);
    assert!(started.iter().find(|s| s.id == "t1").unwrap().live);
    rig.adv(HOUR_MS);
    rig.progress("t1", 5);
    assert_eq!(rig.h.spawn_count(), 2);
    assert_dead(&rig.st("t2"));
    stop_all(&rig.engine);
}

#[test]
fn all_initial_spawn_failures_still_return_e14_and_clear_session() {
    let rig = Rig::new();
    for n in [1, 2] {
        rig.h.plan(n, |plan| plan.spawn_error = Some("boom".into()));
    }
    let error = rig.start_err(vec![land(1), port(2)]);
    assert!(error.starts_with(E14_PREFIX), "{error}");
    assert_idle(&rig.engine);
    rig.adv(HOUR_MS);
    settle();
    assert_eq!(rig.h.spawn_count(), 2);
    assert_idle(&rig.engine);
}

// ---------------------------------------------------------------------------
// C. 再接続の基本
// ---------------------------------------------------------------------------

#[test]
fn write_failure_enters_reconnecting_with_first_backoff() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    let status = rig.wait_st("t1", "first backoff", |s| s.next_retry_in_ms == Some(1000));
    assert!(!status.live);
    assert!(status.reconnecting);
    assert_eq!(status.reconnect_attempts, 1);
    assert!(status.last_error.is_some());
    assert_eq!(rig.h.spawn_count(), 1);
    stop_all(&rig.engine);
}

#[test]
fn next_retry_in_ms_counts_down_with_injected_clock() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1)]);
    rig.trip("t1", &flag);
    rig.adv(400);
    let status = rig.wait_st("t1", "600ms left", |s| s.next_retry_in_ms == Some(600));
    assert!(status.reconnecting);
    stop_all(&rig.engine);
}

#[test]
fn no_respawn_before_deadline_regardless_of_real_time() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    rig.adv(999);
    rig.progress("t2", 5);
    assert_eq!(rig.h.spawn_count(), 2);
    let status = rig.st("t1");
    assert!(status.reconnecting && !status.live);
    stop_all(&rig.engine);
}

#[test]
fn respawn_happens_once_deadline_is_reached() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1)]);
    rig.trip("t1", &flag);
    rig.adv(999);
    rig.adv(1);
    let status = rig.wait_live("t1");
    assert_eq!(rig.h.spawn_count(), 2);
    assert!(status.live && !status.reconnecting);
    assert_eq!(status.next_retry_in_ms, None);
    assert_eq!(status.last_error, None);
    stop_all(&rig.engine);
}

#[test]
fn respawn_reuses_identical_config_and_url() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1)]);
    rig.trip("t1", &flag);
    rig.adv(1000);
    rig.wait_live("t1");
    let configs = lk(&rig.h.configs).clone();
    assert_eq!(configs.len(), 2);
    let (first, second) = (&configs[0], &configs[1]);
    assert_eq!(
        (first.width, first.height, first.video_bitrate_kbps),
        (second.width, second.height, second.video_bitrate_kbps)
    );
    let urls = lk(&rig.h.urls).clone();
    assert_eq!(urls.len(), 2);
    assert!(!urls[0].1.is_empty());
    assert_eq!(urls[0], urls[1]);
    stop_all(&rig.engine);
}

#[test]
fn reconnected_target_receives_frames_of_its_own_orientation() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![port(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    rig.adv(1000);
    rig.wait_live("t1");
    wait_for("new encoder receives frames", || {
        rig.h.probe_gen(1, 1).frame_count() >= 2
    });
    stop_all(&rig.engine);
    let renewed = rig.h.probe_gen(1, 1);
    assert!(lk(&renewed.frames)
        .iter()
        .all(|&(w, h, len)| (w, h) == PORTRAIT && len == (w * h * 4) as usize));
    let audio = lk(&renewed.audio).clone();
    assert!(!audio.is_empty());
    assert!(audio.iter().all(|tick| !tick.is_empty() && tick.iter().all(|&n| n > 0)));
}

#[test]
fn counters_are_cumulative_and_monotonic_across_reconnect() {
    let rig = Rig::new();
    for generation in 0..2 {
        rig.h.plan_gen(1, generation, |plan| plan.reported_drops = 2);
    }
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 2);
    let mut samples = vec![trio(&rig, "t1")];
    rig.trip("t1", &flag);
    let frozen = trio(&rig, "t1");
    samples.push(frozen);
    rig.progress("t2", 3);
    let later = trio(&rig, "t1");
    samples.push(later);
    assert_eq!(frozen, later, "counters must freeze while reconnecting");
    rig.adv(1000);
    rig.wait_live("t1");
    rig.wait_frames("t1", frozen.0 + 2);
    for _ in 0..5 {
        samples.push(trio(&rig, "t1"));
        thread::sleep(Duration::from_millis(40));
    }
    for pair in samples.windows(2) {
        assert!(
            pair[0].0 <= pair[1].0 && pair[0].1 <= pair[1].1 && pair[0].2 <= pair[1].2,
            "{samples:?}"
        );
    }
    let output = rig.engine.get_output_stats();
    assert_eq!(
        output.streaming.video_frames,
        output.stream_targets.iter().map(|t| t.frames_written).sum::<u64>()
    );
    stop_all(&rig.engine);
}

#[test]
fn attempts_reset_only_after_stable_period() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1)]);
    rig.trip("t1", &flag);
    rig.adv(1000);
    let back = rig.wait_live("t1");
    rig.wait_frames("t1", back.frames_written + 3);
    assert_eq!(rig.st("t1").reconnect_attempts, 1);
    rig.adv(10_000);
    rig.wait_st("t1", "attempts reset", |s| s.live && s.reconnect_attempts == 0);
    stop_all(&rig.engine);
}

#[test]
fn failure_during_probation_continues_backoff_sequence() {
    let rig = Rig::new();
    let first = rig.h.flaky(1, 0);
    let second = rig.h.flaky(1, 1);
    second.store(true, SeqCst);
    rig.start(vec![land(1)]);
    rig.trip("t1", &first);
    rig.adv(1000);
    let status = rig.wait_st("t1", "second backoff", |s| {
        s.reconnecting && s.reconnect_attempts == 2 && s.next_retry_in_ms == Some(2000)
    });
    assert!(!status.live);
    stop_all(&rig.engine);
}

#[test]
fn failed_respawns_follow_exponential_backoff_until_exhausted() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.h.doom(1);
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    let delays = drive_all(&rig, &["t1"]);
    assert_eq!(delays, [1000, 2000, 4000, 8000, 16000]);
    assert_eq!(rig.h.spawns_of(1) - 1, 5);
    stop_all(&rig.engine);
}

#[test]
fn exhausted_target_is_terminal_and_never_spawns_again() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.h.doom(1);
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    drive_all(&rig, &["t1"]);
    let status = rig.st("t1");
    assert!(!status.live && !status.reconnecting);
    assert_eq!(status.reconnect_attempts, 5);
    assert_eq!(status.next_retry_in_ms, None);
    assert!(status.last_error.is_some());
    let spawns = rig.h.spawn_count();
    rig.adv(HOUR_MS);
    rig.progress("t2", 5);
    assert_eq!(rig.h.spawn_count(), spawns);
    assert!(!rig.st("t1").reconnecting);
    stop_all(&rig.engine);
}

#[test]
fn failure_after_stable_reconnect_starts_backoff_from_first_attempt() {
    let rig = Rig::new();
    let first = rig.h.flaky(1, 0);
    let second = rig.h.flaky(1, 1);
    rig.start(vec![land(1)]);
    rig.trip("t1", &first);
    rig.adv(1000);
    rig.wait_live("t1");
    rig.adv(10_000);
    rig.wait_st("t1", "stable", |s| s.live && s.reconnect_attempts == 0);
    rig.trip("t1", &second);
    let status = rig.wait_st("t1", "restarted backoff", |s| {
        s.reconnecting && s.reconnect_attempts == 1 && s.next_retry_in_ms == Some(1000)
    });
    assert!(!status.live);
    stop_all(&rig.engine);
}

// ---------------------------------------------------------------------------
// D. 独立性
// ---------------------------------------------------------------------------

#[test]
fn sibling_targets_keep_streaming_while_one_reconnects() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1), land(2), port(3)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    rig.progress("t2", 3);
    rig.progress("t3", 3);
    for id in ["t2", "t3"] {
        let status = rig.st(id);
        assert!(status.live && !status.reconnecting, "{id}");
        assert_eq!(status.reconnect_attempts, 0, "{id}");
    }
    assert_eq!((rig.h.spawns_of(2), rig.h.spawns_of(3)), (1, 1));
    stop_all(&rig.engine);
}

#[cfg(unix)]
#[test]
fn recording_continues_while_target_reconnects() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    let dir = tempfile::tempdir().unwrap();
    rig.engine
        .start_recording(Some(dir.path().join("recording.mp4")))
        .expect("recording needs a working ffmpeg");
    rig.start(vec![land(1), port(2)]);
    wait_for("recording frames", || {
        rig.engine.get_output_stats().recording.video_frames >= 3
    });
    rig.trip("t1", &flag);
    let during = rig.engine.get_output_stats().recording.video_frames;
    rig.adv(1000);
    rig.wait_live("t1");
    wait_for("recording keeps growing", || {
        rig.engine.get_output_stats().recording.video_frames >= during + 3
    });
    let output = rig.engine.get_output_stats();
    assert!(output.recording.live);
    assert!(output.recording_error.is_none());
    stop_all(&rig.engine);
    rig.engine.stop_recording().expect("stop recording");
}

#[test]
fn blocked_respawn_does_not_block_status_or_sibling_frames() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    let gate = Gate::closed();
    rig.h.plan_gen(1, 1, |plan| plan.spawn_gate = Some(Arc::clone(&gate)));
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    rig.adv(1000);
    wait_for("respawn in flight", || rig.h.spawns_of(1) == 2);
    let engine = Arc::clone(&rig.engine);
    let output = within("get_output_stats", move || engine.get_output_stats());
    assert!(output.stream_targets.iter().any(|t| t.id == "t1"));
    rig.progress("t2", 5);
    let status = rig.wait_st("t1", "attempt in flight", |s| s.next_retry_in_ms == Some(0));
    assert!(status.reconnecting);
    gate.release();
    rig.wait_live("t1");
    stop_all(&rig.engine);
}

#[test]
fn two_targets_reconnect_independently_with_own_backoff() {
    let rig = Rig::new();
    let (first, second) = (rig.h.flaky(1, 0), rig.h.flaky(2, 0));
    for generation in 1..=2 {
        rig.h
            .plan_gen(1, generation, |plan| plan.spawn_error = Some("down".into()));
    }
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.wait_frames("t2", 1);
    rig.trip("t1", &first);
    rig.adv(1000);
    rig.wait_st("t1", "attempt 2", |s| {
        s.reconnect_attempts == 2 && s.next_retry_in_ms == Some(2000)
    });
    rig.adv(2000);
    rig.wait_st("t1", "attempt 3", |s| {
        s.reconnect_attempts == 3 && s.next_retry_in_ms == Some(4000)
    });
    rig.trip("t2", &second);
    rig.wait_st("t2", "attempt 1", |s| {
        s.reconnect_attempts == 1 && s.next_retry_in_ms == Some(1000)
    });
    assert_eq!(rig.st("t1").reconnect_attempts, 3);
    rig.adv(1000);
    rig.wait_live("t2");
    assert_eq!((rig.h.spawns_of(1), rig.h.spawns_of(2)), (3, 2));
    let status = rig.st("t1");
    assert!(status.reconnecting);
    assert_eq!(
        (status.reconnect_attempts, status.next_retry_in_ms),
        (3, Some(3000))
    );
    stop_all(&rig.engine);
}

#[test]
fn respawn_waits_for_previous_encoder_finish() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    let gate = Gate::closed();
    rig.h.plan_gen(1, 0, |plan| plan.finish_gate = Some(Arc::clone(&gate)));
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    rig.adv(1000);
    rig.progress("t2", 5);
    assert_eq!(rig.h.spawns_of(1), 1, "respawn must wait for finish()");
    assert!(rig.st("t1").reconnecting);
    gate.release();
    rig.wait_live("t1");
    assert_eq!(rig.h.spawns_of(1), 2);
    assert_eq!(rig.h.probe_gen(1, 0).finishes(), 1);
    stop_all(&rig.engine);
}

#[test]
fn session_stays_active_while_only_target_is_reconnecting() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    let output = rig.engine.get_output_stats();
    assert!(output.streaming.live);
    assert!(output.streaming_error.is_none());
    assert!(rig.engine.get_project().output.stream_enabled);
    assert!(rig.engine.is_on_air());
    assert_eq!(rig.start_err(vec![land(2)]), E13);
    rig.adv(1000);
    rig.wait_live("t1");
    assert!(rig.engine.is_on_air());
    stop_all(&rig.engine);
}

#[test]
fn all_targets_terminal_reports_all_failed_and_allows_new_start() {
    let rig = Rig::new();
    let (first, second) = (rig.h.flaky(1, 0), rig.h.flaky(2, 0));
    rig.h.doom(1);
    rig.h.doom(2);
    rig.start(vec![land(1), port(2)]);
    rig.wait_frames("t1", 1);
    rig.wait_frames("t2", 1);
    first.store(true, SeqCst);
    second.store(true, SeqCst);
    drive_all(&rig, &["t1", "t2"]);
    let output = rig.engine.get_output_stats();
    assert!(!output.streaming.live);
    assert_eq!(output.streaming_error.as_deref(), Some(ALL_FAILED));
    let restarted = rig.start(vec![land(3)]);
    assert_eq!(ids(&restarted), ["t3"]);
    stop_all(&rig.engine);
}

// ---------------------------------------------------------------------------
// E. キャンセル・解放
// ---------------------------------------------------------------------------

#[test]
fn stop_stream_target_cancels_pending_reconnect_immediately() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    let engine = Arc::clone(&rig.engine);
    let stopped = within("stop_stream_target", move || engine.stop_stream_target("t1"))
        .expect("stop reconnecting target");
    assert!(!stopped.live && !stopped.reconnecting);
    assert_eq!(stopped.next_retry_in_ms, None);
    assert_eq!(ids(&rig.snap()), ["t2"]);
    rig.adv(HOUR_MS);
    rig.progress("t2", 5);
    assert_eq!(rig.h.spawn_count(), 2);
    stop_all(&rig.engine);
}

#[test]
fn stop_stream_target_during_inflight_respawn_finishes_orphan_encoder_once() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    let gate = Gate::closed();
    rig.h.plan_gen(1, 1, |plan| plan.spawn_gate = Some(Arc::clone(&gate)));
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    rig.adv(1000);
    wait_for("respawn in flight", || rig.h.spawns_of(1) == 2);
    let stopper = {
        let engine = Arc::clone(&rig.engine);
        thread::spawn(move || engine.stop_stream_target("t1"))
    };
    wait_for("t1 detached from stream targets", || {
        ids(&rig.snap()).iter().all(|id| id != "t1")
    });
    gate.release();
    let result = within("stop_stream_target", move || stopper.join().unwrap());
    assert!(result.is_ok(), "{result:?}");
    let orphan = rig.h.probe_gen(1, 1);
    assert_eq!(orphan.attempts.load(SeqCst), 0, "orphan must never be written");
    assert_eq!(orphan.finishes(), 1);
    assert_eq!(rig.h.probe_gen(1, 0).finishes(), 1);
    rig.adv(HOUR_MS);
    rig.progress("t2", 5);
    assert_eq!(rig.h.spawns_of(1), 2);
    stop_all(&rig.engine);
}

#[test]
fn stop_streaming_cancels_all_reconnects_and_returns_idle() {
    let rig = Rig::new();
    let flags: Vec<Flag> = (1..=3).map(|n| rig.h.flaky(n, 0)).collect();
    rig.start(vec![land(1), land(2), port(3)]);
    for id in ["t1", "t2", "t3"] {
        rig.wait_frames(id, 1);
    }
    for (index, flag) in flags.iter().enumerate() {
        rig.trip(&format!("t{}", index + 1), flag);
    }
    let engine = Arc::clone(&rig.engine);
    within("stop_streaming", move || engine.stop_streaming()).expect("stop all");
    assert_idle(&rig.engine);
    let json = serde_json::to_value(rig.engine.get_output_stats()).unwrap();
    assert!(json.get("streamTargets").is_none(), "{json}");
    rig.adv(HOUR_MS);
    settle();
    assert_eq!(rig.h.spawn_count(), 3);
}

#[test]
fn stopping_one_reconnecting_target_leaves_other_reconnect_intact() {
    let rig = Rig::new();
    let (first, second) = (rig.h.flaky(1, 0), rig.h.flaky(2, 0));
    rig.start(vec![land(1), land(2), port(3)]);
    for id in ["t1", "t2", "t3"] {
        rig.wait_frames(id, 1);
    }
    rig.trip("t1", &first);
    rig.trip("t2", &second);
    rig.engine.stop_stream_target("t1").expect("stop t1");
    rig.progress("t3", 3);
    let status = rig.st("t2");
    assert!(status.reconnecting);
    assert_eq!(
        (status.reconnect_attempts, status.next_retry_in_ms),
        (1, Some(1000))
    );
    rig.adv(1000);
    rig.wait_live("t2");
    assert_eq!(rig.h.spawns_of(1), 1);
    stop_all(&rig.engine);
}

#[test]
fn dropping_engine_cancels_reconnects_and_finishes_every_encoder_once() {
    let rig = Rig::new();
    let (first, second) = (rig.h.flaky(1, 0), rig.h.flaky(2, 0));
    rig.h.plan_gen(1, 1, |plan| plan.spawn_delay = Duration::from_millis(800));
    rig.start(vec![land(1), land(2), port(3)]);
    for id in ["t1", "t2", "t3"] {
        rig.wait_frames(id, 1);
    }
    rig.trip("t1", &first);
    rig.adv(1000);
    rig.trip("t2", &second);
    wait_for("t1 respawn in flight", || rig.h.spawns_of(1) == 2);
    let Rig { engine, h, .. } = rig;
    within("drop engine", move || drop(engine));
    let probes = h.all_probes();
    assert_eq!(probes.len(), h.spawn_count());
    for probe in probes {
        assert_eq!(probe.finishes(), 1);
    }
}

#[test]
fn every_spawned_encoder_is_finished_exactly_once_across_reconnect_cycles() {
    let rig = Rig::new();
    let flags: Vec<Flag> = (0..3).map(|generation| rig.h.flaky(1, generation)).collect();
    rig.start(vec![land(1)]);
    for (cycle, flag) in flags.iter().enumerate() {
        rig.wait_frames("t1", 1);
        let status = rig.trip("t1", flag);
        let delay = status.next_retry_in_ms.expect("scheduled");
        rig.adv(delay);
        wait_for("respawned", || rig.h.spawns_of(1) == cycle + 2);
        rig.wait_live("t1");
    }
    rig.progress("t1", 2);
    stop_all(&rig.engine);
    let probes = rig.h.all_probes();
    assert_eq!(probes.len(), rig.h.spawn_count());
    assert_eq!(probes.len(), 4);
    for probe in probes {
        assert_eq!(probe.finishes(), 1);
    }
}

#[test]
fn concurrent_stop_and_due_reconnect_do_not_deadlock_or_double_finish() {
    for round in 0..20 {
        let rig = Rig::new();
        let flag = rig.h.flaky(1, 0);
        rig.start(vec![land(1), port(2)]);
        rig.wait_frames("t1", 1);
        rig.trip("t1", &flag);
        let barrier = Arc::new(Barrier::new(2));
        let advancer = {
            let (clock, barrier) = (Arc::clone(&rig.clock), Arc::clone(&barrier));
            thread::spawn(move || {
                barrier.wait();
                clock.0.fetch_add(1000, SeqCst);
            })
        };
        let stopper = {
            let (engine, barrier) = (Arc::clone(&rig.engine), Arc::clone(&barrier));
            thread::spawn(move || {
                barrier.wait();
                if round % 2 == 0 {
                    let _ = engine.stop_stream_target("t1");
                } else {
                    let _ = engine.stop_streaming();
                }
            })
        };
        within("concurrent stop and due reconnect", move || {
            advancer.join().unwrap();
            stopper.join().unwrap();
        });
        stop_all(&rig.engine);
        let probes = rig.h.all_probes();
        assert_eq!(probes.len(), rig.h.spawn_count(), "round {round}");
        for probe in probes {
            assert_eq!(probe.finishes(), 1, "round {round}");
        }
    }
}

#[test]
fn new_session_after_stop_starts_with_clean_reconnect_state() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    stop_all(&rig.engine);
    assert_idle(&rig.engine);
    let restarted = rig.start(vec![land(1)]);
    assert!(!restarted[0].reconnecting);
    assert_eq!(restarted[0].reconnect_attempts, 0);
    let spawns = rig.h.spawn_count();
    rig.adv(1000);
    rig.progress("t1", 5);
    assert_eq!(rig.h.spawn_count(), spawns, "old deadline must not respawn");
    let status = rig.st("t1");
    assert!(status.live && !status.reconnecting);
    assert_eq!(status.reconnect_attempts, 0);
    stop_all(&rig.engine);
}

// ---------------------------------------------------------------------------
// F. セキュリティ
// ---------------------------------------------------------------------------

const SECRETS: [&str; 4] = ["KEY_t1", "SIGN_t1", "sign=", "rtmp://127.0.0.1/live/KEY"];

#[test]
fn reconnect_status_and_errors_never_contain_stream_keys() {
    let rig = Rig::new();
    let leak = "rtmp://127.0.0.1/live/KEY_t1?sign=SIGN_t1 failed (KEY_t1) tail=KEY_t1?sign=SIGN_t1";
    let flag = rig.h.flaky(1, 0);
    rig.h.plan_gen(1, 0, |plan| plan.write_error = leak.into());
    rig.h.plan_gen(1, 1, |plan| plan.spawn_error = Some(leak.into()));
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    let status = rig.trip("t1", &flag);
    assert!(status.last_error.is_some());
    rig.adv(1000);
    rig.wait_st("t1", "failed respawn", |s| s.reconnect_attempts == 2);
    assert_eq!(rig.st("t1").endpoint, "rtmp://127.0.0.1/live");
    rig.adv(2000);
    rig.wait_live("t1");
    let stopped = rig.engine.stop_stream_target("t1").expect("stop t1");
    rig.record(serde_json::to_string(&stopped).unwrap());
    stop_all(&rig.engine);
    rig.assert_no_secrets(&SECRETS);
}

#[test]
fn respawn_panic_is_a_failed_attempt_and_payload_is_not_exposed() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.h.plan_gen(1, 1, |plan| {
        plan.spawn_panic = Some("BOOM_PAYLOAD with KEY_t1 and sign=SIGN_t1".into());
    });
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    rig.adv(1000);
    let status = rig.wait_st("t1", "panic counted as attempt", |s| {
        s.reconnecting && s.reconnect_attempts == 2 && s.next_retry_in_ms == Some(2000)
    });
    assert!(status.last_error.is_some());
    rig.progress("t2", 5);
    assert!(rig.st("t2").live);
    let json = serde_json::to_string(&rig.engine.get_output_stats()).unwrap();
    assert!(!json.contains("BOOM_PAYLOAD"), "{json}");
    rig.assert_no_secrets(&["BOOM_PAYLOAD", "KEY_t1", "SIGN_t1", "sign="]);
    rig.adv(2000);
    rig.wait_live("t1");
    stop_all(&rig.engine);
}

#[test]
fn unknown_target_error_hides_secret_while_reconnecting() {
    let rig = Rig::new();
    let flag = rig.h.flaky(1, 0);
    rig.start(vec![land(1), land(2)]);
    rig.wait_frames("t1", 1);
    rig.trip("t1", &flag);
    let error = rig.engine.stop_stream_target("KEY_t1").unwrap_err();
    assert_eq!(error, e15("***"));
    assert!(!error.contains("KEY_t1"));
    assert!(rig.st("t1").reconnecting);
    stop_all(&rig.engine);
}

#[test]
fn project_json_stays_secret_free_after_reconnect_cycle() {
    let rig = Rig::new();
    let (first, second) = (rig.h.flaky(1, 0), rig.h.flaky(2, 0));
    let mut with_url = port(2);
    with_url.url_base = None;
    with_url.stream_key = None;
    with_url.url = Some("rtmp://127.0.0.1/live/KEY_t2?sign=SIGN_t2".into());
    rig.start(vec![land(1), with_url]);
    rig.wait_frames("t1", 1);
    rig.wait_frames("t2", 1);
    rig.trip("t1", &first);
    rig.trip("t2", &second);
    rig.adv(1000);
    rig.wait_live("t1");
    rig.wait_live("t2");
    stop_all(&rig.engine);
    let json = rig.engine.get_project().to_json().unwrap();
    let exported = rig.engine.export_project_json().unwrap();
    for text in [&json, &exported] {
        for secret in ["KEY_t1", "KEY_t2", "SIGN_t2", "sign=", "rtmp://127.0.0.1/live/KEY"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
    }
}
