//! The transition owns the only durable handles to its visual generation and cue.
//! Workers never need a scene lock. Replacing a handle invalidates late results.
use super::{lock, CaptureDevices, StudioEngine, StudioState, Transition};
use flat_audio::soundboard::Voice;
use flat_core::{MagicMoveTransition, TransitionKind};
use flat_render::Frame;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex, Weak},
    time::{Duration, Instant},
};

#[doc(hidden)]
pub struct StingerTestClock {
    origin: Instant,
    now: Arc<Mutex<Instant>>,
}

impl StingerTestClock {
    pub fn set_ms(&self, ms: u64) {
        *lock(&self.now) = self.origin + Duration::from_millis(ms);
    }

    pub fn drain_assets(&self, engine: &StudioEngine) {
        let (audio, visual) = {
            let scene = lock(&engine.scene);
            (
                scene.assets.audio.jobs.clone(),
                scene.assets.visual.jobs.clone(),
            )
        };
        drain(&audio);
        drain(&visual);
    }
}

impl StudioEngine {
    #[doc(hidden)]
    pub fn new_with_stinger_test_clock() -> (Self, StingerTestClock) {
        let engine = Self::with_capture_devices(CaptureDevices::default());
        let origin = Instant::now();
        let now = Arc::new(Mutex::new(origin));
        lock(&engine.scene).assets.clock = Some(now.clone());
        (engine, StingerTestClock { origin, now })
    }
}

fn extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case(ext))
}

fn still(path: &Path) -> bool {
    extension(path, "png") || extension(path, "webp")
}

fn sequence(path: &Path) -> Vec<PathBuf> {
    let Ok(dir) = path.read_dir() else {
        return if still(path) && path.is_file() {
            vec![path.to_owned()]
        } else {
            vec![]
        };
    };
    let mut files = Vec::new();
    for (index, entry) in dir.enumerate() {
        if index >= 4096 {
            return vec![];
        }
        let Ok(entry) = entry else { continue };
        let file = entry.path();
        if !still(&file) || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Some(stem) = file.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let digits = stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        if let Ok(number) = stem[digits..].parse::<u64>() {
            files.push((number, file));
        }
    }
    files.sort_unstable_by(|(a, x), (b, y)| {
        a.cmp(b).then_with(|| x.file_name().cmp(&y.file_name()))
    });
    files.into_iter().map(|(_, file)| file).collect()
}

fn wave(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        let mut name = path.file_name()?.to_owned();
        name.push(".wav");
        Some(path.with_file_name(name))
    } else if extension(path, "wav") {
        Some(path.to_owned())
    } else {
        still(path).then(|| path.with_extension("wav"))
    }
}

type Job = Box<dyn FnOnce() + Send>;
type Jobs = Arc<Mutex<VecDeque<(Slot, Job)>>>;
#[derive(PartialEq)]
enum Slot {
    Preview,
    Program,
    Cue,
}

fn drain(jobs: &Jobs) {
    loop {
        let job = lock(jobs).pop_front();
        let Some((_, run)) = job else { break };
        run();
    }
}

#[derive(Default)]
pub(super) struct Assets {
    clock: Option<Arc<Mutex<Instant>>>,
    visual: Worker,
    audio: Worker,
    cache: Arc<Mutex<VecDeque<Entry>>>,
}

impl Assets {
    pub(super) fn now(&self) -> Instant {
        self.clock.as_ref().map_or_else(Instant::now, |t| *lock(t))
    }

    fn submit(&mut self, slot: Slot, job: Job) {
        // A stalled image decoder must not delay the live WAV.
        let worker = if slot == Slot::Cue {
            &mut self.audio
        } else {
            &mut self.visual
        };
        worker.submit(slot, job, self.clock.is_some());
    }
}

#[derive(Default)]
struct Worker {
    jobs: Jobs,
    wake: Option<mpsc::SyncSender<()>>,
}

