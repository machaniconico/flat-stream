/// How long a stream may drain before FFmpeg is killed.
pub const STREAM_FINISH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Upper bound callers should allow for a whole stream `finish`: the drain above,
/// then kill, wait and helper thread joins, plus scheduling headroom.
#[cfg(windows)]
pub const STREAM_REAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(
    STREAM_FINISH_TIMEOUT.as_secs()
        + win_plan::REAP_TIMEOUT.as_secs()
        + win_plan::STALL_TIMEOUT.as_secs()
        + 3,
);
/// Upper bound callers should allow for a whole stream `finish`: the drain above,
/// then kill, wait and helper thread joins, plus scheduling headroom.
#[cfg(not(windows))]
pub const STREAM_REAP_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(STREAM_FINISH_TIMEOUT.as_secs() + 7);

mod recording;
#[doc(hidden)]
pub mod win_plan;
pub use recording::*;
#[cfg(windows)]
mod windows;
#[cfg(all(windows, feature = "test-helpers"))]
#[doc(hidden)]
pub use windows::test_support;
#[cfg(windows)]
use windows::InputWriter as OutputWriter;
#[cfg(not(windows))]
type OutputWriter = InputWriter;
#[cfg(windows)]
type RecordingId = win_plan::FileIdentity;
#[cfg(not(windows))]
type RecordingId = (u64, u64);
use crate::rtmp::{RtmpUrl, StreamUrl};
use crate::stats::OutputStats;
mod progress;
use crate::OutputError;
use flat_core::{
    AudioCodec, ColorMetadataMode, H264Profile, NvencMultipass, OutputConfig, RateControlMode,
    RecordFormat, VideoCodec, VideoEncoderKind,
};
pub use progress::FfmpegProgress;
use VideoEncoderKind::*;

use flat_render::Frame;
use std::collections::HashMap;
#[cfg(unix)]
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Child;
#[cfg(any(unix, windows))]
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc::Sender,
    Arc,
};
use std::thread::JoinHandle;
use std::{sync::mpsc, thread};

const ENCODERS: [(VideoEncoderKind, &str); 6] = [
    (Nvenc, "h264_nvenc"),
    (VideoToolbox, "h264_videotoolbox"),
    (Qsv, "h264_qsv"),
    (Amf, "h264_amf"),
    (Vaapi, "h264_vaapi"),
    (X264, "libx264"),
];

#[cfg(any(test, unix, windows))]
const MIN_AUTO_HARDWARE_DIMENSION: u32 = 256;

pub fn parse_available_encoders(stdout: &str) -> Vec<VideoEncoderKind> {
    parse_for_video(stdout, VideoCodec::H264)
}

fn parse_for_video(stdout: &str, video: VideoCodec) -> Vec<VideoEncoderKind> {
    ENCODERS
        .iter()
        .filter_map(|&(kind, _)| {
            let name = video_encoder(video, kind);
            #[cfg(windows)]
            if !win_plan::encoder_allowed(name, "windows") {
                return None;
            }
            if kind != X264 && name == video_encoder(video, X264) {
                return None;
            }
            stdout
                .lines()
                .any(|line| line.split_whitespace().nth(1) == Some(name))
                .then_some(kind)
        })
        .collect()
}

pub fn detect_available_encoders(ffmpeg_bin: &str) -> Vec<VideoEncoderKind> {
    encoder_listing(ffmpeg_bin)
        .map(|listing| parse_available_encoders(&listing))
        .unwrap_or_default()
}

pub fn detect_encoders_by_codec(ffmpeg_bin: &str) -> HashMap<&'static str, Vec<VideoEncoderKind>> {
    let listing = encoder_listing(ffmpeg_bin).unwrap_or_default();
    [
        ("h264", VideoCodec::H264),
        ("h265", VideoCodec::H265),
        ("av1", VideoCodec::Av1),
        ("vp9", VideoCodec::Vp9),
    ]
    .into_iter()
    .map(|(key, video)| (key, parse_for_video(&listing, video)))
    .collect()
}

fn spawn_error(bin: &str, source: io::Error) -> OutputError {
    if source.kind() == io::ErrorKind::NotFound {
        OutputError::FfmpegNotFound(bin.into())
    } else {
        OutputError::FfmpegSpawn {
            bin: bin.into(),
            source,
        }
    }
}

pub fn parse_srt_protocol_support(stdout: &str) -> bool {
    let mut output = false;
    for line in stdout.lines().map(str::trim) {
        if output && line == "srt" {
            return true;
        }
        if let Some(name) = line.strip_suffix(':') {
            if name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b" _-".contains(&c))
            {
                output = name == "Output";
            }
        }
    }
    false
}

pub fn detect_srt_support(bin: &str) -> bool {
    #[cfg(windows)]
    return windows::probe(bin, Command::new(bin).args(["-hide_banner", "-protocols"]))
        .is_ok_and(|s| parse_srt_protocol_support(&s));
    #[cfg(unix)]
    return Command::new(bin)
        .args(["-hide_banner", "-protocols"])
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && parse_srt_protocol_support(&String::from_utf8_lossy(&out.stdout))
        });
    #[cfg(not(any(unix, windows)))]
    {
        let _ = bin;
        false
    }
}

fn encoder_listing(bin: &str) -> Result<String, OutputError> {
    list_encoders(bin, false)
}

