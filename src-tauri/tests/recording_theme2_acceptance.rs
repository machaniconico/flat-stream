use flat_core::{
    AudioCodec, Layer, LayerKind, OutputConfig, RateControlMode, RecordFormat, Slide, Transform,
    VideoEncoderKind,
};
use flat_output::{OutputError, OutputStats};
use flat_render::Frame;
use flat_studio::{
    companion::{CompanionConfig, CompanionManager},
    engine::StudioEngine,
    multistream::StreamEncoder,
    obs_ws::{ObsWsConfig, ObsWsManager},
    RecordingProbe,
};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering::SeqCst},
        mpsc::{self, Receiver},
        Arc, Condvar, Mutex,
    },
    thread::{self, sleep},
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(15);
const REAL_SAMPLE: u64 = u64::MAX;

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    ready: Condvar,
}

impl Gate {
    fn wait(&self) -> Result<(), String> {
        let (open, _) = self
            .ready
            .wait_timeout_while(self.open.lock().unwrap(), 2 * WAIT, |open| !*open)
            .unwrap();
        if *open {
            Ok(())
        } else {
            Err("test never released rollover".into())
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.ready.notify_all();
    }
}

struct Probe {
    time_ms: AtomicU64,
    muxed_bytes: AtomicU64,
    sampled_duration: Mutex<Option<Duration>>,
    attempts: Mutex<Vec<PathBuf>>,
    gate: Option<Arc<Gate>>,
    fail: bool,
    ffmpeg: String,
}

impl Default for Probe {
    fn default() -> Self {
        Self {
            time_ms: AtomicU64::new(REAL_SAMPLE),
            muxed_bytes: AtomicU64::new(REAL_SAMPLE),
            sampled_duration: Mutex::new(None),
            attempts: Mutex::new(Vec::new()),
            gate: None,
            fail: false,
            ffmpeg: "ffmpeg".into(),
        }
    }
}

impl Probe {
    fn samples(&self, ms: u64, bytes: u64) {
        self.time_ms.store(ms, SeqCst);
        self.muxed_bytes.store(bytes, SeqCst);
    }

    fn attempts(&self) -> Vec<PathBuf> {
        self.attempts.lock().unwrap().clone()
    }
}

impl RecordingProbe for Probe {
    fn segment_elapsed(&self, _: u32, default: Duration) -> Duration {
        *self.sampled_duration.lock().unwrap() = Some(default);
        match self.time_ms.load(SeqCst) {
            REAL_SAMPLE => default,
            ms => Duration::from_millis(ms),
        }
    }

    fn muxed_file_len(&self, _: &Path) -> Option<u64> {
        match self.muxed_bytes.load(SeqCst) {
            REAL_SAMPLE => None,
            bytes => Some(bytes),
        }
    }

    fn before_rollover_spawn(&self, _: u32, reserved_path: &Path) -> Result<(), String> {
        self.attempts.lock().unwrap().push(reserved_path.to_owned());
        if let Some(gate) = &self.gate {
            gate.wait()?;
        }
        if self.fail {
            Err("injected rollover spawn failure".into())
        } else {
            Ok(())
        }
    }

    fn ffmpeg_bin(&self) -> &str {
        &self.ffmpeg
    }
}

fn engine(
    base: &Path,
    minutes: u32,
    mb: u32,
    configure: impl FnOnce(&mut OutputConfig),
) -> Arc<StudioEngine> {
    let engine = Arc::new(StudioEngine::new());
    set_background(&engine, "#ff0000");
    let mut output = OutputConfig {
        width: 160,
        height: 90,
        fps: 10,
        encoder: VideoEncoderKind::X264,
        keyframe_interval_secs: 1,
        record_path: base.to_str().unwrap().to_owned(),
        split_minutes: minutes,
        split_size_mb: mb,
        ..OutputConfig::default()
    };
    configure(&mut output);
    engine.update_output_config(output).unwrap();
    engine
}

fn set_background(engine: &StudioEngine, color: &str) {
    let mut slide = Slide::new("recording-test", "Recording acceptance");
    slide.background = color.into();
    engine
        .replace_slides(vec![slide], "recording-test")
        .unwrap();
}

fn recording(engine: &StudioEngine) -> OutputStats {
    engine.get_output_stats().recording
}

fn start(engine: &StudioEngine, probe: &Arc<Probe>) -> OutputStats {
    engine
        .start_recording_with_probe(None, true, probe.clone())
        .unwrap()
}

fn paths(stats: &OutputStats) -> Vec<PathBuf> {
    stats
        .recording_files
        .iter()
        .map(|file| PathBuf::from(&file.path))
        .collect()
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(POLL);
    }
}

