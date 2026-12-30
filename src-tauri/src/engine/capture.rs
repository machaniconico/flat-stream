use super::lock;
use flat_audio::devices::{pipewire_source_name, valid_audio_device_name};
use flat_audio::{
    AudioCapture, AudioError, FfmpegAudioSource, HybridAudioCaptureSource, NativeAudioBackend,
    NativeAudioConfig, NativeAudioTarget, VirtualToneSource,
};
use flat_capture::ffmpeg::DshowMode;
use flat_capture::{
    CameraMockSource, CaptureError, ColorBarsSource, FfmpegCaptureKind, FfmpegCaptureSource,
    HybridCaptureSource, NativeCaptureBackend, NativeCaptureConfig, NativeCaptureTarget,
    PortalSources, ScreenMockSource, VideoSource,
};
use flat_core::{AudioSourceConfig, AudioSourceKind};
use flat_render::Frame;
use serde::Serialize;
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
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

#[derive(Clone, Default, Serialize)]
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
        if id.trim_start().starts_with("dshow:") {
            let device = id.strip_prefix("dshow:video=")?;
            return (self.windows
                && kind == VideoKind::Camera
                && flat_core::probe::valid_dshow_selector(device))
            .then(|| FfmpegCaptureKind::Dshow {
                device: device.into(),
                mode: DshowMode::Hd1080p60,
            });
        }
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
                    flat_core::probe::valid_dshow_selector(name).then(|| ("dshow", device.into()))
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

pub(super) fn native_window_id(id: &str) -> bool {
    matches!(
        NativeCaptureTarget::parse(id),
        Ok(NativeCaptureTarget::WgcWindow { .. }
            | NativeCaptureTarget::SckWindow { .. }
            | NativeCaptureTarget::Portal {
                sources: PortalSources::Window | PortalSources::Any
            })
    )
}

fn native_video_target(
    kind: VideoKind,
    id: &str,
    backend: Option<NativeCaptureBackend>,
) -> Option<NativeCaptureTarget> {
    use NativeCaptureBackend::*;
    use NativeCaptureTarget::*;
    if kind == VideoKind::Camera || is_virtual(id) {
        return None;
    }
    if let Ok(target) = NativeCaptureTarget::parse(id) {
        return match kind {
            VideoKind::Window if native_window_id(id) => Some(target),
            VideoKind::Screen if target.kind() == flat_capture::VideoTargetKind::Screen => {
                Some(target)
            }
            _ => None,
        };
    }
    let backend = backend?;
    match (kind, id, backend) {
        (VideoKind::Screen, "screen-0", PipeWirePortal) => Some(Portal {
            sources: PortalSources::Screen,
        }),
        (VideoKind::Screen, "screen-0", _) => Some(PrimaryDisplay { backend }),
        // A portal picker cannot address a specific X11 window. Keep its XID on X11.
        (VideoKind::Window, _, _) => {
            let id = flat_capture::devices::window_id(id.strip_prefix("window:")?)?;
            match backend {
                WindowsGraphicsCapture => Some(WgcWindow { hwnd: id.into() }),
                ScreenCaptureKit => Some(SckWindow { window_id: id }),
                PipeWirePortal | NativeCaptureBackend::Spout | NativeCaptureBackend::Syphon => None,
            }
        }
        _ => None,
    }
}

fn native_audio_target(
    devices: &CaptureDevices,
    source: &AudioSourceConfig,
) -> Option<NativeAudioTarget> {
    let spec = source.device_spec.as_deref().unwrap_or(&source.id);
    if source.kind == AudioSourceKind::Virtual || !valid_audio_device_name(spec) {
        return None;
    }
    let target = NativeAudioTarget::parse(spec).ok().or_else(|| {
        let id = device_index(spec.strip_prefix("pipewire:")?)?;
        (id != u32::MAX).then_some(NativeAudioTarget::PipeWireNode { id })
    })?;
    match target.backend() {
        NativeAudioBackend::PipeWire if devices.linux => Some(target),
        NativeAudioBackend::WasapiProcessLoopback if devices.windows => Some(target),
        _ => None,
    }
}