fn list_encoders(bin: &str, srt: bool) -> Result<String, OutputError> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(["-hide_banner", "-encoders"]);
    if srt {
        cmd.env_remove("FFREPORT");
    }
    #[cfg(windows)]
    return windows::probe(bin, &mut cmd);
    #[cfg(not(windows))]
    {
        let out = cmd.output().map_err(|source| spawn_error(bin, source))?;
        if !out.status.success() {
            return Err(OutputError::FfmpegFailed {
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

pub fn resolve_encoder(
    requested: VideoEncoderKind,
    available: &[VideoEncoderKind],
) -> VideoEncoderKind {
    if requested != Auto {
        return requested;
    }
    ENCODERS
        .iter()
        .map(|&(kind, _)| kind)
        .find(|kind| available.contains(kind))
        .unwrap_or(X264)
}

#[cfg(any(test, unix, windows))]
fn resolve_auto_encoder(
    width: u32,
    height: u32,
    available: &[VideoEncoderKind],
) -> VideoEncoderKind {
    if width < MIN_AUTO_HARDWARE_DIMENSION || height < MIN_AUTO_HARDWARE_DIMENSION {
        return X264;
    }
    resolve_encoder(Auto, available)
}

pub fn codec(kind: VideoEncoderKind) -> &'static str {
    ENCODERS
        .iter()
        .find(|entry| entry.0 == kind)
        .map_or("libx264", |entry| entry.1)
}

pub fn video_encoder(video: VideoCodec, kind: VideoEncoderKind) -> &'static str {
    match video {
        VideoCodec::H264 => codec(kind),
        VideoCodec::H265 => match kind {
            Nvenc => "hevc_nvenc",
            Amf => "hevc_amf",
            Qsv => "hevc_qsv",
            Vaapi => "hevc_vaapi",
            VideoToolbox => "hevc_videotoolbox",
            Auto | X264 => "libx265",
        },
        VideoCodec::Av1 => match kind {
            Nvenc => "av1_nvenc",
            Amf => "av1_amf",
            Qsv => "av1_qsv",
            Vaapi => "av1_vaapi",
            Auto | X264 | VideoToolbox => "libsvtav1",
        },
        VideoCodec::Vp9 => "libvpx-vp9",
    }
}

pub fn validate_codec_container_compatibility(
    format: RecordFormat,
    video: VideoCodec,
    audio: AudioCodec,
) -> Result<(), OutputError> {
    let message = match format {
        RecordFormat::Webm
            if !matches!(video, VideoCodec::Vp9 | VideoCodec::Av1) || audio != AudioCodec::Opus =>
        {
            "WebM は VP9 または AV1 と Opus を選択してください。"
        }
        RecordFormat::Mp4 | RecordFormat::Fmp4
            if video == VideoCodec::Vp9 || audio == AudioCodec::Pcm =>
        {
            "MP4 で VP9 と PCM は使用できません。MKV を選択してください。"
        }
        RecordFormat::Flv if audio != AudioCodec::Aac || video != VideoCodec::H264 => {
            "FLV / RTMP は H.264 と AAC を選択してください。"
        }
        _ => return Ok(()),
    };
    Err(OutputError::InvalidConfig(message.into()))
}

// FFmpeg lists compiled-in drivers even on machines without the corresponding GPU.
#[cfg(any(unix, windows))]
fn select_encoder(
    config: &FfmpegConfig,
    listing: &str,
    srt: bool,
) -> Result<VideoEncoderKind, OutputError> {
    let video = config.video_codec;
    let (width, height) = config.validated_output_size()?;
    let mut available = parse_for_video(listing, video);
    let requested = match (video, config.encoder) {
        (VideoCodec::Vp9, _) | (VideoCodec::Av1, VideoToolbox) => X264,
        (_, kind) => kind,
    };
    loop {
        let kind = if requested == Auto {
            resolve_auto_encoder(width, height, &available)
        } else {
            requested
        };
        if !available.contains(&kind) {
            return Err(OutputError::InvalidConfig(format!(
                "FFmpeg encoder '{}' is unavailable for {video:?} ({:?})",
                video_encoder(video, kind),
                config.rate_control
            )));
        }
        if requested != Auto || usable(&config.ffmpeg_bin, kind, video, Some(config), srt)? {
            return Ok(kind);
        }
        available.retain(|&k| k != kind);
    }
}

pub fn usable_encoders(bin: &str) -> Vec<VideoEncoderKind> {
    let mut available = detect_available_encoders(bin);
    available.retain(|&kind| usable(bin, kind, VideoCodec::H264, None, false).unwrap_or(false));
    available
}

fn usable(
    bin: &str,
    kind: VideoEncoderKind,
    video: VideoCodec,
    profile: Option<&FfmpegConfig>,
    srt: bool,
) -> Result<bool, OutputError> {
    if kind == X264 {
        return Ok(true);
    }
    let mut probe = std::process::Command::new(bin);
    if srt {
        probe.env_remove("FFREPORT");
    }
    #[cfg(not(windows))]
    if kind == Vaapi {
        probe.args(["-vaapi_device", "/dev/dri/renderD128"]);
    }
    probe.args([
        "-nostdin",
        "-f",
        "lavfi",
        "-i",
        "color=size=256x256",
        "-frames:v",
        "1",
    ]);
    #[cfg(not(windows))]
    if kind == Vaapi {
        probe.args(["-vf", "format=nv12,hwupload"]);
    }
    probe.args(["-c:v", video_encoder(video, kind)]);
    if let Some(profile) = profile {
        let mut candidate = profile.clone();
        candidate.encoder = kind;
        probe.args(candidate.video_rate_control_args()?);
    }
    probe.args(["-f", "null", "-"]);
    #[cfg(windows)]
    return match windows::probe(bin, &mut probe) {
        Ok(_) => Ok(true),
        Err(OutputError::FfmpegFailed { .. }) => Ok(false),
        Err(e) => Err(e),
    };
    #[cfg(not(windows))]
    Ok(probe
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success()))
}

#[derive(Debug, Clone)]
pub struct FfmpegConfig {
    pub enhanced_rtmp: bool,
    pub ffmpeg_bin: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub record_audio_tracks: u8,
    pub rate_control: RateControlMode,
    pub max_bitrate_kbps: Option<u32>,
    pub bufsize_kbps: Option<u32>,
    pub crf_or_qp: Option<u8>,
    pub h264_profile: Option<H264Profile>,
    pub b_frames: Option<u8>,
    pub nvenc_multipass: Option<NvencMultipass>,
    pub nvenc_lookahead: Option<u8>,
    pub nvenc_spatial_aq: bool,
    pub nvenc_temporal_aq: bool,
    pub color_metadata: ColorMetadataMode,
    pub output_width: Option<u32>,
    pub output_height: Option<u32>,
    pub legacy_webm_codec_fallback: bool,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    pub encoder: VideoEncoderKind,
    pub video_codec: VideoCodec,
    pub audio_codec: AudioCodec,
    pub record_format: RecordFormat,
    pub keyframe_interval_secs: u32,
    pub preset: String,
    pub extra_output_args: Vec<String>,
}

impl Default for FfmpegConfig {
    fn default() -> Self {
        Self {
            ffmpeg_bin: "ffmpeg".to_string(),
            enhanced_rtmp: false,
            width: 1920,
            height: 1080,
            fps: 30,
            sample_rate: 48_000,
            channels: 2,
            record_audio_tracks: 1,
            rate_control: RateControlMode::Cbr,
            max_bitrate_kbps: None,
            bufsize_kbps: None,
            crf_or_qp: None,
            h264_profile: None,
            b_frames: None,
            nvenc_multipass: None,
            nvenc_lookahead: None,
            nvenc_spatial_aq: false,
            nvenc_temporal_aq: false,
            color_metadata: ColorMetadataMode::Auto,
            output_width: None,
            output_height: None,
            legacy_webm_codec_fallback: true,
            video_bitrate_kbps: 6000,
            audio_bitrate_kbps: 160,
            encoder: X264,
            video_codec: VideoCodec::default(),
            audio_codec: AudioCodec::default(),
            record_format: RecordFormat::Mp4,
            keyframe_interval_secs: 2,
            preset: "veryfast".to_string(),
            extra_output_args: Vec::new(),
        }
    }
}

impl FfmpegConfig {
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        Self {
            width,
            height,
            fps,
            ..Self::default()
        }
    }

    pub fn from_output_config(config: &OutputConfig, ffmpeg_bin: impl Into<String>) -> Self {
        Self {
            ffmpeg_bin: ffmpeg_bin.into(),
            enhanced_rtmp: config.enhanced_rtmp,
            width: config.width,
            height: config.height,
            fps: config.fps,
            sample_rate: config.audio_sample_rate,
            channels: config.audio_channels,
            record_audio_tracks: (config.record_audio_tracks & 0x3f).max(1),
            rate_control: config.rate_control,
            max_bitrate_kbps: config.max_bitrate_kbps,
            bufsize_kbps: config.bufsize_kbps,
            crf_or_qp: config.crf_or_qp,
            h264_profile: config.h264_profile,
            b_frames: config.b_frames,
            nvenc_multipass: config.nvenc_multipass,
            nvenc_lookahead: config.nvenc_lookahead,
            nvenc_spatial_aq: config.nvenc_spatial_aq,
            nvenc_temporal_aq: config.nvenc_temporal_aq,
            color_metadata: config.color_metadata,
            output_width: config.output_width,
            output_height: config.output_height,
            legacy_webm_codec_fallback: true,
            video_bitrate_kbps: config.video_bitrate_kbps,
            audio_bitrate_kbps: config.audio_bitrate_kbps,
            encoder: config.encoder,
            video_codec: config.video_codec,
            audio_codec: config.audio_codec,
            record_format: config.record_format,
            keyframe_interval_secs: config.keyframe_interval_secs,
            preset: config.encoder_preset.clone(),
            extra_output_args: Vec::new(),
        }
    }

    // Older projects implicitly recorded VP9/Opus in WebM while streaming H.264/AAC.
    #[cfg(any(unix, windows))]
    fn recording_codecs(&self) -> (VideoCodec, AudioCodec) {
        match (self.record_format, self.video_codec, self.audio_codec) {
            (RecordFormat::Webm, VideoCodec::H264, AudioCodec::Aac)
                if self.legacy_webm_codec_fallback =>
            {
                (VideoCodec::Vp9, AudioCodec::Opus)
            }
            (_, video, audio) => (video, audio),
        }
    }

    pub fn validate_stream(&self, url: &StreamUrl) -> Result<(), OutputError> {
        if url.is_whip() {
            return if matches!(self.video_codec, VideoCodec::H264 | VideoCodec::Av1) {
                Ok(())
            } else {
                Err(crate::whip::WhipError::UnsupportedCodec.into())
            };
        }
        if url.is_srt() {
            if !matches!(self.video_codec, VideoCodec::H264 | VideoCodec::H265)
                || !matches!(self.audio_codec, AudioCodec::Aac | AudioCodec::Opus)
            {
                return Err(OutputError::InvalidConfig(
                    "SRT (MPEG-TS) requires H.264 or H.265 video and AAC or Opus audio".into(),
                ));
            }
            return Ok(());
        }
        self.validate_rtmp()
    }

    pub fn validate_rtmp(&self) -> Result<(), OutputError> {
        if self.enhanced_rtmp {
            if matches!(
                self.video_codec,
                VideoCodec::H264 | VideoCodec::H265 | VideoCodec::Av1
            ) && self.audio_codec == AudioCodec::Aac
            {
                return Ok(());
            }
            return Err(OutputError::InvalidConfig(
                "Enhanced RTMP は H.264、H.265、AV1 のいずれかと AAC を選択してください。".into(),
            ));
        }
        validate_codec_container_compatibility(
            RecordFormat::Flv,
            self.video_codec,
            self.audio_codec,
        )
    }

    fn validate_rates(&self) -> Result<(), OutputError> {
        let mode = self.rate_control;
        let target = self.video_bitrate_kbps;
        let invalid =
            |field: &str| OutputError::InvalidConfig(format!("invalid {field} for {mode:?}"));
        if !(100..=mode.target_limit()).contains(&target) {
            return Err(invalid("video_bitrate_kbps"));
        }
        if self
            .max_bitrate_kbps
            .is_some_and(|p| !(mode.minimum_peak(target)..=200_000).contains(&p))
        {
            return Err(invalid("max_bitrate_kbps"));
        }
        if self
            .bufsize_kbps
            .is_some_and(|b| !(100..=400_000).contains(&b))
        {
            return Err(invalid("bufsize_kbps"));
        }
        if self.crf_or_qp.is_some_and(|q| q > 51) {
            return Err(invalid("crf_or_qp"));
        }
        if self.encoder != Auto
            && mode != RateControlMode::Cqp
            && target > 100_000
            && video_encoder(self.video_codec, self.encoder) == "libsvtav1"
        {
            return Err(OutputError::InvalidConfig(format!(
                "libsvtav1 {mode:?} video_bitrate_kbps exceeds 100000"
            )));
        }
        Ok(())
    }

    pub fn video_rate_control_args(&self) -> Result<Vec<String>, OutputError> {
        use RateControlMode::*;
        self.validate_rates()?;
        if self.encoder == Auto {
            return Err(OutputError::InvalidConfig(
                "rate control requires a concrete encoder".into(),
            ));
        }
        let name = video_encoder(self.video_codec, self.encoder);
        let mode = self.rate_control;
        let target = self.video_bitrate_kbps;
        let mut args = Vec::new();
        if mode != Cqp {
            args.extend(["-b:v".into(), format!("{target}k")]);
            // SVT's native VBR accepts an average target only.
            if name != "libsvtav1" || mode != Vbr {
                let peak = if mode == Cbr {
                    target
                } else {
                    self.max_bitrate_kbps
                        .unwrap_or((3 * target).div_ceil(2).min(200_000))
                };
                args.extend(["-maxrate".into(), format!("{peak}k")]);
                if !name.ends_with("_videotoolbox") {
                    let mut buffer = self.bufsize_kbps.unwrap_or(2 * peak);
                    if name == "libsvtav1" {
                        buffer = buffer.clamp(target.div_ceil(50), 10 * target);
                    }
                    args.extend(["-bufsize".into(), format!("{buffer}k")]);
                }
            }
        }

        let quality = u32::from(self.crf_or_qp.unwrap_or(23));
        // AV1 hardware uses a 0..255 qindex. Software AV1 still uses CRF.
        let index = if name.starts_with("av1_") {
            quality * 5
        } else {
            quality
        };
        let q = index.to_string();
        let positive = index.max(1).to_string();
        let tail: &[&str] = match (name, mode) {
            ("libx264", Cbr)
                if matches!(self.record_format, RecordFormat::Mp4 | RecordFormat::Fmp4) =>
            {
                &["-x264-params", "filler=1"]
            }
            ("libx264", Cbr) => &["-nal-hrd", "cbr"],
            ("libx265", Cbr) => &["-x265-params", "strict-cbr=1:hrd=1"],
            ("libsvtav1", Cbr) => &["-svtav1-params", "rc=2:pred-struct=1:mbr=0"],
            ("libsvtav1", Vbr) => &["-svtav1-params", "rc=1"],
            ("libvpx-vp9", Vbr) => &[],
            ("libvpx-vp9", Cbr) => &["-minrate", &format!("{target}k")],
            ("libx264" | "libsvtav1", Cqp) => &["-crf", &positive],
            ("libx265" | "libvpx-vp9", Cqp) => &["-crf", &q],
            _ => match (self.encoder, mode) {
                (Nvenc, Cbr) => &["-rc", "cbr", "-cbr_padding", "1"],
                (Nvenc, Vbr) => &["-rc", "vbr"],
                (Nvenc, Cqp) => &["-rc", "constqp", "-qp", &q],
                (Amf, Cbr) => &["-rc", "cbr", "-enforce_hrd", "1", "-filler_data", "1"],
                (Amf, Vbr) => &["-rc", "vbr_peak"],
                (Amf, Cqp) if name == "hevc_amf" => &["-rc", "cqp", "-qp_i", &q, "-qp_p", &q],
                (Amf, Cqp) => &["-rc", "cqp", "-qp_i", &q, "-qp_p", &q, "-qp_b", &q],
                (Qsv, Cqp) => &["-q:v", &positive],
                (Vaapi, Cbr) => &["-rc_mode", "CBR"],
                (Vaapi, Vbr) => &["-rc_mode", "VBR"],
                (Vaapi, Cqp) => &["-rc_mode", "CQP", "-global_quality", &positive],
                (VideoToolbox, Cbr) => &["-constant_bit_rate", "1"],
                (VideoToolbox, Cqp) => &["-q:v", &(100 - 99 * quality / 51).to_string()],
                _ => &[],
            },
        };
        args.extend(tail.iter().map(|s| s.to_string()));
        Ok(args)
    }

    #[cfg(any(unix, windows))]
    fn failure_detail(&self, target: &OutputTarget, stderr: &str) -> String {
        // FFmpeg can repeat individual credentials outside the URL.
        let reason = match target {
            OutputTarget::File(_) => stderr.trim(),
            OutputTarget::Stream(url) if url.is_srt() => return "Stream output failed".into(),
            _ => "Stream output failed",
        };
        format!(
            "{} {:?}: {reason}",
            video_encoder(self.video_codec, self.encoder),
            self.rate_control
        )
    }

    /// Geometry for preflight and candidate selection, before Auto is resolved.
    pub fn validated_output_size(&self) -> Result<(u32, u32), OutputError> {
        // レンダラーと同じ上限(長辺 <= 7680 かつ 短辺 <= 4320)。超える設定は最初のフレームで止まるので開始前に拒否する
        if !flat_core::canvas_size_supported(self.width, self.height) {
            return Err(OutputError::InvalidConfig(format!(
                "invalid output dimensions {}x{}",
                self.width, self.height
            )));
        }
        if self.width & 1 != 0 || self.height & 1 != 0 {
            return Err(OutputError::InvalidConfig(format!(
                "width and height must be even for yuv420p: {}x{}",
                self.width, self.height
            )));
        }
        match (self.output_width, self.output_height) {
            (None, None) => Ok((self.width, self.height)),
            (Some(w), Some(h)) => {
                if !flat_core::canvas_size_supported(w, h) || w & 1 != 0 || h & 1 != 0 {
                    return Err(OutputError::InvalidConfig(format!(
                        "invalid output_width/output_height: {w}x{h} (supported even dimensions required)"
                    )));
                }
                Ok((w, h))
            }
            _ => Err(OutputError::InvalidConfig(
                "output_width and output_height are both required".into(),
            )),
        }
    }

    fn concrete_encoder(&self) -> Result<&'static str, OutputError> {
        if self.encoder == Auto {
            return Err(OutputError::InvalidConfig(
                "a concrete encoder is required".into(),
            ));
        }
        Ok(video_encoder(self.video_codec, self.encoder))
    }

    pub fn encoded_dimensions(&self) -> Result<(u32, u32), OutputError> {
        let size = self.validated_output_size()?;
        self.concrete_encoder()?;
        Ok(size)
    }

    pub fn video_filter_arg(
        &self,
        pre_filter: Option<&str>,
    ) -> Result<Option<String>, OutputError> {
        let (w, h) = self.encoded_dimensions()?;
        let mut chain = Vec::new();
        if let Some(filter) = pre_filter.filter(|s| !s.trim().is_empty()) {
            chain.push(filter.to_owned());
        }
        let bt709 = self.color_metadata == ColorMetadataMode::Bt709;
        let resize = (w, h) != (self.width, self.height);
        if resize || bt709 {
            let mut scale = if resize {
                format!("scale={w}:{h}")
            } else {
                "scale=iw:ih".into()
            };
            if bt709 {
                scale.push_str(":out_color_matrix=bt709:out_range=tv");
            }
            chain.extend([scale, "setsar=1".into()]);
        }
        if bt709 {
            chain.push(
                "setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
                    .into(),
            );
        }
        if video_encoder(self.video_codec, self.encoder).ends_with("_vaapi") {
            chain.push("format=nv12,hwupload".into());
        }
        Ok((!chain.is_empty()).then(|| chain.join(",")))
    }

    fn validate_quality(&self) -> Result<(), OutputError> {
        if self.b_frames.is_some_and(|n| n > 3) {
            return Err(OutputError::InvalidConfig("b_frames exceeds 3".into()));
        }
        if self.nvenc_lookahead.is_some_and(|n| n > 32) {
            return Err(OutputError::InvalidConfig(
                "nvenc_lookahead exceeds 32".into(),
            ));
        }
        Ok(())
    }

    fn low_latency(&self) -> bool {
        matches!(self.preset.as_str(), "realtime_ultra" | "low_latency")
    }

    pub fn video_quality_tuning_args(&self) -> Result<Vec<String>, OutputError> {
        self.validate_quality()?;
        let name = self.concrete_encoder()?;
        let mut args = Vec::new();
        let mut pair = |flag: &str, value: &str| args.extend([flag.to_owned(), value.to_owned()]);
        let profile = self
            .h264_profile
            .filter(|_| self.video_codec == VideoCodec::H264);
        if let Some(profile) = profile {
            pair(
                "-profile:v",
                match profile {
                    H264Profile::High => "high",
                    H264Profile::Main => "main",
                    H264Profile::Baseline if matches!(name, "h264_amf" | "h264_vaapi") => {
                        "constrained_baseline"
                    }
                    H264Profile::Baseline => "baseline",
                },
            );
            // Enable the distinguishing SPS tools even on x264's fastest presets.
            if name == "libx264" && profile != H264Profile::Baseline {
                pair("-coder", "cabac");
                if profile == H264Profile::High {
                    pair("-8x8dct", "1");
                }
            }
        }
        let latency = self.low_latency();
        let count = if latency || profile == Some(H264Profile::Baseline) {
            Some(0)
        } else {
            self.b_frames
        };
        match name {
            "libsvtav1" | "libvpx-vp9" | "hevc_amf" => {}
            "h264_videotoolbox" | "hevc_videotoolbox" if count != Some(0) => {}
            _ => {
                if let Some(n) = count {
                    pair("-bf", &n.to_string());
                }
            }
        }
        if matches!(name, "h264_nvenc" | "hevc_nvenc" | "av1_nvenc")
            && self.rate_control != RateControlMode::Cqp
        {
            if !latency {
                if let Some(mode) = self.nvenc_multipass {
                    pair(
                        "-multipass",
                        match mode {
                            NvencMultipass::Disabled => "disabled",
                            NvencMultipass::Qres => "qres",
                            NvencMultipass::Fullres => "fullres",
                        },
                    );
                }
                if let Some(n) = self.nvenc_lookahead {
                    pair("-rc-lookahead", &n.to_string());
                }
            }
            if self.nvenc_spatial_aq {
                pair("-spatial-aq", "1");
            }
            if !latency && self.nvenc_temporal_aq {
                pair("-temporal-aq", "1");
            }
        }
        if self.color_metadata == ColorMetadataMode::Bt709 {
            pair("-colorspace", "bt709");
            pair("-color_primaries", "bt709");
            pair("-color_trc", "bt709");
            pair("-color_range", "tv");
        }
        Ok(args)
    }

    pub fn validate(&self) -> Result<(), OutputError> {
        if self.ffmpeg_bin.trim().is_empty() {
            return Err(OutputError::InvalidConfig(
                "ffmpeg binary path is empty".to_string(),
            ));
        }
        self.validated_output_size()?;
        self.validate_quality()?;
        for arg in &self.extra_output_args {
            let base = arg.split([':', '=']).next().unwrap_or_default();
            if matches!(
                base,
                "-vf"
                    | "-filter"
                    | "-filter_script"
                    | "-filter_complex"
                    | "-filter_complex_script"
                    | "-lavfi"
                    | "-s"
                    | "-aspect"
                    | "-pix_fmt"
                    | "-profile"
                    | "-bf"
                    | "-coder"
                    | "-8x8dct"
                    | "-multipass"
                    | "-rc-lookahead"
                    | "-spatial-aq"
                    | "-spatial_aq"
                    | "-temporal-aq"
                    | "-temporal_aq"
                    | "-colorspace"
                    | "-color_primaries"
                    | "-color_trc"
                    | "-color_range"
            ) && !arg.starts_with("-filter:a")
            {
                return Err(OutputError::InvalidConfig(
                    "extra_output_args conflicts with video settings".into(),
                ));
            }
        }
        if self.fps == 0 || self.fps > 240 {
            return Err(OutputError::InvalidConfig(format!(
                "invalid fps: {}",
                self.fps
            )));
        }
        if self.sample_rate < 8_000 || self.sample_rate > 192_000 {
            return Err(OutputError::InvalidConfig(format!(
                "invalid audio sample rate: {}",
                self.sample_rate
            )));
        }
        if self.channels == 0 || self.channels > 8 {
            return Err(OutputError::InvalidConfig(format!(
                "invalid audio channel count: {}",
                self.channels
            )));
        }
        self.validate_rates()?;
        if self.audio_bitrate_kbps == 0 {
            return Err(OutputError::InvalidConfig(
                "bitrates must be greater than zero".to_string(),
            ));
        }
        if self.preset.trim().is_empty() {
            return Err(OutputError::InvalidConfig(
                "encoder preset must not be empty".to_string(),
            ));
        }
        Ok(())
    }

    pub(crate) fn video_input_args(&self) -> Vec<String> {
        vec![
            "-hide_banner".to_string(),
            "-loglevel".to_string(),
            "error".to_string(),
            "-nostdin".to_string(),
            "-y".to_string(),
            "-f".to_string(),
            "rawvideo".to_string(),
            "-pix_fmt".to_string(),
            "rgba".to_string(),
            "-s".to_string(),
            format!("{}x{}", self.width, self.height),
            "-r".to_string(),
            self.fps.to_string(),
            "-i".to_string(),
            "pipe:0".to_string(),
        ]
    }

    fn muxer_args(&self) -> &'static [&'static str] {
        match self.record_format {
            RecordFormat::Mp4 => &["-f", "mp4", "-movflags", "+faststart"],
            RecordFormat::Fmp4 => &[
                "-f",
                "mp4",
                "-movflags",
                "+frag_keyframe+empty_moov+default_base_moof",
                "-flush_packets",
                "1",
            ],
            RecordFormat::Mkv => &["-f", "matroska"],
            RecordFormat::Webm => &["-f", "webm"],
            RecordFormat::Flv => &["-f", "flv"],
        }
    }

    fn check_extension(&self, path: &Path) -> Result<(), OutputError> {
        let extension = self.record_format.extension();
        if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case(extension))
        {
            Ok(())
        } else {
            Err(OutputError::InvalidConfig(format!(
                "Select an output path ending in .{extension}"
            )))
        }
    }

    pub fn recording_command_args(
        &self,
        inputs: &[(u8, String)],
        path: &Path,
    ) -> Result<Vec<String>, OutputError> {
        self.check_extension(path)?;
        self.validate()?;
        let mut config = self.clone();
        (config.video_codec, config.audio_codec) = self.recording_codecs();
        validate_codec_container_compatibility(
            config.record_format,
            config.video_codec,
            config.audio_codec,
        )?;
        let mut args = config.filtered_encoding_args(
            inputs,
            None,
            #[cfg(windows)]
            false,
        )?;
        #[cfg(unix)]
        if config.encoder == Vaapi {
            args.splice(0..0, ["-vaapi_device".into(), "/dev/dri/renderD128".into()]);
        }
        args.extend_from_slice(&self.extra_output_args);
        args.extend(self.muxer_args().iter().map(|s| s.to_string()));
        args.push(path.to_string_lossy().into_owned());
        Ok(args)
    }

    #[cfg(all(test, unix))]
    fn encoding_args(&self, inputs: &[(u8, String)]) -> Result<Vec<String>, OutputError> {
        self.filtered_encoding_args(inputs, None)
    }

    #[cfg(any(unix, windows))]
    fn filtered_encoding_args(
        &self,
        inputs: &[(u8, String)],
        pre_filter: Option<&str>,
        #[cfg(windows)] rtmp: bool,
    ) -> Result<Vec<String>, OutputError> {
        if self.encoder == Auto {
            return Self {
                encoder: X264,
                ..self.clone()
            }
            .filtered_encoding_args(
                inputs,
                pre_filter,
                #[cfg(windows)]
                rtmp,
            );
        }
        let (video, audio) = (self.video_codec, self.audio_codec);
        let encoder = video_encoder(video, self.encoder);
        let mut args = self.video_input_args();
        for (_, pipe) in inputs {
            args.extend([
                "-probesize".to_string(),
                "32".to_string(),
                "-analyzeduration".to_string(),
                "1".to_string(),
                "-f".to_string(),
                "f32le".to_string(),
                "-ar".to_string(),
                self.sample_rate.to_string(),
                "-ac".to_string(),
                self.channels.to_string(),
            ]);
            #[cfg(unix)]
            args.extend(["-i".to_string(), pipe.clone()]);
            #[cfg(windows)]
            // RTMP uses the native local pipe path. FFmpeg defaults to file
            // protocol for a path without a scheme. Keep recording argv intact.
            args.extend(if rtmp {
                win_plan::pipe_input_args(pipe.clone())
            } else {
                win_plan::audio_input_args(pipe)
            });
        }
        args.extend(["-map".to_string(), "0:v:0".to_string()]);
        for (index, (track, _)) in inputs.iter().enumerate() {
            args.extend(["-map".to_string(), format!("{}:a:0", index + 1)]);
            if inputs.len() > 1 || cfg!(windows) {
                args.extend([
                    format!("-metadata:s:a:{index}"),
                    format!("title=Track {track}"),
                ]);
                if matches!(self.record_format, RecordFormat::Mp4 | RecordFormat::Fmp4) {
                    args.extend([
                        format!("-metadata:s:a:{index}"),
                        format!("handler_name=Track {track}"),
                    ]);
                }
            }
        }
        args.extend([
            "-c:v".to_string(),
            encoder.into(),
            "-g".into(),
            (self.fps * self.keyframe_interval_secs.clamp(1, 10)).to_string(),
        ]);
        args.extend(self.video_rate_control_args()?);
        args.extend([
            "-r".to_string(),
            self.fps.to_string(),
            "-c:a".to_string(),
            match audio {
                AudioCodec::Aac => "aac",
                AudioCodec::Opus => "libopus",
                AudioCodec::Alac => "alac",
                AudioCodec::Flac => "flac",
                AudioCodec::Pcm => "pcm_s16le",
            }
            .into(),
        ]);
        if matches!(audio, AudioCodec::Aac | AudioCodec::Opus) {
            args.extend(["-b:a".into(), format!("{}k", self.audio_bitrate_kbps)]);
        }
        if matches!(self.record_format, RecordFormat::Mp4 | RecordFormat::Fmp4) {
            if video == VideoCodec::H265 {
                args.extend(["-tag:v".into(), "hvc1".into()]);
            }
            if audio == AudioCodec::Flac {
                args.extend(["-strict".into(), "-2".into()]);
            }
        }
        args.extend([
            "-ar".to_string(),
            if audio == AudioCodec::Opus {
                48000
            } else {
                self.sample_rate
            }
            .to_string(),
            "-ac".to_string(),
            self.channels.to_string(),
        ]);
        if let Some(graph) = self.video_filter_arg(pre_filter)? {
            args.extend(["-vf".into(), graph]);
        }
        let latency = self.low_latency();
        // Only pass native preset names, even for callers bypassing OutputConfig.
        let native = match self.preset.as_str() {
            "realtime_ultra" => "ultrafast",
            "low_latency" => "superfast",
            "balanced_stream" => "fast",
            "high_quality" => "slow",
            "archive_master" => "veryslow",
            name if flat_core::ENCODER_PRESETS.contains(&name) => name,
            _ => "veryfast",
        };
        let flags: &[&str] = if encoder == "libsvtav1" {
            &[
                "-preset",
                if latency { "12" } else { "8" },
                "-pix_fmt",
                "yuv420p",
            ]
        } else if video == VideoCodec::Vp9 {
            &[
                "-deadline",
                "realtime",
                "-cpu-used",
                "5",
                "-pix_fmt",
                "yuv420p",
            ]
        } else {
            if latency {
                match self.encoder {
                    Auto | X264 => args.extend(["-tune".into(), "zerolatency".into()]),
                    Nvenc => args.extend(["-tune".into(), "ll".into()]),
                    _ => {}
                }
            }
            match self.encoder {
                Auto | X264 => &["-preset", native, "-pix_fmt", "yuv420p"],
                Nvenc => &[
                    "-preset",
                    match self.preset.as_str() {
                        "realtime_ultra" | "ultrafast" | "superfast" => "p1",
                        "fast" => "p3",
                        "balanced_stream" | "medium" => "p4",
                        "slow" => "p5",
                        "high_quality" | "slower" | "veryslow" => "p6",
                        "archive_master" => "p7",
                        _ => "p2",
                    },
                    "-pix_fmt",
                    "yuv420p",
                ],
                Amf => &[
                    "-quality",
                    match native {
                        "slow" | "slower" | "veryslow" => "quality",
                        "medium" | "fast" => "balanced",
                        _ => "speed",
                    },
                    "-pix_fmt",
                    "nv12",
                ],
                Qsv => &[
                    "-preset",
                    match native {
                        "ultrafast" | "superfast" => "veryfast",
                        other => other,
                    },
                    "-pix_fmt",
                    "nv12",
                ],
                Vaapi => &[
                    if video == VideoCodec::H264 {
                        "-quality"
                    } else {
                        "-compression_level"
                    },
                    match native {
                        "ultrafast" | "superfast" => "7",
                        "veryfast" | "faster" => "6",
                        "fast" | "medium" => "4",
                        "slow" => "3",
                        "slower" => "2",
                        _ => "1",
                    },
                ],
                VideoToolbox => &[
                    "-realtime",
                    if native == "veryslow" { "0" } else { "1" },
                    "-pix_fmt",
                    "nv12",
                ],
            }
        };
        args.extend(flags.iter().map(|s| s.to_string()));
        args.extend(self.video_quality_tuning_args()?);
        Ok(args)
    }
}

