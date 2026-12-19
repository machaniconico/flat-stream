use super::lock;
use flat_audio::devices::{pipewire_source_name, valid_audio_device_name};
use flat_audio::{AudioCapture, AudioError, FfmpegAudioSource, VirtualToneSource};
use flat_capture::{
    CameraMockSource, CaptureError, ColorBarsSource, FfmpegCaptureKind, FfmpegCaptureSource,
    ScreenMockSource, VideoSource,
};
use flat_core::{AudioSourceConfig, AudioSourceKind};
use flat_render::Frame;
use serde::Serialize;
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    Live,
    Virtual,
    Fallback,
}

#[derive(Default, Serialize)]
pub struct CaptureStatus {
    pub screen: BTreeMap<String, CaptureMode>,
    pub media: BTreeMap<String, CaptureMode>,
    pub window: BTreeMap<String, CaptureMode>,
    pub camera: BTreeMap<String, CaptureMode>,
    pub audio: BTreeMap<String, CaptureMode>,
}

#[derive(Default)]
pub(super) struct CaptureDevices {
    linux: bool,
    windows: bool,
    display: Option<String>,
    default_camera: bool,
    pulse: bool,
    ffmpeg: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum VideoKind {
    Screen,
    Camera,
    Window,
}

impl CaptureDevices {
    pub(super) fn detect() -> Self {
        if cfg!(test) || !cfg!(target_os = "linux") {
            return Self {
                windows: !cfg!(test) && cfg!(target_os = "windows"),
                ..Self::default()
            };
        }
        let runtime_socket = |var, socket| {
            std::env::var_os(var).is_some_and(|dir| PathBuf::from(dir).join(socket).exists())
        };
        Self {
            linux: true,
            windows: false,
            display: std::env::var("DISPLAY").ok().filter(|id| !id.is_empty()),
            default_camera: Path::new("/dev/video0").exists(),
            pulse: std::env::var_os("PULSE_SERVER").is_some_and(|server| !server.is_empty())
                || runtime_socket("PULSE_RUNTIME_PATH", "native")
                || runtime_socket("XDG_RUNTIME_DIR", "pulse/native"),
            ffmpeg: None,
        }
    }

    fn ffmpeg(&self) -> &str {
        self.ffmpeg.as_deref().unwrap_or("ffmpeg")
    }

    fn video_device(&self, kind: VideoKind, id: &str) -> Option<FfmpegCaptureKind> {
        if !self.linux || is_virtual(id) {
            return None;
        }
        match kind {
            VideoKind::Screen => {
                if id.starts_with("x11grab:") && !id.starts_with("x11grab::") {
                    return flat_capture::devices::monitor_input(id, self.local_display()?);
                }
                let display = id
                    .strip_prefix("x11grab:")
                    .or_else(|| id.starts_with(':').then_some(id))
                    .or(self.display.as_deref())?;
                local_display(display).then(|| FfmpegCaptureKind::X11Grab {
                    display: display.into(),
                    offset_x: 0,
                    offset_y: 0,
                })
            }
            VideoKind::Camera => {
                let device = id
                    .strip_prefix("v4l2:")
                    .or_else(|| id.starts_with("/dev/").then_some(id))
                    .or(self.default_camera.then_some("/dev/video0"))?;
                let number = device.strip_prefix("/dev/video")?;
                ascii_digits(number).then(|| FfmpegCaptureKind::V4l2 {
                    device: device.into(),
                })
            }
            VideoKind::Window => Some(FfmpegCaptureKind::Window {
                display: self.local_display()?.into(),
                id: flat_capture::devices::window_id(id.strip_prefix("window:")?)?,
            }),
        }
    }

    fn local_display(&self) -> Option<&str> {
        let display = self.display.as_deref()?;
        local_display(display).then_some(display)
    }

    fn audio_device(&self, source: &AudioSourceConfig) -> Option<(&'static str, String)> {
        self.audio_device_with(source, pipewire_source_name)
    }

