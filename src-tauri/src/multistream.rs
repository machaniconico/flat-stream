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
use std::time::Instant;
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
        let mut config = OutputPipeline::config(settings).map_err(|_| invalid())?;
        config.validate_stream(&url).map_err(|e| e.to_string())?;
        config.width = width;
        config.height = height;
        config.video_bitrate_kbps = rate;
        config.validate().map_err(|_| invalid())?;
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
    cleanup: Option<std::thread::JoinHandle<()>>,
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
            Ok(enc) => {
                sink.stats = enc.stats();
                sink.stats.live = true;
                sink.started = Some(Instant::now());
                sink.encoder = Some(enc);
            }
            Err(error) => sink.fail(diagnostic(error)),
        }
        sink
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
            self.cleanup = Some(std::thread::spawn(move || {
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
pub(crate) struct Target {
    pub sink: StreamSink,
    info: StreamTargetStatus,
}
impl Target {
    pub fn start(r: Resolved, spawn: &StreamSpawner) -> Self {
        Self {
            sink: StreamSink::start(&r.config, &r.url, r.key, spawn),
            info: r.status,
        }
    }
    pub fn id(&self) -> &str {
        &self.info.id
    }
    pub fn size(&self) -> (u32, u32) {
        (self.info.width, self.info.height)
    }
    pub fn status(&self) -> StreamTargetStatus {
        let stats = self.sink.snapshot();
        StreamTargetStatus {
            live: self.sink.live(),
            frames_written: stats.video_frames,
            dropped_frames: stats.dropped_frames,
            elapsed_ms: stats.elapsed_ms,
            last_error: self.sink.error.clone(),
            ..self.info.clone()
        }
    }
}
pub(crate) fn aggregate(targets: &[Target]) -> OutputStats {
    let mut sum = OutputStats::default();
    for (i, t) in targets.iter().enumerate() {
        let s = t.sink.snapshot();
        sum.live |= t.sink.live();
        if i == 0 || s.started_at_ms < sum.started_at_ms {
            sum.started_at_ms = s.started_at_ms;
        }
        sum.elapsed_ms = sum.elapsed_ms.max(s.elapsed_ms);
        sum.video_frames += s.video_frames;
        sum.dropped_frames += s.dropped_frames;
        sum.audio_blocks += s.audio_blocks;
        sum.video_bytes += s.video_bytes;
        sum.audio_bytes += s.audio_bytes;
        sum.bytes_written += s.bytes_written;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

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