#[derive(Debug, Clone)]
pub enum OutputTarget {
    File(PathBuf),
    Rtmp(RtmpUrl),
    Stream(StreamUrl),
}

#[cfg(unix)]
fn attach_audio_input(command: &mut Command) -> io::Result<(String, File, UnixStream)> {
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    unsafe extern "C" {
        fn dup2(oldfd: std::ffi::c_int, newfd: std::ffi::c_int) -> std::ffi::c_int;
    }

    // The socket pair is close-on-exec. Replace the child's copy of the
    // writer with the reader so it cannot keep its own audio input alive.
    let (reader, writer) = UnixStream::pair()?;
    let read_fd = reader.as_raw_fd();
    let input_fd = writer.as_raw_fd();
    unsafe {
        command.pre_exec(move || {
            if dup2(read_fd, input_fd) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((
        format!("pipe:{input_fd}"),
        File::from(OwnedFd::from(writer)),
        reader,
    ))
}

pub(crate) fn validate_frame(frame: &Frame, width: u32, height: u32) -> Result<(), OutputError> {
    if frame.width != width || frame.height != height {
        return Err(OutputError::FrameSizeMismatch {
            got_w: frame.width,
            got_h: frame.height,
            expected_w: width,
            expected_h: height,
        });
    }
    if !frame.is_valid() {
        return Err(OutputError::InvalidConfig(
            "frame buffer is empty or malformed".to_string(),
        ));
    }
    Ok(())
}

pub(crate) struct InputWriter {
    stream: &'static str,
    sender: Option<Sender<Vec<u8>>>,
    pending_bytes: Arc<AtomicUsize>,
    worker: JoinHandle<io::Result<()>>,
}

impl InputWriter {
    pub(crate) fn spawn(
        stream: &'static str,
        mut pipe: impl Write + Send + 'static,
    ) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let pending_bytes = Arc::new(AtomicUsize::new(0));
        let pending = pending_bytes.clone();
        let worker = thread::Builder::new().spawn(move || {
            for bytes in receiver {
                let result = pipe.write_all(&bytes);
                pending.fetch_sub(bytes.len(), Ordering::Relaxed);
                result?;
            }
            Ok(())
        })?;
        Ok(Self {
            stream,
            sender: Some(sender),
            pending_bytes,
            worker,
        })
    }

    pub(crate) fn send(&self, bytes: Vec<u8>) -> Result<(), OutputError> {
        let sender = self.sender.as_ref().ok_or(OutputError::AlreadyFinished)?;
        let len = bytes.len();
        self.pending_bytes.fetch_add(len, Ordering::Relaxed);
        if sender.send(bytes).is_err() {
            self.pending_bytes.fetch_sub(len, Ordering::Relaxed);
            Err(OutputError::Io {
                stream: self.stream,
                source: io::Error::new(io::ErrorKind::BrokenPipe, "ffmpeg input writer stopped"),
            })
        } else {
            Ok(())
        }
    }

    pub(crate) fn backlogged(&self, bytes: usize, limit: usize) -> bool {
        !self.worker.is_finished()
            && self.pending_bytes.load(Ordering::Relaxed) > limit.saturating_sub(bytes)
    }

    pub(crate) fn close(&mut self) {
        self.sender.take();
    }

    pub(crate) fn join(self) -> Result<(), OutputError> {
        self.worker
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("ffmpeg input writer panicked")))
            .map_err(|source| OutputError::Io {
                stream: self.stream,
                source,
            })
    }
}

