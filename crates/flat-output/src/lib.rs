pub mod texture_share;
pub mod bitrate_adapt;
pub use bitrate_adapt::*;
pub mod ffmpeg;
pub mod highlight;
pub mod rtmp;
pub mod stats;
pub mod virtual_cam;
pub mod whip;

pub use ffmpeg::{
    detect_available_encoders, parse_available_encoders, resolve_encoder, FfmpegConfig,
    validate_codec_container_compatibility, FfmpegOutput, OutputTarget,
};
pub use highlight::{
    format_session_subtitles, format_vtt, SubtitleFormat, format_srt, slice_cues_for_window, ClipOrientation, ExportInfo, HighlightRingBuffer, SubtitleCue,
};
pub use rtmp::{validate_rtmp_url, validate_stream_url, RtmpUrl, StreamUrl};
pub use stats::{OutputStats, RecordingFileResult};
pub use ffmpeg::remux_to_mp4;
pub use virtual_cam::{
    build_virtual_camera_args, default_virtual_camera_device, detect_virtual_camera_capability,
    validate_virtual_camera_device, validate_virtual_camera_device_for, VirtualCameraBackend,
    VirtualCameraCapability, VirtualCameraConfig, VirtualCameraOutput,
};

use thiserror::Error;

impl std::fmt::Debug for OutputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FfmpegFailed { .. } => f.write_str("FfmpegFailed(***)"),
            Self::InvalidRtmpUrl(_) => f.write_str("InvalidRtmpUrl(***)"),
            other => std::fmt::Display::fmt(other, f),
        }
    }
}

#[derive(Error)]
pub enum OutputError {
    #[error("{0}")]
    Whip(#[from] whip::WhipError),
    #[error("invalid RTMP URL: {0}")]
    InvalidRtmpUrl(String),
    #[error("ffmpeg binary not found: {0}")]
    FfmpegNotFound(String),
    #[error("failed to spawn ffmpeg `{bin}`: {source}")]
    FfmpegSpawn {
        bin: String,
        #[source]
        source: std::io::Error,
    },
    #[error("ffmpeg exited with status {status}: {stderr}")]
    FfmpegFailed { status: String, stderr: String },
    #[error("failed to write {stream}: {source}")]
    Io {
        stream: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("frame dimensions {got_w}x{got_h} do not match expected {expected_w}x{expected_h}")]
    FrameSizeMismatch {
        got_w: u32,
        got_h: u32,
        expected_w: u32,
        expected_h: u32,
    },
    #[error("invalid output configuration: {0}")]
    InvalidConfig(String),
    #[error("could not confirm ffmpeg termination")]
    ReapFailed,
    #[error("ffmpeg output timed out")]
    TimedOut,
    #[error("output has already finished")]
    AlreadyFinished,
}

#[cfg(test)]
mod tests {
    use super::*;
    use flat_core::{OutputConfig, PresetKind, Project};
    use flat_render::Frame;
    #[cfg(unix)]
    use std::process::Command;

    fn base_config(width: u32, height: u32, fps: u32) -> FfmpegConfig {
        let mut config = FfmpegConfig::new(width, height, fps);
        config.video_bitrate_kbps = 500;
        config.audio_bitrate_kbps = 96;
        config.preset = "ultrafast".to_string();
        config
    }

    #[cfg(unix)]
    fn ffprobe_stream(
        path: &std::path::Path,
        selector: &str,
    ) -> std::collections::HashMap<String, String> {
        let output = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                selector,
                "-show_entries",
                "stream=codec_name,width,height",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(path)
            .output()
            .expect("ffprobe should be runnable");
        assert!(
            output.status.success(),
            "ffprobe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut map = std::collections::HashMap::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some((key, value)) = line.split_once('=') {
                map.insert(key.trim().to_string(), value.trim().to_string());
            }
        }
        map
    }

