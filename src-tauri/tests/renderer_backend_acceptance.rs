//! v0.4.0 B1 acceptance tests for the engine wiring (locked from the S6 SPEC, G31..G33).

use std::collections::BTreeSet;

use flat_render::BackendPreference;
use flat_studio::engine::StudioEngine;

#[test]
fn default_engine_reports_software_renderer() {
    let status = StudioEngine::new().renderer_info();
    assert_eq!(status.backend, "software");
    assert_eq!(status.adapter_name, None);
    assert_eq!(status.fallback_reason.as_deref(), Some("forced"));
    assert_eq!(status.gpu_error_count, 0);
}

#[test]
fn system_capabilities_exposes_renderer_without_breaking_keys() {
    let engine = StudioEngine::new();
    let value = serde_json::to_value(engine.get_system_capabilities()).expect("serialize");

    for key in [
        "availableEncoders",
        "encodersByCodec",
        "os",
        "whisperCliAvailable",
        "ffmpegAvailable",
        "ffprobeAvailable",
        "recordingAvailable",
        "streamingAvailable",
        "videoSources",
        "audioBuses",
        "capture",
    ] {
        assert!(value.get(key).is_some(), "existing key {key} must be kept");
    }

    assert_eq!(value["renderer"]["backend"], "software");
    let renderer = value["renderer"].as_object().expect("renderer is an object");
    let keys: BTreeSet<&str> = renderer.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "preference",
            "backend",
            "adapterName",
            "adapterBackend",
            "deviceType",
            "fallbackReason",
            "gpuErrorCount",
        ])
    );
}

#[test]
fn select_renderer_backend_is_safe_on_any_machine() {
    let engine = StudioEngine::new();

    let status = engine.select_renderer_backend(BackendPreference::Auto);
    assert!(
        status.backend == "wgpu" || status.backend == "software",
        "unexpected backend {:?}",
        status.backend
    );
    assert_eq!(status, engine.renderer_info());
    assert_eq!(status.backend == "wgpu", status.adapter_name.is_some());

    let forced = engine.select_renderer_backend(BackendPreference::ForceSoftware);
    assert_eq!(forced.backend, "software");
}

#[test]
fn startup_preference_survives_backend_selection_and_serialization() {
    let engine = StudioEngine::new();
    for (env, expected) in [
        (None, "auto"),
        (Some("WGPU"), "gpu"),
        (Some("gpu"), "gpu"),
        (Some("software"), "software"),
    ] {
        engine.select_renderer_backend(BackendPreference::from_env_value(env));
        let status = engine.renderer_info();
        assert_eq!(status.preference, expected);
        assert_eq!(serde_json::to_value(status).unwrap()["preference"], expected);
    }
}
