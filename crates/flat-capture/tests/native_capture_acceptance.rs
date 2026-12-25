//! v0.4.0 B2 (OS Native Low-Latency Capture) acceptance tests G1..G51.
//!
//! Written strictly from the S6 SPEC. Numeric platform constants are referenced by name only.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use flat_capture::{
    capability_from_probe, convert_to_rgba, convert_to_rgba_scaled, detect_native_capture_capability,
    detect_native_capture_capability_with, is_native_spec, list_video_targets,
    native_linux::{
        pipewire_frame_view, portal_cursor_mode, portal_request_path, portal_response_result,
        portal_session_path, portal_source_types, select_portal_stream, spa_video_format,
        PortalStream, SPA_SUPPORTED_VIDEO_FORMATS, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRX,
        SPA_VIDEO_FORMAT_I420, SPA_VIDEO_FORMAT_RGBA, SPA_VIDEO_FORMAT_RGBX,
        SPA_VIDEO_FORMAT_XRGB,
    },
    native_macos::{
        sck_error, sck_frame_has_image, sck_frame_view, sck_pixel_format, sck_supported,
        SCK_ERROR_MISSING_ENTITLEMENTS, SCK_ERROR_SYSTEM_STOPPED, SCK_ERROR_USER_DECLINED,
        SCK_ERROR_USER_STOPPED, SCK_FRAME_STATUS_BLANK, SCK_FRAME_STATUS_COMPLETE,
        SCK_FRAME_STATUS_IDLE, SCK_FRAME_STATUS_STARTED, SCK_FRAME_STATUS_STOPPED,
        SCK_FRAME_STATUS_SUSPENDED, SCK_PIXEL_FORMAT_BGRA,
    },
    native_win::{order_wgc_displays, wgc_frame_view, WgcDisplay},
    validate_raw_layout, CaptureError, CaptureStopHandle, ColorBarsSource, FallbackFactory,
    FfmpegCaptureKind, FfmpegCaptureSource, Frame, FrameSink, HybridCaptureSource, HybridState,
    LatestFrameSlot, NativeBackend, NativeCaptureBackend, NativeCaptureCapability,
    NativeCaptureConfig, NativeCaptureError, NativeCapturePermission, NativeCapturePolicy,
    NativeCaptureTarget, NativePixelFormat, NativeProbe, NativeSession, PortalSources,
    RawFrameView, VideoCaptureTarget, VideoSource, VideoTargetKind,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const NATIVE_RGB: [u8; 3] = [30, 20, 10];
const FALLBACK_RGB: [u8; 3] = [3, 2, 1];

fn pause(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

fn wait_until(limit: Duration, cond: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if cond() {
            return true;
        }
        pause(5);
    }
    cond()
}

fn bgra_view(width: u32, height: u32, data: &[u8]) -> RawFrameView<'_> {
    RawFrameView {
        format: NativePixelFormat::Bgra8,
        width,
        height,
        stride: width as usize * 4,
        data,
    }
}

fn solid_bytes(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
    let mut data = Vec::new();
    for _ in 0..(width as usize * height as usize) {
        data.extend_from_slice(&pixel);
    }
    data
}

fn solid_frame(width: u32, height: u32, rgb: [u8; 3]) -> Frame {
    let data = solid_bytes(width, height, [rgb[2], rgb[1], rgb[0], 0]);
    convert_to_rgba(&bgra_view(width, height, &data)).expect("solid frame converts")
}

fn is_solid(frame: &Frame, rgb: [u8; 3]) -> bool {
    frame
        .data
        .chunks_exact(4)
        .all(|p| p == [rgb[0], rgb[1], rgb[2], 255])
}

fn submit_solid(sink: &FrameSink, width: u32, height: u32, rgb: [u8; 3]) {
    let data = solid_bytes(width, height, [rgb[2], rgb[1], rgb[0], 0]);
    sink.submit(&bgra_view(width, height, &data))
        .expect("submit succeeds");
}

fn unavailable_message(result: Result<Frame, CaptureError>) -> String {
    match result {
        Err(CaptureError::Unavailable(message)) => message,
        Err(other) => panic!("expected Unavailable, got {other:?}"),
        Ok(_) => panic!("expected Unavailable, got a frame"),
    }
}

fn config() -> NativeCaptureConfig {
    NativeCaptureConfig::new(NativeCaptureTarget::WgcDisplay { index: 0 }, 4, 2, 50)
}

fn foreign_target() -> NativeCaptureTarget {
    if cfg!(target_os = "linux") {
        NativeCaptureTarget::WgcDisplay { index: 0 }
    } else if cfg!(target_os = "windows") {
        NativeCaptureTarget::SckDisplay { display_id: 1 }
    } else {
        NativeCaptureTarget::Portal {
            sources: PortalSources::Any,
        }
    }
}

fn expected_backend() -> Option<NativeCaptureBackend> {
    if cfg!(target_os = "windows") {
        Some(NativeCaptureBackend::WindowsGraphicsCapture)
    } else if cfg!(target_os = "linux") {
        Some(NativeCaptureBackend::PipeWirePortal)
    } else if cfg!(target_os = "macos") {
        Some(NativeCaptureBackend::ScreenCaptureKit)
    } else {
        None
    }
}

fn assert_honest(cap: &NativeCaptureCapability) {
    if cap.available {
        assert!(cap.backend.is_some(), "available needs a backend: {cap:?}");
        assert!(cap.reason.is_none(), "available must have no reason: {cap:?}");
        assert!(cap.screen || cap.window, "available needs a source: {cap:?}");
        assert_ne!(cap.permission, NativeCapturePermission::Denied);
    } else {
        let reason = cap.reason.as_deref().unwrap_or("");
        assert!(!reason.is_empty(), "unavailable needs a reason: {cap:?}");
        assert!(!cap.screen && !cap.window, "unavailable has no sources: {cap:?}");
    }
}

// --- scripted backend ------------------------------------------------------

#[derive(Default)]
struct Probe {
    starts: AtomicUsize,
    stops: AtomicUsize,
    drops: AtomicUsize,
    started_ok: AtomicBool,
    finished: AtomicBool,
}

enum Mode {
    Idle,
    Fail(NativeCaptureError),
    Panic,
    Cooperative,
    Blocking(Arc<AtomicBool>),
}

struct ScriptedBackend {
    mode: Mode,
    probe: Arc<Probe>,
    sinks: Sender<FrameSink>,
}

struct ScriptedSession {
    probe: Arc<Probe>,
}

