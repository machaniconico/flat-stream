use crate::ffmpeg::{FfmpegConfig, FfmpegOutput};
use crate::stats::OutputStats;
use crate::OutputError;
use flat_audio::BusOutputs;
use flat_core::OutputConfig;
use flat_render::Frame;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipOrientation {
    Landscape,
    Portrait,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportInfo {
    pub path: PathBuf,
    pub orientation: ClipOrientation,
    pub width: u32,
    pub height: u32,
    pub frame_count: usize,
    pub duration_ms: u64,
    pub stats: OutputStats,
    #[serde(default, rename = "subtitleCount")]
    pub subtitle_count: usize,
    #[serde(default, rename = "subtitlePath")]
    pub subtitle_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleFormat {
    Srt,
    Vtt,
}

impl SubtitleFormat {
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Vtt => "vtt",
        }
    }
}

pub fn format_vtt(cues: &[SubtitleCue]) -> String {
    render_subtitles(cues, SubtitleFormat::Vtt, false).0
}

pub fn format_session_subtitles(cues: &[SubtitleCue], format: SubtitleFormat) -> (String, usize) {
    render_subtitles(cues, format, true)
}

pub fn format_srt(cues: &[SubtitleCue]) -> String {
    render_srt(cues).0
}

fn render_srt(cues: &[SubtitleCue]) -> (String, usize) {
    render_subtitles(cues, SubtitleFormat::Srt, false)
}

fn render_subtitles(cues: &[SubtitleCue], format: SubtitleFormat, session: bool) -> (String, usize) {
    let mut origin = None;
    let (mut output, separator) = match format {
        SubtitleFormat::Srt => (String::new(), ','),
        SubtitleFormat::Vtt => (String::from("WEBVTT\n\n"), '.'),
    };
    let mut count = 0;
    for cue in cues {
        let text: String = cue
            .text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .collect();
        let text = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            continue;
        }
        let end_ms = if cue.end_ms <= cue.start_ms {
            cue.start_ms.saturating_add(100)
        } else {
            cue.end_ms
        };
        count += 1;
        let (start, end) = if session {
            let zero = *origin.get_or_insert(cue.start_ms);
            let start = cue.start_ms.saturating_sub(zero);
            (start, end_ms.saturating_sub(zero).max(start.saturating_add(100)))
        } else {
            (cue.start_ms, end_ms)
        };
        let text = match format {
            SubtitleFormat::Srt => {
                let _ = writeln!(output, "{count}");
                text
            }
            SubtitleFormat::Vtt => text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"),
        };
        let _ = writeln!(output, "{} --> {}\n{text}\n",
            timestamp(start, separator), timestamp(end, separator));
    }
    (output, count)
}

fn timestamp(ms: u64, separator: char) -> String {
    let seconds = ms / 1000;
    format!(
        "{:02}:{:02}:{:02}{separator}{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        ms % 1000
    )
}

pub fn slice_cues_for_window(
    cues: &[SubtitleCue],
    window_start_ms: u64,
    window_end_ms: u64,
) -> Vec<SubtitleCue> {
    if window_end_ms < window_start_ms {
        return Vec::new();
    }
    cues.iter()
        .filter(|cue| cue.end_ms >= window_start_ms && cue.start_ms <= window_end_ms)
        .map(|cue| {
            let relative = |ms: u64| ms.clamp(window_start_ms, window_end_ms) - window_start_ms;
            SubtitleCue {
                start_ms: relative(cue.start_ms),
                end_ms: relative(cue.end_ms),
                text: cue.text.clone(),
            }
        })
        .collect()
}

fn subtitles_filter(path: &str) -> String {
    // Escape the filter's option value first, then quote it for the filtergraph parser.
    let mut value = String::new();
    for c in path.chars() {
        if matches!(c, '\\' | ':' | '\'') {
            value.push('\\');
        }
        value.push(c);
    }
    format!("subtitles=filename='{}'", value.replace('\'', "'\\''"))
}

struct RingEntry {
    frame: Frame,
    audio: BusOutputs,
    clocked: bool,
    captured_at_ms: Option<u64>,
}

#[derive(Clone)]
pub struct HighlightRingBuffer {
    fps: u32,
    sample_rate: u32,
    channels: u16,
    capacity_frames: usize,
    entries: VecDeque<Arc<RingEntry>>,
    expected_size: Option<(u32, u32)>,
    total_pushed: u64,
}

