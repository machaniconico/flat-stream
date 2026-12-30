mod adaptation;
use crate::diagnostics::OutputErrorCode as Code;
use crate::{
    engine::{lock, StudioEngine, StudioResult},
    output::OutputPipeline,
};
use adaptation::{Adaptation, LATCHED};
use flat_core::{
    stream_url_base_for_storage, valid_stream_target_id, DualCanvasConfig, OutputConfig,
    StreamOrientation, StreamPlatform, StreamTarget, VideoEncoderKind, MAX_STREAM_TARGETS,
};
use flat_output::{
    BitrateAction, BitrateAdapter, FfmpegConfig, FfmpegOutput, OutputError, OutputStats, StreamUrl,
};
use flat_render::Frame;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Once,
    },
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

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct StreamTargetStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packet_loss_pct: Option<f64>,

    #[serde(default)]
    pub render_dropped_frames: Option<u64>,
    #[serde(default)]
    pub encode_dropped_frames: Option<u64>,
    #[serde(default)]
    pub network_dropped_frames: Option<u64>,
    #[serde(default)]
    pub actual_fps: Option<f64>,
    #[serde(default)]
    pub actual_bitrate_kbps: Option<f64>,
    #[serde(default)]
    pub last_error_code: Option<Code>,
    #[serde(default)]
    pub retry_available: bool,
    pub id: String,
    pub name: String,
    pub platform: StreamPlatform,
    pub orientation: StreamOrientation,
    pub endpoint: String, // stream_url_base_for_storage(解決済み URL)
    pub width: u32,
    pub height: u32,
    pub video_bitrate_kbps: u32, // 実効値
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_video_bitrate_kbps: Option<u32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub adjusting: bool,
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
    fn secret_candidates(&self) -> Vec<String> {
        Vec::new()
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
        self.stats()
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
        if [self.url.as_deref(), self.url_base.as_deref()]
            .into_iter()
            .flatten()
            .any(|url| flat_core::has_srt_scheme(url) || flat_core::has_whip_scheme(url))
        {
            return f.write_str("StreamTargetRequest(***)");
        }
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
pub(crate) fn validate_destinations(
    config: &FfmpegConfig,
    single: Option<&str>,
    targets: &[StreamTarget],
) -> StudioResult<()> {
    for raw in single.into_iter().chain(
        targets
            .iter()
            .filter(|t| t.enabled)
            .map(|t| t.url_base.as_str()),
    ) {
        if let Ok(url) = StreamUrl::parse(raw.trim()) {
            config.validate_stream(&url).map_err(|e| e.to_string())?;
        }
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
        let mut scene = lock(&self.scene);
        let config = FfmpegConfig::from_output_config(&scene.project.output, "ffmpeg");
        validate_destinations(&config, None, &targets)?;
        scene.project.stream_targets = targets.clone();
        Ok(targets)
    }
}

pub(crate) fn adaptive(settings: &OutputConfig) -> bool {
    settings.dynamic_bitrate && settings.rate_control != flat_core::RateControlMode::Cqp
}

fn adapter(settings: &OutputConfig, rate: u32) -> StudioResult<Option<BitrateAdapter>> {
    if !adaptive(settings) {
        return Ok(None);
    }
    let floor = settings
        .dynamic_bitrate_min_kbps
        .unwrap_or((rate / 2).max(500))
        .min(rate);
    BitrateAdapter::new(rate, floor, Default::default())
        .map(Some)
        .map_err(|e| e.to_string())
}

pub(crate) struct Resolved {
    adapter: Option<BitrateAdapter>,
    config: FfmpegConfig,
    url: StreamUrl,
    key: String,
    status: StreamTargetStatus,
}
impl Resolved {
    pub fn single(
        settings: &OutputConfig,
        config: FfmpegConfig,
        url: StreamUrl,
    ) -> StudioResult<Self> {
        let rate = config.video_bitrate_kbps;
        Ok(Self {
            adapter: if url.is_whip() {
                None
            } else {
                adapter(settings, rate)?
            },
            config,
            url,
            key: String::new(),
            status: StreamTargetStatus {
                video_bitrate_kbps: rate,
                ..Default::default()
            },
        })
    }
}
impl StreamTargetRequest {
    pub(crate) fn resolve(
        self,
        settings: &OutputConfig,
        dual: &DualCanvasConfig,
    ) -> StudioResult<Resolved> {
        let id = self.id;
        orientation(&id, self.platform, self.orientation)?;
        let untrimmed = self.url_base.as_deref().unwrap_or_default();
        let base = if flat_core::has_whip_scheme(untrimmed) {
            untrimmed
        } else {
            untrimmed.trim()
        };
        let key = self.stream_key.unwrap_or_default();
        let mut raw = self.url.unwrap_or_default();
        let url = if flat_core::has_whip_scheme(base) || flat_core::has_whip_scheme(&raw) {
            if !raw.is_empty() && !base.is_empty() {
                return Err(flat_output::whip::WhipError::InvalidEndpoint.to_string());
            }
            StreamUrl::parse(if raw.is_empty() { base } else { &raw })
                .map_err(|e| e.to_string())?
                .with_whip_bearer(Some(&key))
                .map_err(|e| e.to_string())?
        } else {
            let srt = flat_core::has_srt_scheme(base);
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
            StreamUrl::parse(&raw)
                .map_err(|_| format!("Stream target '{id}' has an invalid stream URL"))?
        };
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
        if url.is_whip() {
            config.audio_codec = flat_core::AudioCodec::Opus;
        }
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
            if !flat_core::canvas_size_supported(width, height) || width & 1 != 0 || height & 1 != 0
            {
                invalid()
            } else {
                format!("Stream target '{id}': {error}")
            }
        })?;
        let (width, height) = config
            .validated_output_size()
            .map_err(|error| format!("Stream target '{id}': {error}"))?;
        // A separate key can be the very first path segment on a bare host.
        let endpoint = if url.is_whip() {
            if url.as_str().starts_with("whips://") {
                "whips://[REDACTED]".to_owned()
            } else {
                "whip://[REDACTED]".to_owned()
            }
        } else {
            stream_url_base_for_storage(if key.is_empty() { &raw } else { base })
        };
        let mut def = StreamTarget {
            name: self.name,
            ..Default::default()
        };
        def.sanitize();
        Ok(Resolved {
            adapter: if url.is_whip() {
                None
            } else {
                adapter(settings, rate)?
            },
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
                ..Default::default()
            },
        })
    }
}