fn tick_until(engine: &StudioEngine, what: &str, mut ready: impl FnMut() -> bool) {
    wait_until(what, || {
        if ready() {
            return true;
        }
        engine.tick_output_for_test();
        false
    });
}

fn tick(engine: &StudioEngine, count: usize) {
    for _ in 0..count {
        engine.tick_output_for_test();
        sleep(POLL);
    }
}

fn directory_files(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|item| item.unwrap().path())
        .collect();
    paths.sort();
    paths
}

fn background<T: Send + 'static>(task: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (sent, received) = mpsc::channel();
    thread::spawn(move || {
        let _ = sent.send(task());
    });
    received
}

#[test]
fn split_thresholds_trigger_at_exact_time_and_muxed_size_limits_and_respect_pause_resume() {
    // Exercise either threshold independently and both orders when both are enabled.
    for (minutes, mb, paused_case, hit) in [
        (1, 0, true, (60_000, 0)),
        (0, 1, false, (0, 1_000_000)),
        (1, 1, false, (60_000, 999_999)),
        (1, 1, false, (59_999, 1_000_000)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine(&dir.path().join("take.mp4"), minutes, mb, |_| {});
        let probe = Arc::new(Probe::default());
        let below = (
            if minutes > 0 { 59_999 } else { 0 },
            if mb > 0 { 999_999 } else { 0 },
        );
        probe.samples(below.0, below.1);
        assert_eq!(
            paths(&start(&engine, &probe)),
            [dir.path().join("take_part001.mp4")]
        );
        tick_until(
            &engine,
            "raw bytes past 1 MB before the sampled muxed limit",
            || recording(&engine).bytes_written > 1_000_000,
        );
        tick(&engine, 5);
        assert!(
            probe.attempts().is_empty(),
            "rollover below enabled limits: {minutes}/{mb}"
        );
        assert_eq!(paths(&recording(&engine)).len(), 1);

        if paused_case {
            let before = probe.sampled_duration.lock().unwrap().unwrap();
            engine.pause_recording().unwrap();
            let paused = recording(&engine);
            probe.samples(hit.0, hit.1);
            let paused_at = Instant::now();
            while paused_at.elapsed() < Duration::from_millis(700) {
                tick(&engine, 1);
            }
            let still_paused = recording(&engine);
            assert_eq!(still_paused.video_frames, paused.video_frames);
            assert_eq!(still_paused.audio_blocks, paused.audio_blocks);
            assert_eq!(still_paused.elapsed_ms, paused.elapsed_ms);
            assert!(probe.attempts().is_empty(), "rollover while paused");

            probe.samples(below.0, below.1);
            engine.resume_recording().unwrap();
            tick(&engine, 1);
            let resumed = probe.sampled_duration.lock().unwrap().unwrap();
            assert!(resumed >= before);
            assert!(
                resumed - before < Duration::from_millis(500),
                "paused time was counted: {before:?} to {resumed:?}"
            );
            assert!(
                probe.attempts().is_empty(),
                "pause caused a rollover after resume"
            );
        }

        probe.samples(hit.0, hit.1);
        engine.tick_output_for_test();
        wait_until("reservation exactly at the enabled limit", || {
            !probe.attempts().is_empty()
        });
        probe.samples(0, 0);
        assert_eq!(probe.attempts(), [dir.path().join("take_part002.mp4")]);
        tick_until(&engine, "the prepared segment to receive a frame", || {
            paths(&recording(&engine)).len() == 2
        });
        assert_eq!(paths(&engine.stop_recording().unwrap()).len(), 2);
    }
}

#[test]
fn splitting_disabled_keeps_single_file_path_and_behavior() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("single.mp4");
    let engine = engine(&base, 0, 0, |_| {});
    let probe = Arc::new(Probe::default());
    probe.samples(60_000, 1_000_000);
    assert_eq!(paths(&start(&engine, &probe)), [base.clone()]);
    tick(&engine, 5);
    let stopped = engine.stop_recording().unwrap();
    assert!(!stopped.live);
    assert!(stopped.video_frames > 0);
    assert_eq!(paths(&stopped), [base.clone()]);
    assert!(base.is_absolute() && fs::metadata(&base).unwrap().len() > 0);
    assert!(probe.attempts().is_empty());
    assert_eq!(directory_files(dir.path()), [base]);
}

