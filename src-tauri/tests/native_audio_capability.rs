//! v0.4.0 B3 engine wiring acceptance tests G26..G28.
//!
//! The native audio capability is reported additively next to the existing keys. The
//! per-cycle output status payload stays exactly as it was.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use flat_audio::{NativeAudioBackend, NativeAudioCapability};
use flat_studio::engine::StudioEngine;
use serde_json::Value;

const EXISTING_TOP_LEVEL_KEYS: [&str; 15] = [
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
    "nativeCapture",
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

const NATIVE_AUDIO_KEYS: [&str; 6] = [
    "backend",
    "available",
    "perApp",
    "exclude",
    "system",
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

fn assert_honest(cap: &NativeAudioCapability) {
    if cap.available {
        assert!(cap.backend.is_some(), "available needs a backend: {cap:?}");
        assert!(cap.reason.is_none(), "available must have no reason: {cap:?}");
        assert!(
            cap.per_app || cap.exclude || cap.system,
            "available needs a capability flag: {cap:?}"
        );
    } else {
        let reason = cap.reason.as_deref().unwrap_or("");
        assert!(!reason.is_empty(), "unavailable needs a reason: {cap:?}");
        assert!(
            !cap.per_app && !cap.exclude && !cap.system,
            "unavailable has no capabilities: {cap:?}"
        );
    }
}

#[test]
fn system_capabilities_reports_native_audio_additively() {
    let engine = StudioEngine::new();
    let value = serde_json::to_value(engine.get_system_capabilities()).expect("serializes");

    let mut top = expected(&EXISTING_TOP_LEVEL_KEYS);
    assert_eq!(top.len(), 15);
    top.insert("nativeAudio".to_string());
    assert_eq!(top.len(), 16);
    top.insert("backgroundRemoval".to_string());
    assert_eq!(top.len(), 17);
    top.insert("vstHostAvailable".to_string());
    assert_eq!(top.len(), 18);
    assert!(value["vstHostAvailable"].is_boolean());
    top.insert("gameCaptureAvailable".to_string());
    assert_eq!(top.len(), 19);
    assert!(value["gameCaptureAvailable"].is_boolean());
    assert_eq!(keys_of(&value), top);

    assert_eq!(keys_of(&value["nativeAudio"]), expected(&NATIVE_AUDIO_KEYS));
    assert_eq!(keys_of(&value["nativeAudio"]).len(), 6);
    assert_eq!(
        keys_of(&value["nativeCapture"]),
        expected(&NATIVE_CAPTURE_KEYS)
    );
    assert_eq!(keys_of(&value["nativeCapture"]).len(), 6);
    assert_eq!(keys_of(&value["capture"]), expected(&CAPTURE_KEYS));
    assert_eq!(keys_of(&value["capture"]).len(), 5);
}

#[test]
fn native_audio_capability_method_is_consistent() {
    let engine = StudioEngine::new();
    let start = Instant::now();
    let cap = engine.native_audio_capability();
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert_honest(&cap);
    assert_eq!(cap.backend, NativeAudioBackend::for_current_os());

    let value = serde_json::to_value(&cap).expect("serializes");
    let backend = &value["backend"];
    assert!(
        backend.is_null() || backend == "wasapiProcessLoopback" || backend == "pipeWire",
        "unexpected backend JSON: {backend}"
    );

    let round_trip: NativeAudioCapability =
        serde_json::from_value(value).expect("deserializes back");
    assert_eq!(round_trip, cap);
}

#[test]
fn output_status_payload_has_no_native_audio() {
    let engine = StudioEngine::new();
    let value = serde_json::to_value(engine.get_output_stats()).expect("serializes");
    assert!(value.get("nativeAudio").is_none(), "{value}");
    assert_eq!(keys_of(&value["capture"]).len(), 5);
    assert_eq!(keys_of(&value["capture"]), expected(&CAPTURE_KEYS));
}