fn local_display(display: &str) -> bool {
    display
        .strip_prefix(':')
        .is_some_and(|number| match number.split_once('.') {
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

struct LiveCapture<B> {
    // Dropping the FFmpeg source kills and reaps the child, closing the reader's pipe.
    _process: Box<dyn Send>,
    feed: Arc<Mutex<Feed<B>>>,
    started: Instant,
    startup_timeout: Duration,
}

impl<B: Default + Send + 'static> LiveCapture<B> {
    fn start<T, E>(
        process: impl Send + 'static,
        read: impl FnMut() -> Result<T, E> + Send + 'static,
        store: impl FnMut(&mut B, T) + Send + 'static,
    ) -> Option<Self> {
        Self::spawn(process, CAPTURE_TIMEOUT, move || Some(read), store)
    }

    fn spawn<T, E, R: FnMut() -> Result<T, E>>(
        process: impl Send + 'static,
        startup_timeout: Duration,
        open: impl FnOnce() -> Option<R> + Send + 'static,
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
                let Some(mut read) = open() else {
                    lock(&writer).closed = true;
                    return;
                };
                while let Ok(packet) = read() {
                    let mut feed = lock(&writer);
                    store(&mut feed.buffer, packet);
                    feed.latest = Some(Instant::now());
                }
                lock(&writer).closed = true;
            })
            .ok()?;
        Some(Self {
            _process: Box::new(process),
            feed,
            started,
            startup_timeout,
        })
    }

    fn expired(&self, feed: &Feed<B>) -> bool {
        feed.closed
            || match feed.latest {
                Some(latest) => latest.elapsed() >= CAPTURE_TIMEOUT,
                None => self.started.elapsed() >= self.startup_timeout,
            }
    }
}

// The reader owns the hybrid source. Signal its interruptible read on drop,
// leaving the bounded backend teardown off the scene lock.
enum NativeStop {
    Video(flat_capture::CaptureStopHandle),
    Audio(flat_audio::AudioStopHandle),
}

impl Drop for NativeStop {
    fn drop(&mut self) {
        match self {
            Self::Video(stop) => stop.stop(),
            Self::Audio(stop) => stop.stop(),
        }
    }
}

impl<B: Default + Send + 'static> LiveCapture<B> {
    fn native<S: Send + 'static, T, E>(
        timeout: Duration,
        open: impl FnOnce() -> Result<(S, NativeStop), E> + Send + 'static,
        mut read: impl FnMut(&mut S) -> Result<T, E> + Send + 'static,
        store: impl FnMut(&mut B, T) + Send + 'static,
    ) -> Option<Self> {
        let owner = Arc::new(OnceLock::new());
        let weak = Arc::downgrade(&owner);
        // A late open after drop must stop before the first read.
        Self::spawn(
            owner,
            timeout + CAPTURE_TIMEOUT,
            move || {
                if weak.strong_count() == 0 {
                    return None;
                }
                let (mut source, stop) = open().ok()?;
                weak.upgrade()?.set(stop).ok()?;
                Some(move || read(&mut source))
            },
            store,
        )
    }
}

struct CaptureInput<B, F> {
    live: Option<LiveCapture<B>>,
    fallback: F,
    fallback_mode: CaptureMode,
}

impl<B: Default + Send + 'static, F> CaptureInput<B, F> {
    // A pending first packet also displays fallback, but must not be restarted.
    fn failed(&self) -> bool {
        self.fallback_mode == CaptureMode::Fallback
            && self
                .live
                .as_ref()
                .is_none_or(|live| live.expired(&lock(&live.feed)))
    }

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

fn start_video(mut process: FfmpegCaptureSource) -> Option<LiveCapture<Option<Frame>>> {
    let read = process.take_reader()?;
    LiveCapture::start(process, read, |latest, frame| *latest = Some(frame))
}

struct DshowStartup {
    bin: String,
    device: String,
    remaining: std::array::IntoIter<DshowMode, 5>,
}

impl DshowStartup {
    fn next(&mut self) -> Option<LiveCapture<Option<Frame>>> {
        let mode = self.remaining.next()?;
        let kind = FfmpegCaptureKind::Dshow {
            device: self.device.clone(),
            mode,
        };
        let open = if mode != DshowMode::Native {
            FfmpegCaptureSource::new
        } else {
            FfmpegCaptureSource::native_input
        };
        start_video(open(&self.bin, kind, 1280, 720, 60).ok()?)
    }
}