const STOP_FAILED: &str = "配信エンコーダーを停止できませんでした。";

// None means the old publisher may still be running. Some(Err) means it exited
// without usable final stats, so the frozen ones stand.
type Reaped = Option<Result<OutputStats, OutputError>>;

// The only place that decides whether finishing an encoder proved its exit.
fn reap(enc: Box<dyn StreamEncoder>) -> Reaped {
    // Keep guarded's synthetic panic error separate from a real exit status.
    match guarded(|| Ok(enc.finish())).ok()? {
        Ok(stats) => Some(Ok(stats)),
        // FFmpeg reports these only after exit, including input writer joins.
        Err(
            error @ (OutputError::FfmpegFailed { .. }
            | OutputError::TimedOut
            | OutputError::Io {
                stream: "video" | "audio",
                ..
            }),
        ) => Some(Err(error)),
        Err(_) => None,
    }
}

#[derive(Default)]
pub(crate) struct StreamSink {
    stereo_from: Option<usize>,
    whip_error: Option<flat_output::whip::WhipError>,
    pub encoder: Option<Box<dyn StreamEncoder>>,
    pub stats: OutputStats,
    pub error: Option<String>,
    pub code: Option<Code>,
    pub dropped: u64,
    encoder_drops: u64,
    started: Option<Instant>,
    pub(crate) secrets: Vec<String>,
    cleanup: Option<JoinHandle<Reaped>>,
    // Sticky: some publisher of this target was never confirmed stopped.
    unconfirmed: bool,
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
        secrets.extend(url.whip_bearer().map(String::from));
        secrets.retain(|s| !s.is_empty());
        let mut sink = Self {
            stereo_from: url
                .is_whip()
                .then_some(config.channels as usize)
                .filter(|n| *n != 2),
            secrets,
            ..Default::default()
        };
        match respawn(spawn, config, url) {
            Ok(enc) => sink.install(enc),
            Err(error) => sink.fail_output(error),
        }
        sink
    }
    fn install(&mut self, enc: Box<dyn StreamEncoder>) {
        self.whip_error = None;
        self.stats = enc.stats();
        self.stats.live = true;
        self.started = Some(Instant::now());
        self.encoder = Some(enc);
        self.dropped = 0;
        self.error = None;
        self.code = None;
    }
    pub fn candidates(&self) -> Vec<String> {
        let mut values = self.secrets.clone();
        if let Some(enc) = &self.encoder {
            values.extend(enc.secret_candidates())
        }
        values
    }
    fn fail_output(&mut self, e: OutputError) {
        if let OutputError::Whip(w) = e {
            if matches!(w, flat_output::whip::WhipError::StopUnconfirmed) {
                self.unconfirmed = true;
            }
            self.fail(w.to_string());
            self.error = crate::diagnostics::safe_display(&w.to_string(), &self.secrets);
            self.whip_error = Some(w);
        } else {
            self.fail(e.to_string())
        }
    }
    pub fn contains_secret(&self, text: &str) -> bool {
        self.secrets.iter().any(|secret| text.contains(secret))
    }

    pub fn live(&self) -> bool {
        self.encoder.is_some()
    }
    pub fn snapshot(&self) -> OutputStats {
        let mut s = self
            .encoder
            .as_ref()
            .map_or_else(|| self.stats.clone(), |e| e.stats());
        if let Some(at) = self.started {
            s.elapsed_ms = at.elapsed().as_millis() as u64;
            s.dropped_frames = s.dropped_frames.saturating_add(self.dropped);
            s.render_dropped_frames = Some(
                s.render_dropped_frames
                    .unwrap_or(0)
                    .saturating_add(self.dropped),
            );
            s.actual_fps = valid_rate(s.actual_fps);
            s.actual_bitrate_kbps = valid_rate(s.actual_bitrate_kbps);
        }
        s
    }
    pub fn write(&mut self, frame: &Frame, audio: &[f32]) {
        if let Some(enc) = &mut self.encoder {
            let stereo;
            let audio = if let Some(channels) = self.stereo_from {
                stereo = audio
                    .chunks_exact(channels)
                    .flat_map(|s| [s[0], s.get(1).copied().unwrap_or(s[0])])
                    .collect::<Vec<_>>();
                stereo.as_slice()
            } else {
                audio
            };
            match guarded(|| enc.write(frame, &[audio])) {
                Ok(()) => self.stats = enc.stats(),
                Err(e) => self.fail_output(e),
            }
        }
    }
    pub fn fail(&mut self, msg: String) {
        self.fail_as(msg, Code::ConnectionFailed);
    }
    fn fail_as(&mut self, msg: String, code: Code) {
        self.secrets = self.candidates();
        self.code = Some(code);
        self.error = crate::diagnostics::safe_error(&msg, code, &self.secrets);
        self.freeze();
        if let Some(enc) = self.encoder.take() {
            // Let siblings advance while a failed encoder drains. Explicit stop
            // joins this thread after releasing the scene lock.
            self.cleanup = Some(thread::spawn(move || reap(enc)));
        }
    }
    fn freeze(&mut self) {
        if self.live() {
            self.encoder_drops = self.encoder.as_ref().unwrap().stats().dropped_frames;
        }
        self.stats = self.snapshot();
        self.stats.rtt_ms = None;
        self.stats.packet_loss_pct = None;
        self.stats.live = false;
        self.stats.actual_fps = None;
        self.stats.actual_bitrate_kbps = None;
        self.started = None;
    }
    fn merge_final(&mut self, stats: OutputStats) {
        let frozen = &mut self.stats;
        frozen.video_frames = frozen.video_frames.max(stats.video_frames);
        frozen.video_bytes = frozen.video_bytes.max(stats.video_bytes);
        frozen.audio_blocks = frozen.audio_blocks.max(stats.audio_blocks);
        frozen.audio_bytes = frozen.audio_bytes.max(stats.audio_bytes);
        frozen.bytes_written = frozen.bytes_written.max(stats.bytes_written);
        frozen.elapsed_ms = frozen.elapsed_ms.max(stats.elapsed_ms);
        frozen.dropped_frames = frozen
            .dropped_frames
            .saturating_add(stats.dropped_frames.saturating_sub(self.encoder_drops));
        frozen.render_dropped_frames = frozen.render_dropped_frames.max(
            stats
                .render_dropped_frames
                .map(|n| n.saturating_add(self.dropped)),
        );
        frozen.encode_dropped_frames = frozen
            .encode_dropped_frames
            .max(stats.encode_dropped_frames);
        frozen.network_dropped_frames = frozen
            .network_dropped_frames
            .max(stats.network_dropped_frames);
        cap_counts(frozen);
    }
    // False when the old publisher could not be confirmed stopped.
    fn join_cleanup(&mut self) -> bool {
        let Some(cleanup) = self.cleanup.take() else {
            return true;
        };
        let Some(result) = cleanup.join().ok().flatten() else {
            self.unconfirmed = true;
            return false;
        };
        if let Ok(stats) = result {
            self.merge_final(stats);
        }
        true
    }
    // False when any publisher of this sink could not be confirmed stopped.
    pub fn finish(&mut self) -> bool {
        self.freeze();
        if let Some(enc) = self.encoder.take() {
            match reap(enc) {
                Some(Ok(stats)) => self.merge_final(stats),
                Some(Err(e)) => self.fail(e.to_string()),
                None => {
                    self.unconfirmed = true;
                    self.fail_as(STOP_FAILED.into(), Code::StopUnconfirmed);
                }
            }
        }
        self.join_cleanup();
        self.secrets.clear();
        !self.unconfirmed
    }
}