#[test]
fn occupied_part_numbers_are_skipped_via_exclusive_creation() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("take.mp4");
    let part = |n| dir.path().join(format!("take_part{n:03}.mp4"));
    for n in [1_u32, 2, 4] {
        fs::write(part(n), format!("occupied {n}")).unwrap();
    }
    let engine = engine(&base, 0, 1, |_| {});
    let probe = Arc::new(Probe::default());
    probe.samples(0, 0);
    assert_eq!(paths(&start(&engine, &probe)), [part(3)]);
    tick(&engine, 3);
    probe.samples(0, 1_000_000);
    engine.tick_output_for_test();
    wait_until("next free part after occupied part 4", || {
        !probe.attempts().is_empty()
    });
    probe.samples(0, 0);
    assert_eq!(probe.attempts(), [part(5)]);
    tick_until(&engine, "part 5 handoff", || {
        paths(&recording(&engine)).len() == 2
    });
    assert_eq!(paths(&engine.stop_recording().unwrap()), [part(3), part(5)]);
    assert!(!base.exists());
    for n in [1, 2, 4] {
        assert_eq!(
            fs::read(part(n)).unwrap(),
            format!("occupied {n}").into_bytes()
        );
    }
    assert_eq!(
        directory_files(dir.path()),
        (1..=5).map(part).collect::<Vec<_>>()
    );
}

struct StreamCounter {
    writes: Arc<AtomicU64>,
    stats: OutputStats,
}

impl StreamEncoder for StreamCounter {
    fn write(&mut self, frame: &Frame, audio: &[&[f32]]) -> Result<(), OutputError> {
        self.writes.fetch_add(1, SeqCst);
        self.stats
            .record_video(frame.width as usize * frame.height as usize * 4);
        for track in audio {
            self.stats.record_audio(std::mem::size_of_val(*track));
        }
        Ok(())
    }

    fn stats(&self) -> OutputStats {
        self.stats.clone()
    }

    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        Ok(self.stats)
    }
}

fn run_media(binary: &str, args: &[&str]) -> Vec<u8> {
    let output = Command::new(binary).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{binary} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn decoded_video(path: &Path) -> Vec<u8> {
    run_media(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-i",
            path.to_str().unwrap(),
            "-map",
            "0:v:0",
            "-vf",
            "scale=1:1",
            "-pix_fmt",
            "rgb24",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "-",
        ],
    )
}

fn assert_aligned_tracks(path: &Path, video_frames: usize) {
    for index in [0, 1] {
        let pcm = run_media(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-i",
                path.to_str().unwrap(),
                "-map",
                &format!("0:a:{index}"),
                "-f",
                "s16le",
                "-",
            ],
        );
        assert_eq!(
            pcm.len(),
            video_frames * (48_000 / 10) * 2 * 2,
            "{path:?}, audio track {index}"
        );
    }
}