impl Worker {
    // At most one queued request per slot, even during rapid scrubbing.
    fn submit(&mut self, slot: Slot, job: Job, manual: bool) {
        {
            let mut jobs = lock(&self.jobs);
            jobs.retain(|(key, _)| *key != slot);
            jobs.push_back((slot, job));
        }
        if manual {
            return;
        }
        let tx = self.wake.get_or_insert_with(|| {
            let jobs = self.jobs.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            let _ = std::thread::Builder::new()
                .name("stinger".into())
                .spawn(move || {
                    while rx.recv().is_ok() {
                        drain(&jobs);
                    }
                });
            tx
        });
        let _ = tx.try_send(());
    }
}

struct Entry {
    owner: Weak<Visual>,
    index: usize,
    frame: Option<Arc<Frame>>,
    prefetch_attempted: bool,
}

impl Entry {
    fn matches(&self, owner: &Arc<Visual>, index: usize) -> bool {
        self.index == index && self.owner.ptr_eq(&Arc::downgrade(owner))
    }
    fn current(&self) -> bool {
        self.owner.upgrade().is_some_and(|v| {
            v.files
                .get()
                .is_some_and(|files| v.index(files.len()) == self.index)
        })
    }

    fn bytes(&self) -> usize {
        self.frame.as_ref().map_or(0, |f| f.data.len())
    }
}

pub(super) struct Visual {
    path: String,
    files: std::sync::OnceLock<Vec<PathBuf>>,
    requested: Mutex<(u64, u64)>,
}

impl Visual {
    fn index(&self, count: usize) -> usize {
        let (elapsed, duration) = *lock(&self.requested);
        (u128::from(elapsed) * count as u128 / u128::from(duration)) as usize
    }

    fn prepare(self: &Arc<Self>, cache: &Mutex<VecDeque<Entry>>) {
        let files = self.files.get_or_init(|| sequence(Path::new(&self.path)));
        let current = self.index(files.len());
        for (i, path) in files.iter().enumerate().skip(current).take(2) {
            if Arc::strong_count(self) == 1 || self.index(files.len()) != current {
                return;
            }
            {
                let mut frames = lock(cache);
                if i != current {
                    // Only try once per current slot, even if both frames cannot fit.
                    let Some(hit) = frames.iter_mut().find(|e| e.matches(self, current)) else {
                        return;
                    };
                    if hit.prefetch_attempted {
                        return;
                    }
                    hit.prefetch_attempted = true;
                }
                if frames.iter().any(|e| e.matches(self, i)) {
                    continue;
                }
            }
            let frame = Frame::decode_still(path)
                .filter(|f| flat_render::canvas_size_supported(f.width, f.height))
                .map(Arc::new);
            if Arc::strong_count(self) == 1 {
                return;
            }
            let entry = Entry {
                owner: Arc::downgrade(self),
                index: i,
                frame,
                prefetch_attempted: false,
            };
            let mut frames = lock(cache);
            frames.retain(|e| e.owner.strong_count() > 0);
            let mut bytes = frames.iter().map(Entry::bytes).sum::<usize>() + entry.bytes();
            while frames.len() >= 64 || bytes > 128 * 1024 * 1024 {
                // Never evict a displayed frame to make room for prefetch.
                let Some(old) = frames.iter().position(|e| !e.current()) else {
                    return;
                };
                bytes -= frames.remove(old).unwrap().bytes();
            }
            frames.push_back(entry);
        }
    }

    fn request(
        self: &Arc<Self>,
        assets: &mut Assets,
        program: bool,
        elapsed: u64,
        duration: u64,
    ) -> Option<Arc<Frame>> {
        *lock(&self.requested) = (elapsed, duration);
        let mut frame = None;
        if let Some(files) = self.files.get() {
            if files.is_empty() {
                return None;
            }
            let i = self.index(files.len());
            let cache = assets.cache.try_lock().ok()?;
            if let Some(hit) = cache.iter().find(|e| e.matches(self, i)) {
                frame = hit.frame.clone();
                if i + 1 == files.len() || hit.prefetch_attempted {
                    return frame;
                }
            }
        }
        let owner = Arc::downgrade(self);
        let cache = assets.cache.clone();
        assets.submit(
            if program {
                Slot::Program
            } else {
                Slot::Preview
            },
            Box::new(move || {
                if let Some(visual) = owner.upgrade() {
                    visual.prepare(&cache);
                }
            }),
        );
        frame
    }
}

