use crate::{
    engine::{lock, StudioEngine, StudioResult},
    output::OutputPipeline,
};
use flat_core::{
    redact_stream_secrets, stream_url_base_for_storage, valid_stream_target_id, DualCanvasConfig,
    OutputConfig, StreamOrientation, StreamPlatform, StreamTarget, VideoEncoderKind,
    MAX_STREAM_TARGETS,
};
use flat_output::{FfmpegConfig, FfmpegOutput, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    sync::{Arc, Once},
    thread::{self, JoinHandle},
    time::Instant,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub enabled: bool,
    pub initial_delay_ms: u64,
    pub max_delay_ms: u64,
    pub max_attempts: u32,
    pub stable_after_ms: u64,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            ..Self::disabled()
        }
    }
}

impl ReconnectPolicy {
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            initial_delay_ms: 1_000,
            max_delay_ms: 16_000,
            max_attempts: 5,
            stable_after_ms: 10_000,
        }
    }

    /// One-based, deterministic exponential backoff.
    pub fn delay_ms(&self, attempt: u32) -> Option<u64> {
        if !self.enabled || attempt == 0 || attempt > self.max_attempts {
            return None;
        }
        let factor = 1u64.checked_shl(attempt - 1).unwrap_or(u64::MAX);
        Some(
            self.initial_delay_ms
                .saturating_mul(factor)
                .min(self.max_delay_ms),
        )
    }
}

/// Called under the scene lock. Implementations must never block or call the engine.
pub trait ReconnectClock: Send + Sync + 'static {
    fn now_ms(&self) -> u64;
}

pub struct SystemReconnectClock(Instant);

impl SystemReconnectClock {
    pub fn new() -> Self {
        Self(Instant::now())
    }
}

impl Default for SystemReconnectClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectClock for SystemReconnectClock {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}

#[derive(Clone)]
pub struct StreamResilience {
    pub policy: ReconnectPolicy,
    pub clock: Arc<dyn ReconnectClock>,
}

impl Default for StreamResilience {
    fn default() -> Self {
        Self::new(
            ReconnectPolicy::default(),
            Arc::new(SystemReconnectClock::new()),
        )
    }
}

impl StreamResilience {
    pub fn new(policy: ReconnectPolicy, clock: Arc<dyn ReconnectClock>) -> Self {
        Self { policy, clock }
    }

    pub fn disabled() -> Self {
        Self {
            policy: ReconnectPolicy::disabled(),
            ..Self::default()
        }
    }
}

fn default_true() -> bool {
    true
}

/// コマンド引数専用。Serialize を実装しない。Debug は手書きでキーを出さない。
#[derive(Clone, Deserialize)]
pub struct StreamTargetRequest {
    pub id: String,
    pub platform: StreamPlatform,
    #[serde(default)]
    pub name: String,
    pub orientation: StreamOrientation,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub url_base: Option<String>,
    #[serde(default)]
    pub stream_key: Option<String>,
    #[serde(default)]
    pub url: Option<String>, // 統合 URL
    #[serde(default)]
    pub video_bitrate_kbps: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StreamTargetStatus {
    pub id: String,
    pub name: String,
    pub platform: StreamPlatform,
    pub orientation: StreamOrientation,
    pub endpoint: String, // stream_url_base_for_storage(解決済み URL)
    pub width: u32,
    pub height: u32,
    pub video_bitrate_kbps: u32, // 実効値
    pub live: bool,
    pub frames_written: u64,
    pub dropped_frames: u64,
    pub elapsed_ms: u64,
    pub last_error: Option<String>, // redact 済み
    pub reconnecting: bool,
    pub reconnect_attempts: u32,
    pub next_retry_in_ms: Option<u64>,
}

#[doc(hidden)]
pub trait StreamEncoder: Send {
    /// ブロックしてはならない(バックログ時は内部で drop して Ok)
    fn write(&mut self, frame: &flat_render::Frame, audio: &[&[f32]]) -> Result<(), OutputError>;
    fn encoder_kind(&self) -> Option<VideoEncoderKind> {
        None
    }
    fn stats(&self) -> OutputStats;
    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError>;
}
#[doc(hidden)]
pub type StreamSpawner =
    dyn Fn(&FfmpegConfig, &StreamUrl) -> Result<Box<dyn StreamEncoder>, OutputError> + Send + Sync;

impl StreamEncoder for FfmpegOutput {
    fn write(&mut self, frame: &Frame, audio: &[&[f32]]) -> Result<(), OutputError> {
        self.write_realtime_tracks(frame, audio)
    }
    fn stats(&self) -> OutputStats {
        self.stats().clone()
    }
    fn encoder_kind(&self) -> Option<VideoEncoderKind> {
        Some(self.config().encoder)
    }
    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        (*self).finish()
    }
}
pub(crate) fn spawn_stream(
    config: &FfmpegConfig,
    url: &StreamUrl,
) -> Result<Box<dyn StreamEncoder>, OutputError> {
    let mut config = config.clone();
    config.extra_output_args = vec!["-rw_timeout".into(), "5000000".into()];
    Ok(Box::new(FfmpegOutput::stream_url(config, url.as_str())?))
}
impl std::fmt::Debug for StreamTargetRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamTargetRequest")
            .field("id", &self.id)
            .field(
                "url_base",
                &self.url_base.as_deref().map(stream_url_base_for_storage),
            )
            .field("url", &self.url.as_deref().map(stream_url_base_for_storage))
            .field("stream_key", &"***")
            .finish_non_exhaustive()
    }
}
pub(crate) fn validate_ids<'a>(
    ids: impl ExactSizeIterator<Item = &'a str> + Clone,
) -> StudioResult<()> {
    if ids.len() > MAX_STREAM_TARGETS {
        return Err("At most 4 stream targets are supported".into());
    }
    if ids.clone().any(|id| !valid_stream_target_id(id)) {
        return Err("Stream target id must be 1-64 characters of A-Z, a-z, 0-9, '-' or '_'".into());
    }
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id) {
            return Err(format!("Duplicate stream target id '{id}'"));
        }
    }
    Ok(())
}
fn wire(value: impl Serialize) -> String {
    serde_json::to_value(value)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}