    #[cfg(unix)]
    fn ffprobe_duration(path: &std::path::Path) -> f64 {
        let output = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "default=noprint_wrappers=1:nokey=1",
            ])
            .arg(path)
            .output()
            .expect("ffprobe should be runnable");
        assert!(
            output.status.success(),
            "ffprobe duration failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<f64>()
            .unwrap_or(0.0)
    }

    #[test]
    fn ffmpeg_config_from_project_output_config() {
        let mut project = Project::from_preset(PresetKind::GameStream);
        project.output = OutputConfig {
            width: 320,
            height: 180,
            fps: 30,
            ..OutputConfig::default()
        };
        let config = FfmpegConfig::from_output_config(&project.output, "ffmpeg");
        assert_eq!(config.width, 320);
        assert_eq!(config.height, 180);
        assert_eq!(config.fps, 30);
        assert_eq!(config.sample_rate, 48_000);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn invalid_ffmpeg_config_rejected() {
        let mut config = base_config(161, 90, 30);
        assert!(matches!(
            config.validate(),
            Err(OutputError::InvalidConfig(_))
        ));
        config.width = 160;
        config.fps = 0;
        assert!(matches!(
            config.validate(),
            Err(OutputError::InvalidConfig(_))
        ));
        config.fps = 30;
        config.ffmpeg_bin = String::new();
        assert!(matches!(
            config.validate(),
            Err(OutputError::InvalidConfig(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn missing_ffmpeg_record_and_rtmp_return_safe_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = base_config(160, 90, 10);
        config.ffmpeg_bin = "definitely-missing-flat-ffmpeg".to_string();
        let out_path = dir.path().join("missing.mp4");
        let record_err = FfmpegOutput::record_mp4(config.clone(), &out_path).err();
        assert!(matches!(record_err, Some(OutputError::FfmpegNotFound(_))));

        let rtmp_err =
            FfmpegOutput::stream_rtmp(config.clone(), "rtmp://localhost:1935/live/key").err();
        assert!(matches!(rtmp_err, Some(OutputError::FfmpegNotFound(_))));
    }

    #[cfg(not(any(unix, windows)))]
    #[test]
    fn recording_and_streaming_report_unsupported_audio_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recording.mp4");
        let config = base_config(160, 90, 10);
        let record = FfmpegOutput::record_mp4(config.clone(), &path);
        let stream = FfmpegOutput::stream_rtmp(config, "rtmp://localhost:1935/live/key");
        for result in [record, stream] {
            assert!(matches!(
                result,
                Err(OutputError::InvalidConfig(message))
                    if message == "audio pipe output is currently supported on Unix only"
            ));
        }
        assert!(!path.exists());
    }

    #[test]
    fn invalid_rtmp_url_rejected_before_spawn() {
        let config = base_config(160, 90, 10);
        for url in [
            "http://example.com/live",
            "rtmp://",
            "rtmp://host:bad/live",
            "rtmp://host/live key",
            "",
        ] {
            let err = FfmpegOutput::stream_rtmp(config.clone(), url).err();
            assert!(
                matches!(err, Some(OutputError::InvalidRtmpUrl(_))),
                "expected invalid URL for {url:?}, got {err:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn recording_containers_use_compatible_codecs() {
        use flat_core::RecordFormat::*;
        let dir = tempfile::tempdir().unwrap();
        for (format, file, video, audio) in [
            (Mkv, "clip.mkv", "h264", "aac"),
            (Flv, "clip.flv", "h264", "aac"),
            (Webm, "clip.webm", "vp9", "opus"),
        ] {
            let mut config = base_config(160, 90, 10);
            config.record_format = format;
            let path = dir.path().join(file);
            let mut output = FfmpegOutput::record_file(config, &path).unwrap();
            let frame = Frame::filled(160, 90, [0, 42, 84, 255]);
            for _ in 0..3 {
                output
                    .write_frame_with_audio(&frame, &vec![0.0; 9600])
                    .unwrap();
            }
            output.finish().unwrap();
            assert_eq!(ffprobe_stream(&path, "v:0")["codec_name"], video);
            assert_eq!(ffprobe_stream(&path, "a:0")["codec_name"], audio);
        }
    }

    #[cfg(unix)]
    #[test]
    fn record_mp4_with_real_ffmpeg_and_ffprobe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recording.mp4");
        let config = base_config(160, 90, 10);
        let mut output = FfmpegOutput::record_mp4(config, &path).unwrap();
        let audio_per_frame = vec![0.05f32; (48_000 * 2 / 10) as usize];
        for i in 0..4u8 {
            let frame = Frame::filled(160, 90, [20 + i * 40, 60, 120, 255]);
            output
                .write_frame_with_audio(&frame, &audio_per_frame)
                .unwrap();
        }
        let stats = output.finish().unwrap();
        assert_eq!(stats.video_frames, 4);
        assert_eq!(stats.audio_blocks, 4);
        assert!(stats.bytes_written > 0);
        assert!(!stats.live);
        assert!(path.exists());
        assert!(std::fs::metadata(&path).unwrap().len() > 500);

        let video = ffprobe_stream(&path, "v:0");
        assert_eq!(video.get("codec_name").map(String::as_str), Some("h264"));
        assert_eq!(video.get("width").map(String::as_str), Some("160"));
        assert_eq!(video.get("height").map(String::as_str), Some("90"));
        let audio = ffprobe_stream(&path, "a:0");
        assert_eq!(audio.get("codec_name").map(String::as_str), Some("aac"));
        let duration = ffprobe_duration(&path);
        assert!(
            duration > 0.2 && duration < 1.2,
            "unexpected duration {duration}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn record_rejects_mismatched_frame_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mismatch.mp4");
        let config = base_config(160, 90, 10);
        let mut output = FfmpegOutput::record_mp4(config, &path).unwrap();
        let wrong = Frame::filled(80, 45, [255, 0, 0, 255]);
        let err = output.write_video_frame(&wrong);
        assert!(matches!(err, Err(OutputError::FrameSizeMismatch { .. })));
        let odd_audio = vec![0.0f32; 3];
        assert!(matches!(
            output.write_audio(&odd_audio),
            Err(OutputError::InvalidConfig(_))
        ));
    }

    #[test]
    fn highlight_ring_buffer_keeps_last_n_seconds() {
        let mut ring = HighlightRingBuffer::new(0.5, 10, 48_000, 2);
        assert_eq!(ring.capacity_frames(), 5);
        assert_eq!(ring.fps(), 10);
        assert!(ring.is_empty());
        for i in 0..10u8 {
            let frame = Frame::filled(16, 10, [i, 0, 0, 255]);
            ring.push_frame(frame).unwrap();
        }
        assert_eq!(ring.len(), 5);
        assert_eq!(ring.total_pushed(), 10);
        assert!((ring.duration_secs() - 0.5).abs() < 1e-5);
        let frames = ring.snapshot_frames();
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[0].pixel(0, 0).unwrap(), [5, 0, 0, 255]);
        assert_eq!(frames[4].pixel(0, 0).unwrap(), [9, 0, 0, 255]);
        assert_eq!(ring.entries().count(), 5);
        ring.clear();
        assert!(ring.is_empty());
    }

    #[test]
    fn highlight_ring_buffer_rejects_bad_frames() {
        let mut ring = HighlightRingBuffer::new(1.0, 10, 48_000, 2);
        assert!(matches!(
            ring.push_frame(Frame::new(0, 0)),
            Err(OutputError::InvalidConfig(_))
        ));
        ring.push_frame(Frame::filled(16, 10, [0, 0, 0, 255]))
            .unwrap();
        let err = ring.push_frame(Frame::filled(20, 10, [0, 0, 0, 255]));
        assert!(matches!(err, Err(OutputError::FrameSizeMismatch { .. })));
        let empty_ring = HighlightRingBuffer::new(1.0, 10, 48_000, 2);
        let err = empty_ring.export_mp4(
            std::env::temp_dir().join("unused-empty.mp4"),
            ClipOrientation::Landscape,
            &base_config(160, 90, 10),
        );
        assert!(matches!(err, Err(OutputError::InvalidConfig(_))));
    }

    #[cfg(unix)]
    #[test]
    fn highlight_export_landscape_and_portrait_mp4() {
        let dir = tempfile::tempdir().unwrap();
        let mut ring = HighlightRingBuffer::new(0.5, 10, 48_000, 2);
        for i in 0..6u8 {
            let frame = Frame::filled(160, 90, [30 + i * 20, 80, 160, 255]);
            let audio = vec![0.1f32; (48_000 * 2 / 10) as usize];
            ring.push_frame_with_audio(frame, &audio).unwrap();
        }
        assert_eq!(ring.len(), 5);
        assert_eq!(
            ring.orientation_dimensions(ClipOrientation::Landscape),
            Some((160, 90))
        );
        assert_eq!(
            ring.orientation_dimensions(ClipOrientation::Portrait),
            Some((90, 160))
        );

        let base = base_config(160, 90, 10);
        let landscape_path = dir.path().join("clip-landscape.mp4");
        let info = ring.export_landscape_mp4(&landscape_path, &base).unwrap();
        assert_eq!(info.orientation, ClipOrientation::Landscape);
        assert_eq!((info.width, info.height), (160, 90));
        assert_eq!(info.frame_count, 5);
        assert_eq!(info.duration_ms, 500);
        assert_eq!(info.stats.video_frames, 5);
        let v = ffprobe_stream(&landscape_path, "v:0");
        assert_eq!(v.get("codec_name").map(String::as_str), Some("h264"));
        assert_eq!(v.get("width").map(String::as_str), Some("160"));
        assert_eq!(v.get("height").map(String::as_str), Some("90"));
        let a = ffprobe_stream(&landscape_path, "a:0");
        assert_eq!(a.get("codec_name").map(String::as_str), Some("aac"));

        let portrait_path = dir.path().join("clip-portrait.mp4");
        let info = ring.export_portrait_mp4(&portrait_path, &base).unwrap();
        assert_eq!(info.orientation, ClipOrientation::Portrait);
        assert_eq!((info.width, info.height), (90, 160));
        assert_eq!(info.duration_ms, 500);
        let v = ffprobe_stream(&portrait_path, "v:0");
        assert_eq!(v.get("codec_name").map(String::as_str), Some("h264"));
        assert_eq!(v.get("width").map(String::as_str), Some("90"));
        assert_eq!(v.get("height").map(String::as_str), Some("160"));
        let a = ffprobe_stream(&portrait_path, "a:0");
        assert_eq!(a.get("codec_name").map(String::as_str), Some("aac"));
        let duration = ffprobe_duration(&portrait_path);
        assert!(
            duration > 0.25 && duration < 1.0,
            "unexpected duration {duration}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn highlight_export_fills_missing_audio_with_silence() {
        let dir = tempfile::tempdir().unwrap();
        let mut ring = HighlightRingBuffer::new(0.3, 10, 48_000, 2);
        for i in 0..3u8 {
            ring.push_frame(Frame::filled(80, 46, [i * 50, 40, 80, 255]))
                .unwrap();
        }
        let path = dir.path().join("silent.mp4");
        let info = ring
            .export_portrait_mp4(&path, &base_config(80, 46, 10))
            .unwrap();
        // 80x46 -> portrait 46x80 (both even).
        assert_eq!((info.width, info.height), (46, 80));
        let v = ffprobe_stream(&path, "v:0");
        assert_eq!(v.get("width").map(String::as_str), Some("46"));
        assert_eq!(v.get("height").map(String::as_str), Some("80"));
        let a = ffprobe_stream(&path, "a:0");
        assert_eq!(a.get("codec_name").map(String::as_str), Some("aac"));
    }
}
