//! F2 (S7) 受け入れテスト: `flat_capture::texture_share`(AC-40〜AC-53)。
//!
//! SPEC が名前を固定していないため、このテストが定める API:
//! `MemoryTextureHub::{new, add_sender(name, w, h), remove_sender(name),
//! push_frame(name, &RawFrameView), set_available(bool), fail_next_open(TextureShareError),
//! publisher_count()}` と `TextureShareNativeBackend::new(Arc<dyn TextureShareBackend>, lost_timeout)`。

use std::sync::Arc;
use std::time::{Duration, Instant};

use flat_capture::texture_share::*;
use flat_capture::*;

const WAIT: Duration = Duration::from_secs(5);

fn hub() -> MemoryTextureHub {
    MemoryTextureHub::new()
}

fn parse(spec: &str) -> Result<NativeCaptureTarget, NativeCaptureError> {
    NativeCaptureTarget::parse(spec)
}

fn config(sender: &str) -> NativeCaptureConfig {
    let target = parse(&format!("spout:{sender}")).expect("spout spec must parse");
    let mut config = NativeCaptureConfig::new(target, 8, 8, 30);
    config.start_timeout = Duration::from_secs(2);
    config.max_consecutive_failures = 1000;
    config
}

fn fallback() -> Option<FallbackFactory> {
    Some(Box::new(|| {
        Ok(Box::new(ColorBarsSource::new(8, 8)) as Box<dyn VideoSource + Send>)
    }))
}

fn open(hub: &MemoryTextureHub, lost: Duration, sender: &str) -> HybridCaptureSource {
    let backend = TextureShareNativeBackend::new(Arc::new(hub.clone()), lost);
    HybridCaptureSource::new(Box::new(backend), config(sender), fallback()).expect("source opens")
}

/// BGRA の単色フレームを投入する。`rgb` は期待する RGB、アルファは 0 にして破棄を確認する
fn push(hub: &MemoryTextureHub, name: &str, w: u32, h: u32, rgb: [u8; 3]) {
    let data: Vec<u8> = [rgb[2], rgb[1], rgb[0], 0].repeat((w * h) as usize);
    hub.push_frame(
        name,
        &RawFrameView {
            format: NativePixelFormat::Bgra8,
            width: w,
            height: h,
            stride: w as usize * 4,
            data: &data,
        },
    );
}

/// 条件を満たすフレームが届くまで、投入と取得を繰り返す
fn wait_for(
    source: &mut HybridCaptureSource,
    mut feed: impl FnMut(),
    accept: impl Fn(&Frame) -> bool,
) -> Frame {
    let deadline = Instant::now() + WAIT;
    loop {
        feed();
        std::thread::sleep(Duration::from_millis(5));
        if let Ok(frame) = source.capture_frame() {
            if accept(&frame) {
                return frame;
            }
        }
        assert!(Instant::now() < deadline, "frame did not arrive");
    }
}

fn solid(rgb: [u8; 3]) -> impl Fn(&Frame) -> bool {
    move |frame| {
        (frame.width, frame.height) == (8, 8)
            && frame.data.chunks(4).all(|p| p == [rgb[0], rgb[1], rgb[2], 255])
    }
}

#[test]
fn spout_and_syphon_specs_round_trip() {
    for spec in ["spout:VTube Studio", "syphon:配信 出力", "spout:a:b"] {
        assert_eq!(parse(spec).unwrap().to_spec(), spec);
    }
    assert!(matches!(
        parse("spout:a:b").unwrap(),
        NativeCaptureTarget::Spout { sender } if sender == "a:b"
    ));
    assert!(matches!(
        parse("syphon:配信 出力").unwrap(),
        NativeCaptureTarget::Syphon { sender } if sender == "配信 出力"
    ));
}

#[test]
fn texture_sender_names_reject_unsafe_input() {
    let too_many_chars = "a".repeat(129);
    let too_many_bytes = "あ".repeat(85) + "a"; // 256 バイト
    assert_eq!(too_many_bytes.len(), 256);
    let rejected = [
        "", " a", "a ", "a\nb", "a\0b", "a\\b", "a\u{202E}b", "a\u{200B}b", "a\u{00AD}b",
        "a\u{2060}b", "a\u{FEFF}b", "a\u{E0001}b", &too_many_chars, &too_many_bytes,
    ];
    for name in rejected {
        assert!(
            matches!(validate_texture_sender_name(name), Err(TextureShareError::InvalidName(_))),
            "{name:?}"
        );
    }
    let max_chars = "a".repeat(128);
    let max_bytes = "あ".repeat(85); // 255 バイト
    for name in ["VTube Studio", "配信 出力", "a:b (1).x", &max_chars, &max_bytes] {
        assert!(validate_texture_sender_name(name).is_ok(), "{name:?}");
    }
}

