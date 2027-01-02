//! A binding is owned by the current project. Only immutable samples and
//! allowlisted status values cross from the supervisor into the scene.
mod audio;
mod peer;
use super::{lock, StingerTestClock, StudioEngine, StudioResult, StudioState};
pub use audio::{BrowserAudioState, BrowserAudioStatus};
use flat_capture::browser_host::BrowserFrame;
use flat_core::BrowserAudioRouting as Routing;
use flat_core::{
    browser_source::{check_url, validate_local_html, wire::MAX, BrowserUrlDenial, BrowserUrlMode},
    Layer, LayerKind, Slide,
};
use flat_render::Frame;
use peer::Peer;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::AtomicBool;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex, Weak,
    },
    thread,
    time::{Duration, Instant},
};
use BrowserSourceReason as Reason;
use BrowserSourceState as State;
type Key = (String, String);
fn key(s: &str, l: &str) -> Key {
    (s.into(), l.into())
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSourceState {
    Unconfigured,
    Blocked,
    Unavailable,
    Stopped,
    Starting,
    Ready,
    Restarting,
    Failed,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSourceReason {
    CssInvalid,
    BrowserOpenTooLarge,
    EmptyUrl,
    LocalHtmlRequired,
    UrlDenied,
    LocalhostApprovalRequired,
    HostUnavailable,
    NativeUnavailable,
    BrowserOnly,
    Inactive,
    Hidden,
    Crashed,
    Timeout,
    ProtocolError,
    RingError,
    HostFailed,
    RetryExhausted,
}
#[derive(Clone, Copy, Serialize)]
pub struct BrowserSourceStatus {
    pub state: State,
    pub reason: Option<Reason>,
}
impl BrowserSourceStatus {
    fn oversized_open(self) -> bool {
        self.state == State::Blocked && self.reason == Some(Reason::BrowserOpenTooLarge)
    }
}
fn status(state: State, reason: impl Into<Option<Reason>>) -> BrowserSourceStatus {
    BrowserSourceStatus {
        state,
        reason: reason.into(),
    }
}
#[derive(Default, Serialize, PartialEq, Eq)]
pub struct BrowserDiagnosticCounts {
    pub ready: u16,
    pub restarting: u16,
    pub failed: u16,
    pub blocked: u16,
}
impl BrowserDiagnosticCounts {
    pub fn from_statuses<I: IntoIterator<Item = BrowserSourceStatus>>(i: I) -> Self {
        let mut out = Self::default();
        for s in i {
            let count = match s.state {
                State::Ready => &mut out.ready,
                State::Restarting => &mut out.restarting,
                State::Failed => &mut out.failed,
                State::Blocked => &mut out.blocked,
                _ => continue,
            };
            *count = count.saturating_add(1);
        }
        out
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrowserRegistrationKind {
    Localhost,
    LocalHtml,
}
use BrowserRegistrationKind as Kind;
pub enum BrowserTestEvent {
    Spawned {
        slide_id: String,
        layer_id: String,
        generation: u64,
    },
    Reaped {
        generation: u64,
    },
    BackoffScheduled {
        slide_id: String,
        layer_id: String,
        delay_ms: u64,
    },
}
use BrowserTestEvent as Event;
fn serial(counter: &AtomicU64) -> StudioResult<u64> {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < MAX).then_some(n + 1)
        })
        .map(|n| n + 1)
        .map_err(|_| "host_failed".into())
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BrowserWorkerCounts {
    pub live: usize,
    pub retiring: usize,
    pub started: u64,
    pub joined: u64,
}
#[derive(Clone, Default)]
struct Counts(Arc<(Mutex<BrowserWorkerCounts>, std::sync::Condvar)>);
impl Counts {
    fn start(&self) {
        let mut c = lock(&self.0 .0);
        c.started += 1;
        c.live += 1;
    }
    fn join(&self, h: thread::JoinHandle<()>) {
        let _ = h.join();
        let mut c = lock(&self.0 .0);
        c.joined += 1;
        c.live -= 1;
    }
    fn wait(&self) {
        let _guard = self
            .0
             .1
            .wait_while(lock(&self.0 .0), |c| c.retiring != 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}
struct Retirement {
    handle: thread::JoinHandle<()>,
    counts: Counts,
    done: mpsc::Sender<()>,
}
fn reaper() -> std::io::Result<mpsc::Sender<Retirement>> {
    let (tx, rx) = mpsc::channel::<Retirement>();
    thread::Builder::new()
        .name("browser-reaper".into())
        .spawn(move || {
            for job in rx {
                job.counts.join(job.handle);
                let _ = job.done.send(());
                lock(&job.counts.0 .0).retiring -= 1;
                job.counts.0 .1.notify_all();
            }
        })?;
    Ok(tx)
}
struct Config {
    counts: Counts,
    extended: bool,
    exe: PathBuf,
    root: PathBuf,
    manual: bool,
    start: Instant,
    time: AtomicU64,
    events: Mutex<Vec<Event>>,
}
impl Config {
    fn new(exe: PathBuf, root: PathBuf, manual: bool) -> Self {
        Self {
            counts: Counts::default(),
            extended: !manual,
            exe,
            root,
            manual,
            start: Instant::now(),
            time: AtomicU64::new(0),
            events: Mutex::default(),
        }
    }
    fn available(&self) -> bool {
        self.exe.is_absolute()
            && self.exe.symlink_metadata().is_ok_and(|m| {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if m.file_attributes() & 0x400 != 0 {
                        return false;
                    }
                }
                m.is_file() && !m.is_symlink()
            })
    }
    fn now(&self) -> u64 {
        if self.manual {
            self.time.load(Ordering::SeqCst)
        } else {
            self.start.elapsed().as_millis() as u64
        }
    }
    fn event(&self, e: Event) {
        if self.manual {
            lock(&self.events).push(e)
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Source {
    css: Option<String>,
    url: Option<String>,
    w: u32,
    h: u32,
    fps: u32,
}
impl Source {
    fn of(l: &Layer, extended: bool) -> Option<Self> {
        let LayerKind::Browser {
            css,
            url,
            width,
            height,
            fps,
            local_html,
            ..
        } = &l.kind
        else {
            return None;
        };
        Some(Self {
            css: extended.then(|| css.clone()),
            url: (!local_html).then(|| url.clone()),
            w: *width,
            h: *height,
            fps: *fps,
        })
    }
}
struct Binding {
    src: Source,
    approved: bool,
    html: Option<Arc<str>>,
    ticket: Option<(u64, Kind, u64)>,
    active: bool,
    started: bool,
    visible: bool,
    shutdown: bool,
    live: Arc<Mutex<Live>>,
}
impl Binding {
    fn new(src: Source) -> Self {
        Self {
            src,
            approved: false,
            html: None,
            ticket: None,
            active: false,
            started: false,
            visible: false,
            shutdown: false,
            live: Arc::default(),
        }
    }
    fn document(&self) -> Result<Value, BrowserSourceStatus> {
        use Reason::*;
        match self.src.url.as_deref() {
            None => self
                .html
                .as_ref()
                .map(|s| json!({"kind":"local_html","html":s.as_ref()}))
                .ok_or(status(State::Unconfigured, LocalHtmlRequired)),
            Some("") => Err(status(State::Unconfigured, EmptyUrl)),
            Some(url) => match check_url(url, self.approved) {
                Ok(d) if d.mode == BrowserUrlMode::Localhost => {
                    Ok(json!({"kind":"localhost","approved":true,"url":url}))
                }
                Ok(_) => Ok(json!({"kind":"https","url":url})),
                Err(BrowserUrlDenial::LocalhostApprovalRequired) => {
                    Err(status(State::Blocked, LocalhostApprovalRequired))
                }
                _ => Err(status(State::Blocked, UrlDenied)),
            },
        }
    }
    fn reconcile(&mut self, cfg: &Config, reset: bool) {
        let mut live = lock(&self.live);
        live.active = self.active;
        // An oversized open has no desired launch, but retrying it consumes a generation.
        if !reset && live.state.oversized_open() {
            return;
        }
        let run = self.active || self.started && !self.shutdown && !(cfg.extended && reset);
        if self
            .src
            .css
            .as_ref()
            .is_some_and(|v| flat_core::browser_source::validate_browser_css(v.as_bytes()).is_err())
        {
            live.stop(status(State::Blocked, Reason::CssInvalid));
            self.started = false;
            return;
        }
        if !reset && run && live.desired.is_some() {
            return;
        }
        let next = match self.document() {
            Err(s) => s,
            Ok(_) if !cfg.available() => status(State::Unavailable, Reason::HostUnavailable),
            Ok(_) if !run => status(
                State::Stopped,
                if self.started || live.state.reason == Some(Reason::Hidden) {
                    Reason::Hidden
                } else {
                    Reason::Inactive
                },
            ),
            Ok(doc) => {
                self.started = true;
                live.start(Arc::new(Launch {
                    src: self.src.clone(),
                    doc,
                }));
                return;
            }
        };
        self.started = false;
        live.stop(next);
    }
}
struct Launch {
    src: Source,
    doc: Value,
}
impl Launch {
    fn request(&self, g: u64) -> Value {
        let mut v = json!({"generation":g,"width":self.src.w,"height":self.src.h,"fps":self.src.fps,"source":self.doc});
        if let Some(css) = &self.src.css {
            v["css"] = json!(css);
            v["video_format"] = json!(2);
            v["audio_ring"] = json!(true);
        }
        v
    }
}
struct Live {
    active: bool,
    skip_scan: bool,
    audio: audio::Audio,
    desired: Option<Arc<Launch>>,
    generation: Option<u64>,
    state: BrowserSourceStatus,
    frame: Option<(u64, Arc<Frame>)>,
    ready_at: Option<u64>,
    retry: Option<u64>,
    failures: usize,
    hold_frame: bool,
    held_frame: Option<BrowserFrame>,
    hold_reply: bool,
    held_reply: Option<(u64, u64)>,
}
impl Default for Live {
    fn default() -> Self {
        Self {
            active: false,
            skip_scan: false,
            audio: audio::Audio::default(),
            desired: None,
            generation: None,
            state: status(State::Stopped, Reason::Inactive),
            frame: None,
            ready_at: None,
            retry: None,
            failures: 0,
            hold_frame: false,
            held_frame: None,
            hold_reply: false,
            held_reply: None,
        }
    }
}
impl Live {
    fn stop(&mut self, state: BrowserSourceStatus) {
        self.audio.restart();
        self.state = state;
        self.frame = None;
        self.generation = None;
        self.ready_at = None;
        self.retry = None;
        self.desired = None;
    }
    fn start(&mut self, spec: Arc<Launch>) {
        self.stop(status(State::Starting, None));
        self.desired = Some(spec);
        self.failures = 0;
    }
    fn accept(&mut self, f: BrowserFrame, now: u64) {
        if Some(f.generation) != self.generation
            || self.frame.as_ref().is_some_and(|(n, _)| *n >= f.seq)
        {
            return;
        }
        let frame = if self.desired.as_ref().is_some_and(|d| d.src.css.is_some()) {
            flat_render::browser_premultiplied_to_frame(f.width, f.height, f.rgba)
        } else {
            Frame::from_rgba(f.width, f.height, f.rgba).ok()
        };
        let Some(frame) = frame else { return };
        self.frame = Some((f.seq, Arc::new(frame)));
        self.state = status(State::Ready, None);
        self.ready_at.get_or_insert(now);
    }
    fn fail(&mut self, reason: Reason, cfg: &Config, k: &Key) {
        let now = cfg.now();
        if self
            .ready_at
            .is_some_and(|t| now.saturating_sub(t) >= 30000)
        {
            self.failures = 0
        }
        let desired = self.desired.take();
        self.stop(status(State::Restarting, reason));
        match reason {
            Reason::HostUnavailable | Reason::NativeUnavailable => {
                self.state = status(State::Unavailable, reason)
            }
            Reason::UrlDenied => self.state = status(State::Blocked, reason),
            _ if self.failures >= 3 => self.state = status(State::Failed, Reason::RetryExhausted),
            _ => {
                let delay_ms = [250, 500, 1000][self.failures];
                self.failures += 1;
                self.retry = Some(now.saturating_add(delay_ms));
                cfg.event(Event::BackoffScheduled {
                    slide_id: k.0.clone(),
                    layer_id: k.1.clone(),
                    delay_ms,
                });
            }
        }
        self.desired = desired;
    }
}

type Shared = Arc<Mutex<Live>>;
enum Job {
    Wake,
    Drain,
    Step(u64),
    Audio(u64),
    Crash,
}
type Message = (Job, Option<SyncSender<StudioResult<u64>>>);
struct Worker {
    handle: thread::JoinHandle<()>,
    cancel: Arc<AtomicBool>,
    current: Arc<Mutex<Option<Shared>>>,
    tx: SyncSender<Message>,
}
impl Worker {
    fn new(cfg: Arc<Config>, k: Key, previous: Option<Receiver<()>>) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(2);
        let current = Arc::new(Mutex::new(None));
        let slot = current.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let counts = cfg.counts.clone();
        let handle = thread::Builder::new()
            .name("browser-supervisor".into())
            .spawn(move || {
                if let Some(done) = previous {
                    let _ = done.recv();
                }
                Supervisor {
                    cancelled,
                    cfg,
                    k,
                    peer: None,
                    ping: 0,
                    last_frame: 0,
                }
                .run(slot, rx)
            })?;
        counts.start();
        Ok(Self {
            current,
            tx,
            handle,
            cancel,
        })
    }
    fn set(&self, live: Option<Shared>) {
        *lock(&self.current) = live;
        let _ = self.tx.try_send((Job::Wake, None));
    }
}
struct Supervisor {
    cancelled: Arc<AtomicBool>,
    cfg: Arc<Config>,
    k: Key,
    peer: Option<Peer>,
    ping: u64,
    last_frame: u64,
}
impl Supervisor {
    fn reap(&mut self, normal: bool) {
        if let Some(mut peer) = self.peer.take() {
            let generation = peer.generation;
            if normal {
                peer.shutdown()
            }
            drop(peer);
            self.cfg.event(Event::Reaped { generation });
        }
    }
    fn run(&mut self, slot: Arc<Mutex<Option<Shared>>>, rx: Receiver<Message>) {
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        loop {
            let (job, reply) = match rx.recv_timeout(Duration::from_millis(
                if self.cfg.manual || self.peer.is_none() {
                    100
                } else {
                    10
                },
            )) {
                Ok(m) => m,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(_) if self.cfg.manual => continue,
                Err(_) => (Job::Wake, None),
            };
            if self.cancelled.load(Ordering::Acquire) {
                break;
            }
            let current = lock(&slot).clone();
            let result = if let Some(live) = current {
                self.tick(&live, job, &GENERATION)
            } else {
                self.reap(true);
                Ok(0)
            };
            if let Some(tx) = reply {
                let _ = tx.send(result);
            }
        }
        self.reap(true);
    }
    fn tick(&mut self, live: &Shared, job: Job, generations: &AtomicU64) -> StudioResult<u64> {
        let now = self.cfg.now();
        if self
            .peer
            .as_ref()
            .is_some_and(|p| Some(p.generation) != lock(live).generation)
        {
            self.reap(true)
        }
        let (spec, generation) = {
            let mut l = lock(live);
            let Some(spec) = l.desired.clone() else {
                return Ok(0);
            };
            if matches!(
                l.state.state,
                State::Failed | State::Unavailable | State::Blocked
            ) || l.retry.is_some_and(|t| now < t)
            {
                return Ok(0);
            }
            if l.generation.is_none() {
                let Ok(g) = serial(generations) else {
                    l.stop(status(State::Failed, Reason::HostFailed));
                    return Err("host_failed".into());
                };
                l.generation = Some(g);
                l.retry = None;
            }
            (spec, l.generation.unwrap())
        };
        let crash = matches!(job, Job::Crash);
        match self.process(live, &spec, generation, job) {
            Ok(seq) => Ok(seq),
            Err(reason) => {
                {
                    let mut l = lock(live);
                    if l.generation == Some(generation) {
                        l.fail(reason, &self.cfg, &self.k)
                    }
                }
                self.reap(false);
                if crash && reason == Reason::Crashed {
                    Ok(0)
                } else {
                    Err("host_failed".into())
                }
            }
        }
    }
    fn process(&mut self, live: &Shared, spec: &Launch, g: u64, job: Job) -> Result<u64, Reason> {
        let src = &spec.src;
        if self.peer.is_none() {
            let request = spec.request(g);
            if json!({"jsonrpc":"2.0","id":2,"method":"open","params":request})
                .to_string()
                .len() as u64
                >= flat_core::browser_source::wire::LIMIT
            {
                let mut l = lock(live);
                if l.generation == Some(g) {
                    l.stop(status(State::Blocked, Reason::BrowserOpenTooLarge))
                }
                return Ok(0);
            }
            if lock(live).generation != Some(g) {
                return Ok(0);
            }
            self.peer = Some(Peer::spawn(&self.cfg, g, self.cancelled.clone())?);
            self.cfg.event(Event::Spawned {
                slide_id: self.k.0.clone(),
                layer_id: self.k.1.clone(),
                generation: g,
            });
            let peer = self.peer.as_mut().unwrap();
            peer.rpc("hello", json!({"version":1}), 1000)?;
            if lock(live).generation != Some(g) {
                return Ok(0);
            }
            peer.rpc("open", request, 5000)?;
            self.last_frame = self.cfg.now();
            self.ping = self.last_frame.saturating_add(1000);
        }
        let p = self.peer.as_mut().ok_or(Reason::HostFailed)?;
        p.check()?;
        let now = self.cfg.now();
        {
            let l = lock(live);
            if let Some((old, deadline)) = l.held_reply {
                if old == g {
                    return if now >= deadline {
                        Err(Reason::Timeout)
                    } else {
                        Ok(0)
                    };
                }
            }
        }
        if now >= self.ping {
            p.rpc("ping", json!({}), 500)?;
            self.ping = now.saturating_add(1000);
            let mut l = lock(live);
            if std::mem::take(&mut l.hold_reply) {
                l.held_reply = Some((g, now.saturating_add(500)));
                return Ok(0);
            }
        }
        if self.cfg.extended {
            let active = lock(live).active;
            if active != p.active {
                p.rpc("set_visibility", json!({"active":active}), 500)?;
                p.active = active;
                self.last_frame = now;
            }
            audio::gate(p, live, &self.cfg)?;
            if let Job::Audio(t) = job {
                let seq = p.rpc("audio_step", json!({"now_ns":t}), 5000)?;
                audio::scan(p, live, &self.cfg, seq)?;
                return Ok(seq);
            }
            if !self.cfg.manual {
                audio::scan(p, live, &self.cfg, MAX)?;
                if !active {
                    return Ok(0);
                }
            }
        }
        let seq = match job {
            Job::Crash => {
                p.rpc("crash", json!({}), 5000)?;
                return Err(Reason::ProtocolError);
            }
            Job::Step(t) => p.rpc("step", json!({"now_ns":t}), 5000)?,
            _ if self.cfg.manual => return Ok(0),
            _ => 0,
        };
        if !self.cfg.manual && self.cfg.now().saturating_sub(self.last_frame) >= 5000 {
            return Err(Reason::Timeout);
        }
        if self.cfg.extended {
            let mut l = lock(live);
            if std::mem::take(&mut l.hold_reply) {
                l.held_reply = Some((g, now.saturating_add(500)));
                return Ok(seq);
            }
            if std::mem::take(&mut l.skip_scan) {
                return Ok(seq);
            }
        }
        let last = lock(live).frame.as_ref().map_or(0, |f| f.0);
        if let Some(f) = p.frame(src.w, src.h, last)? {
            if self.cfg.manual && seq < f.seq {
                return Err(Reason::ProtocolError);
            }
            let mut l = lock(live);
            self.last_frame = self.cfg.now();
            if std::mem::take(&mut l.hold_frame) {
                l.held_frame = Some(f)
            } else {
                l.accept(f, self.last_frame)
            }
        }
        Ok(seq)
    }
}

pub(crate) struct Manager {
    cfg: Arc<Config>,
    bindings: HashMap<Key, Binding>,
    workers: HashMap<Key, Worker>,
    reaper: Option<mpsc::Sender<Retirement>>,
    retired: HashMap<Key, Receiver<()>>,
    epoch: u64,
    closed: bool,
    pub(super) scene: Weak<Mutex<StudioState>>,
    timer: Option<SyncSender<()>>,
    deadline: Arc<Mutex<Option<Instant>>>,
}
impl Default for Manager {
    fn default() -> Self {
        let exe = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .map(|p| p.with_file_name(format!("flat_browser_host{}", std::env::consts::EXE_SUFFIX)))
            .unwrap_or_default();
        Self {
            cfg: Arc::new(Config::new(
                exe,
                std::env::temp_dir().canonicalize().unwrap_or_default(),
                false,
            )),
            bindings: HashMap::new(),
            workers: HashMap::new(),
            reaper: None,
            retired: HashMap::new(),
            epoch: 0,
            closed: false,
            scene: Weak::new(),
            timer: None,
            deadline: Arc::default(),
        }
    }
}
impl Manager {
    // A single coalescing timer per scene, independent of monitor sampling.
    fn schedule(&mut self, next: Option<Instant>) {
        *lock(&self.deadline) = next;
        if self.cfg.manual || self.scene.strong_count() == 0 {
            return;
        }
        if self.timer.is_none() && next.is_some() {
            let (tx, rx) = mpsc::sync_channel(1);
            let scene = self.scene.clone();
            let due = self.deadline.clone();
            let timer = thread::Builder::new()
                .name("browser-visibility".into())
                .spawn(move || loop {
                    let deadline = *lock(&due);
                    let Some(at) = deadline else {
                        if rx.recv().is_err() {
                            break;
                        }
                        continue;
                    };
                    match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                        Ok(()) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let Some(scene) = scene.upgrade() else { break };
                            let mut scene = lock(&scene);
                            if scene.browser.closed {
                                break;
                            }
                            scene.finish_due_swap();
                            scene.sync_browser();
                        }
                    }
                });
            if timer.is_ok() {
                self.timer = Some(tx)
            }
        }
        if let Some(tx) = &self.timer {
            let _ = tx.try_send(());
        }
    }
    fn retire(&mut self, k: &Key) {
        if let Some(w) = self.workers.remove(k) {
            w.cancel.store(true, Ordering::Release);
            w.set(None);
            let (done, wait) = mpsc::channel();
            self.retired
                .retain(|_, rx| matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            self.retired.insert(k.clone(), wait);
            lock(&self.cfg.counts.0 .0).retiring += 1;
            let job = Retirement {
                handle: w.handle,
                counts: self.cfg.counts.clone(),
                done,
            };
            let _ = self.reaper.as_ref().expect("worker reaper").send(job);
        }
    }
    fn notify(&mut self, k: &Key) {
        let Some(b) = self.bindings.get(k) else {
            return;
        };
        if !self.workers.contains_key(k) && lock(&b.live).desired.is_some() {
            if self.reaper.is_none() {
                self.reaper = reaper().ok();
                if self.reaper.is_none() {
                    lock(&b.live).stop(status(State::Failed, Reason::HostFailed));
                    return;
                }
            }
            match Worker::new(self.cfg.clone(), k.clone(), self.retired.remove(k)) {
                Ok(worker) => {
                    self.workers.insert(k.clone(), worker);
                }
                Err(_) => {
                    lock(&b.live).stop(status(State::Failed, Reason::HostFailed));
                    return;
                }
            }
        }
        if let Some(w) = self.workers.get(k) {
            w.set(Some(b.live.clone()))
        }
    }
    fn get(&mut self, k: &Key) -> StudioResult<&mut Binding> {
        self.bindings.get_mut(k).ok_or_else(|| "not_found".into())
    }
    pub(crate) fn counts(&self) -> BrowserDiagnosticCounts {
        BrowserDiagnosticCounts::from_statuses(self.bindings.values().map(|b| lock(&b.live).state))
    }
    fn sample(&self, s: &str, l: &Layer) -> Option<Arc<Frame>> {
        let b = self.bindings.get(&key(s, &l.id))?;
        if !b.visible
            || !l.transform.visible
            || Source::of(l, self.cfg.extended).as_ref() != Some(&b.src)
        {
            return None;
        }
        let live = lock(&b.live);
        live.frame.as_ref().map(|f| f.1.clone())
    }
    pub(super) fn capture(
        &self,
        slide: &Slide,
        from: Option<&Slide>,
        progress: f32,
        frames: &mut HashMap<String, Frame>,
    ) {
        for layer in &slide.layers {
            if !matches!(layer.kind, LayerKind::Browser { .. }) || !layer.transform.visible {
                continue;
            }
            let incoming = self.sample(&slide.id, layer);
            let outgoing = from.filter(|s| s.id != slide.id).and_then(|s| {
                let old = s.layers.iter().find(|l| l.id == layer.id)?;
                self.sample(&s.id, old)
            });
            let frame = match (outgoing, incoming) {
                (Some(a), Some(b)) if a.width == b.width && a.height == b.height => {
                    if a.data[3..]
                        .iter()
                        .step_by(4)
                        .chain(b.data[3..].iter().step_by(4))
                        .any(|&v| v != 255)
                    {
                        if let Some(frame) = flat_render::blend_browser_transition(&a, &b, progress)
                        {
                            frames.insert(layer.id.clone(), frame);
                        }
                        continue;
                    }
                    let mut out = (*b).clone();
                    // Ordered rounding preserves sub-byte differences during a crossfade.
                    for (i, (dst, src)) in out.data.iter_mut().zip(&a.data).enumerate() {
                        let bias = if (i / 4 + i / 4 / out.width as usize) & 1 == 0 {
                            0.25
                        } else {
                            0.75
                        };
                        *dst = (f32::from(*src) * (1. - progress)
                            + f32::from(*dst) * progress
                            + bias) as u8;
                    }
                    out
                }
                (Some(a), _) if progress < 0.5 => (*a).clone(),
                (_, Some(b)) => (*b).clone(),
                _ => continue,
            };
            frames.insert(layer.id.clone(), frame);
        }
    }
}
// Direct selection must not show the previous page while waiting for the new
// binding's first frame. Keep Magic Move for geometry changes and mixed scenes.
// Explicit program transitions are handled separately by take_program.
pub(super) fn switch_bindings_only(from: &Slide, to: &Slide) -> bool {
    to.transition == flat_core::MagicMoveTransition::default()
        && from.background == to.background
        && !(from.layers.is_empty() && to.layers.is_empty())
        && from.layers.iter().chain(&to.layers).all(|layer| {
            matches!(layer.kind, LayerKind::Browser { .. }) && !layer.is_privacy_group()
        })
        && from.layers.iter().all(|old| {
            to.layers
                .iter()
                .find(|new| new.id == old.id)
                .is_none_or(|new| old.transform == new.transform && old.filters == new.filters)
        })
}

fn matching(slide: Option<&Slide>, k: &Key, src: &Source) -> bool {
    slide.is_some_and(|s| {
        s.id == k.0
            && s.layers.iter().any(|l| {
                l.id == k.1
                    && l.transform.visible
                    && Source::of(l, src.css.is_some()).as_ref() == Some(src)
            })
    })
}
impl StudioState {
    pub(super) fn sync_browser(&mut self) {
        self.sync_browser_at(self.assets.now());
    }

    fn sync_browser_at(&mut self, now: Instant) {
        if self.browser.closed {
            return;
        }
        let preview = self
            .selected
            .as_deref()
            .and_then(|id| self.project.slide(id));
        let program = self.program_slide.as_ref();
        fn outgoing<'a>(
            t: &'a super::Transition,
            target: Option<&Slide>,
            now: Instant,
        ) -> Option<&'a Slide> {
            let timing = t
                .timing
                .as_ref()
                .or_else(|| target.map(|s| &s.transition))?;
            (t.elapsed(now) < timing.duration_ms && !timing.is_instant()).then_some(&t.from)
        }
        let from = self
            .transition
            .as_ref()
            .and_then(|t| outgoing(t, preview, now));
        let program_from = self
            .program_transition
            .as_ref()
            .and_then(|t| outgoing(t, program, now));
        let next = [
            (&self.transition, preview),
            (&self.program_transition, program),
        ]
        .into_iter()
        .filter_map(|(slot, target)| {
            let t = slot.as_ref()?;
            let timing = t
                .timing
                .as_ref()
                .or_else(|| target.map(|s| &s.transition))?;
            Some(t.started + Duration::from_millis(timing.duration_ms))
        })
        .filter(|at| *at > now)
        .min();
        let m = &mut self.browser;
        let mut old = std::mem::take(&mut m.bindings);
        if m.epoch != self.project_epoch {
            for (k, b) in old.drain() {
                m.retire(&k);
                lock(&b.live).stop(status(State::Stopped, Reason::Inactive));
            }
        }
        for s in &self.project.slides {
            for l in &s.layers {
                let Some(src) = Source::of(l, m.cfg.extended) else {
                    continue;
                };
                let LayerKind::Browser {
                    audio_routing,
                    shutdown_when_hidden,
                    refresh_on_activate,
                    ..
                } = &l.kind
                else {
                    continue;
                };
                let k = key(&s.id, &l.id);
                let active = l.transform.visible
                    && (preview.is_some_and(|p| p.id == s.id)
                        || [program, from, program_from]
                            .into_iter()
                            .any(|slide| matching(slide, &k, &src)));
                let mut b = old
                    .remove(&k)
                    .filter(|_| m.epoch == self.project_epoch)
                    .unwrap_or_else(|| Binding::new(src.clone()));
                if b.src.url != src.url {
                    b.ticket = None;
                    b.approved = false;
                    b.html = None;
                }
                let reset = b.src != src || active && !b.active && *refresh_on_activate;
                b.src = src;
                b.active = active;
                b.visible = l.transform.visible;
                b.shutdown = *shutdown_when_hidden;
                let on_air = if self.studio_mode {
                    [program, program_from]
                } else {
                    [preview, from]
                };
                let eligible = active
                    && (*audio_routing == Routing::Monitor
                        || on_air.into_iter().any(|ss| matching(ss, &k, &b.src)));
                lock(&b.live).audio.configure(
                    *audio_routing,
                    eligible,
                    (self.mixer.sample_rate(), self.mixer.channels()),
                );
                b.reconcile(&m.cfg, reset);
                m.bindings.insert(k.clone(), b);
                m.notify(&k);
            }
        }
        m.epoch = self.project_epoch;
        m.schedule(next.filter(|_| !m.bindings.is_empty()));
        for (k, b) in old {
            lock(&b.live).stop(status(State::Stopped, Reason::Inactive));
            m.retire(&k);
        }
    }
}
impl StudioEngine {
    pub(crate) fn shutdown_browser(&self) {
        let mut scene = lock(&self.scene);
        let m = &mut scene.browser;
        m.closed = true;
        m.timer.take();
        for (k, b) in std::mem::take(&mut m.bindings) {
            lock(&b.live).stop(status(State::Stopped, Reason::Inactive));
            m.retire(&k)
        }
        let counts = m.cfg.counts.clone();
        drop(scene);
        counts.wait();
    }
    pub fn get_browser_source_status(&self, s: &str, l: &str) -> StudioResult<BrowserSourceStatus> {
        let mut scene = lock(&self.scene);
        let state = lock(&scene.browser.get(&key(s, l))?.live).state;
        Ok(state)
    }
    pub fn refresh_browser_source(&self, s: &str, l: &str) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        let m = &mut scene.browser;
        let k = key(s, l);
        let cfg = m.cfg.clone();
        let b = m.get(&k)?;
        let current = lock(&b.live).state;
        match current.state {
            State::Unconfigured => return Err("unconfigured".into()),
            State::Blocked if !current.oversized_open() => return Err("blocked".into()),
            State::Unavailable => return Err("unavailable".into()),
            State::Stopped => return Err("inactive".into()),
            _ => (),
        }
        b.reconcile(&cfg, true);
        m.notify(&k);
        Ok(())
    }
    pub fn begin_browser_source_registration(
        &self,
        s: &str,
        l: &str,
        kind: Kind,
    ) -> StudioResult<u64> {
        static TICKET: AtomicU64 = AtomicU64::new(0);
        let mut scene = lock(&self.scene);
        let m = &mut scene.browser;
        let now = m.cfg.now();
        let b = m.get(&key(s, l))?;
        match (&b.src.url, kind) {
            (None, Kind::LocalHtml) => (),
            (Some(url), Kind::Localhost) => {
                if !check_url(url, true).is_ok_and(|d| d.mode == BrowserUrlMode::Localhost) {
                    return Err("blocked".into());
                }
            }
            _ => return Err("invalid_mode".into()),
        }
        let n = serial(&TICKET)?;
        b.ticket = Some((n, kind, now));
        Ok(n)
    }
    fn register(&self, s: &str, l: &str, n: u64, html: Option<&str>) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        let m = &mut scene.browser;
        let k = key(s, l);
        let cfg = m.cfg.clone();
        let b = m.get(&k)?;
        let kind = if html.is_some() {
            Kind::LocalHtml
        } else {
            Kind::Localhost
        };
        if !b.ticket.is_some_and(|(id, op, at)| {
            id == n && op == kind && cfg.now().saturating_sub(at) < 120000
        }) {
            return Err("stale_registration".into());
        }
        b.ticket = None;
        if let Some(html) = html {
            validate_local_html(html.as_bytes()).map_err(|_| "invalid_html")?;
            b.html = Some(html.into());
        } else if b.approved {
            return Ok(());
        } else {
            b.approved = true
        }
        b.reconcile(&cfg, true);
        m.notify(&k);
        Ok(())
    }
    pub fn approve_browser_localhost(&self, s: &str, l: &str, n: u64) -> StudioResult<()> {
        self.register(s, l, n, None)
    }
    pub fn register_browser_local_html(
        &self,
        s: &str,
        l: &str,
        n: u64,
        html: &str,
    ) -> StudioResult<()> {
        self.register(s, l, n, Some(html))
    }
    #[doc(hidden)]
    pub fn with_browser_host_for_test(
        executable: PathBuf,
        temp_root: PathBuf,
    ) -> StudioResult<(Self, BrowserSourceTestControl)> {
        Self::test_host(executable, temp_root, false)
    }
    #[doc(hidden)]
    pub fn with_browser_host_p6a2_for_test(
        executable: PathBuf,
        temp_root: PathBuf,
    ) -> StudioResult<(Self, BrowserSourceTestControl)> {
        Self::test_host(executable, temp_root, true)
    }
    fn test_host(
        executable: PathBuf,
        temp_root: PathBuf,
        extended: bool,
    ) -> StudioResult<(Self, BrowserSourceTestControl)> {
        let (engine, clock) = Self::new_with_stinger_test_clock();
        let cfg = Arc::new(Config {
            extended,
            start: lock(&engine.scene).assets.now(),
            ..Config::new(executable, temp_root, true)
        });
        lock(&engine.scene).browser.cfg = cfg.clone();
        let ctl = BrowserSourceTestControl {
            scene: Arc::downgrade(&engine.scene),
            cfg,
            clock,
            pcm: Mutex::default(),
            reply: Mutex::default(),
            frame: Mutex::default(),
            workers: Mutex::default(),
        };
        Ok((engine, ctl))
    }
}
#[doc(hidden)]
pub struct BrowserSourceTestControl {
    scene: Weak<Mutex<StudioState>>,
    cfg: Arc<Config>,
    clock: StingerTestClock,
    pcm: Mutex<Option<Shared>>,
    reply: Mutex<Option<Shared>>,
    frame: Mutex<Option<Shared>>,
    workers: Mutex<HashMap<Key, SyncSender<Message>>>,
}
fn send(tx: &SyncSender<Message>, job: Job) -> StudioResult<u64> {
    let (done, rx) = mpsc::sync_channel(1);
    tx.send((job, Some(done))).map_err(|_| "host_failed")?;
    rx.recv_timeout(Duration::from_secs(15))
        .map_err(|_| "host_failed")?
}
impl BrowserSourceTestControl {
    pub fn worker_counts(&self) -> BrowserWorkerCounts {
        *lock(&self.cfg.counts.0 .0)
    }
    pub fn drain(&self) {
        let mut workers = lock(&self.workers);
        workers.clear();
        if let Some(scene) = self.scene.upgrade() {
            for (k, w) in &lock(&scene).browser.workers {
                workers.insert(k.clone(), w.tx.clone());
            }
        }
        for tx in workers.values() {
            let _ = send(tx, Job::Drain);
        }
        self.cfg.counts.wait();
    }
    pub fn advance_ms(&self, delta: u64) {
        self.drain();
        let t = self.cfg.now().saturating_add(delta);
        self.cfg.time.store(t, Ordering::SeqCst);
        self.clock.set_ms(t);
        if let Some(scene) = self.scene.upgrade() {
            let mut scene = lock(&scene);
            scene.finish_due_swap();
            scene.sync_browser();
        }
        self.drain()
    }
    fn job(&self, s: &str, l: &str, job: Job) -> StudioResult<u64> {
        self.drain();
        send(lock(&self.workers).get(&key(s, l)).ok_or("not_found")?, job)
    }
    pub fn step(&self, s: &str, l: &str, t: u64) -> StudioResult<u64> {
        self.job(s, l, Job::Step(t))
    }
    pub fn crash(&self, s: &str, l: &str) -> StudioResult<()> {
        self.job(s, l, Job::Crash).map(drop)
    }
    fn live(&self, s: &str, l: &str) -> StudioResult<Shared> {
        Ok(lock(self.scene.upgrade().ok_or("not_found")?.as_ref())
            .browser
            .get(&key(s, l))?
            .live
            .clone())
    }
    pub fn hold_next_frame(&self, s: &str, l: &str) -> StudioResult<()> {
        let live = self.live(s, l)?;
        lock(&live).hold_frame = true;
        *lock(&self.frame) = Some(live);
        Ok(())
    }
    pub fn release_frame(&self) -> StudioResult<()> {
        let live = lock(&self.frame).take().ok_or("not_found")?;
        let mut state = lock(&live);
        let frame = state.held_frame.take().ok_or("not_found")?;
        state.accept(frame, self.cfg.now());
        Ok(())
    }
    pub fn hold_next_reply(&self, s: &str, l: &str) -> StudioResult<()> {
        let live = self.live(s, l)?;
        lock(&live).hold_reply = true;
        *lock(&self.reply) = Some(live);
        Ok(())
    }
    pub fn release_reply(&self) -> StudioResult<()> {
        let live = lock(&self.reply).take().ok_or("not_found")?;
        lock(&live).held_reply.take().ok_or("not_found")?;
        Ok(())
    }
    pub fn take_events(&self) -> Vec<Event> {
        std::mem::take(&mut *lock(&self.cfg.events))
    }
}