fn orientation(id: &str, platform: StreamPlatform, o: StreamOrientation) -> StudioResult<()> {
    if !platform.allowed_orientations().contains(&o) {
        return Err(format!(
            "Stream target '{id}': {} does not support {} output",
            wire(platform),
            wire(o)
        ));
    }
    Ok(())
}
fn bitrate(id: &str, v: Option<u32>) -> StudioResult<()> {
    if v.is_some_and(|v| !(100..=200000).contains(&v)) {
        return Err(format!(
            "Stream target '{id}' video bitrate must be between 100 and 200000 kbps"
        ));
    }
    Ok(())
}
impl StudioEngine {
    pub fn set_stream_targets(
        &self,
        mut targets: Vec<StreamTarget>,
    ) -> StudioResult<Vec<StreamTarget>> {
        validate_ids(targets.iter().map(|t| t.id.as_str()))?;
        for t in &mut targets {
            orientation(&t.id, t.platform, t.orientation)?;
            bitrate(&t.id, t.video_bitrate_kbps)?;
            t.sanitize();
        }
        lock(&self.scene).project.stream_targets = targets.clone();
        Ok(targets)
    }
}

pub(crate) struct Resolved {
    config: FfmpegConfig,
    url: StreamUrl,
    key: String,
    status: StreamTargetStatus,
}
impl StreamTargetRequest {
    pub(crate) fn resolve(
        self,
        settings: &OutputConfig,
        dual: &DualCanvasConfig,
    ) -> StudioResult<Resolved> {
        let id = self.id;
        orientation(&id, self.platform, self.orientation)?;
        let base = self.url_base.as_deref().unwrap_or_default().trim();
        let key = self.stream_key.unwrap_or_default();
        let mut raw = self.url.unwrap_or_default();
        let srt = base.to_ascii_lowercase().starts_with("srt://");
        if (!raw.is_empty() && (!base.is_empty() || !key.is_empty())) || (srt && !key.is_empty()) {
            return Err(format!(
                "Stream target '{id}' must use either url or url_base with stream_key"
            ));
        }
        if raw.is_empty() {
            if base.is_empty() {
                return Err(format!("Stream target '{id}' requires a stream URL"));
            }
            if !srt && self.platform.requires_stream_key() && key.is_empty() {
                return Err(format!("Stream target '{id}' requires a stream key"));
            }
            raw = if key.is_empty() {
                base.to_owned()
            } else {
                format!(
                    "{}/{}",
                    base.trim_end_matches('/'),
                    key.trim_start_matches('/')
                )
            };
        }
        let url = StreamUrl::parse(&raw)
            .map_err(|_| format!("Stream target '{id}' has an invalid stream URL"))?;
        let rate = self
            .video_bitrate_kbps
            .unwrap_or(settings.video_bitrate_kbps);
        bitrate(&id, Some(rate))?;
        let rate = rate.min(settings.rate_control.target_limit());
        let canvas = match self.orientation {
            StreamOrientation::Landscape => &dual.landscape,
            StreamOrientation::Portrait => &dual.portrait,
        };
        let (width, height) = (canvas.width, canvas.height);
        let invalid = || {
            format!(
                "Stream target '{id}': {} canvas {width}x{height} is not a supported output size",
                wire(self.orientation)
            )
        };
        let mut config = OutputPipeline::config(settings)
            .map_err(|error| format!("Stream target '{id}': {error}"))?;
        config.validate_stream(&url).map_err(|e| e.to_string())?;
        config.width = width;
        config.height = height;
        // Slot names are labels. Orient the fixed edges to the actual source.
        if let (Some(a), Some(b)) = (config.output_width, config.output_height) {
            let (long, short) = (a.max(b), a.min(b));
            let (w, h) = if width >= height {
                (long, short)
            } else {
                (short, long)
            };
            config.output_width = Some(w);
            config.output_height = Some(h);
        }
        config.video_bitrate_kbps = rate;
        config.max_bitrate_kbps = config
            .max_bitrate_kbps
            .map(|peak| peak.clamp(config.rate_control.minimum_peak(rate), 200_000));
        config.validate().map_err(|error| {
            if !flat_core::canvas_size_supported(width, height) || width & 1 != 0 || height & 1 != 0 {
                invalid()
            } else {
                format!("Stream target '{id}': {error}")
            }
        })?;
        let (width, height) = config
            .validated_output_size()
            .map_err(|error| format!("Stream target '{id}': {error}"))?;
        // A separate key can be the very first path segment on a bare host.
        let endpoint = stream_url_base_for_storage(if key.is_empty() { &raw } else { base });
        let mut def = StreamTarget {
            name: self.name,
            ..Default::default()
        };
        def.sanitize();
        Ok(Resolved {
            config,
            url,
            key,
            status: StreamTargetStatus {
                id,
                name: def.name,
                platform: self.platform,
                orientation: self.orientation,
                endpoint,
                width,
                height,
                video_bitrate_kbps: rate,
                live: false,
                frames_written: 0,
                dropped_frames: 0,
                elapsed_ms: 0,
                last_error: None,
                reconnecting: false,
                reconnect_attempts: 0,
                next_retry_in_ms: None,
            },
        })
    }
}