pub(super) struct VideoInput(
    CaptureInput<Option<Frame>, Box<dyn VideoSource + Send>>,
    Option<DshowStartup>,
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
        let target = if cfg!(test) {
            None
        } else {
            native_video_target(kind, id, NativeCaptureBackend::for_current_os())
        };
        let mut device = devices.video_device(kind, id);
        // Never broaden an invalid spec or a window picker to the full desktop.
        if flat_capture::is_native_spec(id)
            && !matches!(
                target,
                Some(NativeCaptureTarget::Portal {
                    sources: PortalSources::Screen
                })
            )
        {
            device = None;
        }
        let (width, height) = if kind == VideoKind::Camera {
            (640, 480)
        } else {
            (1280, 720)
        };
        let mut startup = None;
        let live = if let Some(FfmpegCaptureKind::Dshow { device, mode }) = device {
            let mut modes = DshowStartup {
                bin: devices.ffmpeg().into(),
                device,
                remaining: [
                    mode,
                    DshowMode::Hd1080p5994,
                    DshowMode::Hd720p60,
                    DshowMode::Hd720p5994,
                    DshowMode::Native,
                ]
                .into_iter(),
            };
            let live = modes.next();
            if live.is_some() {
                startup = Some(modes);
            }
            live
        } else if let Some(target) = target {
            let config = NativeCaptureConfig::new(target, width, height, 30);
            let bin = devices.ffmpeg().to_owned();
            LiveCapture::native(
                config.start_timeout,
                move || {
                    let source = match device {
                        Some(kind) => {
                            HybridCaptureSource::open_with_ffmpeg_fallback(config, &bin, kind)?
                        }
                        None => HybridCaptureSource::open(config, None)?,
                    };
                    let stop = NativeStop::Video(source.stop_handle());
                    Ok((source, stop))
                },
                VideoSource::capture_frame,
                |latest, frame| *latest = Some(frame),
            )
        } else {
            device.and_then(|device| {
                start_video(
                    FfmpegCaptureSource::native_input(devices.ffmpeg(), device, width, height, 30)
                        .ok()?,
                )
            })
        };
        let fallback_mode = if is_virtual(id)
            || (kind == VideoKind::Window && !id.starts_with("window:") && !native_window_id(id))
        {
            CaptureMode::Virtual
        } else {
            CaptureMode::Fallback
        };
        Self(
            CaptureInput {
                live,
                fallback,
                fallback_mode,
            },
            startup,
        )
    }

    pub(super) fn failed(&self) -> bool {
        self.0.failed()
            && (self.1.as_ref().is_none_or(|s| s.remaining.len() == 0)
                || self
                    .0
                    .live
                    .as_ref()
                    .is_some_and(|live| lock(&live.feed).latest.is_some()))
    }

    pub(super) fn mode(&self) -> CaptureMode {
        self.0.mode()
    }

    pub(super) fn frame(&mut self) -> Result<Frame, CaptureError> {
        if let (Some(startup), Some(live)) = (&mut self.1, &self.0.live) {
            let feed = lock(&live.feed);
            if feed.latest.is_some() {
                // A disconnect after a complete frame requires explicit rediscovery.
                self.1 = None;
            } else {
                let expired = live.expired(&feed);
                drop(feed);
                if !expired {
                    return self.0.fallback.capture_frame();
                }
                self.0.live = None; // reap before opening this exclusive device again
                self.0.live = startup.next();
                if self.0.live.is_none() {
                    self.1 = None;
                }
                return self.0.fallback.capture_frame();
            }
        }
        if let Some(frame) = self.0.live_data(|latest| latest.clone()) {
            return Ok(frame);
        }
        self.0.fallback.capture_frame()
    }
}

pub(super) struct MediaInput {
    pub path: String,
    pub looping: bool,
    input: CaptureInput<Option<Frame>, ()>,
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
            input: CaptureInput {
                live,
                fallback: (),
                fallback_mode: CaptureMode::Fallback,
            },
        }
    }

    pub fn frame(&mut self) -> Option<Frame> {
        self.input.live_data(|latest| latest.clone())
    }

    pub fn mode(&self) -> CaptureMode {
        self.input.mode()
    }
}

