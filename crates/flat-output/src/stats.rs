use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingFileResult {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remux_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputStats {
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

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recording_files: Vec<RecordingFileResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub video_frames: u64,
    pub audio_blocks: u64,
    pub video_bytes: u64,
    pub audio_bytes: u64,
    pub bytes_written: u64,
    pub dropped_frames: u64,
    pub started_at_ms: u64,
    pub elapsed_ms: u64,
    pub live: bool,
}

impl OutputStats {
    pub fn new() -> Self {
        Self {
            started_at_ms: now_ms(),
            live: true,
            ..Self::default()
        }
    }

    pub fn record_video(&mut self, bytes: usize) {
        self.video_frames = self.video_frames.saturating_add(1);
        self.video_bytes = self.video_bytes.saturating_add(bytes as u64);
        self.bytes_written = self.bytes_written.saturating_add(bytes as u64);
    }

    pub fn record_audio(&mut self, bytes: usize) {
        self.audio_blocks = self.audio_blocks.saturating_add(1);
        self.audio_bytes = self.audio_bytes.saturating_add(bytes as u64);
        self.bytes_written = self.bytes_written.saturating_add(bytes as u64);
    }

    pub fn record_drop(&mut self) {
        self.dropped_frames = self.dropped_frames.saturating_add(1);
    }

    pub fn finish(&mut self) {
        let now = now_ms();
        self.elapsed_ms = now.saturating_sub(self.started_at_ms);
        self.live = false;
    }

    pub fn snapshot(&self) -> Self {
        self.clone()
    }

    pub fn video_bitrate_kbps(&self) -> f64 {
        let elapsed = self.elapsed_ms as f64 / 1000.0;
        if elapsed <= 0.0 {
            0.0
        } else {
            (self.video_bytes as f64 * 8.0 / 1000.0) / elapsed
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.bytes_written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_track_video_audio_drops_and_finish() {
        let mut stats = OutputStats::new();
        assert!(stats.live);
        stats.record_video(100);
        stats.record_video(200);
        stats.record_audio(50);
        stats.record_drop();
        assert_eq!(stats.video_frames, 2);
        assert_eq!(stats.audio_blocks, 1);
        assert_eq!(stats.video_bytes, 300);
        assert_eq!(stats.audio_bytes, 50);
        assert_eq!(stats.bytes_written, 350);
        assert_eq!(stats.dropped_frames, 1);
        assert_eq!(stats.total_bytes(), 350);
        let snap = stats.snapshot();
        assert_eq!(snap.video_frames, 2);
        stats.finish();
        assert!(!stats.live);
        assert!(stats.elapsed_ms < 60_000);
    }
}