pub struct BrowserCommand {
    slide: String,
    layer: String,
    op: Operation,
}
enum Operation {
    AudioStatus,
    Mute(bool),
    Status,
    Refresh,
    Begin(Kind),
    Approve(u64),
    Register(u64, String),
}
pub fn parse_browser_command(command: &str, args: &Value) -> StudioResult<BrowserCommand> {
    let invalid = "invalid_request";
    let args = if matches!(
        command,
        "get_browser_audio_status" | "set_browser_audio_muted"
    ) {
        if args.as_object().ok_or(invalid)?.len() != 1 {
            return Err(invalid.into());
        }
        &args["request"]
    } else {
        args
    };
    let len = args.as_object().ok_or(invalid)?.len();
    let string = |k: &str| args[k].as_str().map(str::to_owned).ok_or(invalid);
    let ticket = || {
        args["ticket"]
            .as_u64()
            .filter(|n| (1..=MAX).contains(n))
            .ok_or(invalid)
    };
    let op = match (command, len) {
        ("get_browser_audio_status", 2) => Operation::AudioStatus,
        ("set_browser_audio_muted", 3) => Operation::Mute(args["muted"].as_bool().ok_or(invalid)?),
        ("get_browser_source_status", 2) => Operation::Status,
        ("refresh_browser_source", 2) => Operation::Refresh,
        ("begin_browser_source_registration", 3) => Operation::Begin(match args["kind"].as_str() {
            Some("localhost") => Kind::Localhost,
            Some("local_html") => Kind::LocalHtml,
            _ => return Err(invalid.into()),
        }),
        ("approve_browser_localhost", 3) => Operation::Approve(ticket()?),
        ("register_browser_local_html", 4) => Operation::Register(ticket()?, string("html")?),
        _ => return Err(invalid.into()),
    };
    Ok(BrowserCommand {
        slide: string("slideId")?,
        layer: string("layerId")?,
        op,
    })
}
impl BrowserCommand {
    pub(crate) fn execute(self, engine: &StudioEngine) -> StudioResult<Value> {
        let (s, l) = (&self.slide, &self.layer);
        match self.op {
            Operation::AudioStatus => return Ok(json!(engine.get_browser_audio_status(s, l)?)),
            Operation::Mute(v) => engine.set_browser_audio_muted(s, l, v)?,
            Operation::Status => return Ok(json!(engine.get_browser_source_status(s, l)?)),
            Operation::Begin(k) => {
                return Ok(json!({"ticket":engine.begin_browser_source_registration(s,l,k)?}))
            }
            Operation::Refresh => engine.refresh_browser_source(s, l)?,
            Operation::Approve(n) => engine.approve_browser_localhost(s, l, n)?,
            Operation::Register(n, h) => engine.register_browser_local_html(s, l, n, &h)?,
        }
        Ok(Value::Null)
    }
}