#[test]
fn texture_specs_are_native_specs_with_screen_kind() {
    for (spec, name) in [("spout:x", "spout"), ("syphon:x", "syphon")] {
        assert!(is_native_spec(spec));
        let target = parse(spec).unwrap();
        assert!(matches!(target.kind(), VideoTargetKind::Screen));
        assert_eq!(target.backend().as_str(), name);
    }
}

#[test]
fn malformed_texture_specs_are_invalid_targets() {
    assert!(parse("spout:x").is_ok());
    for spec in ["spout:", "Spout:x", "spout: x", "spout:x\n"] {
        assert!(
            matches!(parse(spec), Err(NativeCaptureError::InvalidTarget(_))),
            "{spec:?}"
        );
    }
}

#[test]
fn existing_native_specs_parse_unchanged() {
    // 新しい spec が解釈できる状態でも、既存の書式は変わらない
    assert!(parse("spout:x").is_ok());
    for spec in [
        "portal:screen",
        "wgc:display:primary",
        "wgc:window:0x1a",
        "sck:display:1",
        "sck:window:5",
    ] {
        assert_eq!(parse(spec).unwrap().to_spec(), spec);
    }
}

#[test]
fn sender_listing_is_validated_sorted_deduped_and_capped() {
    let hub = hub();
    for name in ["beta", "alpha", "alpha", "bad\\name", " padded", "mine"] {
        hub.add_sender(name, 8, 8);
    }
    let targets = texture_share_targets(&hub, Some("mine"));
    let names: Vec<_> = targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Spout: alpha", "Spout: beta"]);
    assert_eq!(targets[0].id, "spout:alpha");
    assert_eq!(targets[0].source_spec, "spout:alpha");
    assert!(matches!(targets[0].kind, VideoTargetKind::Screen));

    for i in 0..80 {
        hub.add_sender(&format!("sender-{i:03}"), 8, 8);
    }
    let targets = texture_share_targets(&hub, None);
    assert_eq!(targets.len(), 64);
    let ids: Vec<_> = targets.iter().map(|t| t.id.clone()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(ids, sorted);
}

#[test]
fn receiver_delivers_frames_through_hybrid_capture_source() {
    let hub = hub();
    hub.add_sender("cam", 16, 16);
    let mut source = open(&hub, WAIT, "cam");
    let frame = wait_for(&mut source, || push(&hub, "cam", 16, 16, [10, 120, 230]), solid([10, 120, 230]));
    assert_eq!(frame.data.len(), 8 * 8 * 4);
    assert_eq!(source.state(), HybridState::Native);
}

#[test]
fn invalid_frames_are_dropped_before_conversion() {
    let hub = hub();
    hub.add_sender("cam", 8, 8);
    let mut source = open(&hub, WAIT, "cam");
    wait_for(&mut source, || push(&hub, "cam", 8, 8, [1, 2, 3]), solid([1, 2, 3]));

    let data = [200u8; 8 * 8 * 4];
    let bad = [
        (NativePixelFormat::Bgra8, 8, 8, 31usize, &data[..]),
        (NativePixelFormat::Bgra8, 8, 8, 32, &data[..100]),
        (NativePixelFormat::Bgra8, 0, 8, 32, &data[..]),
        (NativePixelFormat::Bgra8, 8, 0, 32, &data[..]),
        (NativePixelFormat::Bgra8, 7681, 4320, 7681 * 4, &data[..]),
        (NativePixelFormat::Xrgb8, 8, 8, 32, &data[..]),
    ];
    for (format, width, height, stride, data) in bad {
        for _ in 0..3 {
            hub.push_frame("cam", &RawFrameView { format, width, height, stride, data });
            std::thread::sleep(Duration::from_millis(5));
            // 不正フレームの内容は一度も出力されない
            assert!(solid([1, 2, 3])(&source.capture_frame().unwrap()));
        }
    }
    assert_eq!(source.stats().rejected_frames, 0, "submit の前に破棄する");
    wait_for(&mut source, || push(&hub, "cam", 8, 8, [4, 5, 6]), solid([4, 5, 6]));
}

#[test]
fn missing_sender_fails_fast_and_falls_back() {
    let hub = hub();
    let started = Instant::now();
    let mut source = open(&hub, WAIT, "nobody");
    let frame = source.capture_frame().expect("fallback frame");
    assert!(started.elapsed() < Duration::from_millis(1500), "即失敗する");
    assert_eq!((frame.width, frame.height), (8, 8));
    assert_eq!(source.state(), HybridState::Fallback);
    let reason = source.stats().fallback_reason.expect("reason recorded");
    assert!(reason.contains("target is invalid"), "{reason}");
}

#[test]
fn sender_loss_times_out_and_recovers_before_timeout() {
    let hub = hub();
    hub.add_sender("cam", 8, 8);
    let mut source = open(&hub, Duration::from_millis(600), "cam");
    wait_for(&mut source, || push(&hub, "cam", 8, 8, [1, 2, 3]), solid([1, 2, 3]));

    hub.remove_sender("cam");
    std::thread::sleep(Duration::from_millis(100));
    assert!(source.capture_frame().is_ok());
    assert_eq!(source.state(), HybridState::Native);
    hub.add_sender("cam", 8, 8);
    wait_for(&mut source, || push(&hub, "cam", 8, 8, [4, 5, 6]), solid([4, 5, 6]));

    hub.remove_sender("cam");
    let deadline = Instant::now() + WAIT;
    while source.state() != HybridState::Fallback {
        let _ = source.capture_frame();
        std::thread::sleep(Duration::from_millis(20));
        assert!(Instant::now() < deadline, "TargetClosed にならない");
    }
    let reason = source.stats().fallback_reason.expect("reason recorded");
    assert!(reason.contains("target closed"), "{reason}");
}

#[test]
fn sender_resize_is_accepted_mid_stream() {
    let hub = hub();
    hub.add_sender("cam", 8, 8);
    let mut source = open(&hub, WAIT, "cam");
    wait_for(&mut source, || push(&hub, "cam", 8, 8, [1, 2, 3]), solid([1, 2, 3]));
    wait_for(&mut source, || push(&hub, "cam", 32, 32, [4, 5, 6]), solid([4, 5, 6]));
    wait_for(&mut source, || push(&hub, "cam", 4, 4, [7, 8, 9]), solid([7, 8, 9]));
    assert_eq!(source.state(), HybridState::Native);
}

#[test]
fn receiver_stops_within_bound_and_submits_nothing_after_stop() {
    let hub = hub();
    hub.add_sender("cam", 8, 8);
    let mut source = open(&hub, WAIT, "cam");
    wait_for(&mut source, || push(&hub, "cam", 8, 8, [1, 2, 3]), solid([1, 2, 3]));
    let started = Instant::now();
    source.stop_handle().stop();
    let after_stop = source.stats().native_frames;
    push(&hub, "cam", 8, 8, [4, 5, 6]);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(source.stats().native_frames, after_stop);
    if let Ok(frame) = source.capture_frame() {
        assert!(!solid([4, 5, 6])(&frame));
    }
    drop(source);
    assert!(started.elapsed() < NATIVE_STOP_TIMEOUT + Duration::from_millis(100));
}

#[test]
fn unavailable_backend_reports_unsupported_capability() {
    let none = texture_share_capability_with(None);
    assert!(none.backend.is_none());
    assert!(!none.input_available && !none.output_available);
    assert_eq!(none.default_name, "Flat Stream");
    assert!(none.setup_hint.is_some_and(|hint| !hint.is_empty()));

    let hub = hub();
    let ready = texture_share_capability_with(Some(&hub));
    assert!(ready.input_available && ready.output_available);
    hub.set_available(false);
    let down = texture_share_capability_with(Some(&hub));
    assert!(!down.input_available && !down.output_available);
}

#[test]
fn layout_parsers_never_panic_on_hostile_bytes() {
    let mut names = vec![0u8; 256 * 4];
    names[..5].copy_from_slice(b"ok\0\0\0");
    let inputs: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0],
        vec![0xFF; 3],
        vec![0xFF; 279],
        vec![0xFF; 4096],
        vec![b'a'; 4096],
        vec![0x80; 512],
        names[..7].to_vec(),
        names,
    ];
    for bytes in &inputs {
        for name in spout::parse_sender_names(bytes) {
            assert!(validate_texture_sender_name(&name).is_ok(), "{name:?}");
        }
        if let Ok(info) = spout::parse_texture_info(bytes) {
            assert!(flat_core::canvas_size_supported(info.width, info.height));
        }
    }
    for (app, name) in [("", ""), ("a\0", "b\n"), ("App", "Server")] {
        if let Some(label) = syphon::server_label(app, name) {
            assert!(validate_texture_sender_name(&label).is_ok(), "{label:?}");
        }
    }
}