    fn audio_device_with(
        &self,
        source: &AudioSourceConfig,
        resolve_node: impl FnOnce(u32) -> Option<String>,
    ) -> Option<(&'static str, String)> {
        let spec = source.device_spec.as_deref().unwrap_or(&source.id);
        if source.kind == AudioSourceKind::Virtual
            || is_virtual(spec)
            || !valid_audio_device_name(spec)
        {
            return None;
        }
        if let Some((driver, device)) = spec.split_once(':') {
            if !valid_audio_device_name(device) {
                return None;
            }
            return match driver {
                "pulse" if self.linux => {
                    if let Some(index) = device.strip_prefix("sink-input:") {
                        // Playback streams are not Pulse sources. The monitor captures the whole mix.
                        return device_index(index).map(|_| ("pulse", "@DEFAULT_MONITOR@".into()));
                    }
                    Some(("pulse", device.into()))
                }
                "alsa" if self.linux => Some(("alsa", device.into())),
                "pipewire" if self.linux => {
                    let index = device_index(device)?;
                    let input = match source.kind {
                        AudioSourceKind::Microphone => resolve_node(index)?,
                        _ => "@DEFAULT_MONITOR@".into(),
                    };
                    Some(("pulse", input))
                }
                "dshow" if self.windows => {
                    let name = device.strip_prefix("audio=")?;
                    (valid_audio_device_name(name) && !name.contains(':'))
                        .then(|| ("dshow", device.into()))
                }
                _ => None,
            };
        }
        if !self.linux
            || source.device_spec.is_some()
            || source.kind == AudioSourceKind::Application
        {
            return None;
        }
        if spec.starts_with("alsa_input.") || spec.ends_with(".monitor") {
            return Some(("pulse", spec.into()));
        }
        let default_device = match source.kind {
            AudioSourceKind::Microphone => "default",
            AudioSourceKind::SystemAudio => "@DEFAULT_MONITOR@",
            _ => return None,
        };
        self.pulse.then(|| ("pulse", default_device.into()))
    }
}

fn local_display(display: &str) -> bool {
    display.strip_prefix(':').is_some_and(|number| match number.split_once('.') {
        Some((display, screen)) => ascii_digits(display) && ascii_digits(screen),
        None => ascii_digits(number),
    })
}

fn device_index(value: &str) -> Option<u32> {
    if !ascii_digits(value) {
        return None;
    }
    value.parse().ok()
}

fn ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn color_bars(id: &str) -> bool {
    let id = id.trim();
    id.eq_ignore_ascii_case("color-bars") || id.eq_ignore_ascii_case("color_bars")
}

fn is_virtual(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    color_bars(&id)
        || matches!(
            id.as_str(),
            "screen-mock" | "screen_mock" | "camera-mock" | "camera_mock"
        )
        || matches!(
            id.split(['-', '_', ':', '/']).next(),
            Some("virtual" | "mock")
        )
}

struct Feed<B> {
    buffer: B,
    latest: Option<Instant>,
    closed: bool,
}

struct LiveCapture<P, B> {
    // Dropping the FFmpeg source kills and reaps the child, closing the reader's pipe.
    _process: P,
    feed: Arc<Mutex<Feed<B>>>,
    started: Instant,
}

impl<P, B: Default + Send + 'static> LiveCapture<P, B> {
    fn start<T, E>(
        process: P,
        mut read: impl FnMut() -> Result<T, E> + Send + 'static,
        mut store: impl FnMut(&mut B, T) + Send + 'static,
    ) -> Option<Self> {
        let feed = Arc::new(Mutex::new(Feed {
            buffer: B::default(),
            latest: None,
            closed: false,
        }));
        let writer = feed.clone();
        let started = Instant::now();
        thread::Builder::new()
            .name("flat-studio-capture".into())
            .spawn(move || {
                while let Ok(packet) = read() {
                    let mut feed = lock(&writer);
                    store(&mut feed.buffer, packet);
                    feed.latest = Some(Instant::now());
                }
                lock(&writer).closed = true;
            })
            .ok()?;
        Some(Self {
            _process: process,
            feed,
            started,
        })
    }

    fn expired(&self, feed: &Feed<B>) -> bool {
        feed.closed || feed.latest.unwrap_or(self.started).elapsed() >= CAPTURE_TIMEOUT
    }
}

struct CaptureInput<P, B, F> {
    live: Option<LiveCapture<P, B>>,
    fallback: F,
    fallback_mode: CaptureMode,
}

impl<P, B: Default + Send + 'static, F> CaptureInput<P, B, F> {
    fn mode(&self) -> CaptureMode {
        if let Some(live) = &self.live {
            let feed = lock(&live.feed);
            if feed.latest.is_some() && !live.expired(&feed) {
                return CaptureMode::Live;
            }
        }
        self.fallback_mode
    }

    fn live_data<T>(&mut self, read: impl FnOnce(&mut B) -> Option<T>) -> Option<T> {
        let live = self.live.as_ref()?;
        {
            let mut feed = lock(&live.feed);
            if !live.expired(&feed) {
                return read(&mut feed.buffer);
            }
        }
        self.live = None;
        None
    }
}

fn start_video(
    mut process: FfmpegCaptureSource,
) -> Option<LiveCapture<FfmpegCaptureSource, Option<Frame>>> {
    let read = process.take_reader()?;
    LiveCapture::start(process, read, |latest, frame| *latest = Some(frame))
}

pub(super) struct VideoInput(
    CaptureInput<FfmpegCaptureSource, Option<Frame>, Box<dyn VideoSource + Send>>,
);