#[cfg(test)]
#[test]
fn oversized_open_stays_blocked_until_reset() {
    let cfg = Arc::new(Config {
        extended: true,
        ..Config::new(std::env::current_exe().unwrap(), PathBuf::new(), true)
    });
    let mut binding = Binding::new(Source {
        css: Some(" ".repeat(8192)),
        url: None,
        w: 64,
        h: 64,
        fps: 30,
    });
    binding.active = true;
    binding.html = Some("\x01".repeat(1 << 20).into());
    let mut supervisor = Supervisor {
        cfg: cfg.clone(),
        cancelled: Arc::default(),
        k: key("slide", "browser"),
        peer: None,
        ping: 0,
        last_frame: 0,
    };
    binding.reconcile(&cfg, true);
    let generations = AtomicU64::new(0);
    supervisor
        .tick(&binding.live, Job::Wake, &generations)
        .unwrap();
    assert_eq!(generations.load(Ordering::Relaxed), 1);
    assert!(lock(&binding.live).state.reason == Some(Reason::BrowserOpenTooLarge));

    binding.reconcile(&cfg, false);
    {
        let live = lock(&binding.live);
        assert!(live.state.state == State::Blocked);
        assert!(live.state.reason == Some(Reason::BrowserOpenTooLarge));
        assert!(live.desired.is_none());
        assert_eq!(live.generation, None);
    }
    supervisor
        .tick(&binding.live, Job::Wake, &generations)
        .unwrap();
    assert_eq!(generations.load(Ordering::Relaxed), 1);

    binding.html = Some("short".into());
    binding.reconcile(&cfg, true);
    assert!(lock(&binding.live).state.state == State::Starting);
}