/// Queues video frames and audio blocks for separate FFmpeg input writers.
///
/// Write calls report when data has been queued. Pending inputs are held in
/// memory until FFmpeg reads them. Call [Self::finish] to flush both inputs and
/// check the encoder's exit status.
pub struct FfmpegOutput {
    config: FfmpegConfig,
    target: OutputTarget,
    #[cfg(not(windows))]
    child: Child,
    #[cfg(windows)]
    session: windows::Session,
    video: Option<OutputWriter>,
    audio: Vec<OutputWriter>,
    #[cfg(not(windows))]
    stderr: Option<JoinHandle<String>>,
    finished: bool,
    stats: OutputStats,
    progress: Option<progress::Reader>,
    /// Identity of the recording file, captured when the session starts so
    /// later renames of the recording path cannot hide it from clip exports.
    file_id: Option<RecordingId>,
}

impl FfmpegOutput {
    pub fn new(config: FfmpegConfig, target: OutputTarget) -> Result<Self, OutputError> {
        if matches!(&target, OutputTarget::Stream(url) if url.is_whip()) {
            return Err(crate::whip::WhipError::ManagedTransportRequired.into());
        }
        Self::new_filtered(config, target, None, None)
    }

    #[cfg(not(any(unix, windows)))]
    fn new_filtered(
        config: FfmpegConfig,
        _target: OutputTarget,
        _video_filter: Option<&str>,
        _reservation: Option<&RecordingReservation>,
    ) -> Result<Self, OutputError> {
        config.validate()?;
        Err(OutputError::InvalidConfig(
            "audio pipe output is currently supported on Unix only".to_string(),
        ))
    }