impl HighlightRingBuffer {
    pub fn new(duration_secs: f32, fps: u32, sample_rate: u32, channels: u16) -> Self {
        let fps = fps.max(1);
        let duration = if duration_secs.is_finite() {
            duration_secs.clamp(0.1, 3600.0)
        } else {
            15.0
        };
        let capacity_frames = ((duration * fps as f32).ceil() as usize).max(1);
        let sample_rate = if sample_rate == 0 {
            48_000
        } else {
            sample_rate
        };
        let channels = if channels == 0 { 2 } else { channels.min(8) };
        Self {
            fps,
            sample_rate,
            channels,
            capacity_frames,
            entries: VecDeque::with_capacity(capacity_frames),
            expected_size: None,
            total_pushed: 0,
        }
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn capacity_frames(&self) -> usize {
        self.capacity_frames
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn duration_secs(&self) -> f32 {
        self.entries.len() as f32 / self.fps as f32
    }

    pub fn total_pushed(&self) -> u64 {
        self.total_pushed
    }

    pub fn expected_size(&self) -> Option<(u32, u32)> {
        self.expected_size
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn push_frame(&mut self, frame: Frame) -> Result<(), OutputError> {
        self.push_internal(frame, BusOutputs::default(), false, None)
    }

    pub fn push_frame_with_audio(
        &mut self,
        frame: Frame,
        audio: &[f32],
    ) -> Result<(), OutputError> {
        let cleaned: Vec<f32> = audio
            .iter()
            .map(|s| if s.is_finite() { *s } else { 0.0 })
            .collect();
        let audio = BusOutputs {
            record: cleaned,
            ..BusOutputs::default()
        };
        self.push_internal(frame, audio, false, None)
    }

    /// Stores all three buses. The recording bus must contain an interleaved,
    /// clocked block for this frame, which may vary by one sample per channel.
    pub fn push_frame_with_buses(
        &mut self,
        frame: Frame,
        audio: BusOutputs,
    ) -> Result<(), OutputError> {
        self.push_internal(frame, audio, true, None)
    }

    /// Stores a clocked frame with its capture time in epoch milliseconds.
    pub fn push_captured_frame(
        &mut self,
        frame: Frame,
        audio: BusOutputs,
        captured_at_ms: u64,
    ) -> Result<(), OutputError> {
        self.push_internal(frame, audio, true, Some(captured_at_ms))
    }

    pub fn capture_timestamps_ms(&self) -> impl Iterator<Item = Option<u64>> + '_ {
        self.entries.iter().map(|entry| entry.captured_at_ms)
    }

    pub fn duration_ms(&self) -> u64 {
        (self.entries.len() as u64 * 1000 + u64::from(self.fps) / 2) / u64::from(self.fps)
    }

    fn push_internal(
        &mut self,
        frame: Frame,
        audio: BusOutputs,
        clocked: bool,
        captured_at_ms: Option<u64>,
    ) -> Result<(), OutputError> {
        if !frame.is_valid() || frame.width == 0 || frame.height == 0 {
            return Err(OutputError::InvalidConfig(
                "cannot push an invalid frame into the highlight ring buffer".to_string(),
            ));
        }
        match self.expected_size {
            Some((w, h)) if w != frame.width || h != frame.height => {
                return Err(OutputError::FrameSizeMismatch {
                    got_w: frame.width,
                    got_h: frame.height,
                    expected_w: w,
                    expected_h: h,
                });
            }
            None => self.expected_size = Some((frame.width, frame.height)),
            _ => {}
        }
        self.entries.push_back(Arc::new(RingEntry {
            frame,
            audio,
            clocked,
            captured_at_ms,
        }));
        self.total_pushed += 1;
        while self.entries.len() > self.capacity_frames {
            self.entries.pop_front();
        }
        Ok(())
    }

    /// Returns the latest whole seconds of footage, or all retained frames for zero.
    pub fn snapshot_last_seconds(&self, seconds: u32) -> Self {
        if seconds == 0 {
            return self.clone();
        }
        let max_frames =
            (u128::from(seconds) * u128::from(self.fps)).min(self.capacity_frames as u128) as usize;
        self.snapshot_ending_at(self.total_pushed, max_frames)
    }

    /// Takes a cheap snapshot ending at an absolute frame count.
    pub fn snapshot_ending_at(&self, end: u64, max_frames: usize) -> Self {
        let first = self.total_pushed - self.entries.len() as u64;
        let end = end.clamp(first, self.total_pushed);
        let start = end.saturating_sub(max_frames as u64).max(first);
        let mut snapshot = self.clone();
        snapshot.entries = self
            .entries
            .range((start - first) as usize..(end - first) as usize)
            .cloned()
            .collect();
        snapshot.total_pushed = end;
        snapshot
    }

    pub fn frames(&self) -> impl Iterator<Item = &Frame> {
        self.entries.iter().map(|entry| &entry.frame)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&Frame, &[f32])> {
        self.entries
            .iter()
            .map(|entry| (&entry.frame, entry.audio.record.as_slice()))
    }

    pub fn bus_entries(&self) -> impl Iterator<Item = (&Frame, &BusOutputs)> {
        self.entries
            .iter()
            .map(|entry| (&entry.frame, &entry.audio))
    }

    pub fn snapshot_frames(&self) -> Vec<Frame> {
        self.entries
            .iter()
            .map(|entry| entry.frame.clone())
            .collect()
    }

    pub fn snapshot_audio(&self) -> Vec<Vec<f32>> {
        self.entries
            .iter()
            .map(|entry| entry.audio.record.clone())
            .collect()
    }

    pub fn orientation_dimensions(&self, orientation: ClipOrientation) -> Option<(u32, u32)> {
        let (src_w, src_h) = self.expected_size?;
        let (w, h) = match orientation {
            ClipOrientation::Landscape => (src_w.max(src_h), src_w.min(src_h)),
            ClipOrientation::Portrait => {
                if src_w >= src_h {
                    (src_h, src_w)
                } else {
                    (src_w, src_h)
                }
            }
        };
        Some((make_even(w), make_even(h)))
    }

    pub fn export_mp4(
        &self,
        path: impl AsRef<Path>,
        orientation: ClipOrientation,
        base_config: &FfmpegConfig,
    ) -> Result<ExportInfo, OutputError> {
        self.export_mp4_impl(path.as_ref(), orientation, base_config, None)
    }

    /// Exports an MP4 (9:16 in portrait) and a sidecar for valid, clip-relative cues.
    pub fn export_mp4_with_subtitles(
        &self,
        path: impl AsRef<Path>,
        orientation: ClipOrientation,
        config: &OutputConfig,
        cues: &[SubtitleCue],
    ) -> Result<ExportInfo, OutputError> {
        let config = FfmpegConfig::from_output_config(config, "ffmpeg");
        self.export_mp4_impl(path.as_ref(), orientation, &config, Some(cues))
    }

    fn export_mp4_impl(
        &self,
        path: &Path,
        orientation: ClipOrientation,
        base_config: &FfmpegConfig,
        cues: Option<&[SubtitleCue]>,
    ) -> Result<ExportInfo, OutputError> {
        if self.entries.is_empty() {
            return Err(OutputError::InvalidConfig(
                "highlight ring buffer is empty".to_string(),
            ));
        }
        let (mut target_w, mut target_h) =
            self.orientation_dimensions(orientation).ok_or_else(|| {
                OutputError::InvalidConfig("ring buffer has no frame dimensions".to_string())
            })?;
        if cues.is_some() && orientation == ClipOrientation::Portrait {
            // Both dimensions must be even for 4:2:0. Use multiples of 18 × 32.
            let units = (target_h / 32).max(1);
            (target_w, target_h) = (units * 18, units * 32);
        }
        // Clip geometry and color are independent of the live output profile.
        let mut config = FfmpegConfig {
            h264_profile: None,
            b_frames: None,
            nvenc_multipass: None,
            nvenc_lookahead: None,
            nvenc_spatial_aq: false,
            nvenc_temporal_aq: false,
            color_metadata: flat_core::ColorMetadataMode::Auto,
            output_width: None,
            output_height: None,
            ..base_config.clone()
        };
        config.width = target_w;
        config.height = target_h;
        config.fps = self.fps;
        config.sample_rate = self.sample_rate;
        config.channels = self.channels;
        config.record_audio_tracks = 1;
        config.validate()?;

        let (srt, subtitle_count) = render_srt(cues.unwrap_or_default());
        let subtitle_path = if subtitle_count > 0 {
            let sidecar = std::path::absolute(path.with_extension("srt")).map_err(srt_io)?;
            if sidecar == std::path::absolute(path).map_err(srt_io)? {
                return Err(OutputError::InvalidConfig(
                    "MP4 and SRT paths must differ".into(),
                ));
            }
            // Replace atomically so a pre-existing link cannot redirect the subtitle write.
            let parent = sidecar.parent().ok_or_else(|| {
                OutputError::InvalidConfig("SRT path must have a filename".into())
            })?;
            let mut file = tempfile::NamedTempFile::new_in(parent).map_err(srt_io)?;
            file.write_all(srt.as_bytes()).map_err(srt_io)?;
            file.persist(&sidecar)
                .map_err(|error| srt_io(error.error))?;
            Some(sidecar)
        } else {
            None
        };

        let stats = if let Some(path_str) = subtitle_path.as_deref().and_then(Path::to_str) {
            // Use the requested path for a new clip. Stage replacements separately
            // so neither a failed burn-in nor its retry can truncate an existing movie.
            let destination = std::path::absolute(path).map_err(mp4_io)?;
            let movie = match std::fs::File::create_new(&destination) {
                Ok(_) => tempfile::TempPath::try_from_path(&destination).map_err(mp4_io)?,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let parent = destination.parent().ok_or_else(|| {
                        OutputError::InvalidConfig("MP4 path must have a filename".into())
                    })?;
                    tempfile::NamedTempFile::new_in(parent)
                        .map_err(mp4_io)?
                        .into_temp_path()
                }
                Err(error) => return Err(mp4_io(error)),
            };
            let stats = match self.encode(&movie, &config, Some(&subtitles_filter(path_str))) {
                Ok(stats) => stats,
                Err(error) => {
                    eprintln!("Subtitle burn-in failed, retrying with the SRT sidecar: {error}");
                    self.encode(&movie, &config, None)?
                }
            };
            if *movie == destination {
                movie.keep().map_err(|error| mp4_io(error.error))?;
            } else {
                movie
                    .persist(destination)
                    .map_err(|error| mp4_io(error.error))?;
            }
            stats
        } else {
            self.encode(path, &config, None)?
        };
        Ok(ExportInfo {
            path: path.to_path_buf(),
            orientation,
            width: target_w,
            height: target_h,
            frame_count: self.len(),
            duration_ms: self.duration_ms(),
            stats,
            subtitle_count,
            subtitle_path: subtitle_path.map(|path| path.to_string_lossy().into_owned()),
        })
    }

    fn encode(
        &self,
        path: &Path,
        config: &FfmpegConfig,
        video_filter: Option<&str>,
    ) -> Result<OutputStats, OutputError> {
        let (target_w, target_h) = (config.width, config.height);
        let mut output = FfmpegOutput::record_mp4_filtered(config.clone(), path, video_filter)?;
        let samples_per_frame =
            ((self.sample_rate as f64 / self.fps as f64).round() as usize).max(1);
        let expected_audio = samples_per_frame * self.channels as usize;

        for entry in &self.entries {
            let resized = if entry.frame.width != target_w || entry.frame.height != target_h {
                Some(entry.frame.cover_resize(target_w, target_h))
            } else {
                None
            };
            let frame = resized.as_ref().unwrap_or(&entry.frame);
            output.write_video_frame(frame)?;

            let record = &entry.audio.record;
            if entry.clocked || record.len() == expected_audio {
                output.write_audio(record)?;
            } else {
                let mut padded = vec![0.0f32; expected_audio];
                let copy_len = record.len().min(expected_audio);
                padded[..copy_len].copy_from_slice(&record[..copy_len]);
                output.write_audio(&padded)?;
            }
        }

        output.finish()
    }

    pub fn export_landscape_mp4(
        &self,
        path: impl AsRef<Path>,
        base_config: &FfmpegConfig,
    ) -> Result<ExportInfo, OutputError> {
        self.export_mp4(path, ClipOrientation::Landscape, base_config)
    }

    pub fn export_portrait_mp4(
        &self,
        path: impl AsRef<Path>,
        base_config: &FfmpegConfig,
    ) -> Result<ExportInfo, OutputError> {
        self.export_mp4(path, ClipOrientation::Portrait, base_config)
    }
}

fn make_even(value: u32) -> u32 {
    if value & 1 == 0 {
        value.max(2)
    } else {
        value.saturating_sub(1).max(2)
    }
}

fn srt_io(source: std::io::Error) -> OutputError {
    OutputError::Io {
        stream: "SRT sidecar",
        source,
    }
}

fn mp4_io(source: std::io::Error) -> OutputError {
    OutputError::Io {
        stream: "highlight MP4",
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_last_seconds_handles_empty_and_partially_filled_buffers() {
        let mut ring = HighlightRingBuffer::new(60.0, 10, 48_000, 2);
        assert!(ring.snapshot_last_seconds(30).is_empty());
        assert!(ring.snapshot_last_seconds(0).is_empty());
        ring.push_frame(Frame::filled(2, 2, [0; 4])).unwrap();
        assert_eq!(ring.snapshot_last_seconds(30).len(), 1);
    }

    #[test]
    fn snapshot_last_seconds_selects_the_tail_after_wraparound() {
        let mut ring = HighlightRingBuffer::new(60.0, 10, 48_000, 2);
        for at in 0..650 {
            ring.push_captured_frame(Frame::filled(2, 2, [0; 4]), BusOutputs::default(), at * 100)
                .unwrap();
        }
        for (seconds, count) in [(0, 600), (1, 10), (30, 300), (60, 600), (u32::MAX, 600)] {
            let clip = ring.snapshot_last_seconds(seconds);
            assert_eq!(clip.len(), count);
            assert_eq!(clip.total_pushed(), 650);
            assert!(clip
                .capture_timestamps_ms()
                .eq((650 - count as u64..650).map(|i| Some(i * 100))));
        }
    }

    fn cue(start_ms: u64, end_ms: u64, text: &str) -> SubtitleCue {
        SubtitleCue {
            start_ms,
            end_ms,
            text: text.into(),
        }
    }

    #[test]
    fn formats_numbered_utf8_srt_with_safe_lines_and_corrected_end_times() {
        let cues = [
            cue(0, 5, " \r\n\0\x1b"),
            cue(
                3_723_004,
                3_723_004,
                " こんにちは\r\n\r\n \0\t\r\n世界\x1b\rです ",
            ),
            cue(60_999, 1, "終了"),
        ];
        assert_eq!(
            format_srt(&cues),
            "1\n01:02:03,004 --> 01:02:03,104\nこんにちは\n世界\nです\n\n2\n00:01:00,999 --> 00:01:01,099\n終了\n\n"
        );
        assert!(format_srt(&[]).is_empty());
    }

    #[test]
    fn slices_and_clamps_inclusive_window_boundaries() {
        let cues = [
            cue(10, 99, "before"),
            cue(50, 100, "touches start"),
            cue(75, 120, "left"),
            cue(130, 140, "inside"),
            cue(150, 250, "right"),
            cue(200, 230, "touches end"),
            cue(201, 250, "after"),
        ];
        assert_eq!(
            slice_cues_for_window(&cues, 100, 200),
            [
                cue(0, 0, "touches start"),
                cue(0, 20, "left"),
                cue(30, 40, "inside"),
                cue(50, 100, "right"),
                cue(100, 100, "touches end"),
            ]
        );
        assert!(slice_cues_for_window(&cues, 200, 100).is_empty());
    }

    #[test]
    fn escapes_both_ffmpeg_filter_parsing_layers() {
        assert_eq!(
            subtitles_filter(r"C:\Clips\it's [a,b];clip.srt"),
            r"subtitles=filename='C\:\\Clips\\it\'\''s [a,b];clip.srt'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn retry_keeps_sidecar_when_ffmpeg_cannot_burn_subtitles() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let wrapper = dir.path().join("ffmpeg-no-subtitles");
        std::fs::write(
            &wrapper,
            "#!/bin/sh\nfor arg do\n case \"$arg\" in subtitles=*) exit 1;; esac\ndone\nexec ffmpeg \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = FfmpegConfig::new(160, 90, 10);
        config.encoder = flat_core::VideoEncoderKind::X264;
        config.ffmpeg_bin = wrapper.display().to_string();
        let mut ring = HighlightRingBuffer::new(1.0, 10, 48_000, 2);
        ring.push_frame(Frame::filled(160, 90, [20, 30, 40, 255]))
            .unwrap();
        let path = dir.path().join("retry.mp4");
        let info = ring
            .export_mp4_impl(
                &path,
                ClipOrientation::Portrait,
                &config,
                Some(&[cue(0, 100, "再生")]),
            )
            .unwrap();
        assert_eq!((info.width, info.height), (90, 160));
        assert_eq!(info.subtitle_count, 1);
        assert!(std::fs::metadata(path).unwrap().len() > 0);
        assert_eq!(
            std::fs::read_to_string(info.subtitle_path.unwrap()).unwrap(),
            "1\n00:00:00,000 --> 00:00:00,100\n再生\n\n"
        );
    }
}
