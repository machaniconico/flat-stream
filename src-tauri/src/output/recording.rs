use super::*;
use flat_output::{
    ffmpeg::{RecordingReservation, RecordingTarget},
    RecordingFileResult,
};
use std::sync::mpsc;

const ROLLOVER_WARNING: &str = "録画の自動分割に失敗しました";

#[doc(hidden)]
pub trait RecordingProbe: Send + Sync + 'static {
    fn segment_elapsed(&self, _segment_index: u32, default: Duration) -> Duration {
        default
    }
    fn muxed_file_len(&self, _path: &Path) -> Option<u64> {
        None
    }
    fn before_rollover_spawn(
        &self,
        _segment_index: u32,
        _reserved_path: &Path,
    ) -> Result<(), String> {
        Ok(())
    }
    fn ffmpeg_bin(&self) -> &str {
        "ffmpeg"
    }
}
pub(super) struct SystemProbe;
impl RecordingProbe for SystemProbe {}

struct Segment {
    number: u32,
    path: PathBuf,
    encoder: FfmpegOutput,
}

fn reserve(base: &Path, first: u32) -> StudioResult<(u32, PathBuf, RecordingReservation)> {
    let stem = base.file_stem().ok_or("Missing recording name")?;
    for number in first..=9999 {
        let mut name = stem.to_owned();
        name.push(format!("_part{number:03}"));

        if let Some(ext) = base.extension() {
            name.push(".");
            name.push(ext);
        }
        let path = base.with_file_name(name);
        match RecordingReservation::create(&path) {
            Ok(file) => return Ok((number, path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(err(e)),
        }
    }
    Err("No free recording part number".into())
}

struct Preparation {
    target: Arc<Mutex<Option<RecordingTarget>>>,
    cancelled: Arc<AtomicBool>,
    ready: mpsc::Receiver<StudioResult<Option<Segment>>>,
    worker: JoinHandle<()>,
}

struct Finalizer {
    target: RecordingTarget,
    worker: JoinHandle<StudioResult<()>>,
}

pub(super) struct Cleanup {
    pub(super) worker: JoinHandle<()>,
    pub(super) targets: CleanupTargets,
}

pub(super) struct CleanupTargets {
    files: Vec<RecordingTarget>,
    pending: Option<Arc<Mutex<Option<RecordingTarget>>>>,
}

impl CleanupTargets {
    pub(super) fn new(encoder: &FfmpegOutput, session: Option<&Session>) -> Self {
        let mut files: Vec<_> = encoder.recording_target().into_iter().collect();
        if let Some(session) = session {
            files.extend(session.finalizers.iter().map(|f| f.target.clone()));
        }
        // Preparation may publish its reservation after cleanup starts.
        let pending = session
            .and_then(|s| s.pending.as_ref())
            .map(|p| p.target.clone());
        Self { files, pending }
    }
}

impl Cleanup {
    pub(super) fn targets_file(&self, path: &Path) -> bool {
        !self.worker.is_finished()
            && (self.targets.files.iter().any(|t| t.targets_file(path))
                || self
                    .targets
                    .pending
                    .as_ref()
                    .is_some_and(|p| lock(p).as_ref().is_some_and(|t| t.targets_file(path))))
    }
}

pub(super) struct Session {
    base: PathBuf,
    path: PathBuf,
    number: u32,
    config: FfmpegConfig,
    probe: Arc<dyn RecordingProbe>,
    time_limit: Duration,
    size_limit: u64,
    remux: bool,
    segment_start: Duration,
    previous: OutputStats,
    pending: Option<Preparation>,
    finalizers: Vec<Finalizer>,
}

fn file_result(path: &Path) -> RecordingFileResult {
    RecordingFileResult {
        path: path.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

impl Session {
    pub(super) fn start(
        base: PathBuf,
        settings: &OutputConfig,
        config: FfmpegConfig,
        probe: Arc<dyn RecordingProbe>,
    ) -> StudioResult<Sink> {
        let (number, path, encoder) = if settings.split_minutes > 0 || settings.split_size_mb > 0 {
            let (number, path, file) = reserve(&base, 1)?;
            (number, path, file.start(config.clone()).map_err(err)?)
        } else {
            (
                0,
                base.clone(),
                FfmpegOutput::record_file(config.clone(), &base).map_err(err)?,
            )
        };
        let mut stats = encoder.stats();
        stats.render_dropped_frames = Some(0);
        stats.recording_files.push(file_result(&path));
        let session = Self {
            base,
            path,
            number,
            config,
            probe,
            time_limit: Duration::from_secs(u64::from(settings.split_minutes) * 60),
            size_limit: u64::from(settings.split_size_mb) * 1_000_000,
            remux: settings.record_format == RecordFormat::Mkv && settings.auto_remux_mp4,
            segment_start: Duration::ZERO,
            previous: OutputStats {
                render_dropped_frames: Some(0),
                encode_dropped_frames: Some(0),
                ..Default::default()
            },
            pending: None,
            finalizers: Vec::new(),
        };
        Ok(Sink {
            session: Some(session),
            encoder: Some(encoder),
            stats,
            started: Some(Instant::now()),
            ..Sink::default()
        })
    }

    pub(super) fn targets_file(&self, path: &Path) -> bool {
        self.pending.as_ref().is_some_and(|p| {
            lock(&p.target)
                .as_ref()
                .is_some_and(|t| t.targets_file(path))
        }) || self.finalizers.iter().any(|f| f.target.targets_file(path))
    }

    fn prepare(&self) -> StudioResult<Preparation> {
        let base = self.base.clone();
        let first = self.number + 1;
        let config = self.config.clone();
        let probe = self.probe.clone();
        let target = Arc::new(Mutex::new(None));
        let reserved = target.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stopping = cancelled.clone();
        let (send, ready) = mpsc::channel();
        let worker = thread::Builder::new()
            .spawn(move || {
                let result = (|| {
                    let (number, path, file) = reserve(&base, first)?;
                    *lock(&reserved) = Some(file.target());
                    probe.before_rollover_spawn(number, &path)?;
                    if stopping.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    let encoder = file.start(config).map_err(err)?;
                    Ok(Some(Segment {
                        number,
                        path,
                        encoder,
                    }))
                })();
                let _ = send.send(result);
            })
            .map_err(err)?;
        Ok(Preparation {
            target,
            cancelled,
            ready,
            worker,
        })
    }

    fn handoff(
        &mut self,
        encoder: &mut FfmpegOutput,
        stats: &mut OutputStats,
        dropped: &mut u64,
        elapsed: Duration,
    ) {
        let Some(pending) = &self.pending else { return };
        let result = match pending.ready.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("Recording preparation stopped".into()),
        };
        self.pending = None;
        match result {
            Ok(None) => (),
            Ok(Some(next)) => {
                let old = std::mem::replace(encoder, next.encoder);
                let mut completed = old.stats();
                Sink::add_render_drops(&mut completed, std::mem::take(dropped));
                crate::multistream::add_counts(&mut self.previous, &completed);
                // A failed first write must still freeze the completed segment.
                stats.dropped_frames = self.previous.dropped_frames;
                stats.render_dropped_frames = self.previous.render_dropped_frames;
                stats.encode_dropped_frames = self.previous.encode_dropped_frames;
                self.finalizers.push(Finalizer {
                    target: old.recording_target().expect("recording file"),
                    worker: thread::spawn(move || old.finish().map(drop).map_err(err)),
                });
                self.number = next.number;
                self.path = next.path;
                self.segment_start = elapsed;
                stats.recording_files.push(file_result(&self.path));
            }
            Err(_) => stats.warning = Some(ROLLOVER_WARNING.into()),
        }
    }

    fn update(&mut self, mut current: OutputStats, stats: &mut OutputStats, elapsed: Duration) {
        let mut totals = self.previous.clone();
        // The sink adds the active segment's render drops at snapshot time.
        current.render_dropped_frames = Some(0);
        crate::multistream::add_counts(&mut totals, &current);
        totals.started_at_ms = stats.started_at_ms;
        totals.live = true;
        totals.recording_files = std::mem::take(&mut stats.recording_files);
        totals.warning = stats.warning.take();
        *stats = totals;
        if self.number == 0
            || current.video_frames == 0
            || self.pending.is_some()
            || stats.warning.is_some()
        {
            return;
        }
        let time_hit = !self.time_limit.is_zero()
            && self
                .probe
                .segment_elapsed(self.number, elapsed.saturating_sub(self.segment_start))
                >= self.time_limit;
        let size_hit = self.size_limit > 0
            && self
                .probe
                .muxed_file_len(&self.path)
                .or_else(|| self.path.metadata().ok().map(|m| m.len()))
                .is_some_and(|n| n >= self.size_limit);
        if time_hit || size_hit {
            match self.prepare() {
                Ok(pending) => self.pending = Some(pending),
                Err(_) => stats.warning = Some(ROLLOVER_WARNING.into()),
            }
        }
    }

    // Called outside the scene lock on stop, restart, or encoder failure.
    pub(super) fn finish(
        self,
        encoder: Option<FfmpegOutput>,
        stats: &mut OutputStats,
    ) -> StudioResult<()> {
        if let Some(pending) = self.pending {
            pending.cancelled.store(true, Ordering::Release);
            let _ = pending.worker.join();
            match pending.ready.recv() {
                Ok(Ok(None)) => (),
                Ok(Ok(Some(unused))) => {
                    let target = unused.encoder.recording_target();
                    drop(unused);
                    if let Some(target) = target {
                        target.remove_if_empty();
                    }
                }
                Ok(Err(_)) | Err(_) => stats.warning = Some(ROLLOVER_WARNING.into()),
            }
        }
        let mut result = Ok(());
        for part in self.finalizers {
            let finished = part
                .worker
                .join()
                .unwrap_or_else(|_| Err("Recording finalizer panicked".into()));
            result = result.and(finished);
        }
        if let Some(encoder) = encoder {
            result.and(encoder.finish().map(drop).map_err(err))?;
            if self.remux {
                for file in &mut stats.recording_files {
                    *file = flat_output::remux_to_mp4(&file.path, &self.config.ffmpeg_bin);
                    if let Some(warning) = &file.warning {
                        stats.warning.get_or_insert_with(|| warning.clone());
                    }
                }
            }
        }
        Ok(())
    }
}

impl Sink {
    pub(super) fn check_rollover_warning(&mut self) {
        if self.stats.warning.as_deref() == Some(ROLLOVER_WARNING) {
            self.error_code = Some(Code::EncoderFailed);
            self.error = Some(Code::EncoderFailed.message().into());
        }
    }

    pub(super) fn write(&mut self, frame: &Frame, audio: &[&[f32]]) {
        let Some(start) = self.started else { return };
        let elapsed = self.accumulated + start.elapsed();
        if let Some(encoder) = &mut self.encoder {
            if let Some(session) = &mut self.session {
                session.handoff(encoder, &mut self.stats, &mut self.dropped, elapsed);
            }
            match encoder.write_realtime_tracks(frame, audio) {
                Ok(()) => {
                    if let Some(session) = &mut self.session {
                        session.update(encoder.stats(), &mut self.stats, elapsed);
                        self.check_rollover_warning();
                    } else {
                        self.stats = encoder.stats();
                    }
                }
                Err(error) => self.fail(err(error)),
            }
        }
    }
}
