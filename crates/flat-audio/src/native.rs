#![forbid(unsafe_code)]
use crate::sanitize_sample;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NativeAudioBackend {
    WasapiProcessLoopback,
    PipeWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NativeAudioTarget {
    WasapiProcess { pid: u32 },
    WasapiExcludeProcess { pid: u32 },
    WasapiDefault,
    PipeWireNode { id: u32 },
    PipeWireApp { name: String },
    PipeWireDefault,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NativeAudioError {
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("invalid native audio target: {0}")]
    InvalidTarget(String),
    #[error("invalid pcm layout: {0}")]
    InvalidLayout(String),
    #[error("native audio backend failed: {0}")]
    Backend(String),
    #[error("native audio timed out: {0}")]
    Timeout(String),
    #[error("native audio stopped")]
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Little-endian interleaved PCM. I24 uses three packed bytes.
pub enum NativeSampleFormat {
    I16,
    I24,
    I32,
    F32,
}
#[derive(Debug, Clone, Copy)]
pub struct RawAudioView<'a> {
    pub format: NativeSampleFormat,
    pub sample_rate: u32,
    pub channels: u16,
    pub data: &'a [u8],
}

pub const NATIVE_AUDIO_MIN_RATE: u32 = 8_000;
pub const NATIVE_AUDIO_MAX_RATE: u32 = 192_000;
pub const NATIVE_AUDIO_MAX_CHANNELS: u16 = 8;
pub const NATIVE_AUDIO_BUFFER_MS: u32 = 200;
pub const NATIVE_AUDIO_STOP_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeAudioConfig {
    pub target: NativeAudioTarget,
    pub sample_rate: u32,
    pub channels: u16,
    pub start_timeout: Duration,
    pub stop_timeout: Duration,
    pub read_timeout: Duration,
}

pub trait NativeAudioBackendImpl: Send + 'static {
    fn start(
        &mut self,
        config: &NativeAudioConfig,
        sink: AudioSink,
    ) -> Result<Box<dyn NativeAudioSession>, NativeAudioError>;
}
pub trait NativeAudioSession: Send + 'static {
    fn stop(&mut self);
}
pub type AudioFallbackFactory =
    Box<dyn FnOnce() -> Result<Box<dyn AudioCapture + Send>, AudioError> + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HybridAudioState {
    Native,
    Fallback,
    Failed,
    Stopped,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HybridAudioStats {
    pub native_frames: u64,
    pub fallback_frames: u64,
    pub dropped_frames: u64,
    pub underruns: u64,
    pub rejected_packets: u64,
    pub isolated: bool,
    pub fallback_reason: Option<String>,
    pub reconnect_attempts: u64,
    pub reconnect_successes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NativeAudioPolicy {
    #[default]
    Auto,
    Off,
    PreferNative,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeAudioCapability {
    pub backend: Option<NativeAudioBackend>,
    pub available: bool,
    pub per_app: bool,
    pub exclude: bool,
    pub system: bool,
    pub reason: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeAudioProbe {
    pub backend: Option<NativeAudioBackend>,
    pub api_present: bool,
    pub service_present: bool,
    pub per_app: bool,
    pub exclude: bool,
    pub system: bool,
    pub detail: Option<String>,
}

#[cfg(target_os = "linux")]
use crate::native_linux as platform;
#[cfg(target_os = "windows")]
use crate::native_win as platform;
use crate::{AudioCapture, AudioError, FfmpegAudioSource};
use std::{
    collections::VecDeque,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex, MutexGuard, TryLockError,
    },
    thread,
    time::{Duration, Instant},
};
use NativeAudioError as Error;

impl NativeAudioBackend {
    pub const fn for_current_os() -> Option<Self> {
        if cfg!(target_os = "windows") {
            Some(Self::WasapiProcessLoopback)
        } else if cfg!(target_os = "linux") {
            Some(Self::PipeWire)
        } else {
            None
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WasapiProcessLoopback => "wasapi",
            Self::PipeWire => "pipewire",
        }
    }
}
pub fn is_native_audio_spec(s: &str) -> bool {
    s.starts_with("wasapi:") || s.starts_with("pipewire:")
}
impl NativeAudioTarget {
    pub fn parse(spec: &str) -> Result<Self, Error> {
        let invalid = || Error::InvalidTarget(spec.into());
        match spec {
            "wasapi:default" => return Ok(Self::WasapiDefault),
            "pipewire:default" => return Ok(Self::PipeWireDefault),
            _ => {}
        }
        if let Some(name) = spec.strip_prefix("pipewire:app:") {
            return if name.len() <= 128 && crate::devices::valid_audio_device_name(name) {
                Ok(Self::PipeWireApp { name: name.into() })
            } else {
                Err(invalid())
            };
        }
        let (kind, value) = spec.rsplit_once(':').ok_or_else(invalid)?;
        if value.len() > 10 || !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        let n = value.parse::<u32>().map_err(|_| invalid())?;
        match kind {
            "wasapi:pid" if n != 0 => Ok(Self::WasapiProcess { pid: n }),
            "wasapi:exclude-pid" if n != 0 => Ok(Self::WasapiExcludeProcess { pid: n }),
            "pipewire:node" if n != u32::MAX => Ok(Self::PipeWireNode { id: n }),
            _ => Err(invalid()),
        }
    }
    pub fn to_spec(&self) -> String {
        match self {
            Self::WasapiProcess { pid } => format!("wasapi:pid:{pid}"),
            Self::WasapiExcludeProcess { pid } => format!("wasapi:exclude-pid:{pid}"),
            Self::PipeWireNode { id } => format!("pipewire:node:{id}"),
            Self::PipeWireApp { name } => format!("pipewire:app:{name}"),
            _ => format!("{}:default", self.backend().as_str()),
        }
    }
    pub fn backend(&self) -> NativeAudioBackend {
        match self {
            Self::WasapiDefault
            | Self::WasapiProcess { .. }
            | Self::WasapiExcludeProcess { .. } => NativeAudioBackend::WasapiProcessLoopback,
            _ => NativeAudioBackend::PipeWire,
        }
    }
    pub fn is_per_app(&self) -> bool {
        !matches!(self, Self::WasapiDefault | Self::PipeWireDefault)
    }
}
fn layout(rate: u32, channels: u16) -> Result<(), Error> {
    if !(NATIVE_AUDIO_MIN_RATE..=NATIVE_AUDIO_MAX_RATE).contains(&rate)
        || !(1..=NATIVE_AUDIO_MAX_CHANNELS).contains(&channels)
    {
        Err(Error::InvalidLayout(format!("{rate}Hz/{channels}ch")))
    } else {
        Ok(())
    }
}
impl NativeAudioConfig {
    pub fn new(target: NativeAudioTarget, sample_rate: u32, channels: u16) -> Self {
        Self {
            target,
            sample_rate,
            channels,
            start_timeout: Duration::from_secs(2),
            stop_timeout: NATIVE_AUDIO_STOP_TIMEOUT,
            read_timeout: Duration::from_millis(100),
        }
    }
    pub fn validate(&self) -> Result<(), AudioError> {
        layout(self.sample_rate, self.channels)
            .and_then(|_| NativeAudioTarget::parse(&self.target.to_spec()))
            .map(|_| ())
            .map_err(|e| AudioError::InvalidConfig(e.to_string()))
    }
}
pub fn convert_pcm_to_f32(view: &RawAudioView<'_>) -> Result<Vec<f32>, Error> {
    use NativeSampleFormat::*;
    layout(view.sample_rate, view.channels)?;
    let width = match view.format {
        I16 => 2,
        I24 => 3,
        _ => 4,
    };
    if !view
        .data
        .chunks_exact(width * view.channels as usize)
        .remainder()
        .is_empty()
    {
        return Err(Error::InvalidLayout("partial frame".into()));
    }
    Ok(view
        .data
        .chunks_exact(width)
        .map(|b| match view.format {
            I16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.,
            I24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8388608.,
            I32 => (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2147483648.) as f32,
            F32 => sanitize_sample(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        })
        .collect())
}
pub fn remap_channels(input: &[f32], in_channels: u16, out_channels: u16) -> Vec<f32> {
    let (n, m) = (in_channels as usize, out_channels as usize);
    if n == 0 || m == 0 {
        return vec![];
    }
    let mut out = vec![0.; input.len() / n * m];
    for (src, dst) in input.chunks_exact(n).zip(out.chunks_exact_mut(m)) {
        match (n, m) {
            (1, _) => dst[..m.min(2)].fill(src[0]),
            (_, 1) => dst[0] = (src[0] + src[1]) * 0.5,
            _ => dst[..m.min(n)].copy_from_slice(&src[..m.min(n)]),
        }
    }
    out
}
#[derive(Debug, Clone)]
pub struct LinearResampler {
    input: u32,
    output: u32,
    channels: usize,
    phase: u32,
    previous: Vec<f32>,
}
impl LinearResampler {
    pub fn new(input: u32, output: u32, channels: u16) -> Result<Self, Error> {
        layout(input, channels)?;
        layout(output, channels)?;
        Ok(Self {
            input,
            output,
            channels: channels as usize,
            phase: 0,
            previous: Vec::with_capacity(channels as usize),
        })
    }
    pub fn reset(&mut self) {
        self.phase = 0;
        self.previous.clear()
    }
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let n = self.channels;
        if self.input == self.output {
            return input[..input.len() / n * n].to_vec();
        }
        let mut out = Vec::with_capacity(
            ((input.len() / n) as u64 * self.output as u64 + self.phase as u64)
                .div_euclid(self.input as u64) as usize
                * n,
        );
        // As in GuestRing, measure each crossing backwards from the current frame.
        for frame in input.chunks_exact(n) {
            if self.previous.is_empty() {
                self.previous.extend_from_slice(frame)
            }
            self.phase += self.output;
            while self.phase >= self.input {
                self.phase -= self.input;
                let t = self.phase as f32 / self.output as f32;
                out.extend(frame.iter().zip(&self.previous).map(|(&x, &p)| {
                    if self.phase == 0 || x == p {
                        x
                    } else {
                        x + (p - x) * t
                    }
                }));
            }
            self.previous.copy_from_slice(frame);
        }
        out
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub type NativeAudioRingStats = crate::capture::GuestAudioStats;

#[derive(Default)]
struct Queue {
    data: VecDeque<f32>,
    stats: NativeAudioRingStats,
    closed: bool,
    failure: Option<Error>,
    rejected: u64,
}
#[derive(Clone)]
pub struct NativeAudioRing {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    capacity: usize,
    channels: usize,
}
impl NativeAudioRing {
    pub fn new(rate: u32, channels: u16) -> Result<Self, Error> {
        layout(rate, channels)?;
        let capacity = (rate * NATIVE_AUDIO_BUFFER_MS / 1000) as usize;
        let channels = channels as usize;
        let queue = Queue {
            data: VecDeque::with_capacity(capacity * channels),
            ..Default::default()
        };
        Ok(Self {
            shared: Arc::new((Mutex::new(queue), Condvar::new())),
            capacity,
            channels,
        })
    }
    pub fn capacity_frames(&self) -> usize {
        self.capacity
    }
    pub fn push(&self, input: &[f32]) -> usize {
        let mut q = lock(&self.shared.0);
        if q.closed {
            return 0;
        }
        let n = self.channels;
        let frames = input.len() / n;
        let excess = (q.data.len() / n + frames).saturating_sub(self.capacity);
        let discard = (excess * n).min(q.data.len());
        q.data.drain(..discard);
        q.stats.dropped_frames = q.stats.dropped_frames.saturating_add(excess as u64);
        q.data.extend(&input[excess * n - discard..frames * n]);
        self.shared.1.notify_all();
        frames
    }
    fn read_sample_count(&self, frames: usize) -> Option<usize> {
        // Bound each output allocation to 16 MiB, including silence padding.
        const MAX_SAMPLES: usize = 16 * 1024 * 1024 / size_of::<f32>();
        frames
            .checked_mul(self.channels)
            .filter(|&n| n <= MAX_SAMPLES)
    }
    pub fn pop(&self, frames: usize, timeout: Duration) -> (Vec<f32>, usize) {
        let Some(count) = self.read_sample_count(frames) else {
            return (Vec::new(), 0);
        };
        let (m, cv) = &*self.shared;
        let (mut q, _) = cv
            .wait_timeout_while(lock(m), timeout, |q| !q.closed && q.data.len() < count)
            .unwrap_or_else(|e| e.into_inner());
        let used = q.data.len().min(count);
        let mut samples = vec![0.; count];
        for (dst, x) in samples.iter_mut().zip(q.data.drain(..used)) {
            *dst = x
        }
        if used < count {
            q.stats.underruns += 1
        }
        (samples, used / self.channels)
    }
    pub fn stats(&self) -> NativeAudioRingStats {
        let q = lock(&self.shared.0);
        NativeAudioRingStats {
            buffered_frames: q.data.len() / self.channels,
            ..q.stats
        }
    }
    pub fn close(&self) {
        lock(&self.shared.0).closed = true;
        self.shared.1.notify_all()
    }
}

#[derive(Clone)]
pub struct AudioStopHandle {
    stopped: Arc<AtomicBool>,
    ring: Arc<Mutex<NativeAudioRing>>,
}
impl AudioStopHandle {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        lock(&self.ring).close()
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    fn ring(&self) -> NativeAudioRing {
        lock(&self.ring).clone()
    }
    fn wait_during_backoff(&self, backoff: Duration) {
        let ring = self.ring();
        let (queue, wake) = &*ring.shared;
        let _ = wake.wait_timeout_while(lock(queue), backoff, |_| !self.is_stopped());
    }
}
struct Converter {
    format: NativeSampleFormat,
    channels: u16,
    resampler: LinearResampler,
}
#[derive(Clone)]
pub struct AudioSink {
    ring: NativeAudioRing,
    rate: u32,
    converter: Arc<Mutex<Option<Converter>>>,
}
impl AudioSink {
    pub fn output_format(&self) -> (u32, u16) {
        (self.rate, self.ring.channels as u16)
    }
    pub fn is_stopped(&self) -> bool {
        lock(&self.ring.shared.0).closed
    }
    pub fn fail(&self, error: Error) {
        let mut q = lock(&self.ring.shared.0);
        if !q.closed {
            q.failure = Some(error);
            q.closed = true;
            self.ring.shared.1.notify_all()
        }
    }
    pub fn submit(&self, view: &RawAudioView<'_>) -> Result<usize, Error> {
        if self.is_stopped() {
            return Err(Error::Stopped);
        }
        let pcm = convert_pcm_to_f32(view).inspect_err(|_| {
            lock(&self.ring.shared.0).rejected += 1;
        })?;
        let (rate, ch) = self.output_format();
        let pcm = if view.channels == ch {
            pcm
        } else {
            remap_channels(&pcm, view.channels, ch)
        };
        let mut state = lock(&self.converter);
        let c = match state.as_mut() {
            Some(c)
                if (c.format, c.channels, c.resampler.input)
                    == (view.format, view.channels, view.sample_rate) =>
            {
                c
            }
            _ => state.insert(Converter {
                format: view.format,
                channels: view.channels,
                resampler: LinearResampler::new(view.sample_rate, rate, ch)?,
            }),
        };
        let written = if view.sample_rate == rate {
            self.ring.push(&pcm)
        } else {
            self.ring.push(&c.resampler.process(&pcm))
        };
        if self.is_stopped() {
            Err(Error::Stopped)
        } else {
            Ok(written)
        }
    }
}

impl NativeAudioPolicy {
    pub const ENV_VAR: &'static str = "FLAT_STREAM_NATIVE_AUDIO";
    pub fn from_env_value(value: Option<&str>) -> Self {
        match value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "off" | "0" | "false" | "ffmpeg" => Self::Off,
            "prefer" | "prefer-native" | "prefernative" | "native" => Self::PreferNative,
            _ => Self::Auto,
        }
    }
    pub fn from_env() -> Self {
        Self::from_env_value(std::env::var(Self::ENV_VAR).ok().as_deref())
    }
}
pub fn native_audio_capability_from_probe(p: &NativeAudioProbe) -> NativeAudioCapability {
    let detail = p.detail.as_deref().filter(|s| !s.trim().is_empty());
    let reason = if p.backend.is_none() {
        Some("unsupported platform")
    } else if !p.api_present {
        Some(detail.unwrap_or("missing runtime library"))
    } else if !p.service_present {
        Some(detail.unwrap_or("missing audio service"))
    } else if !(p.per_app || p.exclude || p.system) {
        Some("no capturable source")
    } else {
        None
    };
    let available = reason.is_none();
    NativeAudioCapability {
        backend: p.backend,
        available,
        per_app: available && p.per_app,
        exclude: available && p.exclude,
        system: available && p.system,
        reason: reason.map(str::to_owned),
    }
}
pub fn detect_native_audio_capability() -> NativeAudioCapability {
    detect_native_audio_capability_with(NativeAudioPolicy::from_env())
}
const DISABLED: &str = "disabled by FLAT_STREAM_NATIVE_AUDIO";
pub fn detect_native_audio_capability_with(policy: NativeAudioPolicy) -> NativeAudioCapability {
    let mut cap = native_audio_capability_from_probe(&NativeAudioProbe {
        backend: NativeAudioBackend::for_current_os(),
        ..Default::default()
    });
    if policy == NativeAudioPolicy::Off {
        cap.reason = Some(DISABLED.into());
        return cap;
    }
    let (tx, rx) = mpsc::channel();
    if thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(platform::probe());
        })
        .is_ok()
    {
        if let Ok(probe) = rx.recv_timeout(Duration::from_millis(1900)) {
            return native_audio_capability_from_probe(&probe);
        }
    }
    cap.reason = Some("native audio probe failed or timed out".into());
    cap
}
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
mod platform {
    use super::*;
    pub fn probe() -> NativeAudioProbe {
        NativeAudioProbe::default()
    }
    pub struct Backend;
    impl NativeAudioBackendImpl for Backend {
        fn start(
            &mut self,
            _: &NativeAudioConfig,
            _: AudioSink,
        ) -> Result<Box<dyn NativeAudioSession>, Error> {
            Err(Error::Unsupported("unsupported platform".into()))
        }
    }
}

// Platform resources stay on their owning thread, including COM teardown.
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(crate) fn capture_thread(
    sink: AudioSink,
    run: impl FnOnce(&AudioSink, &mpsc::Sender<Result<(), Error>>) -> Result<(), Error> + Send + 'static,
) -> Result<Box<dyn NativeAudioSession>, Error> {
    struct Session(Option<thread::JoinHandle<()>>, AudioSink);
    impl NativeAudioSession for Session {
        fn stop(&mut self) {
            self.1.ring.close();
            if let Some(worker) = self.0.take() {
                let _ = worker.join();
            }
        }
    }
    let (tx, rx) = mpsc::channel();
    let output = sink.clone();
    let worker = thread::Builder::new()
        .name("flat-audio-capture".into())
        .spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| run(&output, &tx)))
                .unwrap_or_else(|_| Err(Error::Backend("capture thread panicked".into())));
            if let Err(e) = result {
                output.fail(e.clone());
                let _ = tx.send(Err(e));
            }
        })
        .map_err(|e| Error::Backend(e.to_string()))?;
    rx.recv().map_err(|_| Error::Stopped)??;
    Ok(Box::new(Session(Some(worker), sink)))
}