#[test]
fn slow_rollover_and_stop_during_rollover_preserve_ordered_handoff_cumulative_stats_and_no_empty_part(
) {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("slow_part001.mkv");
    let second = dir.path().join("slow_part002.mkv");
    let studio = engine(&dir.path().join("slow.mkv"), 0, 1, |config| {
        config.record_format = RecordFormat::Mkv;
        config.audio_codec = AudioCodec::Pcm;
        config.record_audio_tracks = 0b11;
        config.audio_sample_rate = 48_000;
        config.audio_channels = 2;
    });
    let gate = Arc::new(Gate::default());
    let probe = Arc::new(Probe {
        gate: Some(gate.clone()),
        ..Probe::default()
    });
    probe.samples(0, 0);
    let started = start(&studio, &probe);
    let writes = Arc::new(AtomicU64::new(0));
    let stream_writes = writes.clone();
    studio
        .start_streaming_with(Some("rtmp://127.0.0.1/live/test".into()), &move |_, _| {
            Ok(Box::new(StreamCounter {
                writes: stream_writes.clone(),
                stats: OutputStats::new(),
            }))
        })
        .unwrap();
    tick(&studio, 3);
    probe.samples(0, 1_000_000);
    studio.tick_output_for_test();
    wait_until("blocked rollover preparation", || {
        probe.attempts() == [second.clone()]
    });

    let before = studio.get_output_stats();
    let writes_before = writes.load(SeqCst);
    let ticking = background({
        let studio = studio.clone();
        move || tick(&studio, 8)
    });
    let ticked = ticking.recv_timeout(Duration::from_secs(2));
    if ticked.is_err() {
        gate.release();
    }
    ticked.expect("slow rollover stopped output ticks");
    let during = studio.get_output_stats();
    assert_eq!(paths(&during.recording), [first.clone()]);
    assert_eq!(probe.attempts(), [second.clone()]);
    assert_eq!(
        during.recording.video_frames,
        before.recording.video_frames + 8
    );
    assert!(during.recording.audio_blocks > before.recording.audio_blocks);
    assert!(
        writes.load(SeqCst) >= writes_before + 8,
        "stream ticks stalled"
    );
    assert!(
        during.highlight_seconds > before.highlight_seconds,
        "replay buffer did not advance"
    );

    probe.samples(0, 0);
    gate.release();
    let mut tick_colors = Vec::new();
    let swap_deadline = Instant::now() + WAIT;
    loop {
        assert!(
            Instant::now() < swap_deadline,
            "prepared encoder never became active"
        );
        let blue = tick_colors.len() % 2 == 0;
        set_background(&studio, if blue { "#0000ff" } else { "#ff0000" });
        tick_colors.push(blue);
        studio.tick_output_for_test();
        if paths(&recording(&studio)).len() == 2 {
            break;
        }
        sleep(POLL);
    }
    let swapped = recording(&studio);
    assert_eq!(paths(&swapped), [first.clone(), second.clone()]);
    assert_eq!(swapped.started_at_ms, started.started_at_ms);
    assert_eq!(
        swapped.video_frames,
        during.recording.video_frames + tick_colors.len() as u64
    );
    assert!(swapped.audio_blocks > during.recording.audio_blocks);
    assert!(swapped.elapsed_ms >= during.recording.elapsed_ms);
    assert!(swapped.dropped_frames >= during.recording.dropped_frames);
    for (current, previous) in [
        (swapped.video_bytes, during.recording.video_bytes),
        (swapped.audio_bytes, during.recording.audio_bytes),
        (swapped.bytes_written, during.recording.bytes_written),
    ] {
        assert!(
            current > previous,
            "cumulative byte count did not increase from {previous}: {current}"
        );
    }
    let stopped = studio.stop_recording().unwrap();
    studio.stop_streaming().unwrap();
    assert_eq!(stopped.video_frames, swapped.video_frames);
    assert_eq!(stopped.audio_blocks, swapped.audio_blocks);

    let first_video = decoded_video(&first);
    let second_video = decoded_video(&second);
    let is_blue = |rgb: &[u8]| rgb[2] > rgb[0];
    assert_eq!(first_video.len() / 3, stopped.video_frames as usize - 1);
    assert_eq!(
        second_video.len() / 3,
        1,
        "handoff tick did not go wholly to the new encoder"
    );
    assert!(first_video[..during.recording.video_frames as usize * 3]
        .chunks_exact(3)
        .all(|rgb| !is_blue(rgb)));
    let ordered: Vec<_> = first_video[during.recording.video_frames as usize * 3..]
        .chunks_exact(3)
        .chain(second_video.chunks_exact(3))
        .map(is_blue)
        .collect();
    assert_eq!(ordered, tick_colors);
    assert_aligned_tracks(&first, first_video.len() / 3);
    assert_aligned_tracks(&second, second_video.len() / 3);

    let dir = tempfile::tempdir().unwrap();
    let studio = engine(&dir.path().join("stop.mp4"), 0, 1, |_| {});
    let gate = Arc::new(Gate::default());
    let probe = Arc::new(Probe {
        gate: Some(gate.clone()),
        ..Probe::default()
    });
    probe.samples(0, 0);
    start(&studio, &probe);
    tick(&studio, 4);
    probe.samples(0, 1_000_000);
    studio.tick_output_for_test();
    wait_until("second blocked preparation", || {
        !probe.attempts().is_empty()
    });
    let stopping = background({
        let studio = studio.clone();
        move || studio.stop_recording()
    });
    let scene_read = background({
        let studio = studio.clone();
        move || {
            wait_until("recording to become idle during stop", || {
                !recording(&studio).live
            });
            studio.get_project()
        }
    });
    let observed = scene_read.recv_timeout(Duration::from_secs(2));
    let pending = matches!(stopping.try_recv(), Err(mpsc::TryRecvError::Empty));
    gate.release();
    observed.expect("stop held the scene lock while waiting for rollover");
    assert!(
        pending,
        "stop returned before joining the in-flight preparation"
    );
    let stopped = stopping.recv_timeout(WAIT).unwrap().unwrap();
    let first = dir.path().join("stop_part001.mp4");
    assert_eq!(paths(&stopped), [first.clone()]);
    assert_eq!(directory_files(dir.path()), [first.clone()]);
    assert!(fs::metadata(first).unwrap().len() > 0);
}

