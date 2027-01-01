use crate::diagnostics::{self, OutputErrorCode as Code};
#[doc(hidden)]
pub enum OutputTickFault {
    Mix {
        message: String,
    },
    Render {
        width: u32,
        height: u32,
        message: String,
    },
}
use crate::engine::{
    epoch_ms, err, lock, missing, CaptureStatus, StudioEngine, StudioResult, StudioState,
};
use crate::multistream::{
    adaptive, aggregate, validate_ids, ReconnectClock, ReconnectPolicy, Resolved, StreamResilience,
    StreamSpawner, StreamTargetRequest, StreamTargetStatus, Target,
};
use flat_audio::BusOutputs;
use flat_capture::texture_share::{
    validate_texture_output_name, TextureShareBackend, DEFAULT_NAME,
};
use flat_core::{
    redact_sensitive_text, OutputConfig, Project, RecordFormat, Slide, VideoEncoderKind,
};
use flat_output::texture_share::{TextureShareConfig, TextureShareOutput};
use flat_output::{
    slice_cues_for_window, ClipOrientation, ExportInfo, FfmpegConfig, FfmpegOutput,
    HighlightRingBuffer, OutputStats, StreamUrl, SubtitleCue, VirtualCameraConfig,
    VirtualCameraOutput,
};
use flat_render::Frame;

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Default)]
struct TextureSlot {
    state: Mutex<(Option<Frame>, bool)>,
    ready: Condvar,
}

struct TextureRoute {
    name: String,
    slot: Arc<TextureSlot>,
    sender: Option<JoinHandle<()>>,
}

impl TextureRoute {
    fn start(name: String, mut output: TextureShareOutput) -> StudioResult<Self> {
        let slot = Arc::new(TextureSlot::default());
        let receiver = slot.clone();
        let sender = thread::Builder::new()
            .name("flat-texture-share".into())
            .spawn(move || loop {
                let frame = {
                    let mut state = receiver
                        .ready
                        .wait_while(lock(&receiver.state), |(frame, closed)| {
                            frame.is_none() && !*closed
                        })
                        .unwrap_or_else(|error| error.into_inner());
                    if state.1 {
                        break;
                    }
                    state.0.take().expect("pending texture frame")
                };
                // Never hold the slot or scene lock during device I/O.
                if let Err(error) = output.write_frame(&frame) {
                    eprintln!("Texture share stopped: {error}");
                    break;
                }
            })
            .map_err(err)?;
        Ok(Self {
            name,
            slot,
            sender: Some(sender),
        })
    }

    fn submit(&self, frame: Frame) {
        lock(&self.slot.state).0 = Some(frame);
        self.slot.ready.notify_one();
    }

    fn finished(&self) -> bool {
        self.sender.as_ref().is_some_and(JoinHandle::is_finished)
    }
}

impl Drop for TextureRoute {
    fn drop(&mut self) {
        lock(&self.slot.state).1 = true;
        self.slot.ready.notify_one();
        if let Some(sender) = self.sender.take() {
            let _ = sender.join();
        }
    }
}

#[derive(Serialize)]
pub struct BackgroundRemovalCapability {
    pub backend: String,
    pub model: bool,
}