impl NativeSession for ScriptedSession {
    fn stop(&mut self) {
        self.probe.stops.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for ScriptedSession {
    fn drop(&mut self) {
        self.probe.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl NativeBackend for ScriptedBackend {
    fn start(
        &mut self,
        _config: &NativeCaptureConfig,
        sink: FrameSink,
    ) -> Result<Box<dyn NativeSession>, NativeCaptureError> {
        self.probe.starts.fetch_add(1, Ordering::SeqCst);
        let _ = self.sinks.send(sink.clone());
        let result: Result<Box<dyn NativeSession>, NativeCaptureError> = match &self.mode {
            Mode::Idle => {
                self.probe.started_ok.store(true, Ordering::SeqCst);
                Ok(Box::new(ScriptedSession {
                    probe: Arc::clone(&self.probe),
                }))
            }
            Mode::Fail(error) => Err(error.clone()),
            Mode::Panic => panic!("scripted backend panic"),
            Mode::Cooperative => {
                while !sink.is_stopped() {
                    pause(5);
                }
                Err(NativeCaptureError::Backend("stopped".into()))
            }
            Mode::Blocking(release) => {
                while !release.load(Ordering::SeqCst) {
                    pause(5);
                }
                Err(NativeCaptureError::Backend("released".into()))
            }
        };
        self.probe.finished.store(true, Ordering::SeqCst);
        result
    }
}

fn scripted(mode: Mode) -> (ScriptedBackend, Receiver<FrameSink>, Arc<Probe>) {
    let (tx, rx) = channel();
    let probe = Arc::new(Probe::default());
    let backend = ScriptedBackend {
        mode,
        probe: Arc::clone(&probe),
        sinks: tx,
    };
    (backend, rx, probe)
}

struct Rig {
    source: HybridCaptureSource,
    sinks: Receiver<FrameSink>,
    probe: Arc<Probe>,
}

impl Rig {
    fn sink(&self) -> FrameSink {
        self.sinks
            .recv_timeout(Duration::from_secs(5))
            .expect("backend start hands out the sink")
    }
}

fn rig(mode: Mode, config: NativeCaptureConfig, fallback: Option<FallbackFactory>) -> Rig {
    let (backend, sinks, probe) = scripted(mode);
    let source = match HybridCaptureSource::new(Box::new(backend), config, fallback) {
        Ok(source) => source,
        Err(error) => panic!("HybridCaptureSource::new failed: {error}"),
    };
    Rig {
        source,
        sinks,
        probe,
    }
}

// --- fallback source -------------------------------------------------------

struct SolidSource {
    name: &'static str,
    width: u32,
    height: u32,
    rgb: [u8; 3],
    calls: usize,
    fail_on_call: Option<usize>,
}

impl VideoSource for SolidSource {
    fn name(&self) -> &str {
        self.name
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn capture_frame(&mut self) -> Result<Frame, CaptureError> {
        self.calls += 1;
        if self.fail_on_call == Some(self.calls) {
            return Err(CaptureError::FrameRead("eof".into()));
        }
        Ok(solid_frame(self.width, self.height, self.rgb))
    }
}

fn fallback_factory(calls: &Arc<AtomicUsize>, fail_on_call: Option<usize>) -> FallbackFactory {
    let calls = Arc::clone(calls);
    Box::new(move || {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(SolidSource {
            name: "fallback-solid",
            width: 4,
            height: 2,
            rgb: FALLBACK_RGB,
            calls: 0,
            fail_on_call,
        }) as Box<dyn VideoSource + Send>)
    })
}

fn failing_factory(calls: &Arc<AtomicUsize>) -> FallbackFactory {
    let calls = Arc::clone(calls);
    Box::new(move || {
        calls.fetch_add(1, Ordering::SeqCst);
        Err(CaptureError::FfmpegNotFound("x".into()))
    })
}

// ---------------------------------------------------------------------------
// A. Conversion, stride, dimensions
// ---------------------------------------------------------------------------

#[test]
fn bgra_to_rgba_swaps_channels_and_forces_opaque_alpha() {
    let data = [10, 20, 30, 0, 40, 50, 60, 128];
    let view = RawFrameView {
        format: NativePixelFormat::Bgra8,
        width: 2,
        height: 1,
        stride: 8,
        data: &data,
    };
    let frame = convert_to_rgba(&view).expect("converts");
    assert_eq!(frame.data, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    assert_eq!((frame.width, frame.height), (2, 1));
    assert!(frame.is_valid());
}

#[test]
fn bgrx_xrgb_rgbx_rgba_layouts_convert_exactly() {
    let cases: [(NativePixelFormat, [u8; 4], [u8; 4]); 4] = [
        (NativePixelFormat::Bgrx8, [1, 2, 3, 99], [3, 2, 1, 255]),
        (NativePixelFormat::Xrgb8, [99, 1, 2, 3], [1, 2, 3, 255]),
        (NativePixelFormat::Rgbx8, [1, 2, 3, 99], [1, 2, 3, 255]),
        (NativePixelFormat::Rgba8, [1, 2, 3, 7], [1, 2, 3, 255]),
    ];
    for (format, input, expected) in cases {
        let view = RawFrameView {
            format,
            width: 1,
            height: 1,
            stride: 4,
            data: &input,
        };
        let frame = convert_to_rgba(&view).expect("converts");
        assert_eq!(frame.data, expected.to_vec(), "format {format:?}");
    }
}

#[test]
fn stride_padding_is_removed_and_never_leaks() {
    let row0: [[u8; 4]; 3] = [[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]];
    let row1: [[u8; 4]; 3] = [[13, 14, 15, 16], [17, 18, 19, 20], [21, 22, 23, 24]];
    let mut full: Vec<u8> = Vec::new();
    for row in [row0, row1] {
        for pixel in row {
            full.extend_from_slice(&pixel);
        }
        full.extend_from_slice(&[0xEE; 4]);
    }
    full.extend_from_slice(&[0xEE; 8]);
    assert_eq!(full.len(), 40);

    let expected: Vec<u8> = vec![
        3, 2, 1, 255, 7, 6, 5, 255, 11, 10, 9, 255, 15, 14, 13, 255, 19, 18, 17, 255, 23, 22, 21,
        255,
    ];
    let mut outputs = Vec::new();
    for len in [28usize, 32, 40] {
        let view = RawFrameView {
            format: NativePixelFormat::Bgra8,
            width: 3,
            height: 2,
            stride: 16,
            data: &full[..len],
        };
        let frame = convert_to_rgba(&view).expect("converts");
        assert_eq!(frame.data.len(), 24);
        assert_eq!(frame.data, expected, "len {len}");
        assert!(!frame.data.contains(&0xEE));
        outputs.push(frame.data);
    }
    assert!(outputs.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn truncated_or_understrided_frames_are_rejected() {
    let full = [7u8; 64];
    let cases: [(usize, &[u8]); 4] = [
        (8, &full[..15]),
        (7, &full[..]),
        (0, &full[..]),
        (8, &full[..0]),
    ];
    for (stride, data) in cases {
        let view = RawFrameView {
            format: NativePixelFormat::Bgra8,
            width: 2,
            height: 2,
            stride,
            data,
        };
        assert!(
            matches!(convert_to_rgba(&view), Err(CaptureError::FrameRead(_))),
            "stride {stride} len {}",
            data.len()
        );
    }
}

#[test]
fn frame_dimensions_follow_canvas_size_supported() {
    let invalid: [(u32, u32); 4] = [(0, 1), (1, 0), (7681, 1), (4321, 4321)];
    for (width, height) in invalid {
        let stride = width as usize * 4;
        assert!(
            matches!(
                validate_raw_layout(width, height, stride, usize::MAX),
                Err(CaptureError::FrameRead(_))
            ),
            "{width}x{height}"
        );
    }
    assert!(matches!(
        validate_raw_layout(7680, 4320, 30720, 132_710_400),
        Ok(132_710_400)
    ));
    assert!(matches!(validate_raw_layout(1, 1, 4, 4), Ok(4)));
}

#[test]
fn raw_layout_arithmetic_never_overflows() {
    assert!(matches!(
        validate_raw_layout(7680, 4320, usize::MAX, usize::MAX),
        Err(CaptureError::FrameRead(_))
    ));
    assert!(matches!(
        validate_raw_layout(1, 1, usize::MAX, 4),
        Ok(4)
    ));
}

#[test]
fn scaled_conversion_matches_identity_and_box_filters_downscale() {
    // Identity scale is byte-identical to convert_to_rgba.
    let mut gradient = Vec::new();
    for i in 0..6u8 {
        gradient.extend_from_slice(&[i * 10, i * 10 + 1, i * 10 + 2, i]);
    }
    let view = bgra_view(3, 2, &gradient);
    let plain = convert_to_rgba(&view).expect("converts");
    let scaled = convert_to_rgba_scaled(&view, 3, 2).expect("scales");
    assert_eq!(plain.data, scaled.data);

    // 4x4 checkerboard of 0/255 -> 2x2 average.
    let mut checker = Vec::new();
    for y in 0..4u32 {
        for x in 0..4u32 {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            checker.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let frame = convert_to_rgba_scaled(&bgra_view(4, 4, &checker), 2, 2).expect("scales");
    assert_eq!((frame.width, frame.height), (2, 2));
    for pixel in frame.data.chunks_exact(4) {
        for channel in &pixel[..3] {
            assert!(*channel == 127 || *channel == 128, "channel {channel}");
        }
        assert_eq!(pixel[3], 255);
    }

    // 5x3 solid -> 2x7 stays solid.
    let solid = solid_bytes(5, 3, [10, 20, 30, 40]);
    let frame = convert_to_rgba_scaled(&bgra_view(5, 3, &solid), 2, 7).expect("scales");
    assert_eq!((frame.width, frame.height), (2, 7));
    assert!(is_solid(&frame, [30, 20, 10]));

    // 8x2 left red / right blue -> 4x1.
    let mut halves = Vec::new();
    for _ in 0..2 {
        for x in 0..8 {
            if x < 4 {
                halves.extend_from_slice(&[0, 0, 255, 255]);
            } else {
                halves.extend_from_slice(&[255, 0, 0, 255]);
            }
        }
    }
    let frame = convert_to_rgba_scaled(&bgra_view(8, 2, &halves), 4, 1).expect("scales");
    assert_eq!((frame.width, frame.height), (4, 1));
    for x in 0..4usize {
        let pixel = &frame.data[x * 4..x * 4 + 4];
        if x < 2 {
            assert_eq!(pixel, [255, 0, 0, 255], "x={x}");
        } else {
            assert_eq!(pixel, [0, 0, 255, 255], "x={x}");
        }
    }

    // Unsupported output sizes.
    for (width, height) in [(0u32, 1u32), (7681, 1)] {
        assert!(
            matches!(
                convert_to_rgba_scaled(&bgra_view(5, 3, &solid), width, height),
                Err(CaptureError::InvalidConfig(_))
            ),
            "{width}x{height}"
        );
    }
}

#[test]
fn scaled_conversion_ignores_padding_bytes() {
    let mut data = Vec::new();
    for _ in 0..4 {
        for _ in 0..8 {
            data.extend_from_slice(&[10, 20, 30, 40]);
        }
        data.extend_from_slice(&[0xEE; 8]);
    }
    assert_eq!(data.len(), 160);
    let view = RawFrameView {
        format: NativePixelFormat::Bgra8,
        width: 8,
        height: 4,
        stride: 40,
        data: &data,
    };
    let frame = convert_to_rgba_scaled(&view, 4, 2).expect("scales");
    assert_eq!((frame.width, frame.height), (4, 2));
    assert!(is_solid(&frame, [30, 20, 10]));
}

// ---------------------------------------------------------------------------
// B. Latest frame slot
// ---------------------------------------------------------------------------

#[test]
fn latest_slot_keeps_only_newest_frame_and_bounds_memory() {
    let slot = LatestFrameSlot::new();
    for i in 1..=1000u64 {
        let c = u8::try_from(i % 251).expect("fits");
        assert_eq!(slot.publish(solid_frame(16, 16, [c, c, c])), Some(i));
        if i == 500 {
            assert_eq!(slot.resident_bytes(), 1024);
        }
    }
    assert_eq!(slot.resident_bytes(), 1024);
    assert_eq!(slot.sequence(), 1000);
    assert_eq!(slot.dropped(), 999);
    let newest = slot.take(Duration::from_secs(1)).expect("newest frame");
    let c = u8::try_from(1000u64 % 251).expect("fits");
    assert!(newest == solid_frame(16, 16, [c, c, c]));
    assert_eq!(slot.resident_bytes(), 0);
}

#[test]
fn latest_slot_take_times_out_without_frames() {
    let slot = LatestFrameSlot::new();
    let start = Instant::now();
    let result = slot.take(Duration::from_millis(50));
    let elapsed = start.elapsed();
    assert!(matches!(result, Err(NativeCaptureError::Timeout(50))));
    assert!(elapsed >= Duration::from_millis(40), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[test]
fn latest_slot_wakes_blocked_taker_on_publish_and_close() {
    let slot = LatestFrameSlot::new();

    let (tx, rx) = channel();
    let taker = slot.clone();
    let first = thread::spawn(move || {
        let _ = tx.send(taker.take(Duration::from_secs(10)));
    });
    pause(100);
    slot.publish(solid_frame(4, 2, [1, 2, 3]));
    let result = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("taker wakes on publish");
    assert!(result.is_ok());
    first.join().expect("taker thread");

    let (tx, rx) = channel();
    let taker = slot.clone();
    let second = thread::spawn(move || {
        let _ = tx.send(taker.take(Duration::from_secs(10)));
    });
    pause(100);
    slot.close(NativeCaptureError::TargetClosed("x".into()));
    let result = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("taker wakes on close");
    assert!(matches!(result, Err(NativeCaptureError::TargetClosed(_))));
    second.join().expect("taker thread");

    assert!(slot.publish(solid_frame(4, 2, [1, 2, 3])).is_none());
    assert!(matches!(
        slot.take(Duration::from_secs(1)),
        Err(NativeCaptureError::TargetClosed(_))
    ));
    assert_eq!(slot.resident_bytes(), 0);
    assert!(slot.is_closed());

    slot.close(NativeCaptureError::Backend("late".into()));
    assert!(matches!(
        slot.take(Duration::from_secs(1)),
        Err(NativeCaptureError::TargetClosed(_))
    ));
}

// ---------------------------------------------------------------------------
// C. Errors, targets, policy, capability
// ---------------------------------------------------------------------------

#[test]
fn native_error_classification_and_capture_error_mapping() {
    let cases: Vec<(NativeCaptureError, bool, &str)> = vec![
        (NativeCaptureError::Unsupported("a".into()), true, "unavailable"),
        (
            NativeCaptureError::PermissionDenied("b".into()),
            true,
            "unavailable",
        ),
        (
            NativeCaptureError::TargetClosed("c".into()),
            true,
            "unavailable",
        ),
        (
            NativeCaptureError::InvalidTarget("d".into()),
            true,
            "invalid",
        ),
        (NativeCaptureError::Timeout(7), false, "frame"),
        (NativeCaptureError::Backend("e".into()), false, "frame"),
    ];
    for (error, fatal, kind) in cases {
        assert_eq!(error.is_fatal(), fatal, "{error:?}");
        let text = error.to_string();
        let (got_kind, got_message) = match CaptureError::from(error) {
            CaptureError::Unavailable(message) => ("unavailable", message),
            CaptureError::InvalidConfig(message) => ("invalid", message),
            CaptureError::FrameRead(message) => ("frame", message),
            other => panic!("unexpected mapping {other:?}"),
        };
        assert_eq!(got_kind, kind);
        assert_eq!(got_message, text);
    }
}

#[test]
fn target_specs_round_trip_canonically() {
    let specs: [(&str, bool); 12] = [
        ("wgc:display:primary", false),
        ("wgc:display:0", false),
        ("wgc:display:63", false),
        ("wgc:window:0x1", true),
        ("wgc:window:0xffffffff", true),
        ("sck:display:primary", false),
        ("sck:display:1", false),
        ("sck:display:4294967295", false),
        ("sck:window:42", true),
        ("portal:screen", false),
        ("portal:window", false),
        ("portal:any", false),
    ];
    for (spec, is_window) in specs {
        let target = NativeCaptureTarget::parse(spec).expect(spec);
        assert_eq!(target.to_spec(), spec);
        let prefix = spec.split(':').next().expect("prefix");
        assert_eq!(target.backend().as_str(), prefix, "{spec}");
        if is_window {
            assert!(matches!(target.kind(), VideoTargetKind::Window), "{spec}");
        } else {
            assert!(matches!(target.kind(), VideoTargetKind::Screen), "{spec}");
        }
    }
}

#[test]
fn malformed_target_specs_are_rejected() {
    let rejected = [
        "",
        "wgc:",
        "wgc:display:",
        "wgc:display:64",
        "wgc:display:01",
        "wgc:display:-1",
        "wgc:display:+1",
        "wgc:display: 1",
        "wgc:window:0x0",
        "wgc:window:0x",
        "wgc:window:1a",
        "wgc:window:0X1a",
        "wgc:window:0x1A",
        "wgc:window:0x01",
        "wgc:window:0x100000000",
        "sck:display:0",
        "sck:window:0",
        "sck:display:4294967296",
        "portal:",
        "portal:monitor",
        "portal:primary",
        "x11grab:1920x1080+0+0",
        "window:0x01ab",
        "screen-0",
        "WGC:display:0",
        "wgc:display:primary ",
    ];
    assert_eq!(rejected.len(), 26);
    for spec in rejected {
        assert!(
            matches!(
                NativeCaptureTarget::parse(spec),
                Err(NativeCaptureError::InvalidTarget(_))
            ),
            "{spec:?} must be rejected"
        );
    }
    for spec in ["wgc:", "sck:1", "portal:x"] {
        assert!(is_native_spec(spec), "{spec:?}");
    }
    for spec in ["x11grab:1x1+0+0", "window:0x1", "screen-0", ""] {
        assert!(!is_native_spec(spec), "{spec:?}");
    }
}

#[test]
fn policy_parses_env_values() {
    assert_eq!(
        NativeCapturePolicy::from_env_value(None),
        NativeCapturePolicy::Auto
    );
    for value in ["off", "OFF", " off ", "0", "false", "ffmpeg"] {
        assert_eq!(
            NativeCapturePolicy::from_env_value(Some(value)),
            NativeCapturePolicy::Off,
            "{value:?}"
        );
    }
    for value in ["auto", "1", "true", "", "native", "garbage"] {
        assert_eq!(
            NativeCapturePolicy::from_env_value(Some(value)),
            NativeCapturePolicy::Auto,
            "{value:?}"
        );
    }
    assert_eq!(NativeCapturePolicy::ENV_VAR, "FLAT_STREAM_NATIVE_CAPTURE");
}

#[test]
fn capability_from_probe_is_honest() {
    let backend = Some(NativeCaptureBackend::PipeWirePortal);
    let healthy = NativeProbe {
        backend,
        api_present: true,
        service_present: true,
        screen: true,
        window: true,
        permission: NativeCapturePermission::Prompt,
        detail: None,
    };

    // Row 1: unsupported platform.
    let cap = capability_from_probe(&NativeProbe {
        backend: None,
        ..healthy.clone()
    });
    assert!(!cap.available);
    assert!(cap
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("unsupported platform"));
    assert_honest(&cap);

    // Row 2: runtime library missing.
    let cap = capability_from_probe(&NativeProbe {
        api_present: false,
        ..healthy.clone()
    });
    assert!(!cap.available);
    assert!(cap.reason.as_deref().unwrap_or("").contains("runtime library"));
    assert_honest(&cap);
    let cap = capability_from_probe(&NativeProbe {
        api_present: false,
        detail: Some("libpipewire missing".into()),
        ..healthy.clone()
    });
    assert!(!cap.available);
    assert!(cap
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("libpipewire missing"));
    assert_honest(&cap);

    // Row 3: service missing.
    let cap = capability_from_probe(&NativeProbe {
        service_present: false,
        ..healthy.clone()
    });
    assert!(!cap.available);
    assert!(cap.reason.as_deref().unwrap_or("").contains("service"));
    assert_honest(&cap);
    let cap = capability_from_probe(&NativeProbe {
        service_present: false,
        detail: Some("portal not running".into()),
        ..healthy.clone()
    });
    assert!(!cap.available);
    assert!(cap
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("portal not running"));
    assert_honest(&cap);

    // Row 4: permission denied.
    let cap = capability_from_probe(&NativeProbe {
        permission: NativeCapturePermission::Denied,
        ..healthy.clone()
    });
    assert!(!cap.available);
    assert!(cap.reason.as_deref().unwrap_or("").contains("permission"));
    assert_honest(&cap);

    // Row 5: nothing capturable.
    let cap = capability_from_probe(&NativeProbe {
        screen: false,
        window: false,
        ..healthy.clone()
    });
    assert!(!cap.available);
    assert!(cap
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("no capturable source"));
    assert_honest(&cap);

    // Row 6: available.
    let cap = capability_from_probe(&healthy);
    assert!(cap.available);
    assert!(cap.reason.is_none());
    assert_eq!(cap.backend, healthy.backend);
    assert_eq!(cap.screen, healthy.screen);
    assert_eq!(cap.window, healthy.window);
    assert_eq!(cap.permission, healthy.permission);
    assert_honest(&cap);
}

#[test]
fn capability_serializes_with_stable_camel_case_keys() {
    let cap = NativeCaptureCapability {
        backend: Some(NativeCaptureBackend::PipeWirePortal),
        available: true,
        screen: true,
        window: true,
        permission: NativeCapturePermission::Prompt,
        reason: None,
    };
    let json = serde_json::to_string(&cap).expect("serializes");
    assert_eq!(
        json,
        r#"{"backend":"pipeWirePortal","available":true,"screen":true,"window":true,"permission":"prompt","reason":null}"#
    );
    let back: NativeCaptureCapability = serde_json::from_str(&json).expect("deserializes");
    assert_eq!(back, cap);

    let backends = [
        (NativeCaptureBackend::WindowsGraphicsCapture, "windowsGraphicsCapture"),
        (NativeCaptureBackend::PipeWirePortal, "pipeWirePortal"),
        (NativeCaptureBackend::ScreenCaptureKit, "screenCaptureKit"),
    ];
    for (backend, name) in backends {
        let cap = NativeCaptureCapability {
            backend: Some(backend),
            ..cap.clone()
        };
        let json = serde_json::to_string(&cap).expect("serializes");
        assert!(json.contains(&format!(r#""backend":"{name}""#)), "{json}");
        let back: NativeCaptureCapability = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(back, cap);
    }

    let permissions = [
        (NativeCapturePermission::Granted, "granted"),
        (NativeCapturePermission::Denied, "denied"),
        (NativeCapturePermission::Prompt, "prompt"),
        (NativeCapturePermission::Unknown, "unknown"),
    ];
    for (permission, name) in permissions {
        let cap = NativeCaptureCapability {
            permission,
            ..cap.clone()
        };
        let json = serde_json::to_string(&cap).expect("serializes");
        assert!(json.contains(&format!(r#""permission":"{name}""#)), "{json}");
        let back: NativeCaptureCapability = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(back, cap);
    }

    let none = NativeCaptureCapability {
        backend: None,
        available: false,
        screen: false,
        window: false,
        permission: NativeCapturePermission::Unknown,
        reason: Some("unsupported platform".into()),
    };
    let json = serde_json::to_string(&none).expect("serializes");
    assert!(json.contains(r#""backend":null"#), "{json}");
    let back: NativeCaptureCapability = serde_json::from_str(&json).expect("deserializes");
    assert_eq!(back, none);
}

#[test]
fn detect_is_passive_bounded_and_consistent() {
    for _ in 0..2 {
        let start = Instant::now();
        let cap = detect_native_capture_capability();
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        assert_honest(&cap);
        assert_eq!(cap.backend, NativeCaptureBackend::for_current_os());
    }
    assert_eq!(NativeCaptureBackend::for_current_os(), expected_backend());

    let off = detect_native_capture_capability_with(NativeCapturePolicy::Off);
    assert!(!off.available);
    assert!(off
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("FLAT_STREAM_NATIVE_CAPTURE"));
    assert_honest(&off);
    assert_eq!(off.backend, NativeCaptureBackend::for_current_os());
}

// ---------------------------------------------------------------------------
// D. Hybrid state machine
// ---------------------------------------------------------------------------

#[test]
fn hybrid_delivers_converted_scaled_native_frames() {
    let mut r = rig(Mode::Idle, config(), None);
    assert_eq!(r.source.state(), HybridState::NativeStarting);
    let sink = r.sink();
    submit_solid(&sink, 8, 4, NATIVE_RGB);
    let frame = r.source.capture_frame().expect("native frame");
    assert_eq!((frame.width, frame.height), (4, 2));
    assert!(is_solid(&frame, NATIVE_RGB));
    assert_eq!(r.source.state(), HybridState::Native);
    assert_eq!(r.source.name(), "native-wgc");
    assert_eq!(r.source.dimensions(), (4, 2));
    assert!(r.source.is_available());
    assert_eq!(r.source.stats().native_frames, 1);
}

#[test]
fn hybrid_returns_newest_frame_without_backlog() {
    let mut r = rig(Mode::Idle, config(), None);
    let sink = r.sink();
    for c in 1..=50u8 {
        submit_solid(&sink, 4, 2, [c, c, c]);
    }
    let frame = r.source.capture_frame().expect("native frame");
    assert!(is_solid(&frame, [50, 50, 50]));
    assert_eq!(r.source.stats().dropped_frames, 49);
}

#[test]
fn hybrid_repeats_last_frame_when_source_is_idle() {
    let mut r = rig(Mode::Idle, config(), None);
    let sink = r.sink();
    submit_solid(&sink, 4, 2, NATIVE_RGB);
    let mut frames = Vec::new();
    for _ in 0..3 {
        let start = Instant::now();
        frames.push(r.source.capture_frame().expect("frame"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
    assert!(frames[0] == frames[1] && frames[1] == frames[2]);
    let stats = r.source.stats();
    assert_eq!(stats.repeated_frames, 2);
    assert_eq!(stats.consecutive_failures, 0);
    assert_eq!(r.source.state(), HybridState::Native);
}

#[test]
fn fatal_native_error_falls_back_immediately() {
    let errors = [
        NativeCaptureError::PermissionDenied("denied".into()),
        NativeCaptureError::Unsupported("nope".into()),
        NativeCaptureError::TargetClosed("gone".into()),
        NativeCaptureError::InvalidTarget("bad".into()),
    ];
    for error in errors {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut r = rig(Mode::Idle, config(), Some(fallback_factory(&calls, None)));
        let sink = r.sink();
        submit_solid(&sink, 4, 2, NATIVE_RGB);
        let first = r.source.capture_frame().expect("native frame");
        assert!(is_solid(&first, NATIVE_RGB));

        sink.fail(error.clone());
        let second = r.source.capture_frame().expect("fallback frame");
        assert!(is_solid(&second, FALLBACK_RGB), "{error:?}");
        assert_eq!(r.source.state(), HybridState::Fallback);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let stats = r.source.stats();
        let reason = stats.fallback_reason.as_deref().unwrap_or("");
        assert!(reason.contains(&error.to_string()), "{reason:?}");
        assert_eq!(r.source.name(), "fallback-solid");

        for _ in 0..2 {
            let frame = r.source.capture_frame().expect("fallback frame");
            assert!(is_solid(&frame, FALLBACK_RGB));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(r.source.stats().fallback_frames, 3);
    }
}

#[test]
fn start_failure_falls_back_without_blocking() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut r = rig(
        Mode::Fail(NativeCaptureError::PermissionDenied("denied".into())),
        config(),
        Some(fallback_factory(&calls, None)),
    );
    let start = Instant::now();
    let frame = r.source.capture_frame().expect("fallback frame");
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    assert!(is_solid(&frame, FALLBACK_RGB));
    assert_eq!(r.source.state(), HybridState::Fallback);
}

#[test]
fn start_timeout_falls_back() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut cfg = config();
    cfg.start_timeout = Duration::from_millis(100);
    let mut r = rig(Mode::Idle, cfg, Some(fallback_factory(&calls, None)));
    let start = Instant::now();
    let frame = r.source.capture_frame().expect("fallback frame");
    let elapsed = start.elapsed();
    assert!(is_solid(&frame, FALLBACK_RGB));
    assert!(elapsed >= Duration::from_millis(80), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    let stats = r.source.stats();
    assert!(stats
        .fallback_reason
        .as_deref()
        .unwrap_or("")
        .contains("start"));
}

#[test]
fn consecutive_failures_trigger_fallback_at_threshold() {
    // Below the threshold the native path survives and a good frame resets the counter.
    let calls = Arc::new(AtomicUsize::new(0));
    let mut r = rig(Mode::Idle, config(), Some(fallback_factory(&calls, None)));
    let sink = r.sink();
    submit_solid(&sink, 4, 2, NATIVE_RGB);
    r.source.capture_frame().expect("native frame");
    for _ in 0..2 {
        sink.fail(NativeCaptureError::Backend("glitch".into()));
    }
    r.source.capture_frame().expect("still native");
    assert_eq!(r.source.state(), HybridState::Native);
    assert_eq!(r.source.stats().consecutive_failures, 2);
    submit_solid(&sink, 4, 2, NATIVE_RGB);
    assert_eq!(r.source.stats().consecutive_failures, 0);
    for _ in 0..3 {
        sink.fail(NativeCaptureError::Backend("glitch".into()));
    }
    let frame = r.source.capture_frame().expect("fallback frame");
    assert!(is_solid(&frame, FALLBACK_RGB));
    assert_eq!(r.source.state(), HybridState::Fallback);

    // Rejected (truncated) frames count as failures too.
    let calls = Arc::new(AtomicUsize::new(0));
    let mut r = rig(Mode::Idle, config(), Some(fallback_factory(&calls, None)));
    let sink = r.sink();
    let truncated = [0u8; 8];
    for _ in 0..3 {
        let view = RawFrameView {
            format: NativePixelFormat::Bgra8,
            width: 4,
            height: 2,
            stride: 16,
            data: &truncated,
        };
        assert!(matches!(
            sink.submit(&view),
            Err(CaptureError::FrameRead(_))
        ));
    }
    assert_eq!(r.source.stats().rejected_frames, 3);
    let frame = r.source.capture_frame().expect("fallback frame");
    assert!(is_solid(&frame, FALLBACK_RGB));
    assert_eq!(r.source.state(), HybridState::Fallback);
}

#[test]
fn no_fallback_means_failed_state_with_unavailable_error() {
    let mut r = rig(
        Mode::Fail(NativeCaptureError::PermissionDenied("denied".into())),
        config(),
        None,
    );
    let message = unavailable_message(r.source.capture_frame());
    assert!(!message.is_empty());
    assert_eq!(r.source.state(), HybridState::Failed);
    assert!(!r.source.is_available());
    for _ in 0..10 {
        let start = Instant::now();
        assert!(matches!(
            r.source.capture_frame(),
            Err(CaptureError::Unavailable(_))
        ));
        assert!(start.elapsed() < Duration::from_millis(250));
    }
}

#[test]
fn fallback_factory_error_yields_failed_state() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut r = rig(
        Mode::Fail(NativeCaptureError::Unsupported("nope".into())),
        config(),
        Some(failing_factory(&calls)),
    );
    let message = unavailable_message(r.source.capture_frame());
    assert!(message.contains("fallback"), "{message:?}");
    assert_eq!(r.source.state(), HybridState::Failed);
    assert!(matches!(
        r.source.capture_frame(),
        Err(CaptureError::Unavailable(_))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn fallback_errors_pass_through_and_do_not_repromote() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut r = rig(
        Mode::Fail(NativeCaptureError::PermissionDenied("denied".into())),
        config(),
        Some(fallback_factory(&calls, Some(2))),
    );
    let sink = r.sink();
    let first = r.source.capture_frame().expect("fallback frame");
    assert!(is_solid(&first, FALLBACK_RGB));
    assert!(matches!(
        r.source.capture_frame(),
        Err(CaptureError::FrameRead(_))
    ));
    assert_eq!(r.source.state(), HybridState::Fallback);

    let data = solid_bytes(4, 2, [1, 2, 3, 0]);
    assert!(matches!(
        sink.submit(&bgra_view(4, 2, &data)),
        Err(CaptureError::Unavailable(_))
    ));
    assert_eq!(r.source.state(), HybridState::Fallback);
}

#[test]
fn panicking_backend_is_contained() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut r = rig(Mode::Panic, config(), Some(fallback_factory(&calls, None)));
    let frame = r.source.capture_frame().expect("fallback frame");
    assert!(is_solid(&frame, FALLBACK_RGB));
    let stats = r.source.stats();
    assert!(stats
        .fallback_reason
        .as_deref()
        .unwrap_or("")
        .contains("panic"));

    let mut r = rig(Mode::Panic, config(), None);
    assert!(matches!(
        r.source.capture_frame(),
        Err(CaptureError::Unavailable(_))
    ));
}

#[test]
fn invalid_config_is_rejected_before_starting_backend() {
    let mut bad: Vec<NativeCaptureConfig> = Vec::new();
    let mut cfg = config();
    cfg.width = 0;
    bad.push(cfg);
    let mut cfg = config();
    cfg.width = 7681;
    cfg.height = 1;
    bad.push(cfg);
    let mut cfg = config();
    cfg.fps = 0;
    bad.push(cfg);
    let mut cfg = config();
    cfg.fps = 241;
    bad.push(cfg);
    let mut cfg = config();
    cfg.max_consecutive_failures = 0;
    bad.push(cfg);
    let mut cfg = config();
    cfg.start_timeout = Duration::ZERO;
    bad.push(cfg);

    for cfg in bad {
        let (backend, _rx, probe) = scripted(Mode::Idle);
        let result = HybridCaptureSource::new(Box::new(backend), cfg.clone(), None);
        assert!(
            matches!(result, Err(CaptureError::InvalidConfig(_))),
            "{cfg:?}"
        );
        pause(50);
        assert_eq!(probe.starts.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn target_backend_mismatch_is_unsupported_on_open() {
    let calls = Arc::new(AtomicUsize::new(0));
    let cfg = NativeCaptureConfig::new(foreign_target(), 4, 2, 50);
    let mut source = match HybridCaptureSource::open_with_policy(
        cfg,
        Some(fallback_factory(&calls, None)),
        NativeCapturePolicy::Auto,
    ) {
        Ok(source) => source,
        Err(error) => panic!("open_with_policy failed: {error}"),
    };
    let frame = source.capture_frame().expect("fallback frame");
    assert!(is_solid(&frame, FALLBACK_RGB));
    assert_eq!(source.state(), HybridState::Fallback);
    assert!(source
        .stats()
        .fallback_reason
        .as_deref()
        .unwrap_or("")
        .contains("not supported"));
}

#[test]
fn open_with_policy_off_never_touches_native() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut source = match HybridCaptureSource::open_with_policy(
        config(),
        Some(fallback_factory(&calls, None)),
        NativeCapturePolicy::Off,
    ) {
        Ok(source) => source,
        Err(error) => panic!("open_with_policy failed: {error}"),
    };
    let frame = source.capture_frame().expect("fallback frame");
    assert!(is_solid(&frame, FALLBACK_RGB));
    assert_eq!(source.state(), HybridState::Fallback);
    assert!(source
        .stats()
        .fallback_reason
        .as_deref()
        .unwrap_or("")
        .contains("FLAT_STREAM_NATIVE_CAPTURE"));

    let mut source =
        match HybridCaptureSource::open_with_policy(config(), None, NativeCapturePolicy::Off) {
            Ok(source) => source,
            Err(error) => panic!("open_with_policy failed: {error}"),
        };
    assert!(matches!(
        source.capture_frame(),
        Err(CaptureError::Unavailable(_))
    ));
    assert_eq!(source.state(), HybridState::Failed);
}

#[test]
fn ffmpeg_fallback_factory_integrates_with_existing_source() {
    // A missing ffmpeg binary ends in Failed with a "fallback" message.
    let cfg = NativeCaptureConfig::new(foreign_target(), 64, 48, 10);
    let mut source = match HybridCaptureSource::open_with_ffmpeg_fallback(
        cfg,
        "definitely-missing-ffmpeg-binary-for-b2",
        FfmpegCaptureKind::Lavfi {
            filter: "testsrc2=size=64x48:rate=10".to_string(),
        },
    ) {
        Ok(source) => source,
        Err(error) => panic!("open_with_ffmpeg_fallback failed: {error}"),
    };
    let message = unavailable_message(source.capture_frame());
    assert!(message.contains("fallback"), "{message:?}");
    assert_eq!(source.state(), HybridState::Failed);

    // A real ffmpeg (when installed) feeds frames through the fallback path.
    let cfg = NativeCaptureConfig::new(foreign_target(), 64, 48, 10);
    let mut source = match HybridCaptureSource::open_with_ffmpeg_fallback(
        cfg,
        "ffmpeg",
        FfmpegCaptureKind::Lavfi {
            filter: "testsrc2=size=64x48:rate=10".to_string(),
        },
    ) {
        Ok(source) => source,
        Err(error) => panic!("open_with_ffmpeg_fallback failed: {error}"),
    };
    match source.capture_frame() {
        Ok(frame) => {
            assert_eq!(source.dimensions(), (64, 48));
            assert_eq!((frame.width, frame.height), (64, 48));
            assert!(frame.data.chunks_exact(4).all(|pixel| pixel[3] == 255));
            assert_eq!(source.state(), HybridState::Fallback);
        }
        Err(CaptureError::Unavailable(_)) => {
            assert_eq!(source.state(), HybridState::Failed);
        }
        Err(other) => panic!("unexpected error {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// E. Threads, drop, stop
// ---------------------------------------------------------------------------

#[test]
fn drop_stops_session_and_joins_worker() {
    let mut r = rig(Mode::Idle, config(), None);
    let sink = r.sink();
    submit_solid(&sink, 4, 2, NATIVE_RGB);
    r.source.capture_frame().expect("native frame");

    let Rig { source, probe, .. } = r;
    let start = Instant::now();
    drop(source);
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    assert_eq!(probe.stops.load(Ordering::SeqCst), 1);
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    assert!(sink.is_stopped());
    let data = solid_bytes(4, 2, [1, 2, 3, 0]);
    assert!(matches!(
        sink.submit(&bgra_view(4, 2, &data)),
        Err(CaptureError::Unavailable(_))
    ));
}

#[test]
fn drop_immediately_after_new_is_clean() {
    let r = rig(Mode::Idle, config(), None);
    let Rig { source, probe, .. } = r;
    let start = Instant::now();
    drop(source);
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    if probe.started_ok.load(Ordering::SeqCst) {
        assert_eq!(probe.stops.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn drop_does_not_hang_when_backend_start_blocks() {
    // Cooperative backend: observes is_stopped() and returns promptly.
    let r = rig(Mode::Cooperative, config(), None);
    let _sink = r.sink();
    let Rig { source, probe, .. } = r;
    let start = Instant::now();
    drop(source);
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    assert!(probe.finished.load(Ordering::SeqCst));

    // Uncooperative backend: drop must still return, the worker ends once released.
    let release = Arc::new(AtomicBool::new(false));
    let r = rig(Mode::Blocking(Arc::clone(&release)), config(), None);
    let _sink = r.sink();
    let Rig { source, probe, .. } = r;
    let start = Instant::now();
    drop(source);
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    release.store(true, Ordering::SeqCst);
    assert!(wait_until(Duration::from_secs(5), || probe
        .finished
        .load(Ordering::SeqCst)));
}

#[test]
fn stop_handle_unblocks_capture_frame() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut cfg = config();
    cfg.start_timeout = Duration::from_secs(60);
    let r = rig(Mode::Idle, cfg, Some(fallback_factory(&calls, None)));
    let Rig { source, .. } = r;
    let handle = source.stop_handle();

    let (tx, rx) = channel();
    let worker = thread::spawn(move || {
        let mut source = source;
        let result = source.capture_frame();
        let _ = tx.send((source, result));
    });
    pause(200);
    handle.stop();
    let (mut source, result) = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("capture_frame returns after stop");
    worker.join().expect("worker thread");

    assert!(matches!(result, Err(CaptureError::Unavailable(_))));
    assert_eq!(source.state(), HybridState::Stopped);
    assert!(handle.is_stopped());
    assert!(!source.is_available());
    let start = Instant::now();
    assert!(matches!(
        source.capture_frame(),
        Err(CaptureError::Unavailable(_))
    ));
    assert!(start.elapsed() < Duration::from_millis(250));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn hybrid_types_are_send_and_shareable() {
    fn assert_send<T: Send>() {}
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send::<HybridCaptureSource>();
    assert_send_sync_clone::<FrameSink>();
    assert_send_sync_clone::<CaptureStopHandle>();
    assert_send_sync_clone::<LatestFrameSlot>();
    let _into_boxed: fn(HybridCaptureSource) -> Box<dyn VideoSource + Send> =
        |source| Box::new(source);
}

#[test]
fn concurrent_producer_and_consumer_never_tear_frames() {
    let mut r = rig(Mode::Idle, config(), None);
    let sink = r.sink();
    let producer = thread::spawn(move || {
        for i in 0..2000u32 {
            let c = u8::try_from(i % 251).expect("fits");
            let mut data = Vec::new();
            for _ in 0..4 {
                for _ in 0..8 {
                    data.extend_from_slice(&[c, c, c, 0]);
                }
                data.extend_from_slice(&[0xEE; 8]);
            }
            let view = RawFrameView {
                format: NativePixelFormat::Bgra8,
                width: 8,
                height: 4,
                stride: 40,
                data: &data,
            };
            let _ = sink.submit(&view);
        }
    });

    for _ in 0..500 {
        let frame = r.source.capture_frame().expect("frame");
        assert_eq!((frame.width, frame.height), (4, 2));
        assert_eq!(frame.data.len(), 4 * 2 * 4);
        let first = &frame.data[..4];
        assert_eq!(first[0], first[1]);
        assert_eq!(first[1], first[2]);
        assert_eq!(first[3], 255);
        assert!(frame.data.chunks_exact(4).all(|pixel| pixel == first));
    }
    producer.join().expect("producer thread");

    let Rig { source, .. } = r;
    let start = Instant::now();
    drop(source);
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
}

// ---------------------------------------------------------------------------
// F. Pure per-OS functions (run on every OS)
// ---------------------------------------------------------------------------

#[test]
fn wgc_frame_view_crops_to_content_size_and_uses_row_pitch() {
    let data = [0u8; 160];
    let view = wgc_frame_view(8, 4, 6, 3, 40, &data).expect("cropped view");
    assert_eq!(view.format, NativePixelFormat::Bgra8);
    assert_eq!((view.width, view.height), (6, 3));
    assert_eq!(view.stride, 40);

    let view = wgc_frame_view(8, 4, 10, 5, 40, &data).expect("clamped view");
    assert_eq!((view.width, view.height), (8, 4));

    let failures: [(i32, i32, u32, usize); 6] = [
        (0, 3, 40, 160),
        (-1, 3, 40, 160),
        (6, 0, 40, 160),
        (6, -1, 40, 160),
        (6, 3, 16, 160),
        (6, 3, 40, 50),
    ];
    for (content_w, content_h, row_pitch, len) in failures {
        assert!(
            matches!(
                wgc_frame_view(8, 4, content_w, content_h, row_pitch, &data[..len]),
                Err(NativeCaptureError::Backend(_))
            ),
            "{content_w}x{content_h} pitch {row_pitch} len {len}"
        );
    }
}

#[test]
fn wgc_displays_are_ordered_primary_first_then_by_position() {
    let display = |handle: isize, primary: bool, left: i32| WgcDisplay {
        handle,
        primary,
        left,
        top: 0,
    };
    let ordered = order_wgc_displays(vec![
        display(3, false, 1920),
        display(1, true, 0),
        display(2, false, -1920),
    ]);
    let handles: Vec<isize> = ordered.iter().map(|d| d.handle).collect();
    assert_eq!(handles, vec![1, 2, 3]);

    let many: Vec<WgcDisplay> = (0..70).map(|i| display(i, false, i as i32)).collect();
    let ordered = order_wgc_displays(many);
    assert_eq!(ordered.len(), 64);
    let handles: Vec<isize> = ordered.iter().map(|d| d.handle).collect();
    assert_eq!(handles, (0..64).collect::<Vec<isize>>());
}

#[cfg(target_os = "windows")]
#[test]
fn wgc_runtime_lifetime() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
    }

    let assert_runtime_loaded = || {
        let name: Vec<_> = "GraphicsCapture.dll".encode_utf16().chain([0]).collect();
        // SAFETY: name is NUL-terminated. The borrowed handle is only compared to null.
        assert!(!unsafe { GetModuleHandleW(name.as_ptr()) }.is_null());
    };

    // Exercise probe-only shutdown in a fresh process without a capture worker.
    const PROBE_ONLY: &str = "FLAT_STREAM_TEST_WGC_PROBE_ONLY";
    if std::env::var_os(PROBE_ONLY).is_some() {
        let cap = detect_native_capture_capability_with(NativeCapturePolicy::Auto);
        assert_honest(&cap);
        assert_eq!(
            cap.backend,
            Some(NativeCaptureBackend::WindowsGraphicsCapture)
        );
        assert!(cap.available && cap.screen && cap.window, "{cap:?}");
        assert_runtime_loaded();
        return;
    }
    let probe = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", "wgc_runtime_lifetime"])
        .env(PROBE_ONLY, "1")
        .output()
        .expect("run WGC probe-only process");
    assert!(
        probe.status.success(),
        "WGC probe-only process exited with {}\n{}\n{}",
        probe.status,
        String::from_utf8_lossy(&probe.stdout),
        String::from_utf8_lossy(&probe.stderr)
    );

    let open = |cfg, fallback| {
        HybridCaptureSource::open_with_policy(cfg, fallback, NativeCapturePolicy::Auto)
            .expect("open WGC source")
    };
    let display = NativeCaptureConfig::new(
        NativeCaptureTarget::PrimaryDisplay {
            backend: NativeCaptureBackend::WindowsGraphicsCapture,
        },
        320,
        180,
        30,
    );
    let capture_and_stop = |cycle| {
        let mut source = open(display.clone(), None);
        let frame = source
            .capture_frame()
            .unwrap_or_else(|err| panic!("WGC cycle {cycle}: {err}"));
        assert_eq!(source.state(), HybridState::Native, "WGC cycle {cycle}");
        assert_eq!((frame.width, frame.height), (display.width, display.height));
        assert_eq!(
            frame.data.len(),
            (display.width * display.height * 4) as usize
        );
        source.stop_handle().stop();
        assert_eq!(source.state(), HybridState::Stopped);
        drop(source);
        assert_runtime_loaded();
    };

    capture_and_stop(0);
    let source = open(display.clone(), None);
    let stop = source.stop_handle();
    drop(source);
    assert!(stop.is_stopped());
    for cycle in 1..=20 {
        capture_and_stop(cycle);
    }

    for target in [
        NativeCaptureTarget::WgcWindow { hwnd: 0 },
        NativeCaptureTarget::WgcDisplay { index: 64 },
    ] {
        let expected = NativeCaptureError::InvalidTarget(target.to_spec()).to_string();
        let cfg = NativeCaptureConfig::new(target, 4, 2, 30);
        let mut source = open(cfg.clone(), None);
        assert_eq!(unavailable_message(source.capture_frame()), expected);
        assert_eq!(source.state(), HybridState::Failed);
        drop(source);

        let calls = Arc::new(AtomicUsize::new(0));
        let mut source = open(cfg, Some(fallback_factory(&calls, None)));
        assert!(is_solid(
            &source.capture_frame().expect("fallback frame"),
            FALLBACK_RGB
        ));
        assert_eq!(source.state(), HybridState::Fallback);
        assert_eq!(
            source.stats().fallback_reason.as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn portal_response_codes_map_to_errors() {
    assert!(matches!(portal_response_result(0), Ok(())));
    assert!(matches!(
        portal_response_result(1),
        Err(NativeCaptureError::PermissionDenied(_))
    ));
    for code in [2, 3, u32::MAX] {
        assert!(
            matches!(
                portal_response_result(code),
                Err(NativeCaptureError::Backend(_))
            ),
            "code {code}"
        );
    }
}

#[test]
fn portal_paths_follow_sender_token_convention() {
    assert_eq!(
        portal_request_path(":1.42", "flat_7").as_deref(),
        Some("/org/freedesktop/portal/desktop/request/1_42/flat_7")
    );
    assert_eq!(
        portal_session_path(":1.42", "flat_7").as_deref(),
        Some("/org/freedesktop/portal/desktop/session/1_42/flat_7")
    );
    let long_token = "a".repeat(65);
    for sender in ["1.42", "", ":"] {
        assert!(portal_request_path(sender, "flat_7").is_none(), "{sender:?}");
        assert!(portal_session_path(sender, "flat_7").is_none(), "{sender:?}");
    }
    for token in ["", "a/b", "a-b", "あ", long_token.as_str()] {
        assert!(portal_request_path(":1.42", token).is_none(), "{token:?}");
        assert!(portal_session_path(":1.42", token).is_none(), "{token:?}");
    }
}

#[test]
fn portal_stream_selection_validates_node_and_type() {
    let stream = |node_id: u32, source_type: Option<u32>| PortalStream {
        node_id,
        source_type,
        size: None,
    };
    assert!(matches!(
        select_portal_stream(&[], PortalSources::Any),
        Err(NativeCaptureError::Backend(_))
    ));
    assert!(matches!(
        select_portal_stream(&[stream(u32::MAX, Some(1))], PortalSources::Any),
        Err(NativeCaptureError::Backend(_))
    ));

    let streams = [stream(5, Some(2)), stream(7, Some(1))];
    let screen = select_portal_stream(&streams, PortalSources::Screen).expect("screen stream");
    assert_eq!(screen.node_id, 7);
    let window = select_portal_stream(&streams, PortalSources::Window).expect("window stream");
    assert_eq!(window.node_id, 5);
    let any = select_portal_stream(&streams, PortalSources::Any).expect("any stream");
    assert_eq!(any.node_id, 5);

    let untyped = select_portal_stream(&[stream(9, None)], PortalSources::Screen)
        .expect("untyped stream matches");
    assert_eq!(untyped.node_id, 9);
    let skipped = select_portal_stream(
        &[stream(u32::MAX, Some(1)), stream(3, Some(1))],
        PortalSources::Screen,
    )
    .expect("invalid node is skipped");
    assert_eq!(skipped.node_id, 3);

    assert_eq!(portal_source_types(PortalSources::Screen), 1);
    assert_eq!(portal_source_types(PortalSources::Window), 2);
    assert_eq!(portal_source_types(PortalSources::Any), 3);
    assert_eq!(portal_cursor_mode(true, 6), 2);
    assert_eq!(portal_cursor_mode(true, 1), 1);
    assert_eq!(portal_cursor_mode(false, 7), 1);
}

#[test]
fn spa_formats_map_to_pixel_formats_and_reject_others() {
    assert_eq!(
        spa_video_format(SPA_VIDEO_FORMAT_BGRX),
        Some(NativePixelFormat::Bgrx8)
    );
    assert_eq!(
        spa_video_format(SPA_VIDEO_FORMAT_BGRA),
        Some(NativePixelFormat::Bgra8)
    );
    assert_eq!(
        spa_video_format(SPA_VIDEO_FORMAT_RGBX),
        Some(NativePixelFormat::Rgbx8)
    );
    assert_eq!(
        spa_video_format(SPA_VIDEO_FORMAT_RGBA),
        Some(NativePixelFormat::Rgba8)
    );
    assert_eq!(
        spa_video_format(SPA_VIDEO_FORMAT_XRGB),
        Some(NativePixelFormat::Xrgb8)
    );
    for code in [0, SPA_VIDEO_FORMAT_I420, u32::MAX] {
        assert_eq!(spa_video_format(code), None, "code {code}");
    }
    let distinct: HashSet<u32> = SPA_SUPPORTED_VIDEO_FORMATS.iter().copied().collect();
    assert_eq!(distinct.len(), 5);
    assert_eq!(
        SPA_SUPPORTED_VIDEO_FORMATS,
        [
            SPA_VIDEO_FORMAT_BGRX,
            SPA_VIDEO_FORMAT_BGRA,
            SPA_VIDEO_FORMAT_RGBX,
            SPA_VIDEO_FORMAT_RGBA,
            SPA_VIDEO_FORMAT_XRGB,
        ]
    );
}

#[test]
fn pipewire_frame_view_validates_chunk_layout() {
    let mapped: Vec<u8> = (0..4096u32)
        .map(|i| u8::try_from(i % 256).expect("fits"))
        .collect();
    let view = pipewire_frame_view(NativePixelFormat::Bgrx8, 8, 4, 0, 128, 32, &mapped)
        .expect("valid chunk");
    assert_eq!(view.format, NativePixelFormat::Bgrx8);
    assert_eq!((view.width, view.height), (8, 4));
    assert_eq!(view.stride, 32);
    assert_eq!(view.data.len(), 128);

    let view = pipewire_frame_view(NativePixelFormat::Bgrx8, 8, 4, 64, 128, 32, &mapped)
        .expect("offset chunk");
    assert_eq!(view.data, &mapped[64..192]);

    let failures: [(u32, u32, i32); 6] = [
        (0, 128, -32),
        (0, 128, 0),
        (0, 0, 32),
        (4000, 128, 32),
        (u32::MAX, u32::MAX, 32),
        (0, 100, 32),
    ];
    for (offset, size, stride) in failures {
        assert!(
            matches!(
                pipewire_frame_view(NativePixelFormat::Bgrx8, 8, 4, offset, size, stride, &mapped),
                Err(NativeCaptureError::Backend(_))
            ),
            "offset {offset} size {size} stride {stride}"
        );
    }
}

#[test]
fn sck_version_gate_requires_12_3() {
    for (major, minor) in [(12, 3), (13, 0), (14, 0), (15, 1)] {
        assert!(sck_supported(major, minor), "{major}.{minor}");
    }
    for (major, minor) in [(12, 2), (11, 7), (0, 0)] {
        assert!(!sck_supported(major, minor), "{major}.{minor}");
    }
}

#[test]
fn sck_frame_status_and_pixel_format_filters() {
    assert!(sck_frame_has_image(SCK_FRAME_STATUS_COMPLETE));
    for status in [
        SCK_FRAME_STATUS_IDLE,
        SCK_FRAME_STATUS_BLANK,
        SCK_FRAME_STATUS_SUSPENDED,
        SCK_FRAME_STATUS_STARTED,
        SCK_FRAME_STATUS_STOPPED,
        99,
        -1,
    ] {
        assert!(!sck_frame_has_image(status), "status {status}");
    }

    assert_eq!(
        sck_pixel_format(SCK_PIXEL_FORMAT_BGRA),
        Some(NativePixelFormat::Bgra8)
    );
    assert_eq!(sck_pixel_format(0), None);
    assert_eq!(sck_pixel_format(0x20), None);

    let data = [0u8; 48];
    let view = sck_frame_view(SCK_PIXEL_FORMAT_BGRA, 4, 2, 24, &data).expect("valid view");
    assert_eq!(view.format, NativePixelFormat::Bgra8);
    assert_eq!((view.width, view.height), (4, 2));
    assert_eq!(view.stride, 24);

    assert!(matches!(
        sck_frame_view(0, 4, 2, 24, &data),
        Err(NativeCaptureError::Backend(_))
    ));
    let too_wide = usize::try_from(u64::from(u32::MAX) + 1).unwrap_or(0);
    assert!(matches!(
        sck_frame_view(SCK_PIXEL_FORMAT_BGRA, too_wide, 2, 24, &data),
        Err(NativeCaptureError::Backend(_))
    ));
    assert!(matches!(
        sck_frame_view(SCK_PIXEL_FORMAT_BGRA, 4, 2, 24, &data[..39]),
        Err(NativeCaptureError::Backend(_))
    ));
}

#[test]
fn sck_stream_errors_map_to_native_errors() {
    let message = "stream said so";
    for code in [SCK_ERROR_USER_DECLINED, SCK_ERROR_MISSING_ENTITLEMENTS] {
        let error = sck_error(code, message);
        assert!(matches!(error, NativeCaptureError::PermissionDenied(_)), "{code}");
        assert!(error.to_string().contains(message));
    }
    for code in [SCK_ERROR_USER_STOPPED, SCK_ERROR_SYSTEM_STOPPED] {
        let error = sck_error(code, message);
        assert!(matches!(error, NativeCaptureError::TargetClosed(_)), "{code}");
        assert!(error.to_string().contains(message));
    }
    for code in [-3811i64, 0, 1] {
        let error = sck_error(code, message);
        assert!(matches!(error, NativeCaptureError::Backend(_)), "{code}");
        let text = error.to_string();
        assert!(text.contains(&code.to_string()), "{text:?}");
        assert!(text.contains(message), "{text:?}");
    }
}

// ---------------------------------------------------------------------------
// G. Compatibility
// ---------------------------------------------------------------------------

#[test]
fn existing_public_api_is_unchanged() {
    // Exhaustive match without a wildcard: adding a CaptureError variant breaks this.
    fn classify(error: &CaptureError) -> u8 {
        match error {
            CaptureError::FfmpegNotFound(_) => 0,
            CaptureError::Spawn { .. } => 1,
            CaptureError::FrameRead(_) => 2,
            CaptureError::InvalidConfig(_) => 3,
            CaptureError::Unavailable(_) => 4,
        }
    }
    assert_eq!(classify(&CaptureError::FfmpegNotFound(String::new())), 0);
    assert_eq!(classify(&CaptureError::FrameRead(String::new())), 2);
    assert_eq!(classify(&CaptureError::InvalidConfig(String::new())), 3);
    assert_eq!(classify(&CaptureError::Unavailable(String::new())), 4);

    let _list: fn() -> Vec<VideoCaptureTarget> = list_video_targets;
    let _new: fn(&str, FfmpegCaptureKind, u32, u32, u32) -> Result<FfmpegCaptureSource, CaptureError> =
        FfmpegCaptureSource::new;
    let _native_input: fn(
        &str,
        FfmpegCaptureKind,
        u32,
        u32,
        u32,
    ) -> Result<FfmpegCaptureSource, CaptureError> = FfmpegCaptureSource::native_input;

    let source: Box<dyn VideoSource> = Box::new(ColorBarsSource::new(160, 90));
    assert_eq!(source.dimensions(), (160, 90));
}

#[test]
fn list_video_targets_allows_wgc_windows_on_windows() {
    let targets = list_video_targets();
    let ids: Vec<&str> = targets.iter().take(3).map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["screen-0", "camera-0", "color-bars"]);
    for target in &targets {
        if cfg!(windows) && target.source_spec.starts_with("wgc:window:") {
            assert_eq!(target.kind, VideoTargetKind::Window);
            assert_eq!(target.id, target.source_spec);
            assert!(matches!(
                NativeCaptureTarget::parse(&target.source_spec),
                Ok(NativeCaptureTarget::WgcWindow { .. })
            ));
            continue;
        }
        assert!(
            !is_native_spec(&target.source_spec),
            "{} leaks a native spec",
            target.id
        );
    }
}