#[test]
fn rollover_startup_failure_keeps_current_segment_running_and_surfaces_warning() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("failure_part001.mp4");
    let engine = engine(&dir.path().join("failure.mp4"), 0, 1, |_| {});
    let probe = Arc::new(Probe {
        fail: true,
        ..Probe::default()
    });
    probe.samples(0, 0);
    start(&engine, &probe);
    tick(&engine, 3);
    probe.samples(0, 1_000_000);
    tick_until(&engine, "rollover warning", || {
        recording(&engine).warning.is_some()
    });
    let warned = recording(&engine);
    assert!(warned.live);
    assert_eq!(paths(&warned), [first.clone()]);
    assert!(!warned.warning.as_deref().unwrap().trim().is_empty());
    assert_eq!(directory_files(dir.path()), [first.clone()]);

    tick(&engine, 12);
    let continued = recording(&engine);
    assert!(continued.live);
    assert!(continued.video_frames > warned.video_frames);
    assert_eq!(continued.warning, warned.warning);
    assert_eq!(probe.attempts(), [dir.path().join("failure_part002.mp4")]);
    let stopped = engine.stop_recording().unwrap();
    assert_eq!(paths(&stopped), [first.clone()]);
    assert_eq!(stopped.warning, warned.warning);
    assert!(fs::metadata(&first).unwrap().len() > 0);
    assert_eq!(directory_files(dir.path()), [first]);
}

fn assert_readable_packets(path: &Path) {
    for stream in ["v:0", "a:0"] {
        let bytes = run_media(
            "ffprobe",
            &[
                "-v",
                "error",
                "-select_streams",
                stream,
                "-count_packets",
                "-show_entries",
                "stream=nb_read_packets",
                "-of",
                "default=nw=1:nk=1",
                path.to_str().unwrap(),
            ],
        );
        let count = String::from_utf8_lossy(&bytes);
        assert!(
            count.trim().parse::<u64>().is_ok_and(|n| n > 0),
            "{path:?}: {stream} {count:?}"
        );
    }
}

