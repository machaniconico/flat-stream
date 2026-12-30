//! v0.4.0 B2 engine wiring acceptance tests G52..G54.
//!
//! The native capture capability is reported additively next to the existing keys. The
//! per-cycle output status payload stays exactly as it was.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use flat_capture::{NativeCaptureBackend, NativeCaptureCapability};
use flat_studio::engine::StudioEngine;
use serde_json::Value;

const EXISTING_TOP_LEVEL_KEYS: [&str; 14] = [
    "availableEncoders",
    "encodersByCodec",
    "os",
    "whisperCliAvailable",
    "ffmpegAvailable",
    "ffprobeAvailable",
    "srtAvailable",
    "whipAvailable",
    "recordingAvailable",
    "streamingAvailable",
    "videoSources",
    "audioBuses",
    "capture",
    "renderer",
];

const CAPTURE_KEYS: [&str; 5] = ["screen", "media", "window", "camera", "audio"];

const NATIVE_CAPTURE_KEYS: [&str; 6] = [
    "backend",
    "available",
    "screen",
    "window",
    "permission",
    "reason",
];

fn keys_of(value: &Value) -> BTreeSet<String> {
    value
        .as_object()
        .expect("expected a JSON object")
        .keys()
        .cloned()
        .collect()
}

fn expected(keys: &[&str]) -> BTreeSet<String> {
    keys.iter().map(|key| (*key).to_string()).collect()
}

fn assert_honest(cap: &NativeCaptureCapability) {
    if cap.available {
        assert!(cap.backend.is_some(), "available needs a backend: {cap:?}");
        assert!(cap.reason.is_none(), "available must have no reason: {cap:?}");
        assert!(cap.screen || cap.window, "available needs a source: {cap:?}");
    } else {
        let reason = cap.reason.as_deref().unwrap_or("");
        assert!(!reason.is_empty(), "unavailable needs a reason: {cap:?}");
        assert!(!cap.screen && !cap.window, "unavailable has no sources: {cap:?}");
    }
}

#[test]
fn system_capabilities_reports_native_capture_additively() {
    let engine = StudioEngine::new();
    let value = serde_json::to_value(engine.get_system_capabilities()).expect("serializes");

    let mut top = expected(&EXISTING_TOP_LEVEL_KEYS);
    top.insert("nativeCapture".to_string());
    top.insert("nativeAudio".to_string());
    top.insert("backgroundRemoval".to_string());
    assert_eq!(top.len(), 17);
    top.insert("vstHostAvailable".to_string());
    assert_eq!(top.len(), 18);
    assert!(value["vstHostAvailable"].is_boolean());
    top.insert("gameCaptureAvailable".to_string());
    assert_eq!(top.len(), 19);
    assert!(value["gameCaptureAvailable"].is_boolean());
    assert_eq!(keys_of(&value), top);

    assert_eq!(keys_of(&value["capture"]), expected(&CAPTURE_KEYS));
    assert_eq!(
        keys_of(&value["nativeCapture"]),
        expected(&NATIVE_CAPTURE_KEYS)
    );
}

#[test]
fn native_capture_capability_method_is_consistent() {
    let engine = StudioEngine::new();
    let start = Instant::now();
    let cap = engine.native_capture_capability();
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert_honest(&cap);
    assert_eq!(cap.backend, NativeCaptureBackend::for_current_os());
}

#[test]
fn output_status_payload_is_unchanged() {
    let engine = StudioEngine::new();
    let value = serde_json::to_value(engine.get_output_stats()).expect("serializes");
    assert!(value.get("nativeCapture").is_none(), "{value}");
    assert_eq!(keys_of(&value["capture"]).len(), 5);
    assert_eq!(keys_of(&value["capture"]), expected(&CAPTURE_KEYS));
}