const HIGHLIGHT_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestExportResult {
    pub exported: Vec<ExportInfo>,
    pub failed: Vec<DigestExportFailure>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestExportFailure {
    pub marker_id: String,
    pub reason: String,
}

// Keep earlier exports (including sidecars) intact when the same batch is run again.
fn publish_digest_clip(mut info: ExportInfo, dir: &Path, stem: &str) -> StudioResult<ExportInfo> {
    let mut path = dir.join(format!("{stem}.mp4"));
    let mut suffix = 1;
    while path.try_exists().map_err(err)? || path.with_extension("srt").try_exists().map_err(err)? {
        suffix += 1;
        path = dir.join(format!("{stem}-{suffix}.mp4"));
    }
    let publish = |from: &Path, to: &Path| {
        tempfile::TempPath::try_from_path(from)
            .map_err(err)?
            .persist_noclobber(to)
            .map_err(|error| err(error.error))
    };
    publish(&info.path, &path)?;
    if info.subtitle_path.is_some() {
        let srt = path.with_extension("srt");
        if let Err(error) = publish(&info.path.with_extension("srt"), &srt) {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        info.subtitle_path = Some(srt.to_string_lossy().into_owned());
    }
    info.path = path;
    Ok(info)
}

mod recording;
pub use recording::RecordingProbe;

#[derive(Default)]
struct Sink {
    interrupted: bool,
    session: Option<recording::Session>,
    manual_ticks: bool,
    encoder: Option<FfmpegOutput>,
    cleanup: Option<recording::Cleanup>,
    #[cfg(all(test, windows))]
    before_reap: Option<Box<dyn FnOnce() + Send>>,
    stats: OutputStats,
    started: Option<Instant>,
    accumulated: Duration,
    error: Option<String>,
    error_code: Option<Code>,
    dropped: u64,
}

#[derive(Default)]
pub(crate) struct OutputPipeline {
    camera: Option<VirtualCameraOutput>,
    texture: Option<TextureRoute>,
    replay: bool,
    recording: Sink,
    streaming: Target,
    targets: Vec<Target>,
    retiring: Vec<std::sync::mpsc::Receiver<(Target, bool)>>,
    // A publisher may have outlived its stop. Nothing can confirm its exit later,
    // so every further stream start is refused.
    unreaped: bool,
    highlight: Option<HighlightRingBuffer>,
    marks: HashMap<String, u64>,
    highlight_size: (u32, u32),
    audio_remainder: u32,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputStatus {
    #[serde(default)]
    pub reconnecting: bool,
    #[serde(default)]
    pub reconnect_attempts: u32,
    #[serde(default)]
    pub next_retry_in_ms: Option<u64>,
    #[serde(default)]
    pub retry_available: bool,
    #[serde(default)]
    pub single_stream_live: bool,
    #[serde(default)]
    pub streaming_error_code: Option<Code>,
    #[serde(default)]
    pub recording_error_code: Option<Code>,

    #[serde(default)]
    pub texture_share_live: bool,
    #[serde(default)]
    pub texture_share_name: Option<String>,
    #[serde(default)]
    pub virtual_camera_live: bool,
    #[serde(default)]
    pub virtual_camera_device: Option<String>,
    pub recording_paused: bool,
    pub replay_buffer_active: bool,
    pub active_encoder: VideoEncoderKind,
    pub recording: OutputStats,
    pub streaming: OutputStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_video_bitrate_kbps: Option<u32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub streaming_adjusting: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream_targets: Vec<StreamTargetStatus>,
    pub recording_error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recording_interrupted: bool,
    pub streaming_error: Option<String>,
    pub highlight_seconds: f32,
    pub capture: CaptureStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemCapabilities {
    #[serde(default)]
    pub vst_host_available: bool,
    pub whip_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_removal: Option<BackgroundRemovalCapability>,
    pub available_encoders: Vec<VideoEncoderKind>,
    #[serde(default)]
    pub encoders_by_codec: HashMap<&'static str, Vec<VideoEncoderKind>>,
    pub os: &'static str,
    pub whisper_cli_available: bool,
    pub ffmpeg_available: bool,
    pub ffprobe_available: bool,
    pub srt_available: bool,
    pub recording_available: bool,
    pub streaming_available: bool,
    pub video_sources: Vec<String>,
    pub audio_buses: [&'static str; 3],
    pub capture: CaptureStatus,
    pub renderer: crate::RendererStatus,
    #[serde(default)]
    pub game_capture_available: bool,
    pub native_capture: flat_capture::NativeCaptureCapability,
    pub native_audio: flat_audio::NativeAudioCapability,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum PreflightSeverity {
    Pass,
    Warn,
    Fail,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreflightCheckItem {
    pub id: String,
    pub label: String,
    pub severity: PreflightSeverity,
    pub detail: String,
    pub hint: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReport {
    pub overall: PreflightSeverity,
    pub pass_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
    pub checks: Vec<PreflightCheckItem>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PcPerformanceTier {
    Ultra,
    High,
    Standard,
    Light,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum OptimizeGoal {
    Auto,
    Game,
    Talk,
    Presentation,
    #[serde(rename = "quality_2k")]
    Quality2k,
    #[serde(rename = "quality_4k")]
    Quality4k,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcSpecs {
    pub os: String,
    pub cpu_cores: usize,
    pub total_memory_mb: u64,
    pub ffmpeg_available: bool,
    pub ffprobe_available: bool,
    pub available_encoders: Vec<String>,
    pub hardware_encoder: Option<String>,
    pub tier: PcPerformanceTier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputOptimization {
    pub specs: PcSpecs,
    pub goal: OptimizeGoal,
    pub recommended: OutputConfig,
    pub summary: String,
    pub reasons: Vec<String>,
    pub warnings: Vec<String>,
}

#[cfg(any(windows, test))]
#[repr(C)]
#[derive(Default)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[cfg(any(windows, test))]
impl MemoryStatusEx {
    fn new() -> Self {
        Self {
            dw_length: std::mem::size_of::<Self>() as u32,
            ..Self::default()
        }
    }

    fn total_memory_mb(&self, result: i32) -> Option<u64> {
        (result != 0 && self.ull_total_phys > 0).then_some(self.ull_total_phys / (1024 * 1024))
    }
}

fn memory_mb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
            .map(|kb| kb / 1024)
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        String::from_utf8(out.stdout)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
            .map(|bytes| bytes / 1_048_576)
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
        }

        let mut status = MemoryStatusEx::new();
        // SAFETY: status is writable and its length matches the Win32 structure.
        let result = unsafe { GlobalMemoryStatusEx(&mut status) };
        status.total_memory_mb(result)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

fn evaluate_pc_tier(specs: &PcSpecs) -> PcPerformanceTier {
    use PcPerformanceTier::*;
    let hw = specs.hardware_encoder.is_some();
    let cores = specs.cpu_cores;
    // Allow for memory reserved by the BIOS or kernel on 8 GB and 16 GB systems.
    let has_16gb = specs.total_memory_mb >= 15_000;
    let has_8gb = specs.total_memory_mb >= 7_000;
    if hw && cores >= 8 && has_16gb {
        Ultra
    } else if (hw && cores >= 6 && has_8gb) || (cores >= 12 && has_16gb) {
        High
    } else if hw || (cores >= 4 && has_8gb) {
        Standard
    } else {
        Light
    }
}

fn recommend_output_config(
    specs: &PcSpecs,
    current: &OutputConfig,
    goal: OptimizeGoal,
) -> OutputOptimization {
    use OptimizeGoal::*;
    use PcPerformanceTier::*;
    let mut specs = specs.clone();
    specs.tier = evaluate_pc_tier(&specs);
    let hw = specs.hardware_encoder.is_some() && current.encoder != VideoEncoderKind::X264;
    let mut warnings = Vec::new();
    if !specs.ffmpeg_available || specs.available_encoders.is_empty() {
        warnings.push("配信・録画には H.264 を出力できる FFmpeg が必要です。".into());
    }
    if specs.total_memory_mb == 0 {
        warnings.push("メモリ容量を取得できないため、性能を控えめに見積もりました。".into());
    }
    let (width, fps, video_bitrate_kbps, preset) = match (goal, specs.tier) {
        (Auto | Quality2k, Ultra) => (2560, 60, 16000, "high_quality"),
        (Auto, High) => (1920, 60, 8000, "balanced_stream"),
        (Auto, Standard) => (1920, if hw { 60 } else { 30 }, 6000, "veryfast"),
        (Auto, Light) => (1280, 30, 3000, "low_latency"),
        (Game, Light | Standard) => (1280, 60, 5000, "low_latency"),
        (Game, _) => (1920, 60, 8000, "faster"),
        (Talk, Light) => (1280, 30, 3000, "veryfast"),
        (Talk, _) => (1920, 30, 5000, "veryfast"),
        (Presentation, High | Ultra) => (2560, 30, 12000, "high_quality"),
        (Presentation, _) => (1920, 30, 6000, "balanced_stream"),
        (Quality2k, High) => (2560, 60, 14000, "fast"),
        (Quality2k, _) => (2560, 30, 10000, "veryfast"),
        (Quality4k, Ultra) => (3840, 60, 35000, "high_quality"),
        (Quality4k, High) => (3840, 30, 22000, "fast"),
        (Quality4k, _) => (3840, 30, 22000, "veryfast"),
    };
    if width == 3840 && specs.tier != Ultra
        || width == 2560 && matches!(specs.tier, Light | Standard)
    {
        warnings.push(
            "高解像度ではコマ落ちの可能性があります。短いテスト録画で確認してください。".into(),
        );
    }
    if width >= 2560 && !hw {
        warnings.push("CPU の負荷が高くなります。負荷が続く場合は 1080p に下げてください。".into());
    }
    let mut recommended = OutputConfig {
        width,
        height: width * 9 / 16,
        fps,
        video_bitrate_kbps,
        audio_bitrate_kbps: if width >= 2560 { 192 } else { 160 },
        encoder_preset: preset.into(),
        keyframe_interval_secs: 2,
        ..current.clone()
    };
    recommended.sanitize();
    let reason = match goal {
        Auto => "処理性能に合わせて画質と安定性のバランスを取りました。",
        Game => "動きの速いゲームに合わせて 60 fps と低遅延を優先しました。",
        Talk => "カメラ映像を安定して配信できるよう 30 fps に抑えました。",
        Presentation => "画面共有の文字が読みやすいよう、解像度を優先しました。",
        Quality2k | Quality4k => "細部を保つために映像ビットレートを高めに設定しました。",
    };
    OutputOptimization {
        specs,
        goal,
        summary: format!(
            "{width}×{} · {fps} fps · {video_bitrate_kbps} kbps",
            recommended.height
        ),
        recommended,
        reasons: vec![reason.into()],
        warnings,
    }
}

impl StudioEngine {
    pub fn diagnose_and_optimize_output(&self, goal: OptimizeGoal) -> OutputOptimization {
        use flat_output::ffmpeg::{codec, usable_encoders};
        let available = usable_encoders("ffmpeg");
        let specs = PcSpecs {
            os: std::env::consts::OS.into(),
            cpu_cores: thread::available_parallelism().map_or(1, usize::from),
            total_memory_mb: memory_mb().unwrap_or_default(),
            ffmpeg_available: tool_available("ffmpeg"),
            ffprobe_available: tool_available("ffprobe"),
            available_encoders: available.iter().map(|&kind| codec(kind).into()).collect(),
            hardware_encoder: available
                .iter()
                .find(|&&kind| kind != VideoEncoderKind::X264)
                .map(|&kind| codec(kind).into()),
            tier: PcPerformanceTier::Light,
        };
        recommend_output_config(&specs, &lock(&self.scene).project.output, goal)
    }
}

mod platform;

#[cfg(test)]
fn evaluate_preflight(
    project: &Project,
    active_slide: Option<&Slide>,
    stream_url: Option<&str>,
    ffmpeg: bool,
    ffprobe: bool,
    srt_available: bool,
    encoders: &[VideoEncoderKind],
) -> PreflightReport {
    evaluate_runtime_preflight(
        project,
        active_slide,
        stream_url,
        ffmpeg,
        ffprobe,
        (srt_available, false),
        encoders,
    )
}
fn evaluate_runtime_preflight(
    project: &Project,
    active_slide: Option<&Slide>,
    stream_url: Option<&str>,
    ffmpeg: bool,
    ffprobe: bool,
    (srt_available, whip_available): (bool, bool),
    encoders: &[VideoEncoderKind],
) -> PreflightReport {
    use PreflightSeverity::{Fail, Pass, Warn};

    let target = stream_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .or_else(|| {
            project
                .output
                .rtmp_url
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
        });

    let destinations = target.into_iter().chain(
        project
            .stream_targets
            .iter()
            .filter(|t| t.enabled)
            .map(|t| t.url_base.as_str()),
    );
    let whip = destinations.clone().any(flat_core::has_whip_scheme);
    let missing = if whip && destinations.clone().all(flat_core::has_whip_scheme) {
        Warn
    } else {
        Fail
    };
    let mut checks = Vec::with_capacity(6);
    let mut add = |id: &str, label: &str, (severity, detail, hint): (_, &str, Option<&str>)| {
        checks.push(PreflightCheckItem {
            id: id.into(),
            label: label.into(),
            severity,
            detail: redact_sensitive_text(detail),
            hint: hint.map(redact_sensitive_text),
        });
    };

    add(
        "ffmpeg",
        "FFmpeg / ffprobe",
        match (ffmpeg, ffprobe) {
            (false, _) => (
                missing,
                "FFmpeg が見つかりません",
                Some("FFmpeg をインストールし、PATH を確認してください"),
            ),
            (true, false) => (
                Warn,
                "ffprobe が見つかりません",
                Some("ffprobe をインストールし、PATH を確認してください"),
            ),
            (true, true) => (Pass, "FFmpeg と ffprobe を使用できます", None),
        },
    );

    let size = FfmpegConfig::from_output_config(&project.output, "ffmpeg").validated_output_size();
    let (w, h) = size.as_ref().copied().unwrap_or_default();
    let uhd = w.max(h) >= 3840 && w.min(h) >= 2160;
    let available: Vec<_> = encoders
        .iter()
        .filter(|&&encoder| encoder != VideoEncoderKind::Auto)
        .collect();
    let names = available
        .iter()
        .map(|&&encoder| match encoder {
            VideoEncoderKind::X264 => "libx264".into(),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join(", ");
    add(
        "encoder",
        "映像エンコーダー",
        if available.is_empty() {
            (
                missing,
                "利用可能な映像エンコーダーがありません",
                Some("H.264 エンコーダーを含む FFmpeg を使用してください"),
            )
        } else if available
            .iter()
            .all(|&&encoder| encoder == VideoEncoderKind::X264)
        {
            (
                Warn,
                "利用可能なエンコーダーは libx264 のみです",
                Some(if uhd {
                    "4K の CPU 負荷を確認し、必要に応じて出力解像度を下げてください"
                } else {
                    "CPU 負荷を確認してください"
                }),
            )
        } else {
            (Pass, names.as_str(), None)
        },
    );

    // Parser errors may quote input (for example, an invalid host or port).
    add(
        "stream_url",
        "配信先 URL",
        match target.map(StreamUrl::parse) {
            None => (
                Warn,
                "配信先URL未設定",
                Some("配信先の URL を入力して再診断してください"),
            ),
            Some(Err(_)) => (
                Fail,
                "配信先 URL の形式が無効です",
                Some("RTMPS、RTMP、SRT の URL を確認してください"),
            ),
            Some(Ok(url)) if url.is_whip() => (Pass, "WHIP の URL 形式は有効です", None),
            Some(Ok(url)) if url.is_secure() => (Pass, "RTMPS の URL 形式は有効です", None),
            Some(Ok(url)) if url.is_srt() => (Pass, "SRT の URL 形式は有効です", None),
            Some(Ok(_)) => (
                Warn,
                "RTMP は平文で送信します",
                Some("配信先が対応している場合は RTMPS を使用してください"),
            ),
        },
    );

    if whip && !whip_available {
        add(
            "whip_support",
            "WHIP 出力",
            (
                Fail,
                "WHIP output is unavailable",
                Some("WHIP に対応したデスクトップ環境を使用してください。"),
            ),
        );
    }
    if !srt_available
        && (target.is_some_and(flat_core::has_srt_scheme)
            || project
                .stream_targets
                .iter()
                .any(|t| t.enabled && flat_core::has_srt_scheme(&t.url_base)))
    {
        add(
            "srt_support",
            "SRT 出力",
            (
                Fail,
                "この FFmpeg は SRT 出力に対応していません。",
                Some("libsrt に対応した FFmpeg をインストールし、PATH を確認してください。"),
            ),
        );
    }

    add(
        "audio_stream_bus",
        "配信音声",
        if project
            .audio_sources
            .iter()
            .any(|channel| channel.buses.stream && !channel.muted)
        {
            (Pass, "配信バスに有効な音声チャンネルがあります", None)
        } else {
            (
                Warn,
                "配信バスへ出力される有効な音声がありません",
                Some("音声ミキサーで配信バスを有効にし、ミュートを解除してください"),
            )
        },
    );
    add(
        "active_scene",
        "アクティブシーン",
        if active_slide
            .is_some_and(|slide| slide.layers.iter().any(|layer| layer.transform.visible))
        {
            (Pass, "アクティブシーンに可視ソースがあります", None)
        } else {
            (
                Warn,
                "アクティブシーンに可視ソースがありません",
                Some("シーンを選択し、配信に使うソースを表示してください"),
            )
        },
    );

    let OutputConfig {
        fps,
        video_bitrate_kbps,
        ..
    } = project.output;
    let quality = project.output.rate_control == flat_core::RateControlMode::Cqp;
    let detail = if quality {
        format!("{fps} fps / CQP / CRF")
    } else {
        format!("{fps} fps / {video_bitrate_kbps} kbps")
    };
    let mut hints = Vec::new();
    if quality {
        if !(1..=120).contains(&fps) {
            hints.push("出力設定を 1〜120 fps に調整してください");
        }
    } else {
        if !(1..=120).contains(&fps) || video_bitrate_kbps < 500 {
            hints.push("出力設定を 1〜120 fps、500 kbps 以上に調整してください");
        }
        if uhd && video_bitrate_kbps < 15000 {
            hints.push("4K の画質を保つには 15000 kbps 以上を推奨します");
        } else if w.max(h) >= 2560 && w.min(h) >= 1440 && video_bitrate_kbps < 8000 {
            hints.push("2K の画質を保つには 8000 kbps 以上を推奨します");
        }
    }
    if uhd
        && (project.output.encoder == VideoEncoderKind::X264
            || !available
                .iter()
                .any(|&&kind| kind != VideoEncoderKind::X264))
    {
        hints.push("4K は CPU 負荷が高いため、HW エンコーダーの使用か解像度の変更を推奨します");
    }
    let hint = hints.join("。");
    add(
        "bitrate_fps",
        "ビットレート / FPS",
        if size.is_err() {
            (
                Fail,
                "配信出力の解像度が無効です",
                Some("キャンバス解像度と配信の出力解像度を確認してください"),
            )
        } else if hints.is_empty() {
            (Pass, detail.as_str(), None)
        } else {
            (Warn, detail.as_str(), Some(&hint))
        },
    );

    if quality {
        add(
            "stream_rate_control",
            "配信レート制御",
            (
                Warn,
                "配信に CQP / CRF が設定されています",
                Some("配信先が固定ビットレートを要求する場合は CBR を選択してください"),
            ),
        );
    }

    if let Some((severity, detail)) = platform::evaluate(project, target) {
        add(
            "platform_limits",
            "配信先プラットフォーム",
            (severity, &detail, None),
        );
    }
    let fail_count = checks.iter().filter(|check| check.severity == Fail).count();
    let warn_count = checks.iter().filter(|check| check.severity == Warn).count();
    PreflightReport {
        overall: if fail_count > 0 {
            Fail
        } else if warn_count > 0 {
            Warn
        } else {
            Pass
        },
        pass_count: checks.len() - warn_count - fail_count,
        warn_count,
        fail_count,
        checks,
    }
}

pub(crate) struct Worker {
    shutdown: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl StudioEngine {
    pub fn start_texture_share(&self, name: Option<String>) -> StudioResult<()> {
        self.open_texture(name, TextureShareOutput::start)
    }

    #[doc(hidden)]
    pub fn start_texture_share_with(
        &self,
        backend: Arc<dyn TextureShareBackend>,
        name: Option<String>,
    ) -> StudioResult<()> {
        self.open_texture(name, |config| {
            TextureShareOutput::start_with(backend, config)
        })
    }

    fn open_texture(
        &self,
        name: Option<String>,
        open: impl FnOnce(TextureShareConfig) -> Result<TextureShareOutput, flat_output::OutputError>,
    ) -> StudioResult<()> {
        let name = name.unwrap_or_else(|| DEFAULT_NAME.into());
        validate_texture_output_name(&name).map_err(err)?;
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        if let Some(route) = scene.output.live_texture() {
            return if route.name == name {
                Ok(())
            } else {
                Err("Texture share is already running".into())
            };
        }
        let finished = scene.output.texture.take();
        let settings = &scene.project.output;
        let config = TextureShareConfig {
            name: name.clone(),
            width: settings.width,
            height: settings.height,
        };
        drop(scene);
        drop(finished);
        let route = TextureRoute::start(name, open(config).map_err(err)?)?;
        self.start_output_privacy_monitor();
        let mut scene = lock(&self.scene);
        self.ensure_worker(&mut worker)?;
        scene.output.texture = Some(route);
        Ok(())
    }

    pub fn stop_texture_share(&self) -> StudioResult<()> {
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        let route = scene.output.texture.take();
        let active = scene.output.active();
        drop(scene);
        drop(route);
        if !active {
            worker.take().map_or(Ok(()), Worker::stop)?;
        }
        Ok(())
    }

    pub fn start_virtual_camera(&self, device: Option<String>) -> StudioResult<()> {
        let mut worker = lock(&self.worker);
        let scene = lock(&self.scene);
        if scene.output.camera.is_some() {
            return Err("Virtual camera is already running".into());
        }
        let settings = &scene.project.output;
        let config = VirtualCameraConfig {
            device: device.unwrap_or_else(flat_output::default_virtual_camera_device),
            width: settings.width,
            height: settings.height,
            fps: settings.fps,
        };
        drop(scene);
        let camera = VirtualCameraOutput::start(config).map_err(err)?;
        let mut scene = lock(&self.scene);
        self.ensure_worker(&mut worker)?;
        scene.output.camera = Some(camera);
        Ok(())
    }

    pub fn stop_virtual_camera(&self) -> StudioResult<()> {
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        let camera = scene.output.camera.take();
        let active = scene.output.active();
        drop(scene);
        if !active {
            worker.take().map_or(Ok(()), Worker::stop)?;
        }
        if let Some(mut camera) = camera {
            camera.stop().map_err(err)?;
        }
        Ok(())
    }

    pub fn pause_recording(&self) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        let sink = &scene.output.recording;
        if sink.encoder.is_none() {
            return Err("Recording is not running".into());
        }
        if sink.stats.video_frames == 0 && sink.started.is_some() {
            scene.output_tick();
        }
        let sink = &mut scene.output.recording;
        if let Some(start) = sink.started.take() {
            sink.accumulated += start.elapsed();
            if sink.encoder.is_some() {
                scene.record_event("PAUSED", None);
            }
        }
        Ok(())
    }

    pub fn resume_recording(&self) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        let sink = &mut scene.output.recording;
        if sink.encoder.is_none() {
            return Err("Recording is not running".into());
        }
        if sink.started.is_none() {
            sink.started = Some(Instant::now());
            scene.record_event("RESUMED", None);
        }
        Ok(())
    }

    pub fn start_replay_buffer(&self) -> StudioResult<()> {
        let mut worker = lock(&self.worker);
        let scene = lock(&self.scene);
        let config = OutputPipeline::config(&scene.project.output)?;
        let seconds = scene.project.output.replay_buffer_seconds;
        drop(scene);
        self.start_output_privacy_monitor();
        let mut scene = lock(&self.scene);
        self.ensure_worker(&mut worker)?;
        if !scene.output.active() {
            scene.output.audio_remainder = 0;
        }
        scene.output.prepare_highlight(&config, seconds);
        scene.output.replay = true;
        Ok(())
    }

    pub fn stop_replay_buffer(&self) -> StudioResult<()> {
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        scene.output.replay = false;
        if scene.output.active() {
            return Ok(());
        }
        drop(scene);
        worker.take().map_or(Ok(()), Worker::stop)
    }

    pub fn start_recording(&self, path: Option<PathBuf>) -> StudioResult<OutputStats> {
        self.start_recording_with_probe(path, false, Arc::new(recording::SystemProbe))
    }

    #[doc(hidden)]
    pub fn tick_output_for_test(&self) {
        lock(&self.scene).output_tick();
    }

    #[doc(hidden)]
    pub fn start_recording_with_probe(
        &self,
        path: Option<PathBuf>,
        manual_ticks: bool,
        probe: Arc<dyn RecordingProbe>,
    ) -> StudioResult<OutputStats> {
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        if scene.output.recording.encoder.is_some() {
            return Err("Output is already running".into());
        }
        let settings = scene.project.output.clone();
        let cleanup = scene.output.recording.cleanup.take();
        drop(scene);
        if let Some(cleanup) = cleanup {
            let _ = cleanup.worker.join();
        }
        let mut config = OutputPipeline::recording_config(&settings)?;
        config.ffmpeg_bin = probe.ffmpeg_bin().into();
        let path = path.unwrap_or_else(|| PathBuf::from(&settings.record_path));
        require_format(&path, config.record_format)?;
        let mut sink = recording::Session::start(
            std::path::absolute(path).map_err(err)?,
            &settings,
            config.clone(),
            probe,
        )
        .map_err(|raw| {
            diagnostics::safe_error(
                &raw,
                Code::EncoderFailed,
                &settings.rtmp_url.iter().cloned().collect::<Vec<_>>(),
            )
            .unwrap_or_default()
        })?;
        sink.manual_ticks = manual_ticks;
        self.start_output_privacy_monitor();
        let mut scene = lock(&self.scene);
        if !manual_ticks {
            self.ensure_worker(&mut worker)?;
        }
        if !scene.output.active() {
            scene.output.audio_remainder = 0;
        }
        let seconds = scene.project.output.replay_buffer_seconds;
        scene.output.prepare_highlight(&config, seconds);
        let stats = sink.stats.clone();
        scene.output.recording = sink;
        scene.record_event("STARTED", None);
        scene.sync_output_flags();
        Ok(stats)
    }

    pub fn start_whip_streaming(
        &self,
        url: Option<String>,
        bearer_token: Option<String>,
    ) -> StudioResult<OutputStats> {
        let raw = url
            .or_else(|| lock(&self.scene).project.output.rtmp_url.clone())
            .unwrap_or_default();
        let endpoint = flat_core::normalize_whip_endpoint(&raw)
            .ok_or_else(|| flat_output::whip::WhipError::InvalidEndpoint.to_string())?;
        let spawn = self.stream_spawner();
        self.start_single(
            Some(endpoint),
            bearer_token.as_deref(),
            &*spawn,
            Some((spawn.clone(), StreamResilience::default())),
        )
    }
    pub fn start_streaming(&self, url: Option<String>) -> StudioResult<OutputStats> {
        self.start_streaming_resilient(url, self.stream_spawner(), StreamResilience::default())
    }
    #[doc(hidden)]
    pub fn start_streaming_resilient(
        &self,
        url: Option<String>,
        spawn: Arc<StreamSpawner>,
        resilience: StreamResilience,
    ) -> StudioResult<OutputStats> {
        self.start_single(url, None, &*spawn, Some((spawn.clone(), resilience)))
    }
    #[doc(hidden)]
    pub fn start_streaming_adaptive_with(
        &self,
        url: Option<String>,
        spawn: Arc<StreamSpawner>,
        clock: Arc<dyn ReconnectClock>,
    ) -> StudioResult<OutputStats> {
        self.start_single(
            url,
            None,
            &*spawn,
            Some((
                spawn.clone(),
                StreamResilience::new(ReconnectPolicy::disabled(), clock),
            )),
        )
    }
    #[doc(hidden)]
    pub fn start_streaming_with(
        &self,
        url: Option<String>,
        spawn: &StreamSpawner,
    ) -> StudioResult<OutputStats> {
        self.start_single(url, None, spawn, None)
    }

    // The worker mutex serializes session boundaries. A terminal generation
    // can still own a draining encoder, even after the render thread retired.
    fn finish_streams(&self, targets: Vec<Target>) -> StudioResult<Vec<Target>> {
        // Must outlast the backend's own drain, kill, wait and join sequence.
        self.finish_streams_with_timeout(targets, flat_output::ffmpeg::STREAM_REAP_TIMEOUT)
    }

    fn finish_streams_with_timeout(
        &self,
        targets: Vec<Target>,
        timeout: Duration,
    ) -> StudioResult<Vec<Target>> {
        let mut pending = std::mem::take(&mut lock(&self.scene).output.retiring);
        let previous = pending.len();
        let mut finished = Vec::new();
        let mut all_reaped = true;
        // Even a lone target can block in finish, so none may run on this thread.
        pending.extend(targets.into_iter().map(retire));
        // Keep ownership of timed-out work across stops and project changes.
        // A later start must also pass this barrier before its first spawn.
        let deadline = Instant::now() + timeout;
        while let Some(rx) = pending.last() {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok((target, reaped)) => {
                    if !reaped {
                        all_reaped = false;
                        lock(&self.scene).output.unreaped = true;
                    }
                    if pending.len() > previous {
                        finished.push(target);
                    }
                    pending.pop();
                }
                Err(_) => {
                    lock(&self.scene).output.retiring = pending;
                    return Err(STOP_UNCONFIRMED.into());
                }
            }
        }
        if !all_reaped {
            return Err(STOP_UNCONFIRMED.into());
        }
        finished.reverse();
        Ok(finished)
    }

    fn reap_streams(&self) -> StudioResult<()> {
        let (single, mut targets) = {
            let mut scene = lock(&self.scene);
            (
                std::mem::take(&mut scene.output.streaming),
                std::mem::take(&mut scene.output.targets),
            )
        };
        if single.draining() {
            targets.push(single);
        }
        self.finish_streams(targets)?;
        // An earlier stop may already have consumed and reported the failure.
        if lock(&self.scene).output.unreaped {
            return Err(STOP_UNCONFIRMED.into());
        }
        Ok(())
    }

    fn start_single(
        &self,
        url: Option<String>,
        bearer: Option<&str>,
        spawn: &StreamSpawner,
        owned: Option<(Arc<StreamSpawner>, StreamResilience)>,
    ) -> StudioResult<OutputStats> {
        let mut worker = lock(&self.worker);
        let scene = lock(&self.scene);
        if scene.output.stream_live() {
            return Err("Output is already running".into());
        }
        let settings = scene.project.output.clone();
        let recording = scene.output.recording.encoder.is_some();
        drop(scene);
        let mut config = OutputPipeline::config(&settings)?;
        // An ad-hoc RTMP stream needs AAC even when the running MKV uses PCM.
        if recording
            && settings.rtmp_url.is_none()
            && settings.record_format == RecordFormat::Mkv
            && settings.recording_encoder.is_none()
            && config.audio_codec == flat_core::AudioCodec::Pcm
        {
            config.audio_codec = flat_core::AudioCodec::Aac;
        }
        let url = url
            .as_deref()
            .or(settings.rtmp_url.as_deref())
            .ok_or("A stream URL is required")?;
        let url = StreamUrl::parse(url).map_err(|e| match e {
            flat_output::OutputError::Whip(w) => w.to_string(),
            _ => "Invalid stream URL".into(),
        })?;
        let url = if url.is_whip() {
            config.audio_codec = flat_core::AudioCodec::Opus;
            url.with_whip_bearer(bearer).map_err(err)?
        } else {
            url
        };
        config.validate_stream(&url).map_err(err)?;
        if !url.is_whip() && adaptive(&settings) && owned.is_none() {
            return Err("Dynamic bitrate requires start_streaming_adaptive_with".into());
        }
        let resolved = Resolved::single(&settings, config.clone(), url)?;
        self.reap_streams()?;
        let target = Target::start(resolved, spawn, owned);
        if !target.sink.live() {
            if target.draining() {
                lock(&self.scene).output.unreaped = true;
            }
            return Err(target.sink.error.unwrap_or_default());
        }
        self.start_output_privacy_monitor();
        let mut scene = lock(&self.scene);
        if let Err(error) = self.ensure_worker(&mut worker) {
            drop(scene);
            let _ = self.finish_streams(vec![target]);
            return Err(error);
        }
        if !scene.output.active() {
            scene.output.audio_remainder = 0;
        }
        scene
            .output
            .prepare_highlight(&config, settings.replay_buffer_seconds);
        scene.output.streaming = target;
        scene.sync_output_flags();
        Ok(scene.output.streaming.snapshot())
    }
    pub fn start_multi_stream(
        &self,
        targets: Vec<StreamTargetRequest>,
    ) -> StudioResult<Vec<StreamTargetStatus>> {
        self.start_multi_stream_resilient(
            targets,
            self.stream_spawner(),
            StreamResilience::default(),
        )
    }
    #[doc(hidden)]
    pub fn start_multi_stream_with(
        &self,
        targets: Vec<StreamTargetRequest>,
        spawn: &StreamSpawner,
    ) -> StudioResult<Vec<StreamTargetStatus>> {
        self.start_targets(targets, spawn, None)
    }
    #[doc(hidden)]
    pub fn start_multi_stream_resilient(
        &self,
        targets: Vec<StreamTargetRequest>,
        spawn: Arc<StreamSpawner>,
        resilience: StreamResilience,
    ) -> StudioResult<Vec<StreamTargetStatus>> {
        self.start_targets(targets, &*spawn, Some((spawn.clone(), resilience)))
    }

    fn start_targets(
        &self,
        targets: Vec<StreamTargetRequest>,
        spawn: &StreamSpawner,
        retry: Option<(Arc<StreamSpawner>, StreamResilience)>,
    ) -> StudioResult<Vec<StreamTargetStatus>> {
        if targets.is_empty() {
            return Err("At least one stream target is required".into());
        }
        validate_ids(targets.iter().map(|t| t.id.as_str()))?;
        if !targets.iter().any(|t| t.enabled) {
            return Err("At least one enabled stream target is required".into());
        }
        let mut worker = lock(&self.worker);
        let scene = lock(&self.scene);
        if scene.output.stream_live() {
            return Err("Output is already running".into());
        }
        let settings = scene.project.output.clone();
        let dual = scene.project.dual_canvas.clone();
        drop(scene);
        let resolved = targets
            .into_iter()
            .filter(|t| t.enabled)
            .map(|t| t.resolve(&settings, &dual))
            .collect::<StudioResult<Vec<_>>>()?;
        if adaptive(&settings) && retry.is_none() {
            return Err("Dynamic bitrate requires start_multi_stream_resilient".into());
        }

        self.reap_streams()?;
        let targets: Vec<_> = resolved
            .into_iter()
            .map(|r| Target::start(r, spawn, retry.clone()))
            .collect();
        let live = targets.iter().any(|t| t.sink.live());
        if live {
            self.start_output_privacy_monitor();
        }
        let mut scene = lock(&self.scene);
        if !live {
            scene.output.unreaped |= targets.iter().any(Target::draining);
            return Err("No stream target could be started".into());
        }
        if let Err(error) = self.ensure_worker(&mut worker) {
            drop(scene);
            let _ = self.finish_streams(targets);
            return Err(error);
        }
        if !scene.output.active() {
            scene.output.audio_remainder = 0;
        }
        scene.output.targets = targets;
        scene.sync_output_flags();
        Ok(Self::output_snapshot(&mut scene).stream_targets)
    }
    // Called with worker and scene locked, so an idle worker cannot retire during restart.
    fn ensure_worker(&self, worker: &mut Option<Worker>) -> StudioResult<()> {
        if self.manual_output {
            return Ok(());
        }
        if worker
            .as_ref()
            .is_none_or(|w| w.shutdown.load(Ordering::Acquire))
        {
            *worker = Some(Worker::start(self.scene.clone())?);
        }
        Ok(())
    }
    pub fn stop_stream_target(&self, id: &str) -> StudioResult<StreamTargetStatus> {
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        let index = scene
            .output
            .targets
            .iter()
            .position(|t| t.id() == id)
            .ok_or_else(|| {
                let hidden = !flat_core::valid_stream_target_id(id)
                    || scene.output.streaming.sink.contains_secret(id)
                    || scene
                        .output
                        .targets
                        .iter()
                        .any(|t| t.sink.contains_secret(id));
                let id = if hidden { "***" } else { id };
                format!("Unknown stream target '{id}'")
            })?;
        let target = scene.output.targets.remove(index);
        target.cancel();
        scene.sync_output_flags();
        let active = scene.output.active();
        drop(scene);
        let joined = if active {
            Ok(())
        } else {
            worker.take().map_or(Ok(()), Worker::stop)
        };
        let targets = self.finish_streams(vec![target])?;
        joined.map(|()| targets[0].status())
    }
    pub fn stop_streaming(&self) -> StudioResult<OutputStats> {
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        if scene.output.streaming.sink.live() && scene.output.streaming.snapshot().video_frames == 0
        {
            scene.output_tick();
        }
        scene.output.streaming.cancel();
        for target in &scene.output.targets {
            target.cancel();
        }
        let targets = std::mem::take(&mut scene.output.targets);
        let single = std::mem::take(&mut scene.output.streaming);
        scene.sync_output_flags();
        let active = scene.output.active();
        drop(scene);
        let joined = if active {
            Ok(())
        } else {
            worker.take().map_or(Ok(()), Worker::stop)
        };
        if !targets.is_empty() {
            return Ok(aggregate(&self.finish_streams(targets)?));
        }
        let single = self.finish_streams(vec![single])?.pop().unwrap();
        let result = single
            .sink
            .error
            .clone()
            .map_or_else(|| Ok(single.snapshot()), Err);
        lock(&self.scene).output.streaming = single;
        joined.and(result)
    }
    pub fn stop_recording(&self) -> StudioResult<OutputStats> {
        let mut worker = lock(&self.worker);
        let (encoder, session, cleanup, active, mut stats) = {
            let mut scene = lock(&self.scene);
            let sink = &scene.output.recording;
            // An immediate stop may precede the worker's first render.
            if sink.encoder.is_some() && sink.stats.video_frames == 0 {
                scene.output_tick();
            }
            let sink = &mut scene.output.recording;
            sink.freeze();
            sink.manual_ticks = false;
            let stats = sink.stats.clone();
            let encoder = sink.encoder.take();
            let session = sink.session.take();
            let cleanup = sink.cleanup.take();
            scene.sync_output_flags();
            (encoder, session, cleanup, scene.output.active(), stats)
        };
        let joined = if active {
            Ok(())
        } else {
            worker.take().map_or(Ok(()), Worker::stop)
        };
        if let Some(cleanup) = cleanup {
            let _ = cleanup.worker.join();
        }
        let Some(encoder) = encoder else {
            let mut scene = lock(&self.scene);
            if let Err(error) = joined {
                scene.output.recording.fail(error);
            }
            let sink = &scene.output.recording;
            return if sink.error_code.is_some() {
                Err(scene.recording_stop_error())
            } else {
                Ok(sink.stats.clone())
            };
        };
        let result = if let Some(session) = session {
            session.finish(Some(encoder), &mut stats).map(|()| stats)
        } else {
            encoder.finish().map_err(err).map(|_| stats)
        };
        let mut scene = lock(&self.scene);
        let sink = &mut scene.output.recording;
        let result = result.and_then(|stats| joined.map(|()| stats));
        match &result {
            Ok(stats) => {
                sink.stats = stats.clone();
                sink.interrupted = false;
                sink.check_rollover_warning();
            }
            Err(error) => sink.fail(error.clone()),
        }
        let path = result
            .as_ref()
            .ok()
            .and_then(|stats| stats.recording_files.first());
        scene.record_event("STOPPED", path.map(|file| file.path.as_str()));
        result.map_err(|_| scene.recording_stop_error())
    }

    #[doc(hidden)]
    pub fn new_with_manual_output_ticks_for_test() -> Self {
        let mut engine = Self::new();
        engine.manual_output = true;
        engine
    }
    #[doc(hidden)]
    pub fn fail_next_retry_worker_start_for_test(&self) {
        self.fail_retry_worker.store(true, Ordering::Release);
    }
    #[doc(hidden)]
    pub fn tick_output_health_for_test(&self, missed_slots: u64, fault: Option<OutputTickFault>) {
        let mut scene = lock(&self.scene);
        scene.output.missed(missed_slots);
        scene.tick_with_fault(fault);
    }
    pub fn retry_stream_reconnect(&self, target_id: Option<String>) -> StudioResult<OutputStatus> {
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        let output = &mut scene.output;
        let target = match target_id {
            Some(id) => output
                .targets
                .iter_mut()
                .find(|t| !id.is_empty() && t.id() == id)
                .ok_or("Unknown stream target")?,
            None if output.targets.is_empty() => &mut output.streaming,
            None => return Err("A stream target is required".into()),
        };
        if target.poll_cleanup_blocked()
            || (target.eligible() && (output.unreaped || !output.retiring.is_empty()))
        {
            return Err(STOP_UNCONFIRMED.into());
        }
        if target.eligible() {
            if (!target.active() && self.fail_retry_worker.swap(false, Ordering::AcqRel))
                || self.ensure_worker(&mut worker).is_err()
            {
                return Err("Could not schedule stream retry".into());
            }
            target.request_retry();
            scene.sync_output_flags();
            if let Some(w) = worker.as_ref() {
                w.thread.thread().unpark();
            }
        }
        Ok(Self::output_snapshot(&mut scene))
    }
    pub fn get_output_stats(&self) -> OutputStatus {
        Self::output_snapshot(&mut lock(&self.scene))
    }
    pub fn export_diagnostic_bundle(&self) -> StudioResult<String> {
        let (settings, status, renderer, single, urls, secrets, at, browser) = {
            let mut scene = lock(&self.scene);
            let status = Self::output_snapshot(&mut scene);
            let output = &scene.output;
            let url = |t: &Target| t.sink.secrets.first().cloned();
            let urls: Vec<_> = output.targets.iter().map(url).collect();
            (
                scene.project.output.clone(),
                status,
                crate::RendererStatus::from(scene.renderer.info()),
                url(&output.streaming),
                urls,
                output.secrets(),
                epoch_ms(),
                scene.browser.counts(),
            )
        };
        let mut caps = self.get_system_capabilities();
        if single
            .iter()
            .chain(urls.iter().flatten())
            .any(|u| flat_core::has_whip_scheme(u))
        {
            // WHIP bypasses FFmpeg startup, so probe which listed encoders can actually run.
            caps.available_encoders = flat_output::ffmpeg::usable_encoders("ffmpeg");
        }
        diagnostics::build_with_browser(browser, diagnostics::DiagnosticBundleInput {
            mode: "desktop",
            os: std::env::consts::OS,
            app_version: Some(env!("CARGO_PKG_VERSION")),
            exported_at_ms: at as f64,
            output_settings: &settings,
            output_status: &status,
            capabilities: Some(&caps),
            renderer: Some(Some(&renderer)),
            single_stream_url: single.as_deref(),
            stream_target_urls: &urls.iter().map(Option::as_deref).collect::<Vec<_>>(),
            secret_candidates: &secrets.iter().map(String::as_str).collect::<Vec<_>>(),
        })
    }
    fn output_snapshot(scene: &mut StudioState) -> OutputStatus {
        let virtual_camera_device = scene
            .output
            .camera
            .as_mut()
            .and_then(|camera| camera.is_live().then(|| camera.device().to_owned()));
        let output = &scene.output;
        let texture_share_name = output.texture_name();
        let mut streaming = output.streaming.snapshot();
        let single = output.streaming.status_for(&streaming);
        let snapshots: Vec<_> = output.targets.iter().map(Target::snapshot).collect();
        let mut rows: Vec<_> = output
            .targets
            .iter()
            .zip(&snapshots)
            .map(|(t, s)| t.status_for(s))
            .collect();
        let mut secrets = output.secrets();
        secrets.extend(scene.project.output.rtmp_url.clone());
        let safe = |msg: &Option<String>| {
            msg.as_deref()
                .and_then(|m| diagnostics::safe_display(m, &secrets))
        };
        for row in &mut rows {
            if row.last_error_code == Some(Code::StopUnconfirmed) {
                row.last_error = Some(Code::StopUnconfirmed.message().into());
            }
            row.last_error = safe(&row.last_error);
        }
        let mut error = single.last_error;
        let mut code = single.last_error_code;
        if code == Some(Code::StopUnconfirmed) {
            error = Some(Code::StopUnconfirmed.message().into());
        }
        if !rows.is_empty() {
            streaming = crate::multistream::aggregate_snapshots(&snapshots);
            let mut installed = rows.iter().filter(|r| r.live && !r.adjusting);
            streaming.actual_fps = installed
                .clone()
                .try_fold(f64::INFINITY, |a, r| Some(a.min(r.actual_fps?)))
                .filter(|n| n.is_finite());
            streaming.actual_bitrate_kbps = installed
                .clone()
                .next()
                .and_then(|_| installed.try_fold(0., |a, r| Some(a + r.actual_bitrate_kbps?)))
                .filter(|n| n.is_finite());
            if !output.stream_live() && rows.iter().any(|r| r.last_error_code.is_some()) {
                code = Some(Code::AllTargetsFailed);
                error = Some(Code::AllTargetsFailed.message().into());
            }
        }
        OutputStatus {
            reconnecting: single.reconnecting,
            reconnect_attempts: single.reconnect_attempts,
            next_retry_in_ms: single.next_retry_in_ms,
            retry_available: single.retry_available,
            single_stream_live: single.live,
            recording_error_code: output.recording.error_code,
            streaming_error_code: code,
            texture_share_live: texture_share_name.is_some(),
            texture_share_name,
            virtual_camera_live: virtual_camera_device.is_some(),
            virtual_camera_device,
            recording_paused: output.recording.encoder.is_some()
                && output.recording.started.is_none(),
            replay_buffer_active: output.replay,
            active_encoder: output
                .streaming
                .sink
                .encoder
                .iter()
                .chain(
                    output
                        .targets
                        .iter()
                        .filter_map(|t| t.sink.encoder.as_ref()),
                )
                .find_map(|e| e.encoder_kind())
                .or_else(|| {
                    output
                        .recording
                        .encoder
                        .as_ref()
                        .map(|e| e.config().encoder)
                })
                .unwrap_or(scene.project.output.encoder),
            recording: output.recording.snapshot(),
            recording_error: safe(&output.recording.error),
            recording_interrupted: output.recording.interrupted,
            streaming_adjusting: output.streaming.adjusting(),
            // Pair measured FFmpeg throughput with its encoder reference. Without
            // measurements a fixed-rate stream uses the UI's configured target.
            effective_video_bitrate_kbps: single.effective_video_bitrate_kbps.or_else(|| {
                (single.live
                    && single.actual_bitrate_kbps.is_some()
                    && single.video_bitrate_kbps > 0)
                    .then_some(single.video_bitrate_kbps)
            }),
            stream_targets: rows,
            streaming,
            streaming_error: safe(&error),
            highlight_seconds: output
                .highlight
                .as_ref()
                .map_or(0.0, HighlightRingBuffer::duration_secs),
            capture: scene.capture_status(),
        }
    }

    pub fn export_highlight_digest(
        &self,
        output_dir: &Path,
        vertical: bool,
        marker_ids: &[String],
        include_subtitles: bool,
    ) -> StudioResult<DigestExportResult> {
        const LIMIT: usize = 32;
        let (dir, ids) = {
            let scene = lock(&self.scene);
            if scene.project.highlights.is_empty() {
                return Err("書き出すハイライトマーカーがありません。".into());
            }
            let dir = if output_dir.as_os_str().is_empty() {
                Path::new(&scene.project.output.record_path)
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."))
            } else {
                output_dir
            };
            let ids: Vec<_> = if marker_ids.is_empty() {
                scene
                    .project
                    .highlights
                    .iter()
                    .take(LIMIT)
                    .map(|m| m.id.clone())
                    .collect()
            } else {
                marker_ids.iter().take(LIMIT).cloned().collect()
            };
            (dir.to_owned(), ids)
        };
        std::fs::create_dir_all(&dir).map_err(err)?;
        let dir = std::path::absolute(&dir).map_err(err)?;
        // Encode privately so an existing symlink cannot redirect FFmpeg's output.
        let staging = tempfile::tempdir_in(&dir).map_err(err)?;
        let mut result = DigestExportResult::default();
        for (index, id) in ids.into_iter().enumerate() {
            let safe: String = id
                .chars()
                .take(80)
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let stem = format!("highlight-{:02}-{safe}", index + 1);
            let export = self
                .export_highlight_clip_with_options(
                    staging.path().join(format!("{stem}.mp4")),
                    vertical,
                    Some(&id),
                    include_subtitles,
                )
                .and_then(|info| publish_digest_clip(info, &dir, &stem));
            match export {
                Ok(info) => result.exported.push(info),
                Err(reason) => result.failed.push(DigestExportFailure {
                    marker_id: id,
                    reason,
                }),
            }
        }
        Ok(result)
    }

    pub fn export_highlight_clip(
        &self,
        path: PathBuf,
        vertical: bool,
        marker_id: Option<&str>,
    ) -> StudioResult<ExportInfo> {
        self.export_highlight_clip_with_duration(path, vertical, marker_id, false, None)
    }

    pub fn export_highlight_clip_with_options(
        &self,
        path: PathBuf,
        vertical: bool,
        marker_id: Option<&str>,
        include_subtitles: bool,
    ) -> StudioResult<ExportInfo> {
        self.export_highlight_clip_with_duration(path, vertical, marker_id, include_subtitles, None)
    }

    pub fn export_highlight_clip_with_duration(
        &self,
        path: PathBuf,
        vertical: bool,
        marker_id: Option<&str>,
        include_subtitles: bool,
        duration_secs: Option<u32>,
    ) -> StudioResult<ExportInfo> {
        require_format(&path, RecordFormat::Mp4)?;
        let path = std::path::absolute(path).map_err(err)?;
        let _worker = lock(&self.worker);
        let (ring, config, cues) = {
            let scene = lock(&self.scene);
            let recording = &scene.output.recording;
            if recording
                .encoder
                .as_ref()
                .is_some_and(|e| e.targets_file(&path))
                || recording
                    .session
                    .as_ref()
                    .is_some_and(|s| s.targets_file(&path))
                || recording
                    .cleanup
                    .as_ref()
                    .is_some_and(|c| c.targets_file(&path))
            {
                return Err("The highlight path is already used by the active recording".into());
            }
            let ring = scene
                .output
                .highlight
                .as_ref()
                .filter(|ring| !ring.is_empty())
                .ok_or_else(|| "The highlight buffer has no captured frames".to_string())?;
            let ring = if let Some(id) = marker_id {
                let marker = scene
                    .project
                    .highlights
                    .iter()
                    .find(|marker| marker.id == id)
                    .ok_or_else(|| missing("highlight", id))?;
                let end =
                    scene.output.marks.get(id).ok_or_else(|| {
                        "The highlighted frames are no longer available".to_string()
                    })?;
                let frames = if marker.duration_ms == 0 {
                    ring.capacity_frames()
                } else {
                    ((u128::from(marker.duration_ms) * u128::from(ring.fps())).div_ceil(1000))
                        .min(ring.capacity_frames() as u128) as usize
                };
                ring.snapshot_ending_at(*end, frames)
            } else {
                ring.snapshot_last_seconds(duration_secs.unwrap_or_default())
            };
            let cues = if include_subtitles {
                clip_subtitle_cues(&ring, &scene.subtitle_history)
            } else {
                Vec::new()
            };
            (ring, scene.project.output.clone(), cues)
        };
        let orientation = if vertical {
            ClipOrientation::Portrait
        } else {
            ClipOrientation::Landscape
        };
        if include_subtitles {
            ring.export_mp4_with_subtitles(path, orientation, &config, &cues)
        } else {
            let config = FfmpegConfig::from_output_config(&config, "ffmpeg");
            ring.export_mp4(path, orientation, &config)
        }
        .map_err(err)
    }

    pub fn get_system_capabilities(&self) -> SystemCapabilities {
        self.capabilities_with_ffmpeg("ffmpeg")
    }

    fn capabilities_with_ffmpeg(&self, bin: &str) -> SystemCapabilities {
        let ffmpeg_available = tool_available(bin);
        let ffprobe_available = tool_available("ffprobe");
        let encoders_by_codec = flat_output::ffmpeg::detect_encoders_by_codec(bin);
        let available_encoders = encoders_by_codec["h264"].clone();
        let supported = output_available(ffmpeg_available, &available_encoders);
        let capture = lock(&self.scene).capture_status();
        let native_capture = self.native_capture_capability();
        SystemCapabilities {
            vst_host_available: self.plugin_host_available(),
            whip_available: lock(&self.whip_factory).is_some(),
            background_removal: Some(BackgroundRemovalCapability {
                backend: "builtin-heuristic".into(),
                model: false,
            }),
            available_encoders,
            encoders_by_codec,
            os: std::env::consts::OS,
            whisper_cli_available: crate::whisper::detect_whisper_cli().is_some(),
            ffmpeg_available,
            ffprobe_available,
            srt_available: ffmpeg_available && flat_output::ffmpeg::detect_srt_support(bin),
            recording_available: supported,
            streaming_available: supported,
            video_sources: self.video_specs(),
            audio_buses: ["monitor", "stream", "record"],
            capture,
            renderer: self.renderer_info(),
            game_capture_available: crate::game_capture::available(&native_capture),
            native_capture,
            native_audio: self.native_audio_capability(),
        }
    }

    pub fn run_preflight_check(&self, stream_url: Option<&str>) -> PreflightReport {
        let ffmpeg = tool_available("ffmpeg");
        let ffprobe = tool_available("ffprobe");
        let encoders = flat_output::ffmpeg::usable_encoders("ffmpeg");
        let srt_available = ffmpeg && flat_output::ffmpeg::detect_srt_support("ffmpeg");
        let scene = lock(&self.scene);
        evaluate_runtime_preflight(
            &scene.project,
            scene.selected_slide(),
            stream_url,
            ffmpeg,
            ffprobe,
            (srt_available, lock(&self.whip_factory).is_some()),
            &encoders,
        )
    }
}

impl Drop for StudioEngine {
    fn drop(&mut self) {
        self.shutdown_browser();
        self.stop_whisper_subtitles();
        let _ = self.stop_texture_share();
        let _ = self.stop_virtual_camera();
        let _ = self.stop_replay_buffer();
        let _ = self.stop_recording();
        let _ = self.stop_streaming();
        self.shutdown_plugins();
    }
}

const STOP_UNCONFIRMED: &str = "配信エンコーダーの停止を確認できませんでした。";

// The flag is false when a publisher of the target may still be running.
fn retire(mut target: Target) -> std::sync::mpsc::Receiver<(Target, bool)> {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let reaped = target.finish();
        let _ = tx.send((target, reaped));
    });
    rx
}

impl OutputPipeline {
    pub(crate) fn has_transient_session(&self) -> bool {
        std::iter::once(&self.streaming)
            .chain(&self.targets)
            .any(|target| {
                target.sink.secrets.first().is_some_and(|url| {
                    flat_core::has_srt_scheme(url) || flat_core::has_whip_scheme(url)
                })
            })
    }

    fn secrets(&self) -> Vec<String> {
        self.targets
            .iter()
            .chain([&self.streaming])
            .flat_map(|t| t.sink.candidates())
            .collect()
    }
    fn missed(&mut self, count: u64) {
        if self.recording.encoder.is_some() && self.recording.started.is_some() {
            self.recording.dropped = self.recording.dropped.saturating_add(count);
        }
        self.streaming.missed(count);
        for t in &mut self.targets {
            t.missed(count);
        }
    }
    pub(crate) fn reset_idle(&mut self) {
        let old = std::mem::take(self);
        self.recording.cleanup = old.recording.cleanup;
        self.retiring = old.retiring;
        self.unreaped = old.unreaped;
        for target in old.targets.into_iter().chain([old.streaming]) {
            if target.draining() {
                self.retiring.push(retire(target));
            }
        }
    }

    fn live_texture(&self) -> Option<&TextureRoute> {
        self.texture.as_ref().filter(|route| !route.finished())
    }

    pub(crate) fn texture_name(&self) -> Option<String> {
        self.live_texture().map(|route| route.name.clone())
    }

    pub(crate) fn recording_config(settings: &OutputConfig) -> StudioResult<FfmpegConfig> {
        let mut config = Self::config(&settings.effective_recording_config())?;
        config.legacy_webm_codec_fallback = false;
        flat_output::validate_codec_container_compatibility(
            config.record_format,
            config.video_codec,
            config.audio_codec,
        )
        .map_err(err)?;
        Ok(config)
    }

    pub(crate) fn config(config: &OutputConfig) -> StudioResult<FfmpegConfig> {
        // レンダラー(flat-render)と同じ上限。超える設定で開始すると最初のフレームで止まるので開始前に拒否する
        if !flat_core::canvas_size_supported(config.width, config.height) {
            return Err(format!(
                "output size {}x{} exceeds {}x{} (long side x short side)",
                config.width,
                config.height,
                flat_core::MAX_CANVAS_LONG_SIDE,
                flat_core::MAX_CANVAS_SHORT_SIDE
            ));
        }
        let config = FfmpegConfig::from_output_config(config, "ffmpeg");
        config.validate().map_err(err)?;
        Ok(config)
    }

    pub(crate) fn on_air_snapshot(&self) -> crate::updater::OnAirSnapshot {
        let live = self.stream_live();
        crate::updater::OnAirSnapshot {
            recording: self.recording.encoder.is_some(),
            replay: self.replay,
            virtual_camera: self.camera.is_some() || self.live_texture().is_some(),
            streaming: live && self.targets.is_empty(),
            multistream: live && !self.targets.is_empty(),
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.camera.is_some() || self.live_texture().is_some() || self.capturing()
    }

    pub(crate) fn capturing(&self) -> bool {
        self.replay || self.recording.encoder.is_some() || self.stream_live()
    }

    pub(crate) fn mark(&mut self, id: &str) {
        if let Some(ring) = self.highlight.as_ref().filter(|ring| !ring.is_empty()) {
            self.marks.insert(id.into(), ring.total_pushed());
        }
    }

    fn prepare_highlight(&mut self, config: &FfmpegConfig, seconds: u32) {
        let frames = seconds as usize * config.fps as usize;
        let audio_bytes_per_frame = config.sample_rate.div_ceil(config.fps) as usize
            * config.channels as usize
            * size_of::<f32>()
            * 3;
        // High-channel-count audio can exceed the usual budget on its own.
        // Reserve some space for video even for those formats.
        let video_budget = HIGHLIGHT_BYTES
            .saturating_sub(audio_bytes_per_frame * frames)
            .max(16 * 1024 * 1024);
        let max_pixels = video_budget / frames / 4;
        let pixel_scale =
            (max_pixels as f64 / (f64::from(config.width) * f64::from(config.height))).sqrt();
        let scale = pixel_scale
            .min(480.0 / f64::from(config.width.max(config.height)))
            .min(1.0);
        let even = |dimension| ((f64::from(dimension) * scale) as u32 & !1).max(2);
        let size = (even(config.width), even(config.height));
        if self.highlight_size == size
            && self.highlight.as_ref().is_some_and(|ring| {
                ring.capacity_frames() == frames
                    && ring.fps() == config.fps
                    && ring.sample_rate() == config.sample_rate
                    && ring.channels() == config.channels
            })
        {
            return;
        }
        self.highlight_size = size;
        self.highlight = Some(HighlightRingBuffer::new(
            seconds as f32,
            config.fps,
            config.sample_rate,
            config.channels,
        ));
        self.marks.clear();
    }

    fn stream_live(&self) -> bool {
        self.streaming.active() || self.targets.iter().any(Target::active)
    }
    fn send(&mut self, frame: Frame, audio: BusOutputs, tracks: &[Vec<f32>]) -> StudioResult<()> {
        let captured_at_ms = epoch_ms();
        let tracks: Vec<_> = tracks.iter().map(Vec::as_slice).collect();
        self.recording.write(&frame, &tracks);
        self.streaming.write(&frame, &audio.stream);
        if let Some(ring) = &mut self.highlight {
            let (width, height) = self.highlight_size;
            // Reuse the full-size buffer for sharing when replay is downscaled.
            let replay = if (frame.width, frame.height) != (width, height) {
                let resized = frame.cover_resize(width, height);
                if let Some(route) = &self.texture {
                    route.submit(frame);
                }
                resized
            } else {
                if let Some(route) = &self.texture {
                    route.submit(frame.clone());
                }
                frame
            };
            ring.push_captured_frame(replay, audio, captured_at_ms)
                .map_err(err)?;
        } else if let Some(route) = &self.texture {
            route.submit(frame);
        }
        Ok(())
    }
}

impl Sink {
    fn snapshot(&self) -> OutputStats {
        let mut stats = self.stats.clone();
        if stats.live {
            stats.elapsed_ms = (self.accumulated
                + self.started.map_or(Duration::ZERO, |t| t.elapsed()))
            .as_millis() as u64;
            Self::add_render_drops(&mut stats, self.dropped);
        }
        stats
    }

    fn add_render_drops(stats: &mut OutputStats, count: u64) {
        stats.dropped_frames = stats.dropped_frames.saturating_add(count);
        stats.render_dropped_frames = Some(
            stats
                .render_dropped_frames
                .unwrap_or_default()
                .saturating_add(count),
        );
    }

    fn freeze(&mut self) {
        self.stats = self.snapshot();
        self.stats.live = false;
        self.dropped = 0;
    }

    fn fail(&mut self, error: String) {
        self.interrupted = true;
        self.freeze();
        if let Some(encoder) = self.encoder.take() {
            // The worker lock serializes restart/stop; neither joins under scene.
            #[cfg(all(test, windows))]
            let before_reap = self.before_reap.take();
            let session = self.session.take();
            let targets = recording::CleanupTargets::new(&encoder, session.as_ref());
            let worker = thread::spawn(move || {
                #[cfg(all(test, windows))]
                if let Some(hook) = before_reap {
                    hook();
                }
                drop(encoder);
                if let Some(session) = session {
                    let _ = session.finish(None, &mut OutputStats::default());
                }
            });
            self.cleanup = Some(recording::Cleanup { worker, targets });
        }
        self.error_code = Some(Code::EncoderFailed);
        self.error = diagnostics::safe_error(&error, Code::EncoderFailed, &[]);
    }
}

impl StudioState {
    fn recording_stop_error(&self) -> String {
        let mut secrets = self.output.secrets();
        secrets.extend(self.project.output.rtmp_url.clone());
        self.output
            .recording
            .error
            .as_deref()
            .and_then(|msg| diagnostics::safe_display(msg, &secrets))
            .unwrap_or_default()
    }

    fn record_event(&self, state: &str, path: Option<&str>) {
        self.obs.hub.publish(
            64,
            "RecordStateChanged",
            &[path.unwrap_or_default()],
            || {
                serde_json::json!({"outputActive":state != "STOPPED",
                "outputState":format!("OBS_WEBSOCKET_OUTPUT_{state}"), "outputPath":path})
            },
        );
    }

    fn sync_output_flags(&mut self) {
        self.project.output.record_enabled = self.output.recording.encoder.is_some();
        let live = self.output.stream_live();
        if self.project.output.stream_enabled != live {
            self.project.output.stream_enabled = live;
            self.obs.hub.publish(64, "StreamStateChanged", &[], || {
                let state = if live { "STARTED" } else { "STOPPED" };
                serde_json::json!({"outputActive":live,"outputState":format!("OBS_WEBSOCKET_OUTPUT_{state}")})
            });
        }
    }

    pub(crate) fn render_program_dual(
        &mut self,
        landscape: Option<(u32, u32)>,
        portrait: Option<(u32, u32)>,
    ) -> StudioResult<(Option<Frame>, Option<Frame>)> {
        let mut render = |size| self.render_program(size).map(|(frame, _)| frame);
        Ok((
            landscape.map(&mut render).transpose()?,
            portrait.map(render).transpose()?,
        ))
    }
    fn output_tick(&mut self) {
        self.tick_with_fault(None)
    }
    fn tick_with_fault(&mut self, fault: Option<OutputTickFault>) {
        if !self.output.active() {
            return;
        }
        self.output.streaming.poll_retry();
        for target in &mut self.output.targets {
            target.poll_retry();
        }
        let config = &self.project.output;
        let size = (config.width, config.height);
        let samples = config.audio_sample_rate + self.output.audio_remainder;
        let frames = (samples / config.fps) as usize;
        self.output.audio_remainder = samples % config.fps;
        if let Err(error) = self.deliver_frames(size, frames, fault) {
            self.output.camera = None;
            self.fail_program(error.clone(), Code::OutputError);
            for target in &mut self.output.targets {
                if target.sink.live() || target.adjusting() {
                    target.terminal(error.clone(), Code::OutputError);
                }
            }
        }
        // Explicit stops detach before finalization and publish their own result.
        if self.project.output.record_enabled && self.output.recording.encoder.is_none() {
            self.record_event("STOPPED", None);
        }
        self.sync_output_flags();
    }
    fn fail_program(&mut self, error: String, code: Code) {
        if self.output.recording.encoder.is_some() {
            let rec = &mut self.output.recording;
            if code == Code::RenderFailed && rec.started.is_some() {
                rec.dropped = rec.dropped.saturating_add(1);
            }
            rec.fail(error.clone());
            rec.error_code = Some(code);
            rec.error = diagnostics::safe_error(&error, code, &[]);
        }
        if self.output.streaming.sink.live() || self.output.streaming.adjusting() {
            if code == Code::RenderFailed {
                self.output.streaming.missed(1);
            }
            self.output.streaming.terminal(error, code);
        }
        self.output.replay = false;
    }
    fn deliver_frames(
        &mut self,
        size: (u32, u32),
        frames: usize,
        fault: Option<OutputTickFault>,
    ) -> StudioResult<()> {
        if let Some(OutputTickFault::Mix { message }) = fault {
            return Err(message);
        }
        let program = self.output.replay
            || self.output.recording.encoder.is_some()
            || self.output.streaming.sink.live()
            || self.output.streaming.adjusting();
        let capture = self.output.capturing();
        let audio = if capture {
            Some(self.mix_tracks(frames, self.project.output.record_audio_tracks)?)
        } else {
            if self.whisper_tap.is_some() {
                self.mix(frames)?;
            }
            None
        };
        // Group consumers by snapshot dimensions. Render independently so an error
        // cannot prevent a different size from receiving this tick.
        let mut sizes = Vec::with_capacity(3);
        for target in &self.output.targets {
            if (target.sink.live() || target.adjusting()) && !sizes.contains(&target.size()) {
                sizes.push(target.size());
            }
        }
        if (program || self.output.camera.is_some() || self.output.texture.is_some())
            && !sizes.contains(&size)
        {
            sizes.push(size);
        }
        let mut program_frame = None;
        for dims in sizes {
            let result = if let Some(OutputTickFault::Render{message,..})=fault.as_ref().filter(|f|matches!(f,OutputTickFault::Render{width,height,..} if (*width,*height)==dims)){Err(message.clone())}else if dims.0 >= dims.1 {
                self.render_program_dual(Some(dims), None)
                    .map(|pair| pair.0)
            } else {
                self.render_program_dual(None, Some(dims))
                    .map(|pair| pair.1)
            };
            match result {
                Ok(Some(frame)) => {
                    if let Some((bus, _)) = &audio {
                        for target in &mut self.output.targets {
                            if (target.sink.live() || target.adjusting()) && target.size() == dims {
                                target.write(&frame, &bus.stream);
                            }
                        }
                    }
                    if dims == size {
                        if let Some(camera) = &mut self.output.camera {
                            if let Err(error) = camera.write_frame(&frame) {
                                eprintln!("Virtual camera stopped: {error}");
                                self.output.camera = None;
                            }
                        }
                        if program {
                            program_frame = Some(frame);
                        } else if let Some(route) = &self.output.texture {
                            route.submit(frame);
                        }
                    }
                }
                Ok(None) => unreachable!(),
                Err(error) => {
                    for target in &mut self.output.targets {
                        if (target.sink.live() || target.adjusting()) && target.size() == dims {
                            target.missed(1);
                            target.fail(error.clone());
                        }
                    }
                    if dims == size {
                        self.output.camera = None;
                        self.fail_program(error, Code::RenderFailed);
                    }
                }
            }
        }
        if let (Some(frame), Some((audio, tracks))) = (program_frame, audio) {
            let peak = self.project.auto_highlight.enabled.then(|| {
                if self.output.stream_live() {
                    flat_audio::peak_db(&audio.stream)
                } else if self.output.recording.encoder.is_none() {
                    flat_audio::peak_db(&audio.record)
                } else {
                    tracks
                        .iter()
                        .map(|pcm| flat_audio::peak_db(pcm))
                        .fold(flat_audio::SILENCE_DB, f32::max)
                }
            });
            if let Err(error) = self.output.send(frame, audio, &tracks) {
                self.fail_program(error, Code::OutputError);
            }
            if let Some(db) = peak {
                self.detect_highlight(db);
            }
        }
        Ok(())
    }
}

impl Worker {
    fn start(scene: Arc<Mutex<StudioState>>) -> StudioResult<Self> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let thread = thread::Builder::new()
            .name("flat-studio-output".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let started = Instant::now();
                    let interval = {
                        let mut scene = lock(&scene);
                        let interval =
                            Duration::from_secs_f64(1.0 / f64::from(scene.project.output.fps));
                        if scene
                            .output
                            .texture
                            .as_ref()
                            .is_some_and(TextureRoute::finished)
                        {
                            scene.output.texture = None;
                        }
                        if !scene.output.recording.manual_ticks {
                            scene.output_tick();
                        }
                        let missed = (started.elapsed().as_nanos() / interval.as_nanos()) as u64;
                        let output = &mut scene.output;
                        output.missed(missed);
                        if !output.active() {
                            stop.store(true, Ordering::Release);
                            break;
                        }
                        interval
                    };
                    thread::park_timeout(interval.saturating_sub(started.elapsed()));
                }
            })
            .map_err(err)?;
        Ok(Self { shutdown, thread })
    }

    fn stop(self) -> StudioResult<()> {
        self.shutdown.store(true, Ordering::Release);
        self.thread.thread().unpark();
        self.thread
            .join()
            .map_err(|_| "The output worker panicked".into())
    }
}

fn clip_subtitle_cues(
    ring: &HighlightRingBuffer,
    history: &VecDeque<SubtitleCue>,
) -> Vec<SubtitleCue> {
    let Some(captured) = ring.capture_timestamps_ms().collect::<Option<Vec<_>>>() else {
        return Vec::new();
    };
    let Some((&first, &last)) = captured.first().zip(captured.last()) else {
        return Vec::new();
    };
    let fps = u64::from(ring.fps());
    let frame_offset = |index: usize| (index as u64 * 1000 + fps / 2) / fps;
    let frame_ms = frame_offset(1).max(1);

    // Retiming is necessary when capture stalls or restarts. The exported video
    // packs frames at a fixed FPS, so time between widely spaced frames is dropped.
    let clip_offset = |relative: u64| {
        let at = first + relative;
        let next = captured.partition_point(|&timestamp| timestamp <= at);
        let index = next - 1;
        let start = captured[index];
        let span = captured.get(next).map_or(frame_ms, |&end| end - start);
        let span = if span > frame_ms * 2 { frame_ms } else { span };
        let offset = frame_offset(index);
        offset + (at - start).min(span) * (frame_offset(next) - offset) / span
    };
    let history: Vec<_> = history
        .iter()
        .take_while(|cue| cue.start_ms <= last)
        .cloned()
        .collect();
    slice_cues_for_window(&history, first, last.saturating_add(frame_ms))
        .into_iter()
        .filter_map(|mut cue| {
            cue.start_ms = clip_offset(cue.start_ms);
            cue.end_ms = clip_offset(cue.end_ms);
            (cue.end_ms > cue.start_ms).then_some(cue)
        })
        .collect()
}

fn require_format(path: &std::path::Path, format: RecordFormat) -> StudioResult<()> {
    let extension = format.extension();
    if path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
    {
        Ok(())
    } else {
        Err(format!("Select an output path ending in .{extension}"))
    }
}

fn output_available(ffmpeg: bool, encoders: &[VideoEncoderKind]) -> bool {
    flat_output::ffmpeg::win_plan::output_supported(std::env::consts::FAMILY)
        && ffmpeg
        && !encoders.is_empty()
}

fn tool_available(tool: &str) -> bool {
    let mut command = Command::new(tool);
    flat_core::probe::apply_no_window(&mut command);
    command
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod preflight_tests {
    use super::*;
    use flat_core::PresetKind;
    use PreflightSeverity::{Fail, Pass, Warn};
    use VideoEncoderKind::{Nvenc, X264};

    fn project() -> Project {
        let mut project = Project::from_preset(PresetKind::GameStream);
        project.output.rtmp_url = Some("rtmps://example.test/live".into());
        project
    }

    fn report(project: &Project, url: Option<&str>) -> PreflightReport {
        evaluate_preflight(
            project,
            project.slides.first(),
            url,
            true,
            true,
            true,
            &[Nvenc],
        )
    }

    #[test]
    fn preflight_srt_availability_matrix() {
        const SRT: &str = " SrT://relay:9000?passphrase=private-token ";
        const RTMP: &str = "rtmps://example.test/live";
        for (saved, url, enabled, ffmpeg, expected) in [
            (RTMP, None, false, true, false),
            (SRT, Some(RTMP), false, true, false),
            (SRT, Some(" "), false, true, true),
            (SRT, None, false, false, true),
            (RTMP, Some(SRT), false, true, true),
            (RTMP, Some("SRT://"), false, true, true),
            (RTMP, Some(RTMP), true, true, true),
            (SRT, None, true, true, true),
        ] {
            let mut p = project();
            p.output.rtmp_url = Some(saved.into());
            p.stream_targets.push(flat_core::StreamTarget {
                enabled,
                id: "private-target".into(),
                url_base: SRT.into(),
                ..Default::default()
            });
            let check = |available| {
                evaluate_preflight(&p, p.slides.first(), url, ffmpeg, true, available, &[Nvenc])
            };
            let baseline = check(true);
            assert!(baseline.checks.iter().all(|c| c.id != "srt_support"));
            let mut result = check(false);
            let wire = serde_json::to_string(&result).unwrap();
            assert!(!wire.contains("private-") && !wire.contains("relay"));
            if expected {
                assert_eq!(result.overall, Fail);
                let index = result
                    .checks
                    .iter()
                    .position(|c| c.id == "stream_url")
                    .unwrap();
                let item = result.checks.remove(index + 1);
                assert_eq!(item.id, "srt_support");
                assert_eq!(item.severity, Fail);
                assert_eq!(item.detail, "この FFmpeg は SRT 出力に対応していません。");
            } else {
                assert_eq!(result.overall, baseline.overall);
            }
            assert_eq!(
                result.fail_count,
                baseline.fail_count + usize::from(expected)
            );
            assert_eq!(result.pass_count, baseline.pass_count);
            assert_eq!(result.warn_count, baseline.warn_count);
            assert_eq!(
                serde_json::to_value(result.checks).unwrap(),
                serde_json::to_value(baseline.checks).unwrap()
            );
        }
    }

    fn severity(report: &PreflightReport, id: &str) -> PreflightSeverity {
        report
            .checks
            .iter()
            .find(|check| check.id == id)
            .unwrap()
            .severity
    }

    fn optimization_specs(cpu_cores: usize, total_memory_mb: u64, hw: bool) -> PcSpecs {
        PcSpecs {
            os: "linux".into(),
            cpu_cores,
            total_memory_mb,
            ffmpeg_available: true,
            ffprobe_available: true,
            available_encoders: vec!["libx264".into()],
            hardware_encoder: hw.then(|| "h264_nvenc".into()),
            tier: PcPerformanceTier::Light,
        }
    }

    #[test]
    fn performance_tiers_use_usable_memory_thresholds() {
        use PcPerformanceTier::*;

        for (cores, mb, hw, expected) in [
            (8, 15_900, true, Ultra),
            (6, 7_700, true, High),
            (4, 7_700, false, Standard),
            (8, 15_000, true, Ultra),
            (8, 14_999, true, High),
            (12, 15_000, false, High),
            (12, 14_999, false, Standard),
            (6, 7_000, true, High),
            (6, 6_999, true, Standard),
            (4, 7_000, false, Standard),
            (4, 6_999, false, Light),
        ] {
            let specs = optimization_specs(cores, mb, hw);
            assert_eq!(
                evaluate_pc_tier(&specs),
                expected,
                "{cores} cores, {mb} MB, HW encoder: {hw}"
            );
        }
    }

    #[test]
    fn windows_memory_status_matches_win32_layout() {
        assert_eq!(std::mem::size_of::<MemoryStatusEx>(), 64);
        assert_eq!(std::mem::align_of::<MemoryStatusEx>(), 8);
        assert_eq!(std::mem::offset_of!(MemoryStatusEx, ull_total_phys), 8);
        assert_eq!(MemoryStatusEx::new().dw_length, 64);
    }

    #[test]
    fn windows_memory_status_converts_successful_nonzero_byte_counts() {
        let mut status = MemoryStatusEx::new();
        assert_eq!(status.total_memory_mb(1), None);

        status.ull_total_phys = 15_900 * 1024 * 1024 + 1023;
        assert_eq!(status.total_memory_mb(0), None);
        assert_eq!(status.total_memory_mb(1), Some(15_900));
    }

    #[cfg(windows)]
    #[test]
    fn windows_memory_probe_reports_physical_memory() {
        assert!(memory_mb().is_some_and(|mb| mb > 0));
    }

    #[test]
    fn optimization_profiles() {
        use OptimizeGoal::*;
        use PcPerformanceTier::*;
        let current = OutputConfig {
            record_format: RecordFormat::Mkv,
            record_audio_tracks: 5,
            replay_buffer_seconds: 90,
            ..OutputConfig::default()
        };
        for (cores, gb, hw, tier, auto) in [
            (8, 16, true, Ultra, (2560, 60, 16000, "high_quality")),
            (6, 8, true, High, (1920, 60, 8000, "balanced_stream")),
            (12, 16, false, High, (1920, 60, 8000, "balanced_stream")),
            (4, 8, false, Standard, (1920, 30, 6000, "veryfast")),
            (2, 4, true, Standard, (1920, 60, 6000, "veryfast")),
            (3, 8, false, Light, (1280, 30, 3000, "low_latency")),
        ] {
            let specs = PcSpecs {
                tier,
                ..optimization_specs(cores, gb * 1024, hw)
            };
            assert_eq!(evaluate_pc_tier(&specs), tier);
            for goal in [Auto, Game, Talk, Presentation, Quality2k, Quality4k] {
                let result = recommend_output_config(&specs, &current, goal);
                let out = &result.recommended;
                assert_eq!(
                    (
                        out.record_format,
                        out.record_audio_tracks,
                        out.replay_buffer_seconds
                    ),
                    (RecordFormat::Mkv, 5, 90)
                );
                let profile = (
                    out.width,
                    out.fps,
                    out.video_bitrate_kbps,
                    out.encoder_preset.as_str(),
                );
                match goal {
                    Auto => assert_eq!(profile, auto),
                    Game => assert_eq!(out.fps, 60),
                    Talk => assert_eq!(out.fps, 30),
                    Presentation => {
                        assert!(matches!(profile.3, "balanced_stream" | "high_quality"))
                    }
                    Quality2k if tier == High => assert_eq!(profile, (2560, 60, 14000, "fast")),
                    Quality2k => assert_eq!(out.height, 1440),
                    Quality4k if tier == Ultra => {
                        assert_eq!(profile, (3840, 60, 35000, "high_quality"))
                    }
                    Quality4k => {
                        assert_eq!(out.height, 2160);
                        if tier == High {
                            assert_eq!(profile, (3840, 30, 22000, "fast"));
                        }
                        assert!(!result.warnings.is_empty());
                    }
                }
            }
        }
        assert_eq!(serde_json::to_value(Quality4k).unwrap(), "quality_4k");
        assert_eq!(serde_json::to_value(Quality2k).unwrap(), "quality_2k");
    }

    #[test]
    fn high_resolution_warnings() {
        let mut p = project();
        for (w, h, min) in [(2560, 1440, 8000), (2160, 3840, 15000)] {
            p.output.width = w;
            p.output.height = h;
            p.output.video_bitrate_kbps = min - 1;
            let low = report(&p, None);
            assert_eq!(severity(&low, "bitrate_fps"), Warn);
            assert!(low
                .checks
                .last()
                .unwrap()
                .hint
                .as_ref()
                .unwrap()
                .contains(&min.to_string()));
            p.output.video_bitrate_kbps = min;
            assert_eq!(severity(&report(&p, None), "bitrate_fps"), Pass);
        }
        let cpu = evaluate_preflight(&p, p.slides.first(), None, true, true, true, &[X264]);
        assert_eq!(severity(&cpu, "bitrate_fps"), Warn);
        assert!(cpu
            .checks
            .last()
            .unwrap()
            .hint
            .as_ref()
            .unwrap()
            .contains("CPU"));
    }

    #[test]
    fn preflight_all_pass_and_camel_case_wire_contract() {
        let report = report(&project(), Some("  "));
        assert_eq!(report.overall, Pass);
        assert_eq!(
            (report.pass_count, report.warn_count, report.fail_count),
            (6, 0, 0)
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["overall"], "pass");
        assert_eq!(json["passCount"], 6);
        assert_eq!(
            serde_json::from_value::<PreflightReport>(json).unwrap(),
            report
        );
    }

    #[test]
    fn preflight_tool_and_encoder_availability() {
        let project = project();
        for (ffmpeg, ffprobe, encoders, tool, encoder, overall) in [
            (false, true, &[][..], Fail, Fail, Fail),
            (true, true, &[][..], Pass, Fail, Fail),
            (true, false, &[Nvenc][..], Warn, Pass, Warn),
            (true, true, &[X264][..], Pass, Warn, Warn),
            (true, true, &[Nvenc, X264][..], Pass, Pass, Pass),
        ] {
            let report = evaluate_preflight(
                &project,
                project.slides.first(),
                None,
                ffmpeg,
                ffprobe,
                true,
                encoders,
            );
            assert_eq!(severity(&report, "ffmpeg"), tool);
            assert_eq!(severity(&report, "encoder"), encoder);
            assert_eq!(report.overall, overall);
        }
    }

    #[test]
    fn preflight_url_override_protocol_and_secret_redaction() {
        let mut project = project();
        for (url, expected) in [
            ("https://example.test/live/very-secret", Fail),
            ("rtmp://example.test:very-secret/live", Fail),
            (
                "rtmps://example.test/live/very-secret?token=private-query",
                Pass,
            ),
            ("rtmp://example.test/live/very-secret", Warn),
            ("SRT://[::1]:9000?passphrase=very-secret", Pass),
        ] {
            let report = report(&project, Some(url));
            assert_eq!(severity(&report, "stream_url"), expected);
            assert_eq!(report.overall, expected);
            let json = serde_json::to_string(&report).unwrap();
            assert!(!json.contains("very-secret"));
            assert!(!json.contains("private-query"));
        }
        project.output.rtmp_url = Some("rtmp://example.test/live/saved-secret".into());
        let saved = report(&project, None);
        assert_eq!(severity(&saved, "stream_url"), Warn);
        assert!(!serde_json::to_string(&saved)
            .unwrap()
            .contains("saved-secret"));
        project.output.rtmp_url = None;
        assert_eq!(severity(&report(&project, Some("")), "stream_url"), Warn);
    }

    #[test]
    fn preflight_warns_for_inactive_audio_and_empty_or_hidden_scene() {
        let mut project = project();
        for channel in &mut project.audio_sources {
            channel.muted = true;
        }
        for layer in &mut project.slides[0].layers {
            layer.transform.visible = false;
        }
        let result = report(&project, None);
        assert_eq!(severity(&result, "audio_stream_bus"), Warn);
        assert_eq!(severity(&result, "active_scene"), Warn);
        assert_eq!((result.overall, result.warn_count), (Warn, 2));
        let result = evaluate_preflight(&project, None, None, true, true, true, &[Nvenc]);
        assert_eq!(severity(&result, "active_scene"), Warn);
    }

    #[test]
    fn preflight_checks_bitrate_and_fps_boundaries() {
        let mut project = project();
        for (fps, bitrate, expected) in [
            (0, 500, Warn),
            (1, 500, Pass),
            (120, 500, Pass),
            (121, 500, Warn),
            (60, 499, Warn),
        ] {
            project.output.fps = fps;
            project.output.video_bitrate_kbps = bitrate;
            let result = report(&project, None);
            assert_eq!(severity(&result, "bitrate_fps"), expected);
            assert_eq!(result.overall, expected);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use flat_capture::texture_share::{
        MemoryTextureHub, TexturePublisher, TextureReceiver, TextureSenderInfo, TextureShareError,
        TextureShareKind, TextureShareProbe,
    };
    use flat_core::HighlightMarker;
    use std::sync::mpsc;

    struct SlowBackend {
        hub: MemoryTextureHub,
        started: mpsc::Sender<u8>,
    }

    struct SlowPublisher(Box<dyn TexturePublisher>, mpsc::Sender<u8>);

    impl TexturePublisher for SlowPublisher {
        fn publish(&mut self, rgba: &[u8], w: u32, h: u32) -> Result<(), TextureShareError> {
            let _ = self.1.send(rgba[0]);
            thread::sleep(Duration::from_millis(60));
            self.0.publish(rgba, w, h)
        }
    }

    impl TextureShareBackend for SlowBackend {
        fn kind(&self) -> TextureShareKind {
            self.hub.kind()
        }

        fn probe(&self) -> TextureShareProbe {
            self.hub.probe()
        }

        fn senders(&self) -> Result<Vec<TextureSenderInfo>, TextureShareError> {
            self.hub.senders()
        }

        fn open_receiver(&self, name: &str) -> Result<Box<dyn TextureReceiver>, TextureShareError> {
            self.hub.open_receiver(name)
        }

        fn open_publisher(
            &self,
            name: &str,
            width: u32,
            height: u32,
        ) -> Result<Box<dyn TexturePublisher>, TextureShareError> {
            Ok(Box::new(SlowPublisher(
                self.hub.open_publisher(name, width, height)?,
                self.started.clone(),
            )))
        }
    }

    #[test]
    fn slow_texture_share_publish_does_not_stall_output_worker() {
        let engine = StudioEngine::new();
        let hub = MemoryTextureHub::new();
        let (started, received) = mpsc::channel();
        let backend = SlowBackend {
            hub: hub.clone(),
            started,
        };
        {
            let mut scene = lock(&engine.scene);
            scene.project.output.width = 16;
            scene.project.output.height = 16;
        }
        engine
            .start_texture_share_with(Arc::new(backend), None)
            .unwrap();
        let mut reader = hub.open_receiver(DEFAULT_NAME).unwrap();
        {
            // Keep automatic ticks out of this controlled burst of program frames.
            let mut scene = lock(&engine.scene);
            let mut send = |value| {
                scene
                    .output
                    .send(
                        Frame::filled(16, 16, [value, 0, 0, 255]),
                        BusOutputs::default(),
                        &[],
                    )
                    .unwrap();
            };
            let wait = Duration::from_secs(5);
            send(1);
            while received.recv_timeout(wait).unwrap() != 1 {}
            let start = Instant::now();
            for value in 2..=100 {
                send(value);
            }
            assert!(start.elapsed() < Duration::from_millis(60));
            assert_eq!(received.recv_timeout(wait).unwrap(), 100);
            let mut latest = 0;
            while latest != 100 {
                assert!(reader
                    .receive(wait, &mut |view| latest = view.data[0])
                    .unwrap());
            }
        }
        engine.stop_texture_share().unwrap();
        assert_eq!(hub.publisher_count(), 0);
    }

    #[test]
    fn failed_texture_share_is_not_live_and_can_restart_immediately() {
        let engine = StudioEngine::new();
        let hub = Arc::new(MemoryTextureHub::new());
        {
            let mut scene = lock(&engine.scene);
            scene.project.output.width = 16;
            scene.project.output.height = 16;
            scene.project.output.fps = 1;
        }
        engine.start_texture_share_with(hub.clone(), None).unwrap();
        assert_eq!(hub.publisher_count(), 1);
        // Let the worker complete its first tick before forcing a failed publish.
        let mut reader = hub.open_receiver(DEFAULT_NAME).unwrap();
        assert!(reader.receive(Duration::from_secs(5), &mut |_| {}).unwrap());
        hub.set_available(false);
        {
            // Keep the worker from reaping the route while the sender exits.
            let scene = lock(&engine.scene);
            let route = scene.output.texture.as_ref().unwrap();
            route.submit(Frame::filled(16, 16, [0, 0, 0, 255]));
            let deadline = Instant::now() + Duration::from_secs(5);
            while !route.finished() {
                assert!(Instant::now() < deadline, "texture sender did not exit");
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(hub.publisher_count(), 0);
        }
        let stats = engine.get_output_stats();
        assert!(!stats.texture_share_live);
        assert!(stats.texture_share_name.is_none());
        assert!(!engine.on_air_snapshot().virtual_camera);
        assert!(!lock(&engine.scene).output.active());

        hub.set_available(true);
        engine.start_texture_share_with(hub.clone(), None).unwrap();
        assert_eq!(hub.publisher_count(), 1);
        assert!(engine.get_output_stats().texture_share_live);
        engine.stop_texture_share().unwrap();
    }

    #[test]
    fn start_texture_share_starts_output_privacy_monitor() {
        let engine = StudioEngine::new();
        let mut project = engine.get_project();
        project.privacy_guard.enabled = true;
        engine
            .import_project_json(&project.to_json().unwrap())
            .unwrap();
        assert!(!lock(&engine.os_monitor).status().running);
        engine
            .start_texture_share_with(Arc::new(MemoryTextureHub::new()), None)
            .unwrap();
        assert!(lock(&engine.os_monitor).status().running);
        engine.stop_texture_share().unwrap();
    }

    #[test]
    fn retimes_subtitles_across_a_capture_gap() {
        let mut ring = HighlightRingBuffer::new(1.0, 10, 48_000, 2);
        for at in [1000, 1100, 5000, 5100] {
            ring.push_captured_frame(
                Frame::filled(16, 16, [0, 0, 0, 255]),
                BusOutputs::default(),
                at,
            )
            .unwrap();
        }
        let cue = |start_ms, end_ms, text: &str| SubtitleCue {
            start_ms,
            end_ms,
            text: text.into(),
        };
        let history = VecDeque::from([
            cue(1050, 1150, "before the gap"),
            cue(1210, 4500, "in the gap"),
            cue(4900, 5050, "after the gap"),
            cue(5150, 6000, "after the final frame"),
        ]);
        assert_eq!(
            clip_subtitle_cues(&ring, &history),
            [
                cue(50, 150, "before the gap"),
                cue(200, 250, "after the gap")
            ]
        );
    }

    #[test]
    fn only_a_program_switch_boosts_composite_detection_in_studio_mode() {
        let engine = StudioEngine::new();
        let mut project = engine.get_project();
        project.slides = vec![Slide::new("a", "A"), Slide::new("b", "B")];
        project.auto_highlight.enabled = true;
        engine
            .import_project_json(&project.to_json().unwrap())
            .unwrap();
        engine.set_studio_mode(true);
        engine.select_slide("b").unwrap();
        for _ in 0..8 {
            engine.simulate_comment();
        }
        lock(&engine.scene).detect_highlight(-7.5);
        assert!(engine.get_project().highlights.is_empty());
        engine.transition_to_program(None, None);
        lock(&engine.scene).detect_highlight(-7.5);
        let markers = engine.get_project().highlights;
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].label, "盛り上がり（複合検知）");
    }

    #[test]
    fn digest_exports_available_markers_and_confines_paths() {
        let engine = StudioEngine::new();
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("clips");
        engine
            .update_output_config(OutputConfig {
                width: 160,
                height: 90,
                fps: 10,
                encoder: VideoEncoderKind::X264,
                record_path: output.join("recording.mp4").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .unwrap();
        assert!(engine
            .export_highlight_digest(&output, true, &[], false)
            .unwrap_err()
            .contains("マーカー"));
        let mut ring = HighlightRingBuffer::new(1.0, 10, 48_000, 2);
        for at in [100, 200, 300] {
            let audio = BusOutputs {
                record: vec![0.0; 9600],
                ..Default::default()
            };
            ring.push_captured_frame(Frame::filled(160, 90, [0, 0, 0, 255]), audio, at)
                .unwrap();
        }
        lock(&engine.scene).output.highlight = Some(ring);
        let ids = [
            "../危険\\a".to_owned(),
            "missing".to_owned(),
            "ok".to_owned(),
        ];
        for id in [&ids[0], &ids[2]] {
            engine
                .add_highlight_marker(HighlightMarker {
                    id: id.clone(),
                    ..Default::default()
                })
                .unwrap();
        }
        let result = engine
            .export_highlight_digest(Path::new(""), true, &ids, false)
            .unwrap();
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].marker_id, "missing");
        assert!(!result.failed[0].reason.is_empty());
        assert_eq!(result.exported.len(), 2);
        for info in &result.exported {
            assert!(info.path.is_file());
            assert_eq!(info.path.parent(), Some(output.as_path()));
            let name = info.path.file_name().unwrap().to_str().unwrap();
            assert!(name.is_ascii() && !name.contains("..") && !name.contains('\\'));
        }
        assert!(result.exported[1].path.ends_with("highlight-03-ok.mp4"));
        lock(&engine.scene).subtitle_history.push_back(SubtitleCue {
            start_ms: 100,
            end_ms: 300,
            text: "Digest".into(),
        });
        let all = engine
            .export_highlight_digest(&output, false, &[], true)
            .unwrap();
        assert_eq!(all.exported.len(), 2);
        for info in &all.exported {
            let srt = info.path.with_extension("srt");
            assert_eq!(info.subtitle_path.as_deref(), srt.to_str());
            assert!(srt.is_file());
        }
        assert_ne!(all.exported[0].path, result.exported[0].path);
        assert!(result.exported[0].path.is_file());
        assert!(all.failed.is_empty());
    }

    #[test]
    fn exports_latest_seconds_unless_a_marker_sets_the_window() {
        let engine = StudioEngine::new();
        let dir = tempfile::tempdir().unwrap();
        engine
            .update_output_config(OutputConfig {
                width: 160,
                height: 90,
                fps: 10,
                encoder: VideoEncoderKind::X264,
                ..Default::default()
            })
            .unwrap();
        let mut ring = HighlightRingBuffer::new(2.0, 10, 48_000, 2);
        for _ in 0..15 {
            ring.push_frame(Frame::filled(160, 90, [0, 0, 0, 255]))
                .unwrap();
        }
        lock(&engine.scene).output.highlight = Some(ring);
        engine
            .add_highlight_marker(HighlightMarker {
                id: "mark".into(),
                duration_ms: 400,
                ..Default::default()
            })
            .unwrap();
        for (name, marker, seconds, frames) in [
            ("short", None, 1, 10),
            ("full", None, 0, 15),
            ("marked", Some("mark"), 1, 4),
        ] {
            let info = engine
                .export_highlight_clip_with_duration(
                    dir.path().join(format!("{name}.mp4")),
                    true,
                    marker,
                    false,
                    Some(seconds),
                )
                .unwrap();
            assert_eq!(info.frame_count, frames);
            assert_eq!(info.duration_ms, frames as u64 * 100);
        }
    }

    #[test]
    fn exports_subtitles_for_the_marked_frames_only_when_requested() {
        use flat_core::SubtitleEntry;

        let engine = StudioEngine::new();
        let dir = tempfile::tempdir().unwrap();
        let config = OutputConfig {
            width: 160,
            height: 90,
            fps: 10,
            encoder: VideoEncoderKind::X264,
            ..Default::default()
        };
        engine.update_output_config(config.clone()).unwrap();
        {
            let mut scene = lock(&engine.scene);
            let mut ring = HighlightRingBuffer::new(1.0, 10, 48_000, 2);
            let entry = |id: &str, text: &str| SubtitleEntry {
                id: id.into(),
                text: text.into(),
                ..Default::default()
            };
            scene.push_subtitle(entry("old", "範囲外"), 5_000);
            scene.push_subtitle(entry("first", "最初の字幕 Hello"), 9_800);
            scene.push_subtitle(entry("second", "次の字幕"), 10_200);
            for at in (10_000..10_500).step_by(100) {
                let audio = BusOutputs {
                    record: vec![0.0; 9600],
                    ..Default::default()
                };
                ring.push_captured_frame(Frame::filled(160, 90, [0, 0, 0, 255]), audio, at)
                    .unwrap();
            }
            assert_eq!(
                clip_subtitle_cues(&ring, &scene.subtitle_history),
                [
                    SubtitleCue {
                        start_ms: 0,
                        end_ms: 200,
                        text: "最初の字幕 Hello".into()
                    },
                    SubtitleCue {
                        start_ms: 200,
                        end_ms: 500,
                        text: "次の字幕".into()
                    },
                ]
            );
            scene.output.highlight = Some(ring);
        }
        engine
            .add_highlight_marker(HighlightMarker {
                id: "mark".into(),
                duration_ms: 400,
                ..Default::default()
            })
            .unwrap();
        {
            let mut scene = lock(&engine.scene);
            scene.push_subtitle(
                SubtitleEntry {
                    id: "later".into(),
                    text: "マーカーの後".into(),
                    ..Default::default()
                },
                10_500,
            );
            let ring = scene.output.highlight.as_mut().unwrap();
            let audio = BusOutputs {
                record: vec![0.0; 9600],
                ..Default::default()
            };
            ring.push_captured_frame(Frame::filled(160, 90, [0, 0, 0, 255]), audio, 10_500)
                .unwrap();
        }

        let plain = dir.path().join("plain.mp4");
        let info = engine
            .export_highlight_clip(plain.clone(), true, Some("mark"))
            .unwrap();
        assert_eq!(info.subtitle_count, 0);
        assert_eq!(info.subtitle_path, None);
        assert!(!plain.with_extension("srt").exists());

        let path = dir.path().join(r"ショート:it's [a,b];a.mp4");
        let info = engine
            .export_highlight_clip_with_options(path.clone(), true, Some("mark"), true)
            .unwrap();
        assert_eq!((info.width, info.height), (90, 160));
        assert_eq!(info.duration_ms, 400);
        assert_eq!(info.subtitle_count, 2);
        assert_eq!(
            std::fs::read_to_string(info.subtitle_path.unwrap()).unwrap(),
            "1\n00:00:00,000 --> 00:00:00,100\n最初の字幕 Hello\n\n2\n00:00:00,100 --> 00:00:00,400\n次の字幕\n\n"
        );
        assert!(path.is_file());
        let filters = Command::new("ffmpeg")
            .args(["-hide_banner", "-filters"])
            .output()
            .unwrap();
        if String::from_utf8_lossy(&filters.stdout).contains(" subtitles ") {
            // The source is black. A decoded bright pixel proves the filter ran
            // and its quoted path worked, even though sidecar-only fallback also succeeds.
            let frame = Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(path)
                .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
                .output()
                .unwrap();
            assert!(
                frame.status.success(),
                "{}",
                String::from_utf8_lossy(&frame.stderr)
            );
            assert!(frame.stdout.iter().any(|&pixel| pixel > 180));
        }
    }

    #[cfg(unix)]
    #[test]
    fn standalone_replay_and_pause_are_independent() {
        let engine = StudioEngine::new();
        let dir = tempfile::tempdir().unwrap();
        engine
            .update_output_config(OutputConfig {
                width: 160,
                height: 90,
                fps: 10,
                encoder: VideoEncoderKind::X264,
                replay_buffer_seconds: 5,
                record_format: RecordFormat::Mkv,
                ..Default::default()
            })
            .unwrap();
        engine.start_replay_buffer().unwrap();
        lock(&engine.scene).output_tick();
        assert!(engine.get_output_stats().replay_buffer_active);
        assert_eq!(
            lock(&engine.scene)
                .output
                .highlight
                .as_ref()
                .unwrap()
                .capacity_frames(),
            50
        );
        engine
            .export_highlight_clip(dir.path().join("clip.mp4"), false, None)
            .unwrap();
        assert!(engine
            .start_recording(Some(dir.path().join("wrong.mp4")))
            .is_err());
        engine
            .start_recording(Some(dir.path().join("test.mkv")))
            .unwrap();
        engine.pause_recording().unwrap();
        let paused = engine.get_output_stats();
        assert!(paused.recording_paused);
        thread::sleep(Duration::from_millis(10));
        lock(&engine.scene).output_tick();
        assert_eq!(paused.recording, engine.get_output_stats().recording);
        engine.resume_recording().unwrap();
        lock(&engine.scene).output_tick();
        assert!(engine.stop_recording().unwrap().video_frames > paused.recording.video_frames);
        assert!(engine.get_output_stats().replay_buffer_active);
        engine.stop_replay_buffer().unwrap();
        assert!(lock(&engine.worker).is_none());
    }

    #[test]
    fn virtual_camera_failure_leaves_studio_idle() {
        let engine = StudioEngine::new();
        assert!(engine
            .start_virtual_camera(Some("/dev/video0/../null".into()))
            .is_err());
        let status = engine.get_output_stats();
        assert!(!status.virtual_camera_live);
        assert!(status.virtual_camera_device.is_none());
        assert!(lock(&engine.worker).is_none());
        engine.stop_virtual_camera().unwrap();
    }

    #[test]
    fn output_size_limit_matches_renderer() {
        let with_size = |width: u32, height: u32| OutputConfig {
            width,
            height,
            ..OutputConfig::default()
        };
        // 8K を超える設定は開始前に拒否する(向きは問わない)
        for (w, h) in [
            (8192, 4320),
            (4320, 8192),
            (7682, 2),
            (2, 7682),
            (4322, 4322),
        ] {
            assert!(OutputPipeline::config(&with_size(w, h)).is_err(), "{w}x{h}");
            assert!(!flat_render::canvas_size_supported(w, h), "{w}x{h}");
        }
        // 上限ちょうどは通り、レンダラーも同じサイズを描ける
        for (w, h) in [(7680, 4320), (4320, 7680)] {
            let config = OutputPipeline::config(&with_size(w, h)).unwrap();
            assert_eq!((config.width, config.height), (w, h));
            assert!(flat_render::canvas_size_supported(w, h), "{w}x{h}");
        }
        // sanitize 済みの設定は必ず開始できる大きさになる
        let mut config = with_size(8192, 4320);
        config.sanitize();
        assert_eq!((config.width, config.height), (7680, 4320));
        assert!(OutputPipeline::config(&config).is_ok());
    }

    #[test]
    fn default_1080p60_highlight_exports_full_fifteen_second_marker() {
        let engine = StudioEngine::new();
        let config = OutputPipeline::config(&OutputConfig::default()).unwrap();
        assert_eq!((config.width, config.height, config.fps), (1920, 1080, 60));
        let audio_samples = (config.sample_rate / config.fps) as usize * config.channels as usize;
        let sound = vec![0.0; audio_samples];
        let audio = BusOutputs {
            monitor: sound.clone(),
            stream: sound.clone(),
            record: sound,
        };
        let fill = [22, 40, 78, 255];
        {
            let mut scene = lock(&engine.scene);
            let output = &mut scene.output;
            output.prepare_highlight(&config, 15);
            let full_size = Frame::filled(config.width, config.height, fill);
            output.send(full_size, audio.clone(), &[]).unwrap();
            let (width, height) = output.highlight_size;
            assert_eq!(
                output.highlight.as_ref().unwrap().expected_size(),
                Some((width, height))
            );
            let buffered = Frame::filled(width, height, fill);
            for _ in 0..15 * config.fps {
                output.send(buffered.clone(), audio.clone(), &[]).unwrap();
            }
            let ring = output.highlight.as_ref().unwrap();
            assert_eq!(ring.len(), 900);
            assert_eq!(ring.expected_size(), Some((width, height)));
            assert!(
                ring.bus_entries()
                    .map(|(frame, audio)| {
                        frame.data.len()
                            + size_of::<f32>()
                                * (audio.monitor.len() + audio.stream.len() + audio.record.len())
                    })
                    .sum::<usize>()
                    <= HIGHLIGHT_BYTES
            );
        }
        let marker = engine
            .add_highlight_marker(HighlightMarker {
                id: "play".into(),
                duration_ms: 15_000,
                ..HighlightMarker::default()
            })
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("highlight.mp4");
        let info = engine
            .export_highlight_clip(path.clone(), false, Some(&marker.id))
            .unwrap();
        assert_eq!(info.frame_count, 900);
        assert_eq!(info.duration_ms, 15_000);

        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=duration,nb_frames",
                "-of",
                "default=nw=1",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let video = String::from_utf8(probe.stdout).unwrap();
        assert!(
            video.lines().any(|line| line == "duration=15.000000"),
            "{video}"
        );
        assert!(video.lines().any(|line| line == "nb_frames=900"), "{video}");
    }

    #[test]
    fn highlight_export_rejects_hard_link_to_active_recording() {
        let engine = StudioEngine::new();
        let dir = tempfile::tempdir().unwrap();
        let recording = dir.path().join("recording.mp4");
        let alias = dir.path().join("alias.mp4");
        std::fs::write(&recording, b"recording data").unwrap();
        std::fs::hard_link(&recording, &alias).unwrap();
        assert_ne!(
            recording.canonicalize().unwrap(),
            alias.canonicalize().unwrap()
        );

        // Keep the encoder waiting for input so the file contents stay stable.
        let encoder = FfmpegOutput::record_mp4(FfmpegConfig::new(160, 90, 10), &recording).unwrap();
        lock(&engine.scene).output.recording.encoder = Some(encoder);
        let export = engine.export_highlight_clip(alias, false, None);
        drop(lock(&engine.scene).output.recording.encoder.take());
        assert_eq!(
            export.unwrap_err(),
            "The highlight path is already used by the active recording"
        );
        assert_eq!(std::fs::read(recording).unwrap(), b"recording data");
    }

    #[test]
    fn highlight_export_rejects_renamed_active_recording() {
        let engine = StudioEngine::new();
        let dir = tempfile::tempdir().unwrap();
        let recording = dir.path().join("a.mp4");
        let renamed = dir.path().join("b.mp4");
        std::fs::write(&recording, b"recording data").unwrap();

        // Keep the encoder waiting for input so the file contents stay stable.
        let encoder = FfmpegOutput::record_mp4(FfmpegConfig::new(160, 90, 10), &recording).unwrap();
        std::fs::rename(&recording, &renamed).unwrap();
        lock(&engine.scene).output.recording.encoder = Some(encoder);
        let export = engine.export_highlight_clip(renamed.clone(), false, None);
        drop(lock(&engine.scene).output.recording.encoder.take());
        assert_eq!(
            export.unwrap_err(),
            "The highlight path is already used by the active recording"
        );
        assert_eq!(std::fs::read(renamed).unwrap(), b"recording data");
    }

    #[test]
    fn render_program_dual_matches_render_dual_dimensions() {
        use flat_render::{Renderer, SoftwareRenderer};

        let engine = StudioEngine::new();
        let mut scene = lock(&engine.scene);
        let canvas = &mut scene.project.dual_canvas;
        canvas.landscape.width = 320;
        canvas.landscape.height = 180;
        canvas.portrait.width = 144;
        canvas.portrait.height = 256;
        let landscape_size = Some((canvas.landscape.width, canvas.landscape.height));
        let portrait_size = Some((canvas.portrait.width, canvas.portrait.height));
        let dual = SoftwareRenderer::new()
            .render_dual(&scene.project, 0)
            .unwrap();
        let dimensions = |frame: &Frame| (frame.width, frame.height);

        let (landscape, portrait) = scene
            .render_program_dual(landscape_size, portrait_size)
            .unwrap();
        assert_eq!(dimensions(&landscape.unwrap()), dimensions(&dual.landscape));
        assert_eq!(dimensions(&portrait.unwrap()), dimensions(&dual.portrait));
        assert!(matches!(
            scene.render_program_dual(None, portrait_size),
            Ok((None, Some(frame))) if dimensions(&frame) == dimensions(&dual.portrait)
        ));
        assert!(matches!(
            scene.render_program_dual(landscape_size, None),
            Ok((Some(frame), None)) if dimensions(&frame) == dimensions(&dual.landscape)
        ));
    }
}

#[cfg(all(test, any(unix, windows)))]
mod recording_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn failed_split_keeps_finalizing_recording_protected_during_cleanup() {
        use std::{fs, os::unix::fs::PermissionsExt};

        struct SplitOnce(String);
        impl RecordingProbe for SplitOnce {
            fn ffmpeg_bin(&self) -> &str {
                &self.0
            }
            fn segment_elapsed(&self, index: u32, elapsed: Duration) -> Duration {
                if index == 1 {
                    Duration::from_secs(60)
                } else {
                    elapsed
                }
            }
        }

        let engine = StudioEngine::new();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let script = root.join("ffmpeg-wrapper");
        // Hold the first finalizer after EOF and expose the second encoder's PID.
        fs::write(
            &script,
            r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
for arg do
    if [ "$arg" = rawvideo ]; then
        if mkdir "$dir/first" 2>/dev/null; then
            ffmpeg "$@"
            : > "$dir/finalizing"
            for i in $(seq 1 400); do
                [ -f "$dir/finalizing" ] || exit 0
                sleep 0.05
            done
            exit 1
        fi
        echo $$ > "$dir/second.pid"
        break
    fi
done
exec ffmpeg "$@"
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        engine
            .update_output_config(OutputConfig {
                width: 160,
                height: 90,
                fps: 10,
                encoder: VideoEncoderKind::X264,
                record_format: RecordFormat::Mp4,
                split_minutes: 1,
                ..Default::default()
            })
            .unwrap();
        engine
            .start_recording_with_probe(
                Some(root.join("split.mp4")),
                true,
                Arc::new(SplitOnce(script.to_str().unwrap().into())),
            )
            .unwrap();
        let tick_until = |ready: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !ready() {
                assert!(start.elapsed() < Duration::from_secs(10));
                engine.tick_output_for_test();
                thread::sleep(Duration::from_millis(10));
            }
        };
        let finalizing = root.join("finalizing");
        tick_until(&|| {
            let stats = engine.get_output_stats();
            stats.recording.recording_files.len() == 2
                && stats.highlight_seconds > 1.0
                && finalizing.exists()
        });
        let pid = fs::read_to_string(root.join("second.pid")).unwrap();
        assert!(Command::new("kill")
            .args(["-KILL", pid.trim()])
            .status()
            .unwrap()
            .success());
        tick_until(&|| engine.get_output_stats().recording_error.is_some());

        let first = root.join("split_part001.mp4");
        let alias = root.join("alias.mp4");
        let renamed = root.join("renamed.mp4");
        fs::hard_link(&first, &alias).unwrap();
        let assert_protected = |path: &Path| {
            let bytes = fs::read(path).unwrap();
            assert_eq!(
                engine
                    .export_highlight_clip(path.into(), false, None)
                    .unwrap_err(),
                "The highlight path is already used by the active recording"
            );
            assert!(fs::read(path).unwrap() == bytes);
        };
        assert_protected(&root.join("split_part002.mp4"));
        assert_protected(&first);
        fs::rename(&first, &renamed).unwrap();
        assert_protected(&renamed);
        assert_protected(&alias);
        fs::remove_file(finalizing).unwrap();
        assert!(engine.stop_recording().is_err());
    }

    #[test]
    fn six_track_recording_and_automatic_chat_marker() {
        let engine = StudioEngine::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("six.mkv");
        let mut project = engine.get_project();
        project.output = OutputConfig {
            width: 160,
            height: 90,
            fps: 10,
            encoder: VideoEncoderKind::X264,
            record_format: RecordFormat::Mkv,
            record_audio_tracks: 63,
            ..Default::default()
        };
        project.audio_sources.clear();
        project.auto_highlight.enabled = true;
        project.auto_highlight.chat_rate_per_min = 2;
        engine
            .import_project_json(&project.to_json().unwrap())
            .unwrap();
        engine.simulate_comment();
        engine.simulate_comment();
        engine.start_recording(Some(path.clone())).unwrap();
        for _ in 0..3 {
            lock(&engine.scene).output_tick();
        }
        engine.stop_recording().unwrap();
        let markers = engine.get_project().highlights;
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].label, "Chat surge");
        assert!(lock(&engine.scene)
            .output
            .marks
            .contains_key(&markers[0].id));
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "a",
                "-show_entries",
                "stream_tags=title",
                "-of",
                "default=nw=1:nk=1",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(probe.status.success());
        assert_eq!(
            String::from_utf8(probe.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            ["Track 1", "Track 2", "Track 3", "Track 4", "Track 5", "Track 6"]
        );
    }
}

#[cfg(all(test, windows))]
mod windows_output_tests {
    use super::*;
    use flat_output::OutputError;
    use std::{fs, net::TcpListener, process::Child, sync::mpsc};
    fn studio() -> StudioEngine {
        let engine = StudioEngine::new();
        {
            let mut scene = lock(&engine.scene);
            let project = &mut scene.project;
            project.output = OutputConfig {
                width: 160,
                height: 90,
                fps: 10,
                encoder: VideoEncoderKind::X264,
                record_format: RecordFormat::Mp4,
                ..Default::default()
            };
            project.dual_canvas.landscape.width = 160;
            project.dual_canvas.landscape.height = 90;
            project.audio_sources.clear();
        }
        engine
    }
    #[test]
    fn capabilities_enable_recording_and_streaming_on_windows() {
        let engine = studio();
        let caps = engine.get_system_capabilities();
        assert!(caps.ffmpeg_available && !caps.available_encoders.is_empty());
        assert!(caps.recording_available && caps.streaming_available);
        let missing = engine.capabilities_with_ffmpeg("flat-nonexistent-ffmpeg");
        assert!(
            !missing.ffmpeg_available
                && !missing.recording_available
                && !missing.streaming_available
        );
        assert!(!output_available(true, &[]));
    }
    #[test]
    fn clip_export_rejects_active_recording_via_rename_or_hardlink() {
        let engine = studio();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        let alias = dir.path().join("alias.mp4");
        let renamed = dir.path().join("renamed.mp4");
        let output = FfmpegOutput::record_mp4(FfmpegConfig::new(160, 90, 10), &path).unwrap();
        lock(&engine.scene).output.recording.encoder = Some(output);
        fs::hard_link(&path, &alias).unwrap();
        fs::rename(&path, &renamed).unwrap();
        for candidate in [alias, renamed] {
            assert_eq!(
                engine
                    .export_highlight_clip(candidate, false, None)
                    .unwrap_err(),
                "The highlight path is already used by the active recording"
            );
        }
        let output = lock(&engine.scene).output.recording.encoder.take();
        drop(output);
    }
    #[test]
    fn recording_failure_reaps_child_outside_scene_lock() {
        let engine = Arc::new(studio());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart.mp4");
        let output = FfmpegOutput::record_mp4(FfmpegConfig::new(160, 90, 10), &path).unwrap();
        let (ready, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        {
            let mut scene = lock(&engine.scene);
            let sink = &mut scene.output.recording;
            sink.encoder = Some(output);
            sink.before_reap = Some(Box::new(move || {
                ready.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(3)).unwrap();
            }));
            sink.fail("test failure".into());
        }
        started.recv_timeout(Duration::from_secs(1)).unwrap();
        let restart = engine.clone();
        let worker = thread::spawn(move || restart.start_recording(Some(path)));
        let now = Instant::now();
        while lock(&engine.scene).output.recording.cleanup.is_some() {
            assert!(now.elapsed() < Duration::from_secs(1));
            thread::yield_now();
        }
        assert!(!worker.is_finished());
        let (signal, acquired) = mpsc::channel();
        let scene = engine.scene.clone();
        let observer = thread::spawn(move || {
            let _guard = lock(&scene);
            signal.send(()).unwrap();
        });
        acquired.recv_timeout(Duration::from_millis(100)).unwrap();
        observer.join().unwrap();
        release.send(()).unwrap();
        worker.join().unwrap().unwrap();
        engine.stop_recording().unwrap();
    }
    #[test]
    fn stream_failure_redacts_key_and_srt_secret() {
        for (url, secret) in [
            ("rtmp://127.0.0.1/live/private-key", "private-key"),
            (
                "srt://127.0.0.1:9000?passphrase=private-passphrase",
                "private-passphrase",
            ),
        ] {
            let engine = studio();
            // Make FFmpeg repeat the secret in a diagnostic outside the URL.
            let mut config = FfmpegConfig::new(160, 90, 10);
            config.extra_output_args = vec![format!("-invalid-{secret}")];
            let failure = FfmpegOutput::stream_url(config, url)
                .unwrap()
                .finish()
                .unwrap_err();
            assert!(matches!(failure, OutputError::FfmpegFailed { .. }));
            assert!(!format!("{failure} {failure:?}").contains(secret));

            let result = engine.start_streaming_with(Some(url.into()), &|_, url| {
                let error = OutputError::FfmpegFailed {
                    status: "1".into(),
                    stderr: url.as_str().into(),
                };
                assert_eq!(format!("{error:?}"), "FfmpegFailed(***)");
                Err(error)
            });
            let message = result.unwrap_err();
            assert_eq!(message, "Connection failed");
            assert!(!message.contains(secret));
            assert!(!serde_json::to_string(&engine.get_output_stats())
                .unwrap()
                .contains(secret));
        }
    }
    struct Receiver(Child);
    impl Drop for Receiver {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let mut cmd = Command::new("taskkill");
                flat_core::probe::apply_no_window(&mut cmd);
                let _ = cmd
                    .args(["/T", "/F", "/PID", &self.0.id().to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn receiver(id: &str, path: &Path) -> (Receiver, StreamTargetRequest) {
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let url = format!("rtmp://{addr}/live/{id}");
        let mut cmd = Command::new("ffmpeg");
        flat_core::probe::apply_no_window(&mut cmd);
        let child = cmd
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-listen",
                "1",
                "-i",
                &url,
                "-c",
                "copy",
                "-f",
                "flv",
                "-flush_packets",
                "1",
            ])
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        (
            Receiver(child),
            StreamTargetRequest {
                id: id.into(),
                name: id.into(),
                platform: Default::default(),
                orientation: Default::default(),
                enabled: true,
                url: Some(url),
                url_base: None,
                stream_key: None,
                video_bitrate_kbps: None,
            },
        )
    }
    #[test]
    fn multi_stream_one_destination_drop_other_continues() {
        let dir = tempfile::tempdir().unwrap();
        let engine = studio();
        let a = dir.path().join("a.flv");
        let b = dir.path().join("b.flv");
        let (first, req_a) = receiver("first", &a);
        let (mut second, req_b) = receiver("second", &b);
        thread::sleep(Duration::from_millis(400));
        engine
            .start_multi_stream_with(vec![req_a, req_b], &crate::multistream::spawn_stream)
            .unwrap();
        let now = Instant::now();
        while ![&a, &b]
            .iter()
            .all(|p| p.metadata().is_ok_and(|m| m.len() > 512))
        {
            assert!(
                now.elapsed() < Duration::from_secs(15),
                "{:?}",
                engine.get_output_stats().stream_targets
            );
            thread::sleep(Duration::from_millis(50));
        }
        drop(first);
        let now = Instant::now();
        while engine.get_output_stats().stream_targets[0].live {
            assert!(
                now.elapsed() < Duration::from_secs(15),
                "{:?}",
                engine.get_output_stats().stream_targets
            );
            thread::sleep(Duration::from_millis(100));
        }
        let size = b.metadata().unwrap().len();
        let before = engine.get_output_stats().stream_targets[1].frames_written;
        thread::sleep(Duration::from_millis(3100));
        let status = engine.get_output_stats().stream_targets;
        assert!(status[1].live && status[1].frames_written > before);
        assert!(b.metadata().unwrap().len() > size);
        assert!(engine
            .stop_stream_target("second")
            .unwrap()
            .last_error
            .is_none());
        engine.stop_streaming().unwrap();
        let now = Instant::now();
        while second.0.try_wait().unwrap().is_none() {
            assert!(now.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(30));
        }
    }
}

#[cfg(test)]
mod finish_streams_tests {
    use super::*;
    use crate::multistream::StreamEncoder;
    use flat_core::{StreamOrientation, StreamPlatform};
    use flat_output::{
        ffmpeg::{STREAM_FINISH_TIMEOUT, STREAM_REAP_TIMEOUT},
        OutputError,
    };
    use std::sync::mpsc;

    struct GatedEncoder {
        frames: u64,
        gate: Option<mpsc::Receiver<()>>,
    }

    impl StreamEncoder for GatedEncoder {
        fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
            Ok(())
        }
        fn stats(&self) -> OutputStats {
            OutputStats::default()
        }
        fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
            if let Some(gate) = &self.gate {
                gate.recv().unwrap();
            }
            Ok(OutputStats {
                video_frames: self.frames,
                ..Default::default()
            })
        }
    }

    fn target(id: &str, frames: u64, gate: Option<mpsc::Receiver<()>>) -> Target {
        let resolved = StreamTargetRequest {
            id: id.into(),
            platform: StreamPlatform::Custom,
            name: String::new(),
            orientation: StreamOrientation::Landscape,
            enabled: true,
            url_base: None,
            stream_key: None,
            url: Some("rtmp://example.com/live/key".into()),
            video_bitrate_kbps: None,
        }
        .resolve(&OutputConfig::default(), &Default::default())
        .unwrap();
        let gate = Mutex::new(gate);
        let spawn = move |_: &FfmpegConfig, _: &StreamUrl| {
            Ok(Box::new(GatedEncoder {
                frames,
                gate: lock(&gate).take(),
            }) as Box<dyn StreamEncoder>)
        };
        Target::start(resolved, &spawn, None)
    }

    #[test]
    fn reap_budget_covers_the_backend_teardown() {
        assert!(STREAM_REAP_TIMEOUT >= STREAM_FINISH_TIMEOUT + Duration::from_secs(5));
        if cfg!(windows) {
            let limits = flat_output::ffmpeg::win_plan::Deadlines::default();
            assert!(STREAM_REAP_TIMEOUT > limits.stream_finish + limits.reap + limits.stall);
            assert!(STREAM_REAP_TIMEOUT >= Duration::from_secs(25));
        }
    }

    #[test]
    fn slow_target_within_the_budget_keeps_both_stats() {
        const TEARDOWN: Duration = Duration::from_millis(100);
        let engine = StudioEngine::new();
        let (release, gate) = mpsc::channel();
        let targets = vec![target("healthy", 11, None), target("slow", 22, Some(gate))];
        let releaser = thread::spawn(move || {
            thread::sleep(TEARDOWN);
            release.send(()).unwrap();
        });

        let started = Instant::now();
        let finished = engine.finish_streams(targets).unwrap();

        assert!(started.elapsed() < STREAM_REAP_TIMEOUT);
        releaser.join().unwrap();
        let frames: Vec<_> = finished.iter().map(|t| t.snapshot().video_frames).collect();
        assert_eq!(frames, [11, 22]);
        assert!(lock(&engine.scene).output.retiring.is_empty());
    }

    #[test]
    fn target_past_the_budget_stays_owned_until_reaped() {
        let engine = StudioEngine::new();
        let (release, gate) = mpsc::channel();
        let targets = vec![target("healthy", 11, None), target("slow", 22, Some(gate))];

        assert!(engine
            .finish_streams_with_timeout(targets, Duration::from_millis(20))
            .is_err());
        assert!(!lock(&engine.scene).output.retiring.is_empty());

        release.send(()).unwrap();
        assert!(engine.finish_streams(Vec::new()).unwrap().is_empty());
        assert!(lock(&engine.scene).output.retiring.is_empty());
    }

    #[test]
    fn single_target_past_the_budget_stays_owned_until_reaped() {
        let engine = StudioEngine::new();
        let (release, gate) = mpsc::channel();
        let (unblock, unblocked) = mpsc::channel::<()>();
        // The fallback release makes an unbounded finish fail instead of hang.
        let releaser = thread::spawn(move || {
            let _ = unblocked.recv_timeout(Duration::from_secs(5));
            release.send(()).unwrap();
        });
        let single = target("single", 11, Some(gate));
        assert!(!single.draining());

        assert!(engine
            .finish_streams_with_timeout(vec![single], Duration::from_millis(20))
            .is_err());
        assert_eq!(lock(&engine.scene).output.retiring.len(), 1);

        unblock.send(()).unwrap();
        releaser.join().unwrap();
        assert!(engine
            .finish_streams_with_timeout(Vec::new(), STREAM_REAP_TIMEOUT)
            .unwrap()
            .is_empty());
        assert!(lock(&engine.scene).output.retiring.is_empty());
    }
}

#[cfg(test)]
mod unconfirmed_reap_tests {
    use super::*;
    use crate::multistream::{ReconnectClock, ReconnectPolicy, StreamEncoder};
    use flat_core::{StreamOrientation, StreamPlatform};
    use flat_output::OutputError;
    use std::sync::{atomic::AtomicU64, mpsc};

    const WATCHDOG: Duration = Duration::from_secs(10);

    #[derive(Default)]
    struct Clock(AtomicU64);
    impl ReconnectClock for Clock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct Publisher {
        dropped: Arc<AtomicU64>,
        reapable: bool,
    }
    impl StreamEncoder for Publisher {
        fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
            Ok(())
        }
        fn stats(&self) -> OutputStats {
            OutputStats {
                dropped_frames: self.dropped.load(Ordering::SeqCst),
                ..Default::default()
            }
        }
        fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
            if self.reapable {
                Ok(self.stats())
            } else {
                Err(OutputError::ReapFailed)
            }
        }
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + WATCHDOG;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    // A session whose bitrate candidate is blocked inside its spawn. Once released,
    // the candidate arrives as an orphan that cannot be confirmed stopped.
    struct Blocked {
        engine: Arc<StudioEngine>,
        spawn: Arc<StreamSpawner>,
        resilience: StreamResilience,
        spawned: Arc<AtomicU64>,
        release: mpsc::Sender<()>,
    }

    impl Blocked {
        fn new() -> Self {
            let engine = Arc::new(StudioEngine::new());
            {
                let mut scene = lock(&engine.scene);
                scene.project.output.dynamic_bitrate = true;
                let canvas = &mut scene.project.dual_canvas.landscape;
                (canvas.width, canvas.height, canvas.enabled) = (320, 180, true);
            }
            let clock = Arc::new(Clock::default());
            let dropped = Arc::new(AtomicU64::new(0));
            let spawned = Arc::new(AtomicU64::new(0));
            let (release, gate) = mpsc::channel();
            let gate = Mutex::new(gate);
            let spawn: Arc<StreamSpawner> = {
                let (dropped, spawned) = (dropped.clone(), spawned.clone());
                Arc::new(move |_, _| {
                    let candidate = spawned.fetch_add(1, Ordering::SeqCst) == 1;
                    if candidate {
                        lock(&gate).recv_timeout(WATCHDOG).unwrap();
                    }
                    Ok(Box::new(Publisher {
                        dropped: dropped.clone(),
                        reapable: !candidate,
                    }))
                })
            };
            let blocked = Self {
                engine,
                spawn,
                resilience: StreamResilience::new(ReconnectPolicy::disabled(), clock.clone()),
                spawned,
                release,
            };
            blocked.start().unwrap();
            dropped.store(10_000, Ordering::SeqCst);
            clock.0.store(5_000, Ordering::SeqCst);
            wait_for("the blocked candidate", || blocked.spawns() == 2);
            blocked
        }

        fn spawns(&self) -> u64 {
            self.spawned.load(Ordering::SeqCst)
        }

        fn start(&self) -> StudioResult<()> {
            let request = StreamTargetRequest {
                id: "primary".into(),
                platform: StreamPlatform::Custom,
                name: String::new(),
                orientation: StreamOrientation::Landscape,
                enabled: true,
                url_base: None,
                stream_key: None,
                url: Some("rtmp://example.com/live/key".into()),
                video_bitrate_kbps: None,
            };
            self.engine
                .start_multi_stream_resilient(
                    vec![request],
                    self.spawn.clone(),
                    self.resilience.clone(),
                )
                .map(drop)
        }

        fn assert_starts_refused(&self) {
            // The refusal must not be consumed by the first attempt.
            for _ in 0..2 {
                assert_eq!(self.start().unwrap_err(), STOP_UNCONFIRMED);
                assert_eq!(
                    self.engine
                        .start_streaming_adaptive_with(
                            Some("rtmp://example.com/live/key".into()),
                            self.spawn.clone(),
                            self.resilience.clock.clone(),
                        )
                        .unwrap_err(),
                    STOP_UNCONFIRMED
                );
            }
            assert_eq!(self.spawns(), 2);
        }
    }

    #[test]
    fn stop_then_immediate_start_with_unreapable_orphan_spawns_nothing() {
        let session = Arc::new(Blocked::new());
        let stopping = session.clone();
        let stop = thread::spawn(move || stopping.engine.stop_streaming());
        // Once the target has left the scene, stop holds the worker lock and is
        // waiting on the blocked candidate, so the start below queues behind it.
        wait_for("stop to take the target", || {
            lock(&session.engine.scene).output.targets.is_empty()
        });
        let starting = session.clone();
        let start = thread::spawn(move || starting.start());
        assert_eq!(session.spawns(), 2);

        session.release.send(()).unwrap();

        assert_eq!(stop.join().unwrap().unwrap_err(), STOP_UNCONFIRMED);
        assert_eq!(start.join().unwrap().unwrap_err(), STOP_UNCONFIRMED);
        session.assert_starts_refused();
    }

    #[test]
    fn timed_out_stop_with_unreapable_orphan_refuses_the_next_start() {
        let session = Blocked::new();
        let targets = std::mem::take(&mut lock(&session.engine.scene).output.targets);
        assert!(session
            .engine
            .finish_streams_with_timeout(targets, Duration::from_millis(20))
            .is_err());
        assert_eq!(lock(&session.engine.scene).output.retiring.len(), 1);

        session.release.send(()).unwrap();

        // The retiring generation is drained by the start itself.
        assert_eq!(session.start().unwrap_err(), STOP_UNCONFIRMED);
        assert!(lock(&session.engine.scene).output.retiring.is_empty());
        // Replacing the project must not forget the unconfirmed publisher.
        lock(&session.engine.scene).output.reset_idle();
        session.assert_starts_refused();
    }
}
#[cfg(test)]
mod platform_rtmp_acceptance;
#[path = "output/quality_tuning_acceptance.rs"]
#[cfg(test)]
mod quality_tuning_acceptance;
#[path = "output/rate_control_acceptance.rs"]
#[cfg(test)]
mod rate_control_acceptance;