#[test]
fn real_ffmpeg_1mb_split_and_clean_stop_remux_all_mkv_segments_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("real.mkv");
    let raster = dir.path().join("noise.png");
    let (width, height) = (960, 540);
    // Periodic keyframes of this image exceed the threshold without relying on CBR filler.
    let mut noise = 1_u32;
    image::RgbImage::from_fn(width, height, |_, _| {
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        image::Rgb([(noise >> 16) as u8, (noise >> 8) as u8, noise as u8])
    })
    .save(&raster)
    .unwrap();
    let engine = engine(&base, 0, 1, |config| {
        config.record_format = RecordFormat::Mkv;
        config.auto_remux_mp4 = true;
        config.rate_control = RateControlMode::Cqp;
        config.crf_or_qp = Some(0);
        config.width = width;
        config.height = height;
        config.encoder_preset = "ultrafast".into();
    });
    let mut project = engine.get_project();
    project.canvas_width = width;
    project.canvas_height = height;
    project.slides[0].layers = vec![Layer::new(
        "noise",
        "Noise",
        LayerKind::Image {
            path: raster.to_str().unwrap().into(),
        },
    )
    .with_transform(Transform::full_canvas(width as f32, height as f32))];
    engine
        .import_project_json(&project.to_json().unwrap())
        .unwrap();
    let probe = Arc::new(Probe::default()); // Use the real clock and the real file size.
    start(&engine, &probe);
    tick_until(
        &engine,
        "real muxed file to cross 1 MB and roll over",
        || paths(&recording(&engine)).len() >= 2,
    );
    let finalized = engine.stop_recording().unwrap();
    assert!(!finalized.live);
    assert!(finalized.recording_files.len() >= 2);
    assert!(finalized.warning.is_none(), "{:?}", finalized.warning);
    assert!(!base.exists());
    let first = dir.path().join("real_part001.mkv");
    assert!(fs::metadata(&first).unwrap().len() >= 1_000_000);
    assert_eq!(
        probe.attempts().first(),
        Some(&dir.path().join("real_part002.mkv"))
    );

    for (index, file) in finalized.recording_files.iter().enumerate() {
        let segment = dir.path().join(format!("real_part{:03}.mkv", index + 1));
        let remuxed = segment.with_extension("mp4");
        assert_eq!(Path::new(&file.path), segment);
        assert_eq!(
            file.remux_path.as_deref().map(Path::new),
            Some(remuxed.as_path())
        );
        assert!(file.warning.is_none(), "{file:?}");
        assert_readable_packets(&segment);
        assert_readable_packets(&remuxed);
        // Remove the destination from its published name so a second remux would be observable.
        fs::rename(&remuxed, remuxed.with_extension("retained")).unwrap();
    }
    let repeated = engine.stop_recording().unwrap();
    assert_eq!(
        serde_json::to_value(repeated).unwrap(),
        serde_json::to_value(&finalized).unwrap()
    );
    for file in &finalized.recording_files {
        assert!(
            !Path::new(file.remux_path.as_deref().unwrap()).exists(),
            "stop remuxed again"
        );
    }
}

struct ReleaseFinalizer(PathBuf);

impl Drop for ReleaseFinalizer {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, []);
    }
}