    #[cfg(any(unix, windows))]
    fn new_filtered(
        mut config: FfmpegConfig,
        target: OutputTarget,
        video_filter: Option<&str>,
        reservation: Option<&RecordingReservation>,
    ) -> Result<Self, OutputError> {
        let srt = matches!(&target, OutputTarget::Stream(url) if url.is_srt());
        if srt && config.extra_output_args.iter().any(|arg| arg == "-report") {
            return Err(OutputError::InvalidConfig(
                "FFmpeg reports are unavailable for SRT output".into(),
            ));
        }
        config.validate()?;
        match &target {
            OutputTarget::File(_) => {
                (config.video_codec, config.audio_codec) = config.recording_codecs();
                validate_codec_container_compatibility(
                    config.record_format,
                    config.video_codec,
                    config.audio_codec,
                )?;
            }
            OutputTarget::Stream(url) => config.validate_stream(url)?,
            OutputTarget::Rtmp(url) => config.validate_stream(url)?,
        }
        if !matches!(target, OutputTarget::File(_)) {
            config.record_format = RecordFormat::Flv;
            config.record_audio_tracks = 1;
        }
        config.record_audio_tracks = (config.record_audio_tracks & 0x3f).max(1);
        let tracks = flat_audio::AudioMixer::active_record_tracks(config.record_audio_tracks);
        if tracks.len() > 1 && config.record_format == RecordFormat::Flv {
            return Err(OutputError::InvalidConfig(
                "FLV supports only one audio track".into(),
            ));
        }
        #[cfg(windows)]
        if let OutputTarget::File(path) = &target {
            win_plan::validate_record_path(path.to_str().unwrap_or_default())?;
        }
        let listing = list_encoders(&config.ffmpeg_bin, srt).map_err(|error| match error {
            OutputError::FfmpegFailed { status, .. } if srt => OutputError::FfmpegFailed {
                status,
                stderr: "Stream output failed".into(),
            },
            other => other,
        })?;
        config.encoder = select_encoder(&config, &listing, srt)?;
        config.validate_rates()?;
        let mut command = Command::new(&config.ffmpeg_bin);
        if srt {
            command.env_remove("FFREPORT");
        }
        #[cfg(unix)]
        if config.encoder == Vaapi {
            command.args(["-vaapi_device", "/dev/dri/renderD128"]);
        }
        let mut inputs = Vec::new();
        let mut pipes = Vec::new();
        #[cfg(unix)]
        let mut read_guards = Vec::new();
        for track in tracks {
            #[cfg(windows)]
            let (input, pipe) = windows::audio_pipe(pipes.len())?;
            #[cfg(unix)]
            let (input, pipe, guard) =
                attach_audio_input(&mut command).map_err(|source| OutputError::Io {
                    stream: "audio pipe",
                    source,
                })?;
            inputs.push((track, input));
            pipes.push(pipe);
            #[cfg(unix)]
            read_guards.push(guard);
        }
        #[cfg(windows)]
        let rtmp = match &target {
            OutputTarget::Stream(url) => !url.is_srt(),
            OutputTarget::Rtmp(_) => true,
            OutputTarget::File(_) => false,
        };
        command
            .args(config.filtered_encoding_args(
                &inputs,
                video_filter,
                #[cfg(windows)]
                rtmp,
            )?)
            .args(&config.extra_output_args);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        if !matches!(target, OutputTarget::File(_))
            && config.extra_output_args.iter().any(|a| a == "-progress")
        {
            command.stdout(Stdio::piped());
        }
        if reservation.is_some_and(|file| !file.target.unchanged()) {
            return Err(OutputError::InvalidConfig(
                "Recording reservation changed".into(),
            ));
        }
        #[cfg(unix)]
        let mut created_file = None;
        #[cfg(unix)]
        let mut file_id = None;
        match &target {
            OutputTarget::File(path) => {
                #[cfg(unix)]
                if let Some(part) = reservation {
                    file_id = part.target.id;
                } else {
                    // Create the file before FFmpeg starts so its identity is known
                    // immediately. FFmpeg opens it with O_TRUNC under `-y` and
                    // `+faststart` rewrites in place, so the inode stays the same.
                    let (id, created) =
                        open_output_file(path).map_err(|source| OutputError::Io {
                            stream: "output file",
                            source,
                        })?;
                    file_id = Some(id);
                    if created {
                        created_file = Some(path.clone());
                    }
                }
                command.args(config.muxer_args());
                // Faststart reopens its output to relocate moov. Keep a stable
                // seekable path even if the user renames the active part.
                #[cfg(target_os = "linux")]
                let path = if let Some(part) = reservation {
                    let file = part.file.try_clone().map_err(|source| OutputError::Io {
                        stream: "recording part",
                        source,
                    })?;
                    command.stdout(Stdio::from(file));
                    Path::new("/proc/self/fd/1")
                } else {
                    path.as_path()
                };
                command.arg(path);
            }
            OutputTarget::Stream(url) => {
                command
                    .arg("-f")
                    .arg(if url.is_srt() { "mpegts" } else { "flv" })
                    .arg(url.ffmpeg_srt_url());
            }
            OutputTarget::Rtmp(url) => {
                command.arg("-f").arg("flv").arg(url.as_str());
            }
        }

        #[cfg(windows)]
        return windows::start(
            command,
            config,
            target,
            pipes,
            reservation.and_then(|part| part.target.id),
        );
        #[cfg(unix)]
        {
            let child = command.spawn().map_err(|source| {
                if let Some(path) = &created_file {
                    let _ = std::fs::remove_file(path);
                }
                spawn_error(&config.ffmpeg_bin, source)
            })?;
            drop(read_guards);
            let mut output = Self {
                config,
                target,
                child,
                video: None,
                audio: Vec::new(),
                stderr: None,
                finished: false,
                stats: OutputStats {
                    encode_dropped_frames: Some(0),
                    ..OutputStats::new()
                },
                progress: None,
                file_id,
            };
            output.progress = output.child.stdout.take().map(progress::Reader::start);
            let stdin = output.child.stdin.take().expect("ffmpeg stdin is piped");
            let mut stderr = output.child.stderr.take().expect("ffmpeg stderr is piped");
            output.stderr = Some(
                thread::Builder::new()
                    .spawn(move || {
                        let mut text = String::new();
                        let _ = stderr.read_to_string(&mut text);
                        text
                    })
                    .map_err(|source| OutputError::Io {
                        stream: "ffmpeg stderr reader",
                        source,
                    })?,
            );
            // FFmpeg probes and reads the inputs independently. Each writer must be
            // able to make progress while the other waits for FFmpeg to read.
            output.video =
                Some(
                    InputWriter::spawn("video", stdin).map_err(|source| OutputError::Io {
                        stream: "video",
                        source,
                    })?,
                );
            for pipe in pipes {
                output
                    .audio
                    .push(
                        InputWriter::spawn("audio", pipe).map_err(|source| OutputError::Io {
                            stream: "audio",
                            source,
                        })?,
                    );
            }
            Ok(output)
        }
    }