#[cfg(test)]
#[test]
fn css_edit_preserves_localhost_approval_and_local_html() {
    const URL: &str = "http://localhost:8080/overlay";
    const HTML: &str = "<p>Registered overlay</p>";
    const CSS: &str = "body { color: red; }";
    let host = std::env::var_os("FLAT_STREAM_S7_BROWSER_HOST")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let test = std::env::current_exe().unwrap();
            test.parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(format!("flat_browser_host{}", std::env::consts::EXE_SUFFIX))
        });

    for kind in [Kind::Localhost, Kind::LocalHtml] {
        let root = tempfile::tempdir().unwrap();
        let (engine, control) =
            StudioEngine::with_browser_host_p6a2_for_test(host.clone(), root.path().to_owned())
                .unwrap();
        let mut layer = Layer::new(
            "browser",
            "Browser",
            LayerKind::Browser {
                url: if kind == Kind::Localhost {
                    URL.into()
                } else {
                    String::new()
                },
                local_html: kind == Kind::LocalHtml,
                width: 64,
                height: 64,
                fps: 30,
                css: String::new(),
                shutdown_when_hidden: false,
                refresh_on_activate: false,
                audio_routing: Routing::Disabled,
            },
        );
        let mut slide = Slide::new("slide", "Slide");
        slide.layers.push(layer.clone());
        let project = flat_core::Project {
            slides: vec![slide],
            ..Default::default()
        };
        engine
            .import_project_json(&serde_json::to_string(&project).unwrap())
            .unwrap();
        let ticket = engine
            .begin_browser_source_registration("slide", "browser", kind)
            .unwrap();
        let source = match kind {
            Kind::Localhost => {
                // Policy accepts the hostname and pins its connection to IPv4 loopback.
                let target = check_url(URL, true).unwrap();
                assert_eq!((target.host.as_str(), target.port), ("127.0.0.1", 8080));
                engine
                    .approve_browser_localhost("slide", "browser", ticket)
                    .unwrap();
                json!({"kind":"localhost", "approved":true, "url":URL})
            }
            Kind::LocalHtml => {
                engine
                    .register_browser_local_html("slide", "browser", ticket, HTML)
                    .unwrap();
                json!({"kind":"local_html", "html":HTML})
            }
        };

        let first_frame = |css: &str| {
            assert_eq!(control.step("slide", "browser", 0).unwrap(), 1);
            let shared = control.live("slide", "browser").unwrap();
            let live = lock(&shared);
            assert!(live.state.state == State::Ready);
            let generation = live.generation.unwrap();
            let request = live.desired.as_ref().unwrap().request(generation);
            assert_eq!(request["source"], source);
            assert_eq!(request["css"], css);
            let (seq, frame) = live.frame.as_ref().unwrap();
            assert_eq!(*seq, 1);
            (generation, frame.clone())
        };
        let (before, old_frame) = first_frame("");
        let LayerKind::Browser { css, .. } = &mut layer.kind else {
            unreachable!()
        };
        *css = CSS.into();
        engine.update_layer("slide", layer).unwrap();
        assert!(lock(&control.live("slide", "browser").unwrap())
            .frame
            .is_none());
        let (after, new_frame) = first_frame(CSS);
        assert!(after > before);
        // The opaque fourth pixel's red channel depends on CSS and seq, never generation.
        assert_ne!(old_frame.data[12], new_frame.data[12]);
    }
}
