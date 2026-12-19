use crate::ffmpeg::{FfmpegConfig, FfmpegOutput};
use crate::stats::OutputStats;
use crate::OutputError;
use flat_audio::BusOutputs;
use flat_render::Frame;
use serde::Serialize;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipOrientation {
    Landscape,
    Portrait,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportInfo {
    pub path: PathBuf,
    pub orientation: ClipOrientation,
    pub width: u32,
    pub height: u32,
    pub frame_count: usize,
    pub duration_ms: u64,
    pub stats: OutputStats,
}

struct RingEntry {
    frame: Frame,
    audio: BusOutputs,
    clocked: bool,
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
        self.push_internal(frame, BusOutputs::default(), false)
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
        self.push_internal(frame, audio, false)
    }

    /// Stores all three buses. The recording bus must contain an interleaved,
    /// clocked block for this frame, which may vary by one sample per channel.
    pub fn push_frame_with_buses(
        &mut self,
        frame: Frame,
        audio: BusOutputs,
    ) -> Result<(), OutputError> {
        self.push_internal(frame, audio, true)
    }

    fn push_internal(
        &mut self,
        frame: Frame,
        audio: BusOutputs,
        clocked: bool,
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
        }));
        self.total_pushed += 1;
        while self.entries.len() > self.capacity_frames {
            self.entries.pop_front();
        }
        Ok(())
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
        if self.entries.is_empty() {
            return Err(OutputError::InvalidConfig(
                "highlight ring buffer is empty".to_string(),
            ));
        }
        let (target_w, target_h) = self.orientation_dimensions(orientation).ok_or_else(|| {
            OutputError::InvalidConfig("ring buffer has no frame dimensions".to_string())
        })?;
        let mut config = base_config.clone();
        config.width = target_w;
        config.height = target_h;
        config.fps = self.fps;
        config.sample_rate = self.sample_rate;
        config.channels = self.channels;
        config.record_audio_tracks = 1;
        config.validate()?;

        let path_buf = path.as_ref().to_path_buf();
        let mut output = FfmpegOutput::record_mp4(config.clone(), &path_buf)?;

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

        let stats = output.finish()?;
        let frame_count = self.entries.len();
        let duration_ms = (frame_count as f64 * 1000.0 / self.fps as f64).round() as u64;
        Ok(ExportInfo {
            path: path_buf,
            orientation,
            width: target_w,
            height: target_h,
            frame_count,
            duration_ms,
            stats,
        })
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