// Never forward unstructured stderr. It may contain arbitrary fragments of the URL.
fn diagnostic(error: OutputError) -> String {
    match error {
        OutputError::FfmpegFailed { .. } => "Stream encoder failed".into(),
        OutputError::InvalidRtmpUrl(_) => "Invalid stream URL".into(),
        OutputError::FfmpegNotFound(_) => "FFmpeg not found".into(),
        OutputError::FfmpegSpawn { .. } => "Could not start FFmpeg".into(),
        OutputError::Io { .. } => "Stream connection failed".into(),
        OutputError::InvalidConfig(_) => "Invalid encoder configuration".into(),
        other => other.to_string(),
    }
}
#[derive(Default)]
pub(crate) struct StreamSink {
    pub encoder: Option<Box<dyn StreamEncoder>>,
    pub stats: OutputStats,
    pub error: Option<String>,
    pub dropped: u64,
    started: Option<Instant>,
    secrets: Vec<String>,
    cleanup: Option<JoinHandle<()>>,
}
impl StreamSink {
    pub fn start(
        config: &FfmpegConfig,
        url: &StreamUrl,
        key: String,
        spawn: &StreamSpawner,
    ) -> Self {
        let mut secrets = vec![
            url.as_str().into(),
            key,
            url.path()
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .trim_start_matches('/')
                .split_once('/')
                .map_or("", |(_, tail)| tail)
                .into(),
        ];
        if let Some((_, query)) = url.path().split_once('?') {
            secrets.extend(
                query
                    .split('&')
                    .filter_map(|part| part.split_once('=').map(|(_, value)| value.to_owned())),
            );
        }
        secrets.retain(|s| !s.is_empty());
        let mut sink = Self {
            secrets,
            ..Default::default()
        };
        match spawn(config, url) {
            Ok(enc) => sink.install(enc),
            Err(error) => sink.fail(diagnostic(error)),
        }
        sink
    }
    fn install(&mut self, enc: Box<dyn StreamEncoder>) {
        self.stats = enc.stats();
        self.stats.live = true;
        self.started = Some(Instant::now());
        self.encoder = Some(enc);
        self.dropped = 0;
        self.error = None;
    }
    pub fn contains_secret(&self, text: &str) -> bool {
        self.secrets.iter().any(|secret| text.contains(secret))
    }