    pub fn record_mp4(config: FfmpegConfig, path: impl AsRef<Path>) -> Result<Self, OutputError> {
        Self::record_mp4_filtered(config, path.as_ref(), None)
    }

    pub(crate) fn record_mp4_filtered(
        mut config: FfmpegConfig,
        path: &Path,
        video_filter: Option<&str>,
    ) -> Result<Self, OutputError> {
        config.record_format = RecordFormat::Mp4;
        Self::new_filtered(
            config,
            OutputTarget::File(path.to_path_buf()),
            video_filter,
            None,
        )
    }

    pub fn stream_url(mut config: FfmpegConfig, url: &str) -> Result<Self, OutputError> {
        let parsed = StreamUrl::parse(url)?;
        if parsed.is_whip() {
            return Err(crate::whip::WhipError::ManagedTransportRequired.into());
        }
        config
            .extra_output_args
            .extend(["-stats_period", "0.5", "-progress", "pipe:1"].map(String::from));
        Self::new(config, OutputTarget::Stream(parsed))
    }

    pub fn record_file(config: FfmpegConfig, path: impl AsRef<Path>) -> Result<Self, OutputError> {
        config.check_extension(path.as_ref())?;
        Self::new(config, OutputTarget::File(path.as_ref().to_path_buf()))
    }

    pub fn stream_rtmp(mut config: FfmpegConfig, url: &str) -> Result<Self, OutputError> {
        config
            .extra_output_args
            .extend(["-stats_period", "0.5", "-progress", "pipe:1"].map(String::from));
        let parsed = RtmpUrl::parse(url)?;
        Self::new(config, OutputTarget::Rtmp(parsed))
    }

    pub fn config(&self) -> &FfmpegConfig {
        &self.config
    }

    pub fn target(&self) -> &OutputTarget {
        &self.target
    }

    pub fn targets_file(&self, path: &Path) -> bool {
        matches!(&self.target, OutputTarget::File(target)
            if targets_recording(target, self.file_id, path))
    }

    pub fn stats(&self) -> OutputStats {
        let mut stats = self.stats.clone();
        if let Some(reader) = &self.progress {
            (stats.actual_fps, stats.actual_bitrate_kbps) = reader.rates();
        }
        stats
    }
    pub fn write_video_frame(&mut self, frame: &Frame) -> Result<(), OutputError> {
        if self.finished {
            return Err(OutputError::AlreadyFinished);
        }
        validate_frame(frame, self.config.width, self.config.height)?;
        #[cfg(windows)]
        self.session.check()?;
        self.video
            .as_ref()
            .ok_or(OutputError::AlreadyFinished)?
            .send(frame.data.clone())?;
        self.stats.record_video(frame.data.len());
        Ok(())
    }

    pub fn write_audio(&mut self, samples: &[f32]) -> Result<(), OutputError> {
        if self.finished {
            return Err(OutputError::AlreadyFinished);
        }
        self.validate_tracks(&[samples])?;
        #[cfg(windows)]
        self.session.check()?;
        self.write_tracks(&[samples])
    }

    fn validate_tracks(&self, tracks: &[&[f32]]) -> Result<(), OutputError> {
        let channels = self.config.channels as usize;
        if tracks.len() != self.audio.len()
            || tracks
                .iter()
                .any(|samples| samples.len() != tracks[0].len() || samples.len() % channels != 0)
        {
            return Err(OutputError::InvalidConfig(format!(
                "expected {} aligned audio blocks of {} channels",
                self.audio.len(),
                channels
            )));
        }
        Ok(())
    }