fn blocking_finalizer(dir: &Path) -> (String, ReleaseFinalizer, PathBuf) {
    #[cfg(unix)]
    let (name, contents) = (
        "ffmpeg-with-slow-exit",
        r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
for arg do
    if [ "$arg" = rawvideo ] && mkdir "$dir/first-recording" 2>/dev/null; then
        ffmpeg "$@"
        : > "$dir/finalizing"
        for i in $(seq 1 400); do
            if [ -f "$dir/release" ]; then exit 0; fi
            sleep 0.05
        done
        exit 1
    fi
done
exec ffmpeg "$@"
"#,
    );
    #[cfg(windows)]
    let (name, contents) = (
        "ffmpeg-with-slow-exit.cmd",
        r#"@echo off
set "dir=%~dp0"
set "args=%*"
:next
if "%~1"=="" goto normal
if "%~1"=="rawvideo" goto recording
shift /1
goto next
:recording
mkdir "%dir%first-recording" 2>nul
if errorlevel 1 goto normal
ffmpeg %args%
if errorlevel 1 exit /b 1
type nul > "%dir%finalizing"
for /l %%i in (1,1,20) do (
    if exist "%dir%release" exit /b 0
    ping -n 2 127.0.0.1 >nul
)
exit /b 1
:normal
ffmpeg %args%
exit /b %errorlevel%
"#,
    );
    let script = dir.join(name);
    #[cfg(unix)]
    fs::write(&script, contents).unwrap();
    #[cfg(windows)]
    fs::write(&script, contents.replace('\n', "\r\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    }
    (
        script.to_str().unwrap().to_owned(),
        ReleaseFinalizer(dir.join("release")),
        dir.join("finalizing"),
    )
}

#[test]
fn active_and_finalizing_segments_block_highlight_clip_overwrite_across_rename_and_hardlink() {
    let dir = tempfile::tempdir().unwrap();
    let studio = engine(&dir.path().join("alias.mp4"), 0, 1, |output| {
        output.record_format = RecordFormat::Fmp4;
    });
    let (ffmpeg, release, finalizing) = blocking_finalizer(dir.path());
    let probe = Arc::new(Probe {
        ffmpeg,
        ..Probe::default()
    });
    probe.samples(0, 0);
    start(&studio, &probe);
    tick_until(
        &studio,
        "replay to hold enough frames for a highlight",
        || studio.get_output_stats().highlight_seconds > 1.0,
    );
    let original = dir.path().join("alias_part001.mp4");
    let renamed = dir.path().join("renamed-first.mp4");
    let hard_link = dir.path().join("hard-link-first.mp4");
    #[cfg(unix)]
    {
        fs::rename(&original, &renamed).unwrap();
        fs::hard_link(&renamed, &hard_link).unwrap();
    }
    #[cfg(not(unix))]
    fs::hard_link(&original, &hard_link).unwrap();
    let unrelated = dir.path().join("unrelated-highlight.mp4");
    studio
        .export_highlight_clip(unrelated.clone(), false, None)
        .unwrap();
    assert!(fs::metadata(&unrelated).unwrap().len() > 0);

    let assert_rejected = |alias: &Path| {
        let bytes = fs::read(alias).unwrap();
        assert!(
            studio
                .export_highlight_clip(alias.to_owned(), false, None)
                .is_err(),
            "overwrote {alias:?}"
        );
        assert!(
            fs::read(alias).unwrap().starts_with(&bytes),
            "changed {alias:?}"
        );
    };
    #[cfg(unix)]
    assert_rejected(&renamed);
    #[cfg(not(unix))]
    assert_rejected(&original);
    assert_rejected(&hard_link);

    probe.samples(0, 1_000_000);
    studio.tick_output_for_test();
    wait_until("rollover reserve", || !probe.attempts().is_empty());
    probe.samples(0, 0);
    tick_until(&studio, "next segment to become active", || {
        paths(&recording(&studio)).len() == 2
    });
    wait_until("encoder shutdown to enter the finalizer", || {
        finalizing.exists()
    });
    #[cfg(not(unix))]
    fs::rename(&original, &renamed).unwrap();
    let active_alias = dir.path().join("hard-link-second.mp4");
    fs::hard_link(dir.path().join("alias_part002.mp4"), &active_alias).unwrap();
    assert_rejected(&active_alias);
    assert_rejected(&renamed);
    assert_rejected(&hard_link);
    assert!(
        !release.0.exists(),
        "finalizer was released before alias checks"
    );
    drop(release);
    studio.stop_recording().unwrap();
}

fn send_ws(socket: &mut TcpStream, value: Value) {
    let body = value.to_string().into_bytes();
    let mask = [0x14, 0x25, 0x36, 0x47];
    assert!(body.len() < 126);
    let mut packet = vec![0x81, 0x80 | body.len() as u8];
    packet.extend_from_slice(&mask);
    packet.extend(body.iter().enumerate().map(|(i, byte)| byte ^ mask[i % 4]));
    socket.write_all(&packet).unwrap();
}

fn read_ws(socket: &mut TcpStream) -> Value {
    let mut header = [0; 2];
    socket.read_exact(&mut header).unwrap();
    assert_eq!(header[0], 0x81);
    assert_eq!(header[1] & 0x80, 0);
    let length = if header[1] == 126 {
        let mut length = [0; 2];
        socket.read_exact(&mut length).unwrap();
        u16::from_be_bytes(length) as usize
    } else {
        assert!(header[1] < 126);
        header[1] as usize
    };
    let mut body = vec![0; length];
    socket.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn obs_stop_recording(port: u16) -> Value {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    write!(socket, "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").unwrap();
    let mut http_head = Vec::new();
    while !http_head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        http_head.push(byte[0]);
        assert!(http_head.len() < 8192);
    }
    assert!(http_head.starts_with(b"HTTP/1.1 101"), "{http_head:?}");
    assert_eq!(read_ws(&mut socket)["op"], 0);
    send_ws(
        &mut socket,
        json!({ "op": 1, "d": { "rpcVersion": 1, "eventSubscriptions": 0 } }),
    );
    assert_eq!(read_ws(&mut socket)["op"], 2);
    send_ws(
        &mut socket,
        json!({ "op": 6, "d": { "requestType": "StopRecord", "requestId": "stop" } }),
    );
    let reply = read_ws(&mut socket);
    assert_eq!(reply["op"], 7, "{reply}");
    assert_eq!(reply["d"]["requestId"], "stop");
    assert_eq!(reply["d"]["requestStatus"]["result"], true, "{reply}");
    reply["d"]["responseData"]["outputPath"].clone()
}

#[test]
fn companion_and_obs_ws_report_actual_first_split_path_without_empty_base_file() {
    let dir = tempfile::tempdir().unwrap();
    let configured = dir.path().join("deck.mp4");
    let engine = engine(&configured, 1, 0, |_| {});
    let companion = CompanionManager::new();
    let mut config = CompanionConfig::ephemeral();
    config.allow_output_control = true;
    let port = companion
        .start(engine.clone(), config)
        .unwrap()
        .port
        .unwrap();
    let access = companion.access().unwrap();
    let (_, token) = access.url.split_once("#token=").unwrap();
    let agent = ureq::AgentBuilder::new().timeout(WAIT).build();
    let response: Value = agent
        .post(&format!("http://127.0.0.1:{port}/api/action"))
        .set("X-Deck-Token", token)
        .send_json(json!({ "type": "start_recording", "confirm": true }))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(response["ok"], true, "{response}");

    let reported = PathBuf::from(companion.status().last_recording_path.unwrap());
    assert!(reported.is_absolute());
    assert_eq!(reported.parent(), Some(dir.path()));
    let stem = reported.file_stem().unwrap().to_str().unwrap();
    let unnumbered =
        reported.with_file_name(format!("{}.mp4", stem.strip_suffix("_part001").unwrap()));
    assert_eq!(reported.extension().unwrap(), "mp4");
    assert!(!unnumbered.exists() && !configured.exists());
    assert_eq!(directory_files(dir.path()), [reported.clone()]);
    assert_eq!(paths(&recording(&engine)), [reported.clone()]);
    wait_until("Companion recording to write frames", || {
        recording(&engine).video_frames >= 3
    });

    let obs = ObsWsManager::default();
    let port = obs
        .start(engine.clone(), ObsWsConfig::ephemeral(None))
        .unwrap()
        .port
        .unwrap();
    assert_eq!(obs_stop_recording(port), json!(reported));
    assert!(!recording(&engine).live);
    assert_eq!(directory_files(dir.path()), [reported.clone()]);
    assert!(fs::metadata(reported).unwrap().len() > 0);
    obs.stop();
    companion.stop();
}