    pub fn live(&self) -> bool {
        self.encoder.is_some()
    }
    pub fn snapshot(&self) -> OutputStats {
        let mut s = self.stats.clone();
        if let Some(at) = self.started {
            s.elapsed_ms = at.elapsed().as_millis() as u64;
            s.dropped_frames += self.dropped;
        }
        s
    }
    pub fn write(&mut self, frame: &Frame, audio: &[f32]) {
        if let Some(enc) = &mut self.encoder {
            match enc.write(frame, &[audio]) {
                Ok(()) => self.stats = enc.stats(),
                Err(e) => self.fail(diagnostic(e)),
            }
        }
    }
    pub fn fail(&mut self, msg: String) {
        self.error = Some(redact_stream_secrets(
            &msg,
            &self.secrets.iter().map(String::as_str).collect::<Vec<_>>(),
        ));
        self.freeze();
        if let Some(enc) = self.encoder.take() {
            // Let siblings advance while a failed encoder drains. Explicit stop
            // joins this thread after releasing the scene lock.
            self.cleanup = Some(thread::spawn(move || {
                let _ = enc.finish();
            }));
        }
    }
    fn freeze(&mut self) {
        self.stats = self.snapshot();
        self.stats.live = false;
        self.started = None;
    }
    pub fn finish(&mut self) {
        if let Some(enc) = self.encoder.take() {
            self.freeze();
            match enc.finish() {
                Ok(mut stats) => {
                    stats.live = false;
                    stats.elapsed_ms = self.stats.elapsed_ms;
                    stats.dropped_frames += self.dropped;
                    self.stats = stats;
                }
                Err(e) => self.fail(diagnostic(e)),
            }
        }
        if let Some(cleanup) = self.cleanup.take() {
            let _ = cleanup.join();
        }
        self.secrets.clear();
    }
}

// The default panic hook prints the payload before join can discard it. Filter
// only the spawner call on our dedicated thread, preserving the host hook elsewhere.
fn respawn(
    spawn: &StreamSpawner,
    config: &FfmpegConfig,
    url: &StreamUrl,
) -> Result<Box<dyn StreamEncoder>, OutputError> {
    thread_local! { static SPAWNING: Cell<bool> = const { Cell::new(false) }; }
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !SPAWNING.get() {
                previous(info);
            }
        }));
    });
    SPAWNING.set(true);
    let result = spawn(config, url);
    SPAWNING.set(false);
    result
}

enum RetryState {
    Idle,
    Waiting(u64),
    Spawning(JoinHandle<Result<Box<dyn StreamEncoder>, OutputError>>),
    Probation { since: u64, wrote: bool },
}

struct Retry {
    config: FfmpegConfig,
    url: StreamUrl,
    spawn: Arc<StreamSpawner>,
    resilience: StreamResilience,
    state: RetryState,
}

impl Retry {
    fn remaining(&self) -> Option<u64> {
        match self.state {
            RetryState::Waiting(deadline) => {
                Some(deadline.saturating_sub(self.resilience.clock.now_ms()))
            }
            RetryState::Spawning(_) => Some(0),
            _ => None,
        }
    }

    fn schedule(&mut self, attempts: &mut u32) {
        self.state = RetryState::Idle;
        let Some(next) = attempts.checked_add(1) else {
            return;
        };
        let Some(delay) = self.resilience.policy.delay_ms(next) else {
            return;
        };
        *attempts = next;
        self.state = RetryState::Waiting(self.resilience.clock.now_ms().saturating_add(delay));
    }

    fn check_stable(&mut self, attempts: &mut u32) {
        if let RetryState::Probation { since, wrote: true } = self.state {
            if self.resilience.clock.now_ms().saturating_sub(since)
                >= self.resilience.policy.stable_after_ms
            {
                *attempts = 0;
                self.state = RetryState::Idle;
            }
        }
    }
}

