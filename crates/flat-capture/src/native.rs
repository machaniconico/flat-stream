#[cfg(target_os = "linux")]
use crate::native_linux::sys as platform;
#[cfg(target_os = "macos")]
use crate::native_macos::sys as platform;
#[cfg(target_os = "windows")]
use crate::native_win::sys as platform;
use crate::{
    CaptureError, FfmpegCaptureKind, FfmpegCaptureSource, Frame, VideoSource, VideoTargetKind,
};
use flat_core::canvas_size_supported;
use serde::{Deserialize, Serialize};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativePixelFormat {
    Bgra8,
    Bgrx8,
    Rgba8,
    Rgbx8,
    Xrgb8,
}

#[derive(Debug, Clone, Copy)]
pub struct RawFrameView<'a> {
    pub format: NativePixelFormat,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NativeCaptureError {
    #[error("native capture is not supported: {0}")]
    Unsupported(String),
    #[error("native capture permission denied: {0}")]
    PermissionDenied(String),
    #[error("native capture target is invalid: {0}")]
    InvalidTarget(String),
    #[error("native capture target closed: {0}")]
    TargetClosed(String),
    #[error("native capture timed out after {0} ms")]
    Timeout(u64),
    #[error("native capture backend failed: {0}")]
    Backend(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NativeCaptureBackend {
    Spout,
    Syphon,
    WindowsGraphicsCapture,
    PipeWirePortal,
    ScreenCaptureKit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortalSources {
    Screen,
    Window,
    Any,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NativeCaptureTarget {
    Spout { sender: String },
    Syphon { sender: String },
    PrimaryDisplay { backend: NativeCaptureBackend },
    WgcDisplay { index: u32 },
    WgcWindow { hwnd: u64 },
    SckDisplay { display_id: u32 },
    SckWindow { window_id: u32 },
    Portal { sources: PortalSources },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCaptureConfig {
    pub target: NativeCaptureTarget,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub cursor: bool,
    pub start_timeout: Duration,
    pub max_consecutive_failures: u32,
}

pub const NATIVE_STOP_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NativeCapturePermission {
    Granted,
    Denied,
    Prompt,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeCaptureCapability {
    pub backend: Option<NativeCaptureBackend>,
    pub available: bool,
    pub screen: bool,
    pub window: bool,
    pub permission: NativeCapturePermission,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeProbe {
    pub backend: Option<NativeCaptureBackend>,
    pub api_present: bool,
    pub service_present: bool,
    pub screen: bool,
    pub window: bool,
    pub permission: NativeCapturePermission,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NativeCapturePolicy {
    #[default]
    Auto,
    Off,
}

pub trait NativeBackend: Send + 'static {
    fn start(
        &mut self,
        config: &NativeCaptureConfig,
        sink: FrameSink,
    ) -> Result<Box<dyn NativeSession>, NativeCaptureError>;
}
pub trait NativeSession: Send + 'static {
    fn stop(&mut self);
}

pub type FallbackFactory =
    Box<dyn FnOnce() -> Result<Box<dyn VideoSource + Send>, CaptureError> + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HybridState {
    NativeStarting,
    Native,
    Fallback,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HybridStats {
    pub native_frames: u64,
    pub repeated_frames: u64,
    pub fallback_frames: u64,
    pub dropped_frames: u64,
    pub rejected_frames: u64,
    pub consecutive_failures: u32,
    pub fallback_reason: Option<String>,
}

use NativeCaptureError as Error;

pub fn validate_raw_layout(
    width: u32,
    height: u32,
    stride: usize,
    len: usize,
) -> Result<usize, CaptureError> {
    let invalid = || CaptureError::FrameRead("invalid native frame layout".into());
    if !canvas_size_supported(width, height) {
        return Err(invalid());
    }
    let row = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or_else(invalid)?;
    if stride < row {
        return Err(invalid());
    }
    usize::try_from(height - 1)
        .ok()
        .and_then(|n| n.checked_mul(stride))
        .and_then(|n| n.checked_add(row))
        .filter(|&n| n <= len)
        .ok_or_else(invalid)
}

pub(crate) fn checked_view(
    format: NativePixelFormat,
    width: u32,
    height: u32,
    stride: usize,
    data: &[u8],
) -> Result<RawFrameView<'_>, Error> {
    validate_raw_layout(width, height, stride, data.len())
        .map_err(|e| Error::Backend(e.to_string()))?;
    Ok(RawFrameView {
        format,
        width,
        height,
        stride,
        data,
    })
}

pub fn convert_to_rgba(v: &RawFrameView<'_>) -> Result<Frame, CaptureError> {
    validate_raw_layout(v.width, v.height, v.stride, v.data.len())?;
    convert_to_rgba_scaled(v, v.width, v.height)
}

// Represent pixel edges in units of 1/output. Both dimensions are bounded
// by 7680, so edge products fit u32 and weighted color sums fit u64.
fn footprint(i: u32, input: u32, output: u32) -> impl Iterator<Item = (u32, u64)> {
    let (a, b) = if output > input {
        let nearest = ((2 * i + 1) * input) / (2 * output);
        (nearest * output, (nearest + 1) * output)
    } else {
        (i * input, (i + 1) * input)
    };
    (a / output..b.div_ceil(output))
        .map(move |j| (j, u64::from(b.min((j + 1) * output) - a.max(j * output))))
}

pub fn convert_to_rgba_scaled(
    v: &RawFrameView<'_>,
    width: u32,
    height: u32,
) -> Result<Frame, CaptureError> {
    if !canvas_size_supported(width, height) {
        return Err(CaptureError::InvalidConfig(
            "invalid output dimensions".into(),
        ));
    }
    validate_raw_layout(v.width, v.height, v.stride, v.data.len())?;
    let len = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| CaptureError::InvalidConfig("frame too large".into()))?;
    let mut data = Vec::with_capacity(len);
    let [r, g, b] = match v.format {
        NativePixelFormat::Bgra8 | NativePixelFormat::Bgrx8 => [2, 1, 0],
        NativePixelFormat::Xrgb8 => [1, 2, 3],
        _ => [0, 1, 2],
    };
    if (width, height) == (v.width, v.height) {
        for row in v.data.chunks(v.stride).take(height as usize) {
            for p in row.chunks_exact(4).take(width as usize) {
                data.extend_from_slice(&[p[r], p[g], p[b], 255]);
            }
        }
    } else {
        let area = u64::from(width.max(v.width)) * u64::from(height.max(v.height));
        for y in 0..height {
            for x in 0..width {
                let mut sum = [area / 2; 3];
                for (sy, wy) in footprint(y, v.height, height) {
                    for (sx, wx) in footprint(x, v.width, width) {
                        // The checked final row end bounds every offset, including padded rows.
                        let i = sy as usize * v.stride + sx as usize * 4;
                        for (acc, c) in sum.iter_mut().zip([r, g, b]) {
                            *acc += u64::from(v.data[i + c]) * wx * wy;
                        }
                    }
                }
                data.extend_from_slice(&sum.map(|s| (s / area) as u8));
                data.push(255);
            }
        }
    }
    Ok(Frame {
        width,
        height,
        data,
    })
}

impl Error {
    pub fn is_fatal(&self) -> bool {
        !matches!(self, Self::Timeout(_) | Self::Backend(_))
    }
}
impl From<Error> for CaptureError {
    fn from(e: Error) -> Self {
        match e {
            Error::InvalidTarget(_) => Self::InvalidConfig(e.to_string()),
            Error::Timeout(_) | Error::Backend(_) => Self::FrameRead(e.to_string()),
            _ => Self::Unavailable(e.to_string()),
        }
    }
}

impl NativeCaptureBackend {
    pub const fn for_current_os() -> Option<Self> {
        if cfg!(target_os = "windows") {
            Some(Self::WindowsGraphicsCapture)
        } else if cfg!(target_os = "linux") {
            Some(Self::PipeWirePortal)
        } else if cfg!(target_os = "macos") {
            Some(Self::ScreenCaptureKit)
        } else {
            None
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WindowsGraphicsCapture => "wgc",
            Self::PipeWirePortal => "portal",
            Self::ScreenCaptureKit => "sck",
            Self::Spout => "spout",
            Self::Syphon => "syphon",
        }
    }
}
pub fn is_native_spec(s: &str) -> bool {
    // A malformed texture prefix must never fall through to a desktop grab.
    ["wgc:", "portal:", "sck:"].iter().any(|p| s.starts_with(p))
        || s.split_once(':').is_some_and(|(prefix, _)| {
            let prefix = prefix.trim();
            prefix.eq_ignore_ascii_case("spout") || prefix.eq_ignore_ascii_case("syphon")
        })
}
impl NativeCaptureTarget {
    pub fn parse(s: &str) -> Result<Self, Error> {
        let invalid = || Error::InvalidTarget(s.into());
        if let Some(name) = s.strip_prefix("spout:").or_else(|| s.strip_prefix("syphon:")) {
            crate::texture_share::validate_texture_sender_name(name).map_err(|_| invalid())?;
            let sender = name.to_owned();
            let target = if s.starts_with("spout:") { Self::Spout { sender } } else { Self::Syphon { sender } };
            return (target.to_spec() == s).then_some(target).ok_or_else(invalid);
        }
        let (prefix, id) = s.rsplit_once(':').ok_or_else(invalid)?;
        let number = || id.parse::<u32>().map_err(|_| invalid());
        let target = match (prefix, id) {
            ("wgc:display", "primary") => Self::PrimaryDisplay {
                backend: NativeCaptureBackend::WindowsGraphicsCapture,
            },
            ("sck:display", "primary") => Self::PrimaryDisplay {
                backend: NativeCaptureBackend::ScreenCaptureKit,
            },
            ("wgc:display", _) if number()? <= 63 => Self::WgcDisplay { index: number()? },
            ("wgc:window", _) => {
                let hwnd = u32::from_str_radix(id.strip_prefix("0x").ok_or_else(invalid)?, 16)
                    .map_err(|_| invalid())?;
                if hwnd == 0 {
                    return Err(invalid());
                }
                Self::WgcWindow { hwnd: hwnd.into() }
            }
            ("sck:display", _) if number()? > 0 => Self::SckDisplay {
                display_id: number()?,
            },
            ("sck:window", _) if number()? > 0 => Self::SckWindow {
                window_id: number()?,
            },
            ("portal", _) => Self::Portal {
                sources: match id {
                    "screen" => PortalSources::Screen,
                    "window" => PortalSources::Window,
                    "any" => PortalSources::Any,
                    _ => return Err(invalid()),
                },
            },
            _ => return Err(invalid()),
        };
        if target.to_spec() == s {
            Ok(target)
        } else {
            Err(invalid())
        }
    }
    pub fn to_spec(&self) -> String {
        match self {
            Self::Spout { sender } => format!("spout:{sender}"),
            Self::Syphon { sender } => format!("syphon:{sender}"),
            Self::PrimaryDisplay { backend } => format!("{}:display:primary", backend.as_str()),
            Self::WgcDisplay { index } => format!("wgc:display:{index}"),
            Self::WgcWindow { hwnd } => format!("wgc:window:{hwnd:#x}"),
            Self::SckDisplay { display_id } => format!("sck:display:{display_id}"),
            Self::SckWindow { window_id } => format!("sck:window:{window_id}"),
            Self::Portal { sources } => format!(
                "portal:{}",
                match sources {
                    PortalSources::Screen => "screen",
                    PortalSources::Window => "window",
                    PortalSources::Any => "any",
                }
            ),
        }
    }
    pub fn backend(&self) -> NativeCaptureBackend {
        match self {
            Self::Spout { .. } => NativeCaptureBackend::Spout,
            Self::Syphon { .. } => NativeCaptureBackend::Syphon,
            Self::PrimaryDisplay { backend } => *backend,
            Self::WgcDisplay { .. } | Self::WgcWindow { .. } => {
                NativeCaptureBackend::WindowsGraphicsCapture
            }
            Self::Portal { .. } => NativeCaptureBackend::PipeWirePortal,
            _ => NativeCaptureBackend::ScreenCaptureKit,
        }
    }
    /// Portal picker filters do not identify a particular window.
    pub fn kind(&self) -> VideoTargetKind {
        match self {
            Self::WgcWindow { .. } | Self::SckWindow { .. } => VideoTargetKind::Window,
            _ => VideoTargetKind::Screen,
        }
    }
}
impl NativeCaptureConfig {
    pub fn new(target: NativeCaptureTarget, width: u32, height: u32, fps: u32) -> Self {
        let start_timeout =
            Duration::from_secs(if matches!(target, NativeCaptureTarget::Portal { .. }) {
                120
            } else {
                10
            });
        Self {
            target,
            width,
            height,
            fps,
            cursor: true,
            start_timeout,
            max_consecutive_failures: 3,
        }
    }
    pub fn validate(&self) -> Result<(), CaptureError> {
        if canvas_size_supported(self.width, self.height)
            && (1..=240).contains(&self.fps)
            && (Duration::from_millis(1)..=Duration::from_secs(600)).contains(&self.start_timeout)
            && (1..=1000).contains(&self.max_consecutive_failures)
        {
            Ok(())
        } else {
            Err(CaptureError::InvalidConfig(
                "invalid native capture size, fps, timeout or failure threshold".into(),
            ))
        }
    }
}
impl NativeCapturePolicy {
    pub const ENV_VAR: &'static str = "FLAT_STREAM_NATIVE_CAPTURE";
    pub fn from_env_value(value: Option<&str>) -> Self {
        match value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "off" | "0" | "false" | "ffmpeg" => Self::Off,
            _ => Self::Auto,
        }
    }
    pub fn from_env() -> Self {
        Self::from_env_value(std::env::var(Self::ENV_VAR).ok().as_deref())
    }
}
pub fn capability_from_probe(p: &NativeProbe) -> NativeCaptureCapability {
    let detail = p.detail.as_deref().filter(|s| !s.trim().is_empty());
    let reason = if p.backend.is_none() {
        Some("unsupported platform")
    } else if !p.api_present {
        Some(detail.unwrap_or("missing runtime library"))
    } else if !p.service_present {
        Some(detail.unwrap_or("missing capture service"))
    } else if p.permission == NativeCapturePermission::Denied {
        Some("permission denied")
    } else if !p.screen && !p.window {
        Some("no capturable source")
    } else {
        None
    };
    let available = reason.is_none();
    NativeCaptureCapability {
        backend: p.backend,
        available,
        screen: available && p.screen,
        window: available && p.window,
        permission: p.permission,
        reason: reason.map(str::to_owned),
    }
}
const DISABLED: &str = "disabled by FLAT_STREAM_NATIVE_CAPTURE";
pub fn detect_native_capture_capability() -> NativeCaptureCapability {
    detect_native_capture_capability_with(NativeCapturePolicy::from_env())
}
pub fn detect_native_capture_capability_with(
    policy: NativeCapturePolicy,
) -> NativeCaptureCapability {
    let mut cap = capability_from_probe(&NativeProbe {
        backend: NativeCaptureBackend::for_current_os(),
        ..Default::default()
    });
    if policy == NativeCapturePolicy::Off {
        cap.reason = Some(DISABLED.into());
        return cap;
    }
    // Bound even OS calls that do not expose a timeout (e.g. bus authentication).
    let (tx, rx) = std::sync::mpsc::channel();
    if thread::Builder::new()
        .name("flat-capture-probe".into())
        .spawn(move || {
            let _ = tx.send(platform::probe());
        })
        .is_ok()
    {
        if let Ok(p) = rx.recv_timeout(Duration::from_millis(1900)) {
            return capability_from_probe(&p);
        }
    }
    cap.reason = Some("native capture probe failed or timed out".into());
    cap
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod platform {
    use super::*;
    pub fn probe() -> NativeProbe {
        NativeProbe::default()
    }
    pub fn backend() -> Box<dyn NativeBackend> {
        Box::new(Unsupported("unsupported platform".into()))
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct Slot {
    frame: Option<Frame>,
    closed: Option<Error>,
    sequence: u64,
    dropped: u64,
}
#[derive(Clone, Default)]
pub struct LatestFrameSlot {
    inner: Arc<SlotSync>,
}

#[derive(Default)]
struct SlotSync {
    state: Mutex<Slot>,
    changed: Condvar,
}
impl LatestFrameSlot {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn publish(&self, frame: Frame) -> Option<u64> {
        let mut s = lock(&self.inner.state);
        if s.closed.is_some() {
            return None;
        }
        if s.frame.replace(frame).is_some() {
            s.dropped += 1
        }
        s.sequence += 1;
        self.inner.changed.notify_all();
        Some(s.sequence)
    }
    pub fn take(&self, timeout: Duration) -> Result<Frame, Error> {
        let (mut s, _) = self
            .inner
            .changed
            .wait_timeout_while(lock(&self.inner.state), timeout, |s| {
                s.closed.is_none() && s.frame.is_none()
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(e) = &s.closed {
            return Err(e.clone());
        }
        s.frame
            .take()
            .ok_or_else(|| Error::Timeout(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)))
    }
    pub fn close(&self, reason: Error) {
        self.close_if_open(reason);
    }
    // Return the winning error if a producer closed the slot before demotion.
    fn close_if_open(&self, reason: Error) -> Option<Error> {
        let mut s = lock(&self.inner.state);
        if let Some(existing) = &s.closed {
            return Some(existing.clone());
        }
        s.frame = None;
        s.closed = Some(reason);
        self.inner.changed.notify_all();
        None
    }
    fn wait_closed(&self) {
        drop(
            self.inner
                .changed
                .wait_while(lock(&self.inner.state), |s| s.closed.is_none())
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
    pub fn is_closed(&self) -> bool {
        lock(&self.inner.state).closed.is_some()
    }
    pub fn sequence(&self) -> u64 {
        lock(&self.inner.state).sequence
    }
    pub fn dropped(&self) -> u64 {
        lock(&self.inner.state).dropped
    }
    pub fn resident_bytes(&self) -> usize {
        lock(&self.inner.state)
            .frame
            .as_ref()
            .map_or(0, |f| f.data.len())
    }
}

#[derive(Clone)]
pub struct FrameSink {
    slot: LatestFrameSlot,
    stats: Arc<Mutex<HybridStats>>,
    conversion: Arc<Mutex<()>>,
    size: (u32, u32),
    limit: u32,
}
fn stopped() -> CaptureError {
    CaptureError::Unavailable("capture stopped".into())
}
impl FrameSink {
    pub fn submit(&self, view: &RawFrameView<'_>) -> Result<u64, CaptureError> {
        if self.is_stopped() {
            return Err(stopped());
        }
        // Serialize producers without blocking consumers or stop during conversion.
        let _guard = lock(&self.conversion);
        if self.is_stopped() {
            return Err(stopped());
        }
        match convert_to_rgba_scaled(view, self.size.0, self.size.1) {
            Ok(frame) => {
                let mut stats = lock(&self.stats);
                let seq = self.slot.publish(frame).ok_or_else(stopped)?;
                stats.consecutive_failures = 0;
                Ok(seq)
            }
            Err(e) => {
                self.failure(Error::Backend(e.to_string()), true);
                Err(e)
            }
        }
    }
    pub fn fail(&self, e: Error) {
        self.failure(e, false)
    }
    fn failure(&self, e: Error, rejected: bool) {
        if e.is_fatal() {
            self.slot.close(e);
            return;
        }
        let mut stats = lock(&self.stats);
        if self.is_stopped() {
            return;
        }
        stats.rejected_frames += u64::from(rejected);
        stats.consecutive_failures += 1;
        if stats.consecutive_failures >= self.limit {
            self.slot.close(Error::Backend(format!(
                "{} consecutive native capture failures: {e}",
                self.limit
            )))
        }
    }
    pub fn is_stopped(&self) -> bool {
        self.slot.is_closed()
    }
    pub fn output_size(&self) -> (u32, u32) {
        self.size
    }
}
#[derive(Clone)]
pub struct CaptureStopHandle {
    slot: LatestFrameSlot,
    requested: Arc<AtomicBool>,
}
impl CaptureStopHandle {
    pub fn stop(&self) {
        self.requested.store(true, Ordering::Release);
        self.slot.close(Error::TargetClosed("stopped".into()))
    }
    pub fn is_stopped(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }
}
struct Unsupported(String);
impl NativeBackend for Unsupported {
    fn start(
        &mut self,
        _: &NativeCaptureConfig,
        _: FrameSink,
    ) -> Result<Box<dyn NativeSession>, Error> {
        Err(Error::Unsupported(self.0.clone()))
    }
}

// A blocking VideoSource (including a pipe read from FFmpeg) cannot be
// interrupted through its trait. Only issue reads on demand and keep the
// caller interruptible even while the factory or the read is blocked.
struct Fallback {
    name: String,
    requests: std::sync::mpsc::Sender<()>,
    frames: std::sync::mpsc::Receiver<Result<Frame, CaptureError>>,
}

fn receive<T>(
    rx: &std::sync::mpsc::Receiver<T>,
    stop: &CaptureStopHandle,
) -> Result<T, CaptureError> {
    use std::sync::mpsc::RecvTimeoutError;
    while !stop.is_stopped() {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(value) if !stop.is_stopped() => return Ok(value),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(CaptureError::Unavailable("fallback worker exited".into()))
            }
            _ => break,
        }
    }
    Err(stopped())
}

impl Fallback {
    fn start(
        factory: FallbackFactory,
        stop: &CaptureStopHandle,
        workers: &mut Vec<thread::JoinHandle<()>>,
    ) -> Result<Self, CaptureError> {
        use std::sync::mpsc::channel;
        let (ready, started) = channel();
        let (requests, commands) = channel();
        let (output, frames) = channel();
        let cancel = stop.clone();
        let worker = thread::Builder::new()
            .name("flat-capture-fallback".into())
            .spawn(move || {
                if cancel.is_stopped() {
                    return;
                }
                let mut source = match factory() {
                    Ok(source) => source,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                if ready.send(Ok(source.name().to_owned())).is_err() {
                    return;
                }
                while receive(&commands, &cancel).is_ok() {
                    if output.send(source.capture_frame()).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| CaptureError::Unavailable(e.to_string()))?;
        workers.push(worker);
        let name = receive(&started, stop)??;
        Ok(Self {
            name,
            requests,
            frames,
        })
    }
    fn frame(&self, stop: &CaptureStopHandle) -> Result<Frame, CaptureError> {
        self.requests.send(()).map_err(|_| stopped())?;
        receive(&self.frames, stop)?
    }
}

pub struct HybridCaptureSource {
    config: NativeCaptureConfig,
    started: Instant,
    state: HybridState,
    stop: CaptureStopHandle,
    stats: Arc<Mutex<HybridStats>>,
    last: Option<Frame>,
    factory: Option<FallbackFactory>,
    fallback: Option<Fallback>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl HybridCaptureSource {
    pub fn new(
        mut backend: Box<dyn NativeBackend>,
        config: NativeCaptureConfig,
        factory: Option<FallbackFactory>,
    ) -> Result<Self, CaptureError> {
        config.validate()?;
        let started = Instant::now();
        let slot = LatestFrameSlot::new();
        let stop = CaptureStopHandle {
            slot: slot.clone(),
            requested: Arc::default(),
        };
        let stats = Arc::default();
        let sink = FrameSink {
            slot: slot.clone(),
            stats: Arc::clone(&stats),
            conversion: Arc::default(),
            size: (config.width, config.height),
            limit: config.max_consecutive_failures,
        };
        let cfg = config.clone();
        let worker = thread::Builder::new()
            .name("flat-capture-native".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    let mut session = backend.start(&cfg, sink)?;
                    slot.wait_closed();
                    session.stop();
                    Ok(())
                }));
                match result {
                    Ok(Ok(())) => (),
                    Ok(Err(e)) => slot.close(e),
                    Err(_) => slot.close(Error::Backend("panic in native backend".into())),
                }
            })
            .map_err(|e| CaptureError::Unavailable(e.to_string()))?;
        Ok(Self {
            config,
            started,
            state: HybridState::NativeStarting,
            stop,
            stats,
            last: None,
            factory,
            fallback: None,
            workers: vec![worker],
        })
    }
    pub fn open(
        config: NativeCaptureConfig,
        fallback: Option<FallbackFactory>,
    ) -> Result<Self, CaptureError> {
        Self::open_with_policy(config, fallback, NativeCapturePolicy::from_env())
    }
    pub fn open_with_policy(
        config: NativeCaptureConfig,
        fallback: Option<FallbackFactory>,
        policy: NativeCapturePolicy,
    ) -> Result<Self, CaptureError> {
        let target = config.target.backend();
        let backend: Box<dyn NativeBackend> = if policy == NativeCapturePolicy::Off {
            Box::new(Unsupported(DISABLED.into()))
        } else if Some(target) != NativeCaptureBackend::for_current_os() {
            if matches!(target, NativeCaptureBackend::Spout | NativeCaptureBackend::Syphon) {
                if let Some(b) = crate::texture_share::platform_texture_share_backend()
                    .filter(|b| b.kind().native() == target)
                {
                    return Self::new(Box::new(crate::texture_share::TextureShareNativeBackend::new(
                        b, Duration::from_secs(10),
                    )), config, fallback);
                }
            }
            Box::new(Unsupported(format!(
                "{} is not supported on this OS",
                target.as_str()
            )))
        } else {
            platform::backend()
        };
        Self::new(backend, config, fallback)
    }
    pub fn open_with_ffmpeg_fallback(
        config: NativeCaptureConfig,
        ffmpeg_bin: &str,
        kind: FfmpegCaptureKind,
    ) -> Result<Self, CaptureError> {
        if matches!(config.target, NativeCaptureTarget::Spout { .. } | NativeCaptureTarget::Syphon { .. }) {
            return Self::open(config, None);
        }
        let bin = ffmpeg_bin.to_owned();
        let (w, h, fps) = (config.width, config.height, config.fps);
        Self::open(
            config,
            Some(Box::new(move || {
                Ok(Box::new(FfmpegCaptureSource::native_input(
                    &bin, kind, w, h, fps,
                )?))
            })),
        )
    }
    pub fn state(&self) -> HybridState {
        if self.stop.is_stopped() {
            HybridState::Stopped
        } else {
            self.state
        }
    }
    pub fn stats(&self) -> HybridStats {
        let mut s = lock(&self.stats).clone();
        s.dropped_frames = self.stop.slot.dropped();
        s
    }
    pub fn stop_handle(&self) -> CaptureStopHandle {
        self.stop.clone()
    }
    fn demote(&mut self, reason: String) {
        let reason = self
            .stop
            .slot
            .close_if_open(Error::Backend(reason.clone()))
            .map_or(reason, |existing| existing.to_string());
        self.last = None;
        self.state = HybridState::Failed;
        lock(&self.stats).fallback_reason = Some(reason.clone());
        if self.stop.is_stopped() {
            return;
        }
        if let Some(factory) = self.factory.take() {
            match Fallback::start(factory, &self.stop, &mut self.workers) {
                Ok(source) => {
                    self.fallback = Some(source);
                    self.state = HybridState::Fallback
                }
                Err(e) => {
                    lock(&self.stats).fallback_reason =
                        Some(format!("{reason}; fallback failed: {e}"))
                }
            }
        }
    }
}
impl VideoSource for HybridCaptureSource {
    fn name(&self) -> &str {
        if let Some(source) = &self.fallback {
            return &source.name;
        }
        match self.config.target.backend() {
            NativeCaptureBackend::WindowsGraphicsCapture => "native-wgc",
            NativeCaptureBackend::PipeWirePortal => "native-portal",
            NativeCaptureBackend::ScreenCaptureKit => "native-sck",
            NativeCaptureBackend::Spout => "native-spout",
            NativeCaptureBackend::Syphon => "native-syphon",
        }
    }
    fn dimensions(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }
    fn is_available(&self) -> bool {
        !matches!(self.state(), HybridState::Failed | HybridState::Stopped)
    }
    fn capture_frame(&mut self) -> Result<Frame, CaptureError> {
        loop {
            match self.state() {
                HybridState::Stopped => return Err(stopped()),
                HybridState::Failed => {
                    return Err(CaptureError::Unavailable(
                        lock(&self.stats)
                            .fallback_reason
                            .clone()
                            .unwrap_or_default(),
                    ))
                }
                HybridState::Fallback => {
                    let frame = self
                        .fallback
                        .as_ref()
                        .ok_or_else(stopped)?
                        .frame(&self.stop)?;
                    if self.stop.is_stopped() {
                        return Err(stopped());
                    }
                    lock(&self.stats).fallback_frames += 1;
                    return Ok(frame);
                }
                HybridState::NativeStarting | HybridState::Native => {
                    let timeout = if self.state == HybridState::NativeStarting {
                        self.config
                            .start_timeout
                            .saturating_sub(self.started.elapsed())
                    } else {
                        Duration::from_secs(1) / self.config.fps
                    };
                    let result = self.stop.slot.take(timeout);
                    if self.stop.is_stopped() {
                        return Err(stopped());
                    }
                    match result {
                        Ok(frame) => {
                            self.state = HybridState::Native;
                            self.last = None;
                            self.last = Some(frame.clone());
                            lock(&self.stats).native_frames += 1;
                            return Ok(frame);
                        }
                        Err(Error::Timeout(_)) => {
                            if let Some(last) =
                                self.last.as_ref().filter(|_| !self.stop.slot.is_closed())
                            {
                                lock(&self.stats).repeated_frames += 1;
                                return Ok(last.clone());
                            }
                            self.demote("native capture start timed out".into());
                        }
                        Err(e) => self.demote(e.to_string()),
                    }
                }
            }
        }
    }
}
impl Drop for HybridCaptureSource {
    fn drop(&mut self) {
        self.stop.stop();
        self.fallback.take();
        let start = Instant::now();
        for worker in self.workers.drain(..) {
            while !worker.is_finished() {
                if start.elapsed() >= NATIVE_STOP_TIMEOUT {
                    return;
                }
                thread::sleep(Duration::from_millis(2));
            }
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn timeout_demotion_preserves_an_intervening_close_reason() {
        let config =
            NativeCaptureConfig::new(NativeCaptureTarget::WgcDisplay { index: 0 }, 1, 1, 30);
        let mut source =
            HybridCaptureSource::open_with_policy(config, None, NativeCapturePolicy::Off)
                .expect("valid config");
        // Model the backend closing between a timed-out take and demotion.
        source.stop.slot.wait_closed();
        source.demote("native capture start timed out".into());
        assert_eq!(
            source.stats().fallback_reason,
            Some(Error::Unsupported(DISABLED.into()).to_string())
        );
    }

    #[test]
    fn fractional_box_filter_weights_partial_pixels() {
        let data = [0, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0];
        let view = RawFrameView {
            format: NativePixelFormat::Rgba8,
            width: 3,
            height: 1,
            stride: usize::MAX,
            data: &data,
        };
        let frame = convert_to_rgba_scaled(&view, 2, 1).expect("valid row");
        assert_eq!(frame.data, [85, 0, 0, 255, 85, 0, 0, 255]);
    }

    struct BlockedRead(mpsc::Sender<()>, mpsc::Receiver<()>);
    impl VideoSource for BlockedRead {
        fn name(&self) -> &str {
            "blocked"
        }
        fn dimensions(&self) -> (u32, u32) {
            (1, 1)
        }
        fn capture_frame(&mut self) -> Result<Frame, CaptureError> {
            let _ = self.0.send(());
            let _ = self.1.recv();
            Ok(Frame::new(1, 1))
        }
    }

    #[test]
    fn stop_interrupts_a_blocked_fallback_read() {
        let (entered, reading) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let config =
            NativeCaptureConfig::new(NativeCaptureTarget::WgcDisplay { index: 0 }, 1, 1, 30);
        let mut source = HybridCaptureSource::open_with_policy(
            config,
            Some(Box::new(move || Ok(Box::new(BlockedRead(entered, wait))))),
            NativeCapturePolicy::Off,
        )
        .expect("valid config");
        let stop = source.stop_handle();
        let (done, result) = mpsc::channel();
        let consumer = thread::spawn(move || {
            let _ = done.send(source.capture_frame());
            source
        });
        reading
            .recv_timeout(Duration::from_secs(2))
            .expect("read started");
        stop.stop();
        let reply = result.recv_timeout(Duration::from_millis(500));
        let _ = release.send(());
        assert!(matches!(reply, Ok(Err(CaptureError::Unavailable(_)))));
        assert_eq!(
            consumer.join().expect("consumer").state(),
            HybridState::Stopped
        );
    }
}