// The default panic hook prints the payload before join can discard it. Filter
// guarded spawn and finish calls, preserving the host hook elsewhere.
fn respawn(
    spawn: &StreamSpawner,
    config: &FfmpegConfig,
    url: &StreamUrl,
) -> Result<Box<dyn StreamEncoder>, OutputError> {
    guarded(|| spawn(config, url))
}

fn guarded<T>(op: impl FnOnce() -> Result<T, OutputError>) -> Result<T, OutputError> {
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
    let previous = SPAWNING.replace(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(op)).unwrap_or_else(|_| {
        Err(OutputError::FfmpegFailed {
            status: "panic".into(),
            stderr: String::new(),
        })
    });
    SPAWNING.set(previous);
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
    manual: bool,
    server_deadline: u64,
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

    fn schedule(&mut self, attempts: &mut u32, failure: Option<&flat_output::whip::WhipError>) {
        self.server_deadline = 0;
        if let Some(w) = failure {
            if !w.is_retryable() {
                self.state = RetryState::Idle;
                return;
            }
            self.server_deadline = self.resilience.clock.now_ms().saturating_add(
                w.retry_after_seconds()
                    .unwrap_or_default()
                    .saturating_mul(1000),
            );
        }
        self.state = RetryState::Idle;
        if self.manual {
            return;
        }
        let Some(next) = attempts.checked_add(1) else {
            return;
        };
        let Some(delay) = self.resilience.policy.delay_ms(next) else {
            return;
        };
        *attempts = next;
        self.state = RetryState::Waiting(
            self.resilience
                .clock
                .now_ms()
                .saturating_add(delay)
                .max(self.server_deadline),
        );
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

#[derive(Default)]
pub(crate) struct Target {
    adaptation: Option<Adaptation>,
    pub sink: StreamSink,
    info: StreamTargetStatus,
    source_size: (u32, u32),
    retry: Option<Retry>,
    previous: Option<OutputStats>,
}

impl Target {
    pub fn start(
        r: Resolved,
        spawn: &StreamSpawner,
        retry: Option<(Arc<StreamSpawner>, StreamResilience)>,
    ) -> Self {
        let source_size = (r.config.width, r.config.height);
        let sink = StreamSink::start(&r.config, &r.url, r.key, spawn);
        let mut retry = retry.map(|(spawn, resilience)| Retry {
            config: r.config,
            url: r.url,
            spawn,
            resilience,
            state: RetryState::Idle,
            manual: false,
            server_deadline: 0,
        });
        let mut info = r.status;
        if flat_core::has_whip_scheme(&info.endpoint) {
            let candidates = sink.candidates();
            if crate::diagnostics::safe_display(&info.endpoint, &candidates).as_ref()
                != Some(&info.endpoint)
            {
                info.endpoint.clear()
            }
            info.name =
                crate::diagnostics::safe_display(&info.name, &candidates).unwrap_or_default();
        }
        if let (Some(retry), Some(w)) = (&mut retry, &sink.whip_error) {
            retry.schedule(&mut info.reconnect_attempts, Some(w))
        }
        let adaptation = r.adapter.zip(retry.as_ref()).map(|(mut adapter, retry)| {
            adapter.begin(retry.resilience.clock.now_ms(), sink.stats.dropped_frames);
            Adaptation {
                adapter,
                initial: retry.config.clone(),
                failures: 0,
                job: None,
            }
        });
        Self {
            sink,
            adaptation,
            info,
            source_size,
            retry,
            previous: None,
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
            || self.adjusting()
            || self.retry.as_ref().is_some_and(|r| {
                matches!(r.state, RetryState::Waiting(_) | RetryState::Spawning(_))
            })
    }
    pub fn write(&mut self, frame: &Frame, audio: &[f32]) {
        if !self.sink.live() {
            if self
                .adaptation
                .as_ref()
                .and_then(|a| a.job.as_ref())
                .is_some_and(adaptation::Job::missed_frame)
            {
                self.sink.stats.record_drop();
            }
            return;
        }
        self.sink.write(frame, audio);
        if let Some(retry) = &mut self.retry {
            if !self.sink.live() {
                retry.schedule(
                    &mut self.info.reconnect_attempts,
                    self.sink.whip_error.as_ref(),
                );
            } else if let RetryState::Probation { wrote, .. } = &mut retry.state {
                *wrote = true;
                retry.check_stable(&mut self.info.reconnect_attempts);
                if matches!(retry.state, RetryState::Idle) {
                    self.rebase();
                }
            } else if matches!(retry.state, RetryState::Idle) {
                self.observe();
            }
        }
    }

    // Render and mix failures are terminal even during probation.
    pub fn fail(&mut self, msg: String) {
        self.terminal(msg, Code::RenderFailed)
    }
    pub fn terminal(&mut self, msg: String, code: Code) {
        if let Some(job) = self.take_job() {
            self.sink.cleanup = Some(thread::spawn(move || {
                let (stats, reaped) = job.reap();
                // Without final stats the frozen ones stand, as after any failed exit.
                reaped.then(|| stats.ok_or(OutputError::TimedOut))
            }));
        }
        self.sink.fail_as(msg, code);
        if code == Code::StopUnconfirmed {
            self.sink.error = crate::diagnostics::safe_display(STOP_FAILED, &self.sink.secrets);
        }
        if let Some(retry) = &mut self.retry {
            retry.state = RetryState::Idle;
        }
        self.info.reconnect_attempts = 0;
    }

    pub fn poll_cleanup_blocked(&mut self) -> bool {
        if self.sink.cleanup.as_ref().is_some_and(|h| h.is_finished()) && !self.sink.join_cleanup()
        {
            self.terminal(STOP_FAILED.into(), Code::StopUnconfirmed);
        }
        self.sink.unconfirmed
    }
    pub fn eligible(&self) -> bool {
        self.sink
            .whip_error
            .as_ref()
            .is_none_or(|w| w.is_retryable())
            && !self.sink.unconfirmed
            && !self.sink.live()
            && !self.adjusting()
            && self.sink.code == Some(Code::ConnectionFailed)
            && self.retry.as_ref().is_some_and(|r| {
                r.resilience.clock.now_ms() >= r.server_deadline
                    && (matches!(r.state, RetryState::Idle) || r.remaining().is_some_and(|n| n > 0))
            })
    }
    pub fn request_retry(&mut self) {
        let retry = self.retry.as_mut().unwrap();
        if matches!(retry.state, RetryState::Idle) {
            retry.manual = true;
            self.info.reconnect_attempts = self.info.reconnect_attempts.saturating_add(1);
        }
        retry.state = RetryState::Waiting(retry.resilience.clock.now_ms());
        self.poll_retry();
    }
    fn accumulate(previous: &mut Option<OutputStats>, frozen: &OutputStats) {
        // A failed initial launch has no generation to merge.
        if frozen.render_dropped_frames.is_none() {
            return;
        }
        if let Some(prev) = previous {
            add_counts(prev, frozen);
            prev.elapsed_ms = prev.elapsed_ms.saturating_add(frozen.elapsed_ms);
        } else {
            *previous = Some(frozen.clone());
        }
    }
    pub fn poll_retry(&mut self) {
        if self.poll_cleanup_blocked() {
            return;
        }
        if self.adjusting() {
            self.poll_adjustment();
            return;
        }
        let Some(retry) = &mut self.retry else { return };
        let attempts = &mut self.info.reconnect_attempts;
        match &retry.state {
            RetryState::Idle => return,
            RetryState::Probation { .. } => {
                if self.sink.live() {
                    retry.check_stable(attempts);
                    if matches!(retry.state, RetryState::Idle) {
                        self.rebase();
                    }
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
                if !self.sink.join_cleanup() {
                    // Never run a second publisher beside one that may be alive.
                    self.terminal(STOP_FAILED.into(), Code::StopUnconfirmed);
                    return;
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
                        self.sink.fail(
                            OutputError::Io {
                                stream: "reconnect",
                                source,
                            }
                            .to_string(),
                        );
                        retry.schedule(attempts, self.sink.whip_error.as_ref());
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
                Self::accumulate(&mut self.previous, &frozen);
                self.sink.install(enc);
                if let Some(a) = &mut self.adaptation {
                    if a.latched() {
                        self.sink.error = Some(LATCHED.into())
                    } else {
                        a.failures = 0;
                    }
                }
                retry.manual = false;
                retry.state = RetryState::Probation {
                    since: retry.resilience.clock.now_ms(),
                    wrote: false,
                };
            }
            Err(error) => {
                self.sink.fail_output(error);
                retry.schedule(attempts, self.sink.whip_error.as_ref());
            }
        }
    }

    pub fn draining(&self) -> bool {
        self.sink.cleanup.is_some()
            || self.sink.unconfirmed
            || self.adjusting()
            || self
                .retry
                .as_ref()
                .is_some_and(|r| matches!(r.state, RetryState::Spawning(_)))
    }

    // Only after removing this target from the scene and releasing its lock.
    // False when a publisher may still be running, so no new one may start.
    pub fn finish(&mut self) -> bool {
        if self.active() && self.adaptation.is_some() {
            self.sink.error = None;
        }
        if let Some(job) = self.take_job() {
            let (stats, reaped) = job.reap();
            if let Some(stats) = stats {
                self.sink.merge_final(stats);
            }
            self.sink.unconfirmed |= !reaped;
        }
        if let Some(RetryState::Spawning(handle)) = self.retry.take().map(|r| r.state) {
            self.sink.unconfirmed |= match handle.join() {
                Ok(Ok(orphan)) => reap(orphan).is_none(),
                Ok(Err(OutputError::Whip(flat_output::whip::WhipError::StopUnconfirmed))) => true,
                Ok(Err(_)) => false,
                Err(_) => true,
            };
        }
        self.adaptation = None;
        self.info.reconnect_attempts = 0;
        self.sink.finish()
    }

    pub fn snapshot(&self) -> OutputStats {
        let mut stats = self.sink.snapshot();
        if let Some(previous) = &self.previous {
            add_counts(&mut stats, previous);
            stats.elapsed_ms = stats.elapsed_ms.saturating_add(previous.elapsed_ms);
            stats.started_at_ms = previous.started_at_ms;
        }
        cap_counts(&mut stats);
        stats.live = self.active();
        stats
    }

    pub fn status(&self) -> StreamTargetStatus {
        self.status_for(&self.snapshot())
    }
    pub fn status_for(&self, stats: &OutputStats) -> StreamTargetStatus {
        let next_retry_in_ms = self.retry.as_ref().and_then(Retry::remaining);
        StreamTargetStatus {
            rtt_ms: stats.rtt_ms,
            packet_loss_pct: stats.packet_loss_pct,
            live: self.sink.live(),
            adjusting: self.adjusting(),
            effective_video_bitrate_kbps: self.effective_rate(),
            frames_written: stats.video_frames,
            dropped_frames: stats.dropped_frames,
            elapsed_ms: stats.elapsed_ms,
            last_error: self.sink.error.clone(),
            last_error_code: self.sink.code,
            retry_available: self.eligible(),
            render_dropped_frames: stats.render_dropped_frames,
            encode_dropped_frames: stats.encode_dropped_frames,
            network_dropped_frames: stats.network_dropped_frames,
            actual_fps: stats.actual_fps,
            actual_bitrate_kbps: stats.actual_bitrate_kbps,
            reconnecting: next_retry_in_ms.is_some(),
            next_retry_in_ms,
            ..self.info.clone()
        }
    }
}

fn valid_rate(rate: Option<f64>) -> Option<f64> {
    rate.filter(|n| n.is_finite() && *n >= 0.)
}
fn cap_counts(s: &mut OutputStats) {
    let mut left = s.dropped_frames;
    for n in [
        &mut s.render_dropped_frames,
        &mut s.encode_dropped_frames,
        &mut s.network_dropped_frames,
    ]
    .into_iter()
    .flatten()
    {
        *n = (*n).min(left);
        left -= *n;
    }
}
pub(crate) fn add_counts(sum: &mut OutputStats, s: &OutputStats) {
    sum.video_frames = sum.video_frames.saturating_add(s.video_frames);
    sum.dropped_frames = sum.dropped_frames.saturating_add(s.dropped_frames);
    sum.audio_blocks = sum.audio_blocks.saturating_add(s.audio_blocks);
    sum.video_bytes = sum.video_bytes.saturating_add(s.video_bytes);
    sum.audio_bytes = sum.audio_bytes.saturating_add(s.audio_bytes);
    sum.bytes_written = sum.bytes_written.saturating_add(s.bytes_written);
    sum.render_dropped_frames = sum
        .render_dropped_frames
        .zip(s.render_dropped_frames)
        .map(|(a, b)| a.saturating_add(b));
    sum.encode_dropped_frames = sum
        .encode_dropped_frames
        .zip(s.encode_dropped_frames)
        .map(|(a, b)| a.saturating_add(b));
    sum.network_dropped_frames = sum
        .network_dropped_frames
        .zip(s.network_dropped_frames)
        .map(|(a, b)| a.saturating_add(b));

    cap_counts(sum);
}
pub(crate) fn aggregate(targets: &[Target]) -> OutputStats {
    let snapshots: Vec<_> = targets.iter().map(Target::snapshot).collect();
    aggregate_snapshots(&snapshots)
}
pub(crate) fn aggregate_snapshots(snapshots: &[OutputStats]) -> OutputStats {
    let Some(first) = snapshots.first() else {
        return OutputStats::default();
    };
    let mut sum = first.clone();
    sum.rtt_ms = None;
    sum.packet_loss_pct = None;
    for s in &snapshots[1..] {
        sum.live |= s.live;
        sum.started_at_ms = sum.started_at_ms.min(s.started_at_ms);
        sum.elapsed_ms = sum.elapsed_ms.max(s.elapsed_ms);
        add_counts(&mut sum, s);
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

    // Fails the first write, then polls until the retry settles.
    fn reconnect_after(finish: fn() -> Result<OutputStats, OutputError>) -> (Target, usize) {
        struct Encoder(Option<fn() -> Result<OutputStats, OutputError>>);
        impl StreamEncoder for Encoder {
            fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
                Err(OutputError::TimedOut)
            }
            fn stats(&self) -> OutputStats {
                OutputStats::default()
            }
            fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
                self.0.map_or_else(|| Ok(OutputStats::default()), |f| f())
            }
        }

        let resolved = Resolved::single(
            &OutputConfig::default(),
            FfmpegConfig::default(),
            StreamUrl::parse("rtmp://example.com/live/key").unwrap(),
        )
        .unwrap();
        let (tx, spawned) = mpsc::channel();
        let respawn: Arc<StreamSpawner> = Arc::new(move |_, _| {
            tx.send(()).unwrap();
            Ok(Box::new(Encoder(None)))
        });
        let policy = ReconnectPolicy {
            initial_delay_ms: 1,
            max_delay_ms: 1,
            ..Default::default()
        };
        let mut target = Target::start(
            resolved,
            &move |_, _| Ok(Box::new(Encoder(Some(finish)))),
            Some((
                respawn,
                StreamResilience::new(policy, Arc::new(SystemReconnectClock::new())),
            )),
        );
        target.write(&Frame::new(2, 2), &[]);
        assert!(target.status().reconnecting);
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while target.status().reconnecting {
            assert!(Instant::now() < deadline);
            target.poll_retry();
            thread::yield_now();
        }
        target.poll_retry();
        (target, spawned.try_iter().count())
    }

    #[test]
    fn uncertain_cleanup_stops_reconnect_without_spawning() {
        for finish in [
            (|| Err(OutputError::ReapFailed)) as fn() -> Result<OutputStats, OutputError>,
            || panic!("private"),
        ] {
            let (mut target, spawned) = reconnect_after(finish);
            assert_eq!(spawned, 0);
            assert!(matches!(
                target.retry.as_ref().unwrap().state,
                RetryState::Idle
            ));
            let status = target.status();
            assert!(!status.live && !status.reconnecting);
            assert_eq!(
                status.last_error.as_deref(),
                Some("配信エンコーダーを停止できませんでした。")
            );
            // Polling consumed the cleanup, but a later start must still see the failure.
            assert!(target.draining());
            assert!(!target.finish());
        }
    }

    #[test]
    fn confirmed_cleanup_reconnects_once() {
        for finish in [
            (|| Ok(OutputStats::default())) as fn() -> Result<OutputStats, OutputError>,
            || Err(OutputError::TimedOut),
            || {
                Err(OutputError::FfmpegFailed {
                    status: "exit status: 1".into(),
                    stderr: "private".into(),
                })
            },
            || {
                Err(OutputError::Io {
                    stream: "video",
                    source: std::io::ErrorKind::BrokenPipe.into(),
                })
            },
        ] {
            let (mut target, spawned) = reconnect_after(finish);
            assert_eq!(spawned, 1);
            assert!(target.status().live);
            target.finish();
        }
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