pub(crate) struct Target {
    pub sink: StreamSink,
    info: StreamTargetStatus,
    source_size: (u32, u32),
    retry: Option<Retry>,
    previous: OutputStats,
}

impl Target {
    pub fn start(
        r: Resolved,
        spawn: &StreamSpawner,
        retry: Option<(Arc<StreamSpawner>, StreamResilience)>,
    ) -> Self {
        let source_size = (r.config.width, r.config.height);
        let sink = StreamSink::start(&r.config, &r.url, r.key, spawn);
        let retry = retry
            .filter(|_| sink.live())
            .map(|(spawn, resilience)| Retry {
                config: r.config,
                url: r.url,
                spawn,
                resilience,
                state: RetryState::Idle,
            });
        let previous = OutputStats {
            started_at_ms: sink.stats.started_at_ms,
            ..OutputStats::default()
        };
        Self {
            sink,
            info: r.status,
            source_size,
            retry,
            previous,
        }
    }
    pub fn id(&self) -> &str {
        &self.info.id
    }
    pub fn size(&self) -> (u32, u32) {
        self.source_size
    }
    pub fn active(&self) -> bool {
        self.sink.live()
            || self.retry.as_ref().is_some_and(|r| {
                matches!(r.state, RetryState::Waiting(_) | RetryState::Spawning(_))
            })
    }
    pub fn write(&mut self, frame: &Frame, audio: &[f32]) {
        self.sink.write(frame, audio);
        if let Some(retry) = &mut self.retry {
            if !self.sink.live() {
                retry.schedule(&mut self.info.reconnect_attempts);
            } else if let RetryState::Probation { wrote, .. } = &mut retry.state {
                *wrote = true;
                retry.check_stable(&mut self.info.reconnect_attempts);
            }
        }
    }

    // Render and mix failures are terminal even during probation.
    pub fn fail(&mut self, msg: String) {
        self.sink.fail(msg);
        if let Some(retry) = &mut self.retry {
            retry.state = RetryState::Idle;
        }
        self.info.reconnect_attempts = 0;
    }

    pub fn poll_retry(&mut self) {
        let Some(retry) = &mut self.retry else { return };
        let attempts = &mut self.info.reconnect_attempts;
        match &retry.state {
            RetryState::Idle => return,
            RetryState::Probation { .. } => {
                if self.sink.live() {
                    retry.check_stable(attempts);
                } else {
                    retry.state = RetryState::Idle;
                    *attempts = 0;
                }
                return;
            }
            RetryState::Waiting(deadline) => {
                // Leave the cleanup handle with the sink until it has drained.
                // A stop during this wait cancels the retry without spawning.
                if retry.resilience.clock.now_ms() < *deadline
                    || self.sink.cleanup.as_ref().is_some_and(|h| !h.is_finished())
                {
                    return;
                }
                if let Some(cleanup) = self.sink.cleanup.take() {
                    let _ = cleanup.join();
                }
                let spawn = retry.spawn.clone();
                let config = retry.config.clone();
                let url = retry.url.clone();
                match thread::Builder::new()
                    .name("flat-stream-reconnect".into())
                    .spawn(move || respawn(&*spawn, &config, &url))
                {
                    Ok(handle) => retry.state = RetryState::Spawning(handle),
                    Err(source) => {
                        self.sink.fail(diagnostic(OutputError::Io {
                            stream: "reconnect",
                            source,
                        }));
                        retry.schedule(attempts);
                    }
                }
                return;
            }
            RetryState::Spawning(handle) if !handle.is_finished() => return,
            RetryState::Spawning(_) => {}
        }

        let RetryState::Spawning(handle) = std::mem::replace(&mut retry.state, RetryState::Idle)
        else {
            unreachable!()
        };
        match handle.join().unwrap_or_else(|_| {
            Err(OutputError::FfmpegFailed {
                status: "panic".into(),
                stderr: String::new(),
            })
        }) {
            Ok(enc) => {
                // Commit the frozen generation only once, on successful handover.
                let frozen = self.sink.snapshot();
                add_counts(&mut self.previous, &frozen);
                self.previous.elapsed_ms += frozen.elapsed_ms;
                self.sink.install(enc);
                retry.state = RetryState::Probation {
                    since: retry.resilience.clock.now_ms(),
                    wrote: false,
                };
            }
            Err(error) => {
                self.sink.fail(diagnostic(error));
                retry.schedule(attempts);
            }
        }
    }

