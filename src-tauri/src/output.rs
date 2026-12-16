use crate::engine::{err, lock, missing, CaptureStatus, StudioEngine, StudioResult, StudioState};
use flat_audio::BusOutputs;
use flat_core::{OutputConfig, VideoEncoderKind};
use flat_output::{
    ClipOrientation, ExportInfo, FfmpegConfig, FfmpegOutput, HighlightRingBuffer, OutputStats,
};
use flat_render::Frame;
use serde::Serialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const HIGHLIGHT_SECONDS: f32 = 15.0;
const HIGHLIGHT_BYTES: usize = 128 * 1024 * 1024;

#[derive(Default)]
struct Sink {
    encoder: Option<FfmpegOutput>,
    stats: OutputStats,
    started: Option<Instant>,
    error: Option<String>,
    dropped: u64,
}

#[derive(Default)]
pub(crate) struct OutputPipeline {
    recording: Sink,
    streaming: Sink,
    highlight: Option<HighlightRingBuffer>,
    marks: HashMap<String, u64>,
    highlight_size: (u32, u32),
    audio_remainder: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputStatus {
    pub recording: OutputStats,
    pub streaming: OutputStats,
    pub recording_error: Option<String>,
    pub streaming_error: Option<String>,
    pub highlight_seconds: f32,
    pub capture: CaptureStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemCapabilities {
    pub os: &'static str,
    pub ffmpeg_available: bool,
    pub ffprobe_available: bool,
    pub recording_available: bool,
    pub streaming_available: bool,
    pub video_sources: [&'static str; 3],
    pub audio_buses: [&'static str; 3],
    pub capture: CaptureStatus,
}

#[derive(Clone, Copy)]
enum Mode {
    Recording,
    Streaming,
}

pub(crate) struct Worker {
    shutdown: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl StudioEngine {
    pub fn start_recording(&self, path: Option<PathBuf>) -> StudioResult<OutputStats> {
        self.start_output(Mode::Recording, path, None)
    }

    pub fn start_streaming(&self, url: Option<String>) -> StudioResult<OutputStats> {
        self.start_output(Mode::Streaming, None, url)
    }

    fn start_output(
        &self,
        mode: Mode,
        path: Option<PathBuf>,
        url: Option<String>,
    ) -> StudioResult<OutputStats> {
        let mut worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        if scene.output.sink(mode).encoder.is_some() {
            return Err("Output is already running".into());
        }
        let config = OutputPipeline::config(&scene.project.output)?;
        let encoder = match mode {
            Mode::Recording => {
                let path = path.unwrap_or_else(|| PathBuf::from(&scene.project.output.record_path));
                require_mp4(&path)?;
                FfmpegOutput::record_mp4(config.clone(), std::path::absolute(path).map_err(err)?)
                    .map_err(err)?
            }
            Mode::Streaming => {
                let url = url
                    .as_deref()
                    .or(scene.project.output.rtmp_url.as_deref())
                    .ok_or_else(|| "An RTMP URL is required".to_string())?;
                let mut stream_config = config.clone();
                stream_config.extra_output_args = vec!["-rw_timeout".into(), "5000000".into()];
                FfmpegOutput::stream_rtmp(stream_config, url).map_err(err)?
            }
        };
        if worker.is_none() {
            *worker = Some(Worker::start(self.scene.clone())?);
        }
        if !scene.output.active() {
            scene.output.audio_remainder = 0;
        }
        scene.output.prepare_highlight(&config);
        let stats = encoder.stats().clone();
        *scene.output.sink_mut(mode) = Sink {
            encoder: Some(encoder),
            stats: stats.clone(),
            started: Some(Instant::now()),
            ..Sink::default()
        };
        scene.sync_output_flags();
        Ok(stats)
    }

    pub fn stop_recording(&self) -> StudioResult<OutputStats> {
        self.stop_output(Mode::Recording)
    }

    pub fn stop_streaming(&self) -> StudioResult<OutputStats> {
        self.stop_output(Mode::Streaming)
    }

    fn stop_output(&self, mode: Mode) -> StudioResult<OutputStats> {
        let mut worker = lock(&self.worker);
        let (encoder, active, dropped) = {
            let mut scene = lock(&self.scene);
            let sink = scene.output.sink(mode);
            // An immediate stop may precede the worker's first render.
            if sink.encoder.is_some() && sink.stats.video_frames == 0 {
                scene.output_tick();
            }
            let sink = scene.output.sink_mut(mode);
            let encoder = sink.encoder.take();
            let dropped = sink.dropped;
            sink.stats.live = false;
            scene.sync_output_flags();
            (encoder, scene.output.active(), dropped)
        };
        let joined = if active {
            Ok(())
        } else {
            worker.take().map_or(Ok(()), Worker::stop)
        };
        let Some(encoder) = encoder else {
            joined?;
            let scene = lock(&self.scene);
            let sink = scene.output.sink(mode);
            return sink
                .error
                .clone()
                .map_or_else(|| Ok(sink.stats.clone()), Err);
        };
        let result = encoder
            .finish()
            .map(|mut stats| {
                stats.dropped_frames += dropped;
                stats
            })
            .map_err(err);
        let mut scene = lock(&self.scene);
        let sink = scene.output.sink_mut(mode);
        match &result {
            Ok(stats) => sink.stats = stats.clone(),
            Err(error) => sink.fail(error.clone()),
        }
        result.and_then(|stats| joined.map(|()| stats))
    }

    pub fn get_output_stats(&self) -> OutputStatus {
        let scene = lock(&self.scene);
        let output = &scene.output;
        OutputStatus {
            recording: output.recording.snapshot(),
            streaming: output.streaming.snapshot(),
            recording_error: output.recording.error.clone(),
            streaming_error: output.streaming.error.clone(),
            highlight_seconds: output
                .highlight
                .as_ref()
                .map_or(0.0, HighlightRingBuffer::duration_secs),
            capture: scene.capture_status(),
        }
    }

    pub fn export_highlight_clip(
        &self,
        path: PathBuf,
        vertical: bool,
        marker_id: Option<&str>,
    ) -> StudioResult<ExportInfo> {
        require_mp4(&path)?;
        let path = std::path::absolute(path).map_err(err)?;
        let _worker = lock(&self.worker);
        let (ring, config) = {
            let scene = lock(&self.scene);
            if scene
                .output
                .recording
                .encoder
                .as_ref()
                .is_some_and(|encoder| encoder.targets_file(&path))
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
                ring.clone()
            };
            (
                ring,
                FfmpegConfig::from_output_config(&scene.project.output, "ffmpeg"),
            )
        };
        let orientation = if vertical {
            ClipOrientation::Portrait
        } else {
            ClipOrientation::Landscape
        };
        ring.export_mp4(path, orientation, &config).map_err(err)
    }

    pub fn get_system_capabilities(&self) -> SystemCapabilities {
        let ffmpeg_available = tool_available("ffmpeg");
        let ffprobe_available = tool_available("ffprobe");
        let x264 = ffmpeg_available
            && Command::new("ffmpeg")
                .args(["-hide_banner", "-encoders"])
                .output()
                .is_ok_and(|output| {
                    output.status.success()
                        && String::from_utf8_lossy(&output.stdout)
                            .lines()
                            .any(|line| line.split_whitespace().nth(1) == Some("libx264"))
                });
        SystemCapabilities {
            os: std::env::consts::OS,
            ffmpeg_available,
            ffprobe_available,
            recording_available: cfg!(unix) && x264,
            streaming_available: cfg!(unix) && x264,
            video_sources: ["screen-0", "camera-0", "color-bars"],
            audio_buses: ["monitor", "stream", "record"],
            capture: lock(&self.scene).capture_status(),
        }
    }
}

impl Drop for StudioEngine {
    fn drop(&mut self) {
        let _ = self.stop_recording();
        let _ = self.stop_streaming();
    }
}

impl OutputPipeline {
    pub(crate) fn config(config: &OutputConfig) -> StudioResult<FfmpegConfig> {
        if !matches!(
            config.encoder,
            VideoEncoderKind::Auto | VideoEncoderKind::X264
        ) {
            return Err("The FFmpeg output pipeline supports Auto and X264 encoders".into());
        }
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

    pub(crate) fn active(&self) -> bool {
        self.recording.encoder.is_some() || self.streaming.encoder.is_some()
    }

    pub(crate) fn mark(&mut self, id: &str) {
        if let Some(ring) = self.highlight.as_ref().filter(|ring| !ring.is_empty()) {
            self.marks.insert(id.into(), ring.total_pushed());
        }
    }

    fn prepare_highlight(&mut self, config: &FfmpegConfig) {
        let frames = HIGHLIGHT_SECONDS as usize * config.fps as usize;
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
                ring.fps() == config.fps
                    && ring.sample_rate() == config.sample_rate
                    && ring.channels() == config.channels
            })
        {
            return;
        }
        self.highlight_size = size;
        self.highlight = Some(HighlightRingBuffer::new(
            HIGHLIGHT_SECONDS,
            config.fps,
            config.sample_rate,
            config.channels,
        ));
        self.marks.clear();
    }

    fn sink(&self, mode: Mode) -> &Sink {
        match mode {
            Mode::Recording => &self.recording,
            Mode::Streaming => &self.streaming,
        }
    }

    fn sink_mut(&mut self, mode: Mode) -> &mut Sink {
        match mode {
            Mode::Recording => &mut self.recording,
            Mode::Streaming => &mut self.streaming,
        }
    }

    fn send(&mut self, frame: Frame, audio: BusOutputs) -> StudioResult<()> {
        self.recording.write(&frame, &audio.record);
        self.streaming.write(&frame, &audio.stream);
        if let Some(ring) = &mut self.highlight {
            let (width, height) = self.highlight_size;
            let frame = if (frame.width, frame.height) == (width, height) {
                frame
            } else {
                frame.cover_resize(width, height)
            };
            ring.push_frame_with_buses(frame, audio).map_err(err)?;
        }
        Ok(())
    }
}

impl Sink {
    fn snapshot(&self) -> OutputStats {
        let mut stats = self.stats.clone();
        if let Some(started) = self.started.filter(|_| stats.live) {
            stats.elapsed_ms = started.elapsed().as_millis() as u64;
            stats.dropped_frames = stats.dropped_frames.saturating_add(self.dropped);
        }
        stats
    }

    fn write(&mut self, frame: &Frame, audio: &[f32]) {
        if let Some(encoder) = &mut self.encoder {
            match encoder.write_realtime_frame(frame, audio) {
                Ok(()) => self.stats = encoder.stats().clone(),
                Err(error) => self.fail(err(error)),
            }
        }
    }

    fn fail(&mut self, error: String) {
        self.encoder.take();
        self.error = Some(error);
        self.stats.dropped_frames += self.dropped;
        self.stats.finish();
    }
}

impl StudioState {
    fn sync_output_flags(&mut self) {
        self.project.output.record_enabled = self.output.recording.encoder.is_some();
        self.project.output.stream_enabled = self.output.streaming.encoder.is_some();
    }

    fn output_tick(&mut self) {
        if !self.output.active() {
            return;
        }
        let config = &self.project.output;
        let size = (config.width, config.height);
        let samples = config.audio_sample_rate + self.output.audio_remainder;
        let frames = (samples / config.fps) as usize;
        self.output.audio_remainder = samples % config.fps;
        let result = self.render(size).and_then(|(frame, _)| {
            let audio = self.mix(frames)?;
            self.output.send(frame, audio)
        });
        if let Err(error) = result {
            for sink in [&mut self.output.recording, &mut self.output.streaming] {
                if sink.encoder.is_some() {
                    sink.fail(error.clone());
                }
            }
        }
        self.sync_output_flags();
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
                        scene.output_tick();
                        let missed = (started.elapsed().as_nanos() / interval.as_nanos()) as u64;
                        for mode in [Mode::Recording, Mode::Streaming] {
                            let sink = scene.output.sink_mut(mode);
                            if sink.encoder.is_some() {
                                sink.dropped += missed;
                            }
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


fn require_mp4(path: &std::path::Path) -> StudioResult<()> {
    if path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
    {
        Ok(())
    } else {
        Err("Select an output path ending in .mp4".into())
    }
}

fn tool_available(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use flat_core::HighlightMarker;

    #[test]
    fn output_size_limit_matches_renderer() {
        let with_size = |width: u32, height: u32| OutputConfig {
            width,
            height,
            ..OutputConfig::default()
        };
        // 8K を超える設定は開始前に拒否する(向きは問わない)
        for (w, h) in [(8192, 4320), (4320, 8192), (7682, 2), (2, 7682), (4322, 4322)] {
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
            output.prepare_highlight(&config);
            let full_size = Frame::filled(config.width, config.height, fill);
            output.send(full_size, audio.clone()).unwrap();
            let (width, height) = output.highlight_size;
            assert_eq!(
                output.highlight.as_ref().unwrap().expected_size(),
                Some((width, height))
            );
            let buffered = Frame::filled(width, height, fill);
            for _ in 0..15 * config.fps {
                output.send(buffered.clone(), audio.clone()).unwrap();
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
}