    fn write_tracks(&mut self, tracks: &[&[f32]]) -> Result<(), OutputError> {
        let mut byte_count = 0;
        for (writer, &samples) in self.audio.iter().zip(tracks) {
            let mut bytes = Vec::with_capacity(samples.len() * 4);
            for sample in samples {
                let value = flat_audio::sanitize_sample(*sample).clamp(-1.0, 1.0);
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            byte_count += bytes.len();
            writer.send(bytes)?;
        }
        self.stats.record_audio(byte_count);
        Ok(())
    }

    pub fn write_frame_with_audio(
        &mut self,
        frame: &Frame,
        audio: &[f32],
    ) -> Result<(), OutputError> {
        if !matches!(self.target, OutputTarget::File(_)) {
            return self.write_realtime_frame(frame, audio);
        }
        self.validate_tracks(&[audio])?;
        self.write_video_frame(frame)?;
        self.write_tracks(&[audio])
    }

    /// Queues a complete frame and its audio or drops both if an input is backed up.
    pub fn write_realtime_frame(
        &mut self,
        frame: &Frame,
        audio: &[f32],
    ) -> Result<(), OutputError> {
        self.write_realtime_tracks(frame, &[audio])
    }

    /// One PCM slice per selected track, in ascending track number order.
    pub fn write_realtime_tracks(
        &mut self,
        frame: &Frame,
        tracks: &[&[f32]],
    ) -> Result<(), OutputError> {
        const MAX_VIDEO_BYTES: usize = 128 * 1024 * 1024;
        const MAX_AUDIO_BYTES: usize = 16 * 1024 * 1024;
        let video = self.video.as_ref().ok_or(OutputError::AlreadyFinished)?;

        self.validate_tracks(tracks)?;
        // Bound low-resolution latency as well as total queue memory.
        let limit = if matches!(self.target, OutputTarget::File(_)) {
            MAX_VIDEO_BYTES
        } else {
            MAX_VIDEO_BYTES.min(frame.data.len().saturating_mul(60))
        };
        if video.backlogged(frame.data.len(), limit)
            || self.audio.iter().zip(tracks).any(|(writer, audio)| {
                writer.backlogged(
                    std::mem::size_of_val(*audio),
                    MAX_AUDIO_BYTES / self.audio.len(),
                )
            })
        {
            #[cfg(windows)]
            self.session.check()?;
            self.stats.record_drop();
            self.stats.encode_dropped_frames = self
                .stats
                .encode_dropped_frames
                .map(|n| n.saturating_add(1));
            return Ok(());
        }
        self.write_video_frame(frame)?;
        self.write_tracks(tracks)
    }

    #[cfg(not(windows))]
    fn wait_for_exit(&mut self) -> io::Result<std::process::ExitStatus> {
        if let OutputTarget::Rtmp(_) | OutputTarget::Stream(_) = &self.target {
            let deadline = std::time::Instant::now() + STREAM_FINISH_TIMEOUT;
            loop {
                if let Some(status) = self.child.try_wait()? {
                    return Ok(status);
                }
                if std::time::Instant::now() >= deadline {
                    self.child.kill()?;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        self.child.wait()
    }

    #[cfg(not(windows))]
    pub fn finish(mut self) -> Result<OutputStats, OutputError> {
        // Signal both writers before waiting. They drain queued data and close
        // their pipes so FFmpeg can flush encoders and finalize the container.
        for writer in self.video.iter_mut().chain(&mut self.audio) {
            writer.close();
        }
        let status = self.wait_for_exit().map_err(|_| OutputError::ReapFailed)?;
        self.finished = true;
        let video = self.video.take().map(InputWriter::join).transpose();
        let audio = self
            .audio
            .drain(..)
            .map(InputWriter::join)
            .collect::<Result<Vec<_>, _>>();
        let stderr = self
            .stderr
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        if !status.success() {
            return Err(OutputError::FfmpegFailed {
                status: status.to_string(),
                stderr: self.config.failure_detail(&self.target, &stderr),
            });
        }
        video?;
        audio?;
        self.stats.finish();
        Ok(self.stats.clone())
    }
}

fn same_file(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        matches!((left.metadata(), right.metadata()), (Ok(left), Ok(right))
            if (left.dev(), left.ino()) == (right.dev(), right.ino()))
    }
    #[cfg(not(unix))]
    {
        matches!((left.canonicalize(), right.canonicalize()), (Ok(left), Ok(right))
            if left == right)
    }
}

/// Opens `path` for writing without truncating it and returns its `(dev, ino)`
/// and whether this call created the file.
#[cfg(unix)]
fn open_output_file(path: &Path) -> io::Result<((u64, u64), bool)> {
    use std::os::unix::fs::MetadataExt;

    let (file, created) = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => (file, true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            (std::fs::OpenOptions::new().write(true).open(path)?, false)
        }
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    Ok(((metadata.dev(), metadata.ino()), created))
}

/// Returns true when writing to `candidate` would overwrite the recording.
///
/// Checks both the current recording path and the file identity cached
/// when recording started. The cached identity still matches after the
/// recording was renamed or when `candidate` is a hard link to it.
fn targets_recording(
    recording: &Path,
    recording_id: Option<RecordingId>,
    candidate: &Path,
) -> bool {
    if same_file(recording, candidate) {
        return true;
    }
    #[cfg(unix)]
    if let Some(id) = recording_id {
        use std::os::unix::fs::MetadataExt;

        return match candidate.metadata() {
            Ok(metadata) => (metadata.dev(), metadata.ino()) == id,
            // A missing file is created as a new inode by FFmpeg.
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            // The identity is unknown, so refuse rather than risk truncation.
            Err(_) => true,
        };
    }
    #[cfg(windows)]
    if let Some(id) = recording_id {
        return windows::matches_identity(candidate, id);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = recording_id;
    false
}

#[cfg(not(windows))]
impl Drop for FfmpegOutput {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            for writer in self.video.iter_mut().chain(&mut self.audio) {
                writer.close();
            }
            let _ = self.child.wait();
            for writer in self.video.take().into_iter().chain(self.audio.drain(..)) {
                let _ = writer.join();
            }
            if let Some(stderr) = self.stderr.take() {
                let _ = stderr.join();
            }
        }
    }
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn validate_uses_renderer_canvas_limit() {
        let with_size = |width: u32, height: u32| FfmpegConfig {
            width,
            height,
            ..FfmpegConfig::from_output_config(&flat_core::OutputConfig::default(), "ffmpeg")
        };
        // 長辺 <= 7680 かつ 短辺 <= 4320(向きは問わない)。8192x4320 は旧上限 16384 では通っていた
        for (w, h) in [
            (8192, 4320),
            (4320, 8192),
            (7682, 2),
            (2, 7682),
            (4322, 4322),
            (0, 2),
        ] {
            assert!(with_size(w, h).validate().is_err(), "{w}x{h}");
        }
        for (w, h) in [(7680, 4320), (4320, 7680), (2, 2)] {
            assert!(with_size(w, h).validate().is_ok(), "{w}x{h}");
        }
    }

    #[test]
    fn renamed_recording_is_detected_by_cached_identity() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("a.mp4");
        let renamed = dir.path().join("b.mp4");
        let (id, created) = open_output_file(&original).unwrap();
        assert!(created);
        std::fs::rename(&original, &renamed).unwrap();

        assert!(original.metadata().is_err());
        assert!(!same_file(&original, &renamed));
        assert!(targets_recording(&original, Some(id), &renamed));
    }

    #[test]
    fn hard_link_to_recording_is_detected_by_cached_identity() {
        let dir = tempfile::tempdir().unwrap();
        let recording = dir.path().join("a.mp4");
        let alias = dir.path().join("c.mp4");
        let (id, _) = open_output_file(&recording).unwrap();
        std::fs::hard_link(&recording, &alias).unwrap();
        std::fs::rename(&recording, dir.path().join("moved.mp4")).unwrap();

        assert!(targets_recording(&recording, Some(id), &alias));
    }

    #[test]
    fn unrelated_files_are_not_treated_as_recording() {
        let dir = tempfile::tempdir().unwrap();
        let recording = dir.path().join("a.mp4");
        let other = dir.path().join("other.mp4");
        let missing = dir.path().join("missing.mp4");
        let (id, _) = open_output_file(&recording).unwrap();
        std::fs::write(&other, b"clip").unwrap();

        assert!(!targets_recording(&recording, Some(id), &other));
        assert!(!targets_recording(&recording, Some(id), &missing));
        assert!(targets_recording(&recording, Some(id), &recording));
    }

    #[test]
    fn existing_recording_file_keeps_its_contents_and_identity() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        std::fs::write(&path, b"existing").unwrap();
        let metadata = path.metadata().unwrap();
        let (id, created) = open_output_file(&path).unwrap();

        assert!(!created);
        assert_eq!(id, (metadata.dev(), metadata.ino()));
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
    }
}

#[cfg(unix)]
#[test]
fn encoder_flags_and_gop() {
    let mut config = FfmpegConfig::new(320, 180, 24);
    config.keyframe_interval_secs = 3;
    for (kind, name) in ENCODERS {
        config.encoder = kind;
        let args = config.encoding_args(&[(1, "pipe:3".into())]).unwrap();
        assert!(args.windows(2).any(|w| w == ["-c:v", name]));
        assert!(args.windows(2).any(|w| w == ["-g", "72"]));
        assert!(args
            .windows(4)
            .any(|w| w == ["-b:v", "6000k", "-maxrate", "6000k"]));
        assert_eq!(
            args.windows(2).any(|w| w == ["-bufsize", "12000k"]),
            kind != VideoToolbox
        );
        if kind == Vaapi {
            assert_eq!(args.iter().filter(|a| *a == "-rc_mode").count(), 1);
            assert!(args.contains(&"format=nv12,hwupload".into()));
        }
    }
}

#[cfg(unix)]
#[test]
fn vaapi_effort_option_depends_on_codec() {
    for (video_codec, effort) in [
        (VideoCodec::H264, "-quality"),
        (VideoCodec::H265, "-compression_level"),
        (VideoCodec::Av1, "-compression_level"),
    ] {
        let config = FfmpegConfig {
            encoder: Vaapi,
            video_codec,
            ..Default::default()
        };
        let args = config.encoding_args(&[]).unwrap();
        assert!(args.windows(2).any(|pair| pair == [effort, "6"]));
        assert_eq!(
            args.iter()
                .filter(|s| matches!(s.as_str(), "-quality" | "-compression_level"))
                .count(),
            1
        );
    }
}

#[test]
fn encoder_priority_and_names() {
    let kinds = parse_available_encoders(
        " V..... libx264rgb\n V..... h264_qsv\n V....D h264_nvenc\n V..... libx264",
    );
    assert_eq!(kinds, [Nvenc, Qsv, X264]);
    assert_eq!(
        resolve_encoder(Auto, &[X264, Qsv, Amf, VideoToolbox]),
        VideoToolbox
    );
    assert_eq!(resolve_encoder(Auto, &[]), X264);
    assert_eq!(resolve_encoder(Qsv, &kinds), Qsv);
}

#[test]
fn auto_encoder_uses_x264_when_either_dimension_is_small() {
    let available = [Nvenc, X264];
    for (width, height) in [(108, 192), (254, 512), (512, 254)] {
        assert_eq!(resolve_auto_encoder(width, height, &available), X264);
    }
    for (width, height) in [(256, 256), (1920, 1080)] {
        assert_eq!(resolve_auto_encoder(width, height, &available), Nvenc);
    }
}