    // Only after removing this target from the scene and releasing its lock.
    pub fn finish(&mut self) {
        if let Some(RetryState::Spawning(handle)) = self.retry.take().map(|r| r.state) {
            if let Ok(Ok(orphan)) = handle.join() {
                let _ = orphan.finish();
            }
        }
        self.sink.finish();
    }

    fn snapshot(&self) -> OutputStats {
        let mut stats = self.sink.snapshot();
        add_counts(&mut stats, &self.previous);
        stats.elapsed_ms += self.previous.elapsed_ms;
        stats.started_at_ms = self.previous.started_at_ms;
        stats.live = self.active();
        stats
    }

    pub fn status(&self) -> StreamTargetStatus {
        let stats = self.snapshot();
        let next_retry_in_ms = self.retry.as_ref().and_then(Retry::remaining);
        StreamTargetStatus {
            live: self.sink.live(),
            frames_written: stats.video_frames,
            dropped_frames: stats.dropped_frames,
            elapsed_ms: stats.elapsed_ms,
            last_error: self.sink.error.clone(),
            reconnecting: next_retry_in_ms.is_some(),
            next_retry_in_ms,
            ..self.info.clone()
        }
    }
}

fn add_counts(sum: &mut OutputStats, s: &OutputStats) {
    sum.video_frames += s.video_frames;
    sum.dropped_frames += s.dropped_frames;
    sum.audio_blocks += s.audio_blocks;
    sum.video_bytes += s.video_bytes;
    sum.audio_bytes += s.audio_bytes;
    sum.bytes_written += s.bytes_written;
}

pub(crate) fn aggregate(targets: &[Target]) -> OutputStats {
    let mut sum = OutputStats::default();
    for (i, t) in targets.iter().enumerate() {
        let s = t.snapshot();
        sum.live |= s.live;
        if i == 0 || s.started_at_ms < sum.started_at_ms {
            sum.started_at_ms = s.started_at_ms;
        }
        sum.elapsed_ms = sum.elapsed_ms.max(s.elapsed_ms);
        add_counts(&mut sum, &s);
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_failure_during_probation_clears_attempts() {
        struct Encoder;
        impl StreamEncoder for Encoder {
            fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
                Ok(())
            }
            fn stats(&self) -> OutputStats {
                OutputStats::default()
            }
            fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
                Ok(self.stats())
            }
        }

        let resolved = StreamTargetRequest {
            id: "test".into(),
            platform: StreamPlatform::Custom,
            name: String::new(),
            orientation: StreamOrientation::Landscape,
            enabled: true,
            url_base: None,
            stream_key: None,
            url: Some("rtmp://example.com/live/key".into()),
            video_bitrate_kbps: None,
        }
        .resolve(&OutputConfig::default(), &DualCanvasConfig::default())
        .unwrap();
        let spawn: Arc<StreamSpawner> = Arc::new(|_, _| Ok(Box::new(Encoder)));
        let mut target = Target::start(
            resolved,
            &*spawn,
            Some((spawn.clone(), StreamResilience::default())),
        );
        let retry = target.retry.as_mut().unwrap();
        retry.state = RetryState::Probation {
            since: retry.resilience.clock.now_ms(),
            wrote: false,
        };
        target.info.reconnect_attempts = 1;
        assert!(target.status().live);

        target.fail("render failed".into());

        let status = target.status();
        assert!(!status.live);
        assert!(!status.reconnecting);
        assert_eq!(status.next_retry_in_ms, None);
        assert_eq!(status.reconnect_attempts, 0);
        assert_eq!(status.last_error.as_deref(), Some("render failed"));
        assert!(matches!(
            target.retry.as_ref().unwrap().state,
            RetryState::Idle
        ));
        target.finish();
    }

    #[test]
    fn srt_base_with_leading_space_rejects_separate_key() {
        let request = StreamTargetRequest {
            id: "srt".into(),
            platform: StreamPlatform::Custom,
            name: String::new(),
            orientation: StreamOrientation::Landscape,
            enabled: true,
            url_base: Some(" srt://h:9000".into()),
            stream_key: Some("key".into()),
            url: None,
            video_bitrate_kbps: None,
        };
        let result = request.resolve(&OutputConfig::default(), &DualCanvasConfig::default());
        assert_eq!(
            result.err().as_deref(),
            Some("Stream target 'srt' must use either url or url_base with stream_key")
        );
    }
}