pub(super) struct Cue {
    format: (u64, u32, u16),
    ready: Arc<Mutex<Option<Voice>>>,
}

impl Transition {
    pub(super) fn overlay(
        &mut self,
        assets: &mut Assets,
        target: &MagicMoveTransition,
        elapsed: u64,
    ) -> Option<Arc<Frame>> {
        let timing = self.timing.as_ref().unwrap_or(target);
        let path = timing.stinger.as_ref().map_or("", |s| s.path.as_str());
        if timing.kind != TransitionKind::Stinger
            || elapsed >= timing.duration_ms
            || path.is_empty()
        {
            self.visual = None;
            return None;
        }
        if self.visual.as_ref().is_none_or(|v| v.path != path) {
            self.visual = Some(Arc::new(Visual {
                path: path.to_owned(),
                files: Default::default(),
                requested: Mutex::new((elapsed, timing.duration_ms)),
            }));
        }
        self.visual
            .as_ref()?
            .request(assets, self.timing.is_some(), elapsed, timing.duration_ms)
    }
}

impl StudioState {
    pub(super) fn prepare_stinger(
        &mut self,
        program: bool,
        target: &MagicMoveTransition,
        activation: bool,
    ) {
        let slot = if program {
            &mut self.program_transition
        } else {
            &mut self.transition
        };
        let Some(t) = slot else { return };
        let elapsed = t.elapsed(self.assets.now());
        t.overlay(&mut self.assets, target, elapsed);
        let timing = t.timing.as_ref().unwrap_or(target);
        if timing.kind != TransitionKind::Stinger || elapsed >= timing.duration_ms {
            t.cue = None;
            return;
        }
        if !activation || (!program && self.studio_mode) {
            return;
        }
        let Some(config) = timing
            .stinger
            .as_ref()
            .filter(|c| c.audio_enabled && c.audio_volume > 0. && !c.path.is_empty())
        else {
            return;
        };
        let gain = config.audio_volume;
        let path = PathBuf::from(&config.path);
        let (rate, channels) = (self.mixer.sample_rate(), self.mixer.channels());
        let ready = Arc::new(Mutex::new(None));
        let result = Arc::downgrade(&ready);
        t.cue = Some(Cue {
            format: (self.project_epoch, rate, channels),
            ready,
        });
        self.assets.submit(
            Slot::Cue,
            Box::new(move || {
                if result.strong_count() == 0 {
                    return;
                }
                let voice = wave(&path).and_then(|p| {
                    super::soundboard::prepare_cue(p.to_str()?, gain, rate, channels)
                });
                if let Some(ready) = result.upgrade() {
                    *lock(&ready) = voice;
                }
            }),
        );
    }

    pub(super) fn enqueue_stinger(&mut self) {
        let preview = self
            .selected
            .as_deref()
            .and_then(|id| self.project.slide(id));
        let slot = if self.studio_mode {
            &mut self.program_transition
        } else {
            &mut self.transition
        };
        let Some(t) = slot else { return };
        let Some(cue) = &t.cue else { return };
        let timing = t.timing.as_ref().or_else(|| preview.map(|s| &s.transition));
        if timing.is_none_or(|timing| t.elapsed(self.assets.now()) >= timing.duration_ms)
            || cue.format
                != (
                    self.project_epoch,
                    self.mixer.sample_rate(),
                    self.mixer.channels(),
                )
        {
            t.cue = None;
            return;
        }
        let voice = lock(&cue.ready).take();
        if let Some(voice) = voice {
            t.cue = None;
            self.soundboard.enqueue(voice);
        }
    }
}