#[cfg(unix)]
#[test]
fn record_mapping_preserves_single_and_labels_sparse_tracks() {
    let mut config = FfmpegConfig::new(320, 180, 24);
    let inputs = [(1, "pipe:3".into()), (6, "pipe:5".into())];
    assert_eq!(config.encoding_args(&inputs[..1]).unwrap().join(" "),
        "-hide_banner -loglevel error -nostdin -y -f rawvideo -pix_fmt rgba -s 320x180 -r 24 -i pipe:0 -probesize 32 -analyzeduration 1 -f f32le -ar 48000 -ac 2 -i pipe:3 -map 0:v:0 -map 1:a:0 -c:v libx264 -g 48 -b:v 6000k -maxrate 6000k -bufsize 12000k -x264-params filler=1 -r 24 -c:a aac -b:a 160k -ar 48000 -ac 2 -preset veryfast -pix_fmt yuv420p");
    let mp4 = config.encoding_args(&inputs).unwrap();
    assert!(mp4
        .windows(2)
        .any(|w| w == ["-metadata:s:a:1", "handler_name=Track 6"]));
    config.record_format = RecordFormat::Mkv;
    let args = config.encoding_args(&inputs).unwrap().join(" ");
    assert!(args.contains("-i pipe:5 -map 0:v:0 -map 1:a:0 -metadata:s:a:0 title=Track 1 -map 2:a:0 -metadata:s:a:1 title=Track 6"));
}

#[cfg(unix)]
#[test]
fn invalid_track_blocks_are_rejected_before_queuing_video() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = FfmpegConfig::new(160, 90, 10);
    config.record_audio_tracks = 33;
    let mut output = FfmpegOutput::record_mp4(config, dir.path().join("tracks.mp4")).unwrap();
    let frame = Frame::new(160, 90);
    for blocks in [
        vec![&[0.0; 2][..]],
        vec![&[0.0; 2], &[0.0; 4]],
        vec![&[0.0], &[0.0]],
    ] {
        assert!(output.write_realtime_tracks(&frame, &blocks).is_err());
        assert_eq!(output.stats().video_frames, 0);
    }
    output
        .write_realtime_tracks(&frame, &[&[0.0; 9600], &[0.25; 9600]])
        .unwrap();
    output.finish().unwrap();
}

#[cfg(unix)]
#[test]
fn extended_encoder_flags() {
    let x264 = "ultrafast ultrafast superfast superfast veryfast faster fast fast medium slow slow slower veryslow veryslow";
    let nvenc = "p1 p1 p1 p2 p2 p2 p4 p3 p4 p6 p5 p6 p6 p7";
    for ((preset, native), p) in flat_core::ENCODER_PRESETS
        .into_iter()
        .zip(x264.split_whitespace())
        .zip(nvenc.split_whitespace())
    {
        for (encoder, _) in ENCODERS {
            let mut config = FfmpegConfig::new(3840, 2160, 60);
            config.encoder = encoder;
            config.preset = preset.into();
            let args = config.encoding_args(&[(1, "pipe:3".into())]).unwrap();
            assert!(args.windows(2).any(|w| w == ["-maxrate", "6000k"]));
            assert_eq!(
                args.windows(2).any(|w| w == ["-bufsize", "12000k"]),
                encoder != VideoToolbox
            );
            let expected = match encoder {
                X264 => ["-preset", native],
                Nvenc => ["-preset", p],
                Qsv => [
                    "-preset",
                    if matches!(native, "ultrafast" | "superfast") {
                        "veryfast"
                    } else {
                        native
                    },
                ],
                Amf => [
                    "-quality",
                    match native {
                        "slow" | "slower" | "veryslow" => "quality",
                        "fast" | "medium" => "balanced",
                        _ => "speed",
                    },
                ],
                Vaapi => {
                    assert!(args.windows(2).any(|pair| pair == ["-rc_mode", "CBR"]));
                    [
                        "-quality",
                        match native {
                            "ultrafast" | "superfast" => "7",
                            "veryfast" | "faster" => "6",
                            "fast" | "medium" => "4",
                            "slow" => "3",
                            "slower" => "2",
                            _ => "1",
                        },
                    ]
                }
                VideoToolbox => ["-realtime", if native == "veryslow" { "0" } else { "1" }],
                Auto => unreachable!(),
            };
            assert!(
                args.windows(2).any(|pair| pair == expected),
                "{preset} {encoder:?}"
            );
            if matches!(preset, "realtime_ultra" | "low_latency") {
                let tune = match encoder {
                    X264 => ["-tune", "zerolatency"],
                    Nvenc => ["-tune", "ll"],
                    _ => ["-bf", "0"],
                };
                assert!(args.windows(2).any(|pair| pair == tune));
            }
        }
    }
}
#[cfg(all(test, unix))]
mod codec_tests {
    use super::*;
    use AudioCodec::*;
    use RecordFormat::*;
    use VideoCodec::*;

    #[test]
    fn srt_codec_matrix() {
        let url = StreamUrl::parse("srt://localhost:9000").unwrap();
        let mut config = FfmpegConfig::new(640, 480, 30);
        for video in [H264, H265, Vp9, Av1] {
            for audio in [Aac, Opus, Flac, Alac, Pcm] {
                config.video_codec = video;
                config.audio_codec = audio;
                let result = config.validate_stream(&url);
                if matches!(video, H264 | H265) && matches!(audio, Aac | Opus) {
                    result.unwrap();
                } else {
                    assert!(result.unwrap_err().to_string().contains("SRT (MPEG-TS)"));
                }
            }
        }
    }

    #[test]
    fn encoder_must_be_listed_for_selected_codec() {
        let mut config = FfmpegConfig::new(640, 480, 30);
        for (video, kind, name) in [
            (Av1, X264, "libsvtav1"),
            (H265, X264, "libx265"),
            (Vp9, Nvenc, "libvpx-vp9"),
            (Av1, Nvenc, "av1_nvenc"),
            (H264, Auto, "libx264"),
        ] {
            config.video_codec = video;
            config.encoder = kind;
            for listing in [
                "",
                " V..... nonexistent_encoder",
                &format!(" V..... {name}_other"),
            ] {
                let error = select_encoder(&config, listing, false).unwrap_err();
                assert!(matches!(error, OutputError::InvalidConfig(msg) if msg.contains(name)));
            }
            let selected = select_encoder(&config, &format!(" V..... {name}"), false).unwrap();
            assert_eq!(video_encoder(video, selected), name);
        }
        assert_eq!(parse_for_video(" V..... libsvtav1", Av1), [X264]);
        assert_eq!(parse_for_video(" V..... libvpx-vp9", Vp9), [X264]);
    }

    #[test]
    fn codecs_and_containers() {
        let rtmp = StreamUrl::parse("rtmp://localhost/live/test").unwrap();
        for (video, name) in [
            (H264, "libx264"),
            (H265, "libx265"),
            (Av1, "libsvtav1"),
            (Vp9, "libvpx-vp9"),
        ] {
            for (audio, sound) in [
                (Aac, "aac"),
                (Opus, "libopus"),
                (Flac, "flac"),
                (Alac, "alac"),
                (Pcm, "pcm_s16le"),
            ] {
                let config = OutputConfig {
                    video_codec: video,
                    audio_codec: audio,
                    record_format: Mkv,
                    ..Default::default()
                };
                let mut ff = FfmpegConfig::from_output_config(&config, "ffmpeg");
                ff.encoder = X264;
                let args = ff.encoding_args(&[(1, "pipe:3".into())]).unwrap().join(" ");
                assert!(args.contains(&format!("-c:v {name} ")));
                assert!(args.contains("-b:v 6000k"));
                assert!(args.contains(&format!("-c:a {sound} ")));
                assert_eq!(args.contains("-b:a 160k"), matches!(audio, Aac | Opus));
                assert!(!args.contains("hvc1"));
                assert_eq!(
                    ff.validate_stream(&rtmp).is_ok(),
                    audio == Aac && video == H264
                );
                for (container, ok) in [
                    (Mkv, true),
                    (Mp4, video != Vp9 && audio != Pcm),
                    (Webm, matches!(video, Vp9 | Av1) && audio == Opus),
                    (Flv, video == H264 && audio == Aac),
                ] {
                    assert_eq!(
                        validate_codec_container_compatibility(container, video, audio).is_ok(),
                        ok
                    );
                    if ok {
                        ff.record_format = container;
                        let args = ff.encoding_args(&[(1, "pipe:3".into())]).unwrap().join(" ");
                        assert_eq!(
                            args.contains("-tag:v hvc1"),
                            container == Mp4 && video == H265
                        );
                        if container == Mp4 && video == H264 {
                            assert!(args.contains("-x264-params filler=1"));
                            assert!(!args.contains("-nal-hrd cbr"));
                        }
                        assert!(args.contains(&format!("-c:v {name} ")));
                        assert!(args.contains(&format!("-c:a {sound} ")));
                    }
                }
            }
        }
    }

    #[test]
    fn encoder_matrix() {
        for (kind, names) in [
            (Auto, ["libx264", "libx265", "libsvtav1"]),
            (X264, ["libx264", "libx265", "libsvtav1"]),
            (Nvenc, ["h264_nvenc", "hevc_nvenc", "av1_nvenc"]),
            (Amf, ["h264_amf", "hevc_amf", "av1_amf"]),
            (Qsv, ["h264_qsv", "hevc_qsv", "av1_qsv"]),
            (Vaapi, ["h264_vaapi", "hevc_vaapi", "av1_vaapi"]),
            (
                VideoToolbox,
                ["h264_videotoolbox", "hevc_videotoolbox", "libsvtav1"],
            ),
        ] {
            assert_eq!([H264, H265, Av1].map(|v| video_encoder(v, kind)), names);
            assert_eq!(video_encoder(Vp9, kind), "libvpx-vp9");
        }
        assert_eq!(
            parse_for_video(" V..... hevc_qsv\n V..... h264_nvenc", H265),
            vec![Qsv]
        );
    }
}