impl VideoInput {
    pub(super) fn new(devices: &CaptureDevices, kind: VideoKind, id: &str) -> Self {
        let fallback: Box<dyn VideoSource + Send> = if color_bars(id) {
            Box::new(ColorBarsSource::new(320, 180))
        } else if (kind == VideoKind::Camera && id != "screen-0")
            || matches!(id, "camera-0" | "camera-mock" | "camera_mock")
        {
            Box::new(CameraMockSource::new(160, 120))
        } else {
            Box::new(ScreenMockSource::new(320, 180))
        };
        let live = devices.video_device(kind, id).and_then(|device| {
            let (width, height) = match kind {
                VideoKind::Camera => (640, 480),
                _ => (1280, 720),
            };
            let process = FfmpegCaptureSource::native_input(devices.ffmpeg(), device, width, height, 30).ok()?;
            start_video(process)
        });
        let fallback_mode = if is_virtual(id) || (kind == VideoKind::Window && !id.starts_with("window:")) {
            CaptureMode::Virtual
        } else {
            CaptureMode::Fallback
        };
        Self(CaptureInput {
            live,
            fallback,
            fallback_mode,
        })
    }

    pub(super) fn mode(&self) -> CaptureMode {
        self.0.mode()
    }

    pub(super) fn frame(&mut self) -> Result<Frame, CaptureError> {
        if let Some(frame) = self.0.live_data(|latest| latest.clone()) {
            return Ok(frame);
        }
        self.0.fallback.capture_frame()
    }
}

pub(super) struct MediaInput {
    pub path: String,
    pub looping: bool,
    input: CaptureInput<FfmpegCaptureSource, Option<Frame>, ()>,
}

impl MediaInput {
    pub fn new(devices: &CaptureDevices, path: &str, looping: bool) -> Self {
        let live = (|| {
            if cfg!(test) || path.starts_with('-') || !Path::new(path).is_file() {
                return None;
            }
            let kind = FfmpegCaptureKind::MediaFile {
                path: path.into(),
                looping,
            };
            start_video(FfmpegCaptureSource::new(devices.ffmpeg(), kind, 1280, 720, 30).ok()?)
        })();
        Self {
            path: path.into(),
            looping,
            input: CaptureInput { live, fallback: (), fallback_mode: CaptureMode::Fallback },
        }
    }

    pub fn frame(&mut self) -> Option<Frame> {
        self.input.live_data(|latest| latest.clone())
    }

    pub fn mode(&self) -> CaptureMode {
        self.input.mode()
    }
}

pub(super) struct AudioInput {
    input: CaptureInput<FfmpegAudioSource, VecDeque<f32>, VirtualToneSource>,
    device: Option<(&'static str, String)>,
}

impl AudioInput {
    pub(super) fn new(
        devices: &CaptureDevices,
        source: &AudioSourceConfig,
        rate: u32,
        channels: u16,
    ) -> Self {
        let fallback_hz = match source.kind {
            AudioSourceKind::Microphone => 440.0,
            AudioSourceKind::Application => 330.0,
            _ => 220.0,
        };
        let device = devices.audio_device(source);
        let virtual_source = source.kind == AudioSourceKind::Virtual
            || (source.device_spec.is_none()
                && (is_virtual(&source.id)
                    || (source.kind == AudioSourceKind::Application && device.is_none())));
        let (fallback_mode, fallback) = if virtual_source {
            (
                CaptureMode::Virtual,
                VirtualToneSource::sine(fallback_hz, rate, channels).with_amplitude(0.25),
            )
        } else {
            (
                CaptureMode::Fallback,
                VirtualToneSource::silence(rate, channels),
            )
        };
        Self {
            input: CaptureInput {
                live: None,
                fallback,
                fallback_mode,
            },
            device,
        }
    }

    pub(super) fn mode(&self) -> CaptureMode {
        self.input.mode()
    }

    pub(super) fn samples(
        &mut self,
        devices: &CaptureDevices,
        frames: usize,
    ) -> Result<Vec<f32>, AudioError> {
        if let Some((driver, device)) = self.device.take() {
            let rate = self.input.fallback.sample_rate();
            let channels = self.input.fallback.channels();
            let args = ["-f".into(), driver.into(), "-i".into(), device];
            self.input.live = FfmpegAudioSource::new(devices.ffmpeg(), &args, rate, channels)
                .ok()
                .and_then(|mut process| {
                    let chunk = (rate / 100).max(1) as usize;
                    // Output can request as much as a second of audio per tick at 1 fps.
                    let capacity = (rate as usize + chunk * 10) * usize::from(channels);
                    let read = process.take_reader(chunk)?;
                    LiveCapture::start(process, read, move |buffer: &mut VecDeque<f32>, pcm| {
                        let excess = (buffer.len() + pcm.len()).saturating_sub(capacity);
                        buffer.drain(..excess);
                        buffer.extend(pcm);
                    })
                });
        }
        let channels = usize::from(self.input.fallback.channels());
        let count = frames * channels;
        let headroom = self.input.fallback.sample_rate() as usize * channels / 10;
        if let Some(samples) = self.input.live_data(|buffer| {
            (!buffer.is_empty()).then(|| {
                let stale = buffer.len().saturating_sub(count + headroom);
                // Drop whole sample frames to preserve channel order.
                buffer.drain(..stale - stale % channels);
                let mut samples: Vec<_> = buffer.drain(..count.min(buffer.len())).collect();
                samples.resize(count, 0.0);
                samples
            })
        }) {
            return Ok(samples);
        }
        self.input.fallback.read_samples(frames)
    }
}

#[cfg(test)]
mod tests;