// Delegate blocking fallback reads to a worker so stop can interrupt the caller.
struct Fallback {
    requests: mpsc::Sender<usize>,
    replies: mpsc::Receiver<Result<Vec<f32>, AudioError>>,
}
impl Fallback {
    fn start(factory: AudioFallbackFactory, config: &NativeAudioConfig) -> Result<Self, String> {
        let (rate, ch) = (config.sample_rate, config.channels);
        let (requests, commands) = mpsc::channel();
        let (output, replies) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("flat-audio-fallback".into())
            .spawn(move || {
                let mut source = match factory() {
                    Ok(s) if (s.sample_rate(), s.channels()) == (rate, ch) => s,
                    Ok(_) => {
                        let _ = tx.send(Err("fallback format mismatch".into()));
                        return;
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        return;
                    }
                };
                if tx.send(Ok(())).is_err() {
                    return;
                }
                while let Ok(frames) = commands.recv() {
                    if output.send(source.read_samples(frames)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        rx.recv_timeout(config.start_timeout)
            .map_err(|e| format!("fallback start: {e}"))??;
        Ok(Self { requests, replies })
    }
    fn read(&self, frames: usize, stop: &AudioStopHandle) -> Result<Vec<f32>, AudioError> {
        self.requests
            .send(frames)
            .map_err(|_| AudioError::CaptureRead("fallback exited".into()))?;
        while !stop.is_stopped() {
            match self.replies.recv_timeout(Duration::from_millis(10)) {
                Ok(data) => return data,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err(AudioError::CaptureRead("fallback exited".into())),
            }
        }
        Err(stopped())
    }
}
fn stopped() -> AudioError {
    AudioError::CaptureRead(Error::Stopped.to_string())
}

/// Fallback may include the entire system mix. Check `stats().isolated`
/// after each read before routing audio that requires isolation.
pub struct HybridAudioCaptureSource {
    name: String,
    config: NativeAudioConfig,
    stop: AudioStopHandle,
    backend: Option<Arc<Mutex<Box<dyn NativeAudioBackendImpl>>>>,
    session: Option<Box<dyn NativeAudioSession>>,
    factory: Option<AudioFallbackFactory>,
    fallback: Option<Fallback>,
    stats: HybridAudioStats,
    max_reconnect_attempts: u32,
    consecutive_reconnect_failures: u32,
    reconnect_backoff: Duration,
}
impl HybridAudioCaptureSource {
    pub fn new(
        config: NativeAudioConfig,
        policy: NativeAudioPolicy,
        backend: Box<dyn NativeAudioBackendImpl>,
        fallback: AudioFallbackFactory,
    ) -> Result<Self, AudioError> {
        config.validate()?;
        let ring = NativeAudioRing::new(config.sample_rate, config.channels)
            .map_err(|e| AudioError::InvalidConfig(e.to_string()))?;
        let mut source = Self {
            name: format!("hybrid-audio:{}", config.target.to_spec()),
            config,
            stop: AudioStopHandle {
                stopped: Arc::default(),
                ring: Arc::new(Mutex::new(ring)),
            },
            backend: Some(Arc::new(Mutex::new(backend))),
            session: None,
            factory: Some(fallback),
            fallback: None,
            stats: Default::default(),
            max_reconnect_attempts: 0,
            consecutive_reconnect_failures: 0,
            reconnect_backoff: Duration::ZERO,
        };
        match policy {
            NativeAudioPolicy::Off => source.switch(DISABLED.into()),
            NativeAudioPolicy::Auto if !source.target().is_per_app() => {
                source.switch("automatic policy uses fallback for default audio".into())
            }
            _ => match source.start() {
                Ok(session) => source.session = Some(session),
                Err(e) => source.switch(e.to_string()),
            },
        }
        Ok(source)
    }
    /// Retry native capture after a running session fails. Each attempt waits
    /// for `backoff` before starting. Zero attempts selects immediate fallback.
    /// A read that returns native frames replenishes the attempt budget.
    pub fn with_reconnect(mut self, max_attempts: u32, backoff: Duration) -> Self {
        self.max_reconnect_attempts = max_attempts;
        self.reconnect_backoff = backoff;
        self
    }

    fn start(&self) -> Result<Box<dyn NativeAudioSession>, Error> {
        const STOP_POLL: Duration = Duration::from_millis(25);
        let config = self.config.clone();
        let backend = Arc::clone(self.backend.as_ref().ok_or(Error::Stopped)?);
        let sink = AudioSink {
            ring: self.stop.ring(),
            rate: config.sample_rate,
            converter: Arc::default(),
        };
        // Rendezvous ensures a late session always has an owner to stop it.
        let (tx, rx) = mpsc::sync_channel(0);
        thread::Builder::new()
            .name("flat-audio-start".into())
            .spawn(move || {
                // A timed-out start can still produce a session. Hold the lock
                // through cleanup of that session before starting the backend again.
                let mut backend = loop {
                    if sink.is_stopped() {
                        return;
                    }
                    match backend.try_lock() {
                        Ok(guard) => break guard,
                        Err(TryLockError::Poisoned(error)) => break error.into_inner(),
                        Err(TryLockError::WouldBlock) => thread::sleep(STOP_POLL),
                    }
                };
                if sink.is_stopped() {
                    return;
                }
                let result = catch_unwind(AssertUnwindSafe(|| backend.start(&config, sink)))
                    .unwrap_or_else(|_| Err(Error::Backend("backend start panicked".into())));
                if let Err(mpsc::SendError(Ok(mut late))) = tx.send(result) {
                    late.stop()
                }
            })
            .map_err(|e| Error::Backend(e.to_string()))?;
        let start = Instant::now();
        loop {
            if self.stop.is_stopped() {
                return Err(Error::Stopped);
            }
            let remaining = self.config.start_timeout.saturating_sub(start.elapsed());
            match rx.recv_timeout(remaining.min(STOP_POLL)) {
                Err(mpsc::RecvTimeoutError::Timeout) if remaining > STOP_POLL => continue,
                result => return result.map_err(|e| Error::Timeout(e.to_string()))?,
            }
        }
    }
    fn end_native(&mut self) {
        self.stop.ring().close();
        if let Some(mut session) = self.session.take() {
            let (tx, rx) = mpsc::channel();
            if thread::Builder::new()
                .name("flat-audio-stop".into())
                .spawn(move || {
                    session.stop();
                    drop(session);
                    let _ = tx.send(());
                })
                .is_ok()
            {
                let _ = rx.recv_timeout(self.config.stop_timeout.min(NATIVE_AUDIO_STOP_TIMEOUT));
            }
        }
    }
    fn reconnect(&mut self, mut error: Error) -> Result<(), AudioError> {
        self.end_native();
        while self.consecutive_reconnect_failures < self.max_reconnect_attempts {
            self.stop.wait_during_backoff(self.reconnect_backoff);
            {
                // Keep retired sinks closed even when a backend worker stops late.
                let mut current = lock(&self.stop.ring);
                if self.stop.is_stopped() {
                    return Err(stopped());
                }
                let next = NativeAudioRing::new(self.config.sample_rate, self.config.channels)
                    .map_err(|e| AudioError::InvalidConfig(e.to_string()))?;
                {
                    let q = lock(&current.shared.0);
                    self.stats.dropped_frames += q.stats.dropped_frames;
                    self.stats.underruns += q.stats.underruns;
                    self.stats.rejected_packets += q.rejected;
                }
                *current = next;
            }
            // Starting a session consumes an attempt until it delivers native frames.
            self.consecutive_reconnect_failures += 1;
            self.stats.reconnect_attempts += 1;
            match self.start() {
                Ok(session) => {
                    self.session = Some(session);
                    if self.stop.is_stopped() {
                        self.end_native();
                        return Err(stopped());
                    }
                    self.stats.reconnect_successes += 1;
                    return Ok(());
                }
                Err(e) => {
                    self.stop.ring().close();
                    error = e;
                }
            }
        }
        if self.stop.is_stopped() {
            return Err(stopped());
        }
        self.switch(error.to_string());
        Ok(())
    }
    fn switch(&mut self, mut reason: String) {
        self.end_native();
        self.backend = None;
        if let Some(factory) = self.factory.take() {
            match Fallback::start(factory, &self.config) {
                Ok(f) => self.fallback = Some(f),
                Err(e) => reason.push_str(&format!("; fallback failed: {e}")),
            }
        }
        self.stats.fallback_reason = Some(reason);
    }
    pub fn open(
        config: NativeAudioConfig,
        fallback: AudioFallbackFactory,
    ) -> Result<Self, AudioError> {
        Self::open_with_policy(config, NativeAudioPolicy::from_env(), fallback)
    }
    pub fn open_with_policy(
        config: NativeAudioConfig,
        policy: NativeAudioPolicy,
        fallback: AudioFallbackFactory,
    ) -> Result<Self, AudioError> {
        Self::new(config, policy, Box::new(platform::Backend), fallback)
    }
    pub fn open_with_ffmpeg_fallback(
        config: NativeAudioConfig,
        ffmpeg_bin: &str,
        input_args: &[String],
    ) -> Result<Self, AudioError> {
        let (bin, args, rate, ch) = (
            ffmpeg_bin.to_owned(),
            input_args.to_vec(),
            config.sample_rate,
            config.channels,
        );
        Self::open(
            config,
            Box::new(move || Ok(Box::new(FfmpegAudioSource::new(&bin, &args, rate, ch)?))),
        )
    }
    pub fn state(&self) -> HybridAudioState {
        if self.stop.is_stopped() {
            HybridAudioState::Stopped
        } else if self.session.is_some() {
            HybridAudioState::Native
        } else if self.fallback.is_some() {
            HybridAudioState::Fallback
        } else {
            HybridAudioState::Failed
        }
    }
    pub fn stats(&self) -> HybridAudioStats {
        let ring = self.stop.ring();
        let q = lock(&ring.shared.0);
        HybridAudioStats {
            dropped_frames: self.stats.dropped_frames + q.stats.dropped_frames,
            underruns: self.stats.underruns + q.stats.underruns,
            rejected_packets: self.stats.rejected_packets + q.rejected,
            isolated: self.state() == HybridAudioState::Native && self.target().is_per_app(),
            ..self.stats.clone()
        }
    }
    pub fn stop_handle(&self) -> AudioStopHandle {
        self.stop.clone()
    }
    pub fn target(&self) -> &NativeAudioTarget {
        &self.config.target
    }
}
impl AudioCapture for HybridAudioCaptureSource {
    fn name(&self) -> &str {
        &self.name
    }
    fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }
    fn channels(&self) -> u16 {
        self.config.channels
    }
    fn read_samples(&mut self, frames: usize) -> Result<Vec<f32>, AudioError> {
        if self.stop.is_stopped() {
            return Err(stopped());
        }
        if frames == 0 {
            return Ok(vec![]);
        }
        if self.stop.ring().read_sample_count(frames).is_none() {
            return Err(AudioError::InvalidConfig("audio read too large".into()));
        }
        while self.session.is_some() {
            let ring = self.stop.ring();
            let (data, real) = ring.pop(frames, self.config.read_timeout);
            if self.stop.is_stopped() {
                return Err(stopped());
            }
            let failure = lock(&ring.shared.0).failure.take();
            if let Some(error) = failure {
                if self.consecutive_reconnect_failures >= self.max_reconnect_attempts {
                    self.switch(error.to_string());
                } else {
                    self.reconnect(error)?;
                }
            } else {
                if real > 0 {
                    self.consecutive_reconnect_failures = 0;
                }
                self.stats.native_frames += real as u64;
                return Ok(data);
            }
        }
        let fallback = self.fallback.as_ref().ok_or_else(|| {
            AudioError::CaptureRead(self.stats.fallback_reason.clone().unwrap_or_default())
        })?;
        let data = fallback.read(frames, &self.stop)?;
        self.stats.fallback_frames += (data.len() / self.channels() as usize) as u64;
        Ok(data)
    }
}
impl Drop for HybridAudioCaptureSource {
    fn drop(&mut self) {
        self.stop.stop();
        self.end_native()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_packet_is_recoverable_and_format_change_resets_phase() {
        let ring = NativeAudioRing::new(48000, 1).unwrap();
        let sink = AudioSink {
            rate: 48000,
            ring: ring.clone(),
            converter: Arc::default(),
        };
        let mut packet = RawAudioView {
            channels: 1,
            sample_rate: 96000,
            format: NativeSampleFormat::I16,
            data: &[0],
        };
        assert!(matches!(sink.submit(&packet), Err(Error::InvalidLayout(_))));
        assert_eq!(lock(&ring.shared.0).rejected, 1);
        packet.data = &[0, 64];
        assert_eq!(sink.submit(&packet), Ok(0));
        packet.format = NativeSampleFormat::F32;
        packet.data = &[0, 0, 128, 63];
        assert_eq!(sink.submit(&packet), Ok(0));
        assert_eq!(sink.submit(&packet), Ok(1));
        assert_eq!(ring.pop(1, Duration::ZERO), (vec![1.], 1));
    }
    #[test]
    fn close_releases_waiters_and_preserves_queued_audio() {
        let ring = NativeAudioRing::new(48000, 1).unwrap();
        ring.push(&[0.25]);
        let reader = ring.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || tx.send(reader.pop(2, Duration::from_secs(30))).unwrap());
        ring.close();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            (vec![0.25, 0.], 1)
        );
        assert_eq!(ring.push(&[1.]), 0);
    }
}