// Resolve only on demotion, keeping device discovery off the mixer thread.
fn audio_fallback(target: &NativeAudioTarget, microphone: bool) -> Option<(&'static str, String)> {
    match target.backend() {
        NativeAudioBackend::PipeWire => {
            let device = match target {
                NativeAudioTarget::PipeWireNode { id } if microphone => pipewire_source_name(*id)?,
                _ if microphone => "default".into(),
                _ => "@DEFAULT_MONITOR@".into(),
            };
            Some(("pulse", device))
        }
        NativeAudioBackend::WasapiProcessLoopback => {
            if cfg!(test) || !cfg!(target_os = "windows") {
                return None;
            }
            let device = flat_audio::discover_audio_targets().into_iter().find(|t| {
                t.backend == flat_audio::AudioBackendKind::Dshow
                    && t.kind == flat_audio::AudioTargetKind::SystemAudio
            })?;
            Some(("dshow", device.device_spec.strip_prefix("dshow:")?.into()))
        }
    }
}

fn open_native_audio(
    config: NativeAudioConfig,
    bin: String,
    microphone: bool,
) -> Result<(HybridAudioCaptureSource, NativeStop), AudioError> {
    let target = config.target.clone();
    let (rate, channels) = (config.sample_rate, config.channels);
    let fallback: flat_audio::AudioFallbackFactory = Box::new(move || {
        let (driver, device) = audio_fallback(&target, microphone)
            .ok_or_else(|| AudioError::CaptureRead("no matching FFmpeg audio device".into()))?;
        let args = ["-f".into(), driver.into(), "-i".into(), device];
        Ok(Box::new(FfmpegAudioSource::new(
            &bin, &args, rate, channels,
        )?))
    });
    let policy = if cfg!(test) {
        flat_audio::NativeAudioPolicy::Off
    } else {
        flat_audio::NativeAudioPolicy::from_env()
    };
    let source = HybridAudioCaptureSource::open_with_policy(config, policy, fallback)?;
    let stop = NativeStop::Audio(source.stop_handle());
    Ok((source, stop))
}

pub(super) struct AudioInput {
    input: CaptureInput<VecDeque<f32>, VirtualToneSource>,
    device: Option<(&'static str, String)>,
    native: Option<NativeAudioTarget>,
    microphone: bool,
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
        let native = native_audio_target(devices, source);
        let device = if native.is_none() {
            devices.audio_device(source)
        } else {
            None
        };
        let virtual_source = source.kind == AudioSourceKind::Virtual
            || (source.device_spec.is_none()
                && (is_virtual(&source.id)
                    || (source.kind == AudioSourceKind::Application
                        && device.is_none()
                        && !flat_audio::is_native_audio_spec(&source.id))));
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
            native,
            microphone: source.kind == AudioSourceKind::Microphone,
        }
    }

    pub(super) fn mode(&self) -> CaptureMode {
        self.input.mode()
    }

    pub(super) fn failed(&self) -> bool {
        self.device.is_none() && self.native.is_none() && self.input.failed()
    }

    pub(super) fn samples(
        &mut self,
        devices: &CaptureDevices,
        frames: usize,
    ) -> Result<Vec<f32>, AudioError> {
        if self.native.is_some() || self.device.is_some() {
            let rate = self.input.fallback.sample_rate();
            let channels = self.input.fallback.channels();
            let chunk = (rate / 100).max(1) as usize;
            // Output can request as much as a second of audio per tick at 1 fps.
            let capacity = (rate as usize + chunk * 10) * usize::from(channels);
            let store = move |buffer: &mut VecDeque<f32>, pcm: Vec<f32>| {
                let excess = (buffer.len() + pcm.len()).saturating_sub(capacity);
                buffer.drain(..excess);
                buffer.extend(pcm);
            };
            self.input.live = if let Some(target) = self.native.take() {
                let config = NativeAudioConfig::new(target, rate, channels);
                let bin = devices.ffmpeg().to_owned();
                let microphone = self.microphone;
                LiveCapture::native(
                    config.start_timeout,
                    move || open_native_audio(config, bin, microphone),
                    move |source| source.read_samples(chunk),
                    store,
                )
            } else {
                self.device.take().and_then(|(driver, device)| {
                    let args = ["-f".into(), driver.into(), "-i".into(), device];
                    let mut process =
                        FfmpegAudioSource::new(devices.ffmpeg(), &args, rate, channels).ok()?;
                    let read = process.take_reader(chunk)?;
                    LiveCapture::start(process, read, store)
                })
            };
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
