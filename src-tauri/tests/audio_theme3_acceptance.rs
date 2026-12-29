use flat_core::{AudioSourceConfig, AudioSourceKind, BusRouting, DspPreset};
use flat_studio::engine::StudioEngine;
use serde_json::Value;

const TONE: &str = "theme3-tone";
const CORRECTION_KEYS: [&str; 4] = ["sync_offset_ms", "eq_low_db", "eq_mid_db", "eq_high_db"];

fn engine_with_delayed_tone() -> (StudioEngine, AudioSourceConfig) {
    let engine = StudioEngine::new();
    let initial = engine.get_project();
    assert_eq!(initial.output.audio_sample_rate, 48_000);
    for source in initial.audio_sources {
        engine.remove_audio_source(&source.id).unwrap();
    }
    let source = engine
        .add_audio_source(AudioSourceConfig {
            kind: AudioSourceKind::Virtual,
            dsp_preset: DspPreset::Off,
            limiter_enabled: false,
            sync_offset_ms: 60,
            buses: BusRouting::all(),
            ..AudioSourceConfig::new(TONE, "Theme 3 Test Tone")
        })
        .unwrap();
    (engine, source)
}

fn poll_tone(engine: &StudioEngine) -> f32 {
    let meters = engine.poll_audio_meters().unwrap();
    assert_eq!(meters.sources.len(), 1);
    let rms_db = meters.sources[TONE].rms_db;
    assert!(rms_db.is_finite());
    rms_db
}

fn assert_cold_start(engine: &StudioEngine) {
    for poll in 1..=3 {
        let level = poll_tone(engine);
        assert!(
            level <= -119.0,
            "20 ms meter poll {poll}: expected silence, got {level} dB"
        );
    }
    let level = poll_tone(engine);
    assert!(
        level > -20.0,
        "20 ms meter poll 4: expected delayed tone, got {level} dB"
    );
}

#[test]
fn virtual_tone_respects_60ms_delay_across_20ms_meter_polls() {
    let (engine, _) = engine_with_delayed_tone();
    assert_cold_start(&engine);
}

#[test]
fn live_eq_update_changes_measured_level_preserves_stream_and_round_trips_json() {
    let (engine, mut source) = engine_with_delayed_tone();
    for _ in 0..4 {
        poll_tone(&engine);
    }
    let measured_level = || {
        let mut sum = 0.0;
        for poll in 1..=8 {
            let measured = poll_tone(&engine);
            assert!(
                measured > -20.0,
                "active 220 Hz tone dropped out on poll {poll}: {measured} dB"
            );
            sum += measured;
        }
        sum / 8.0
    };
    let flat = measured_level();
    source.eq_low_db = 12.0;
    source = engine.update_audio_source(source).unwrap();
    let boosted = measured_level();
    source.eq_low_db = -12.0;
    source = engine.update_audio_source(source).unwrap();
    let cut = measured_level();
    assert!(
        boosted > flat && flat > cut,
        "expected boost > flat > cut, got {boosted}, {flat}, {cut} dB"
    );

    // Rebind the virtual capture device without introducing host audio hardware.
    source.eq_low_db = 0.0;
    source.device_spec = Some("theme3-virtual-rebind".into());
    source = engine.update_audio_source(source).unwrap();
    assert_cold_start(&engine);

    // Verify both update entry points when mute and unmute happen between polls.
    assert!(engine.set_audio_source_muted(TONE, Some(true)).unwrap());
    assert!(!engine.set_audio_source_muted(TONE, Some(false)).unwrap());
    assert_cold_start(&engine);

    source.muted = true;
    source = engine.update_audio_source(source).unwrap();
    source.muted = false;
    source = engine.update_audio_source(source).unwrap();
    assert_cold_start(&engine);

    source.eq_low_db = -12.0;
    source.eq_mid_db = 0.02;
    source.eq_high_db = 4.0;
    source = engine.update_audio_source(source).unwrap();
    let json = engine.export_project_json().unwrap();
    let restored = engine.import_project_json(&json).unwrap();
    assert_eq!(restored.audio_sources, [source.clone()]);
    assert_eq!(restored.audio_sources[0].sync_offset_ms, 60);
    assert_eq!(
        [
            restored.audio_sources[0].eq_low_db,
            restored.audio_sources[0].eq_mid_db,
            restored.audio_sources[0].eq_high_db
        ],
        [-12.0, 0.02, 4.0]
    );

    source.sync_offset_ms = 0;
    source.eq_low_db = 0.0;
    source.eq_mid_db = -0.0;
    source.eq_high_db = 0.0;
    let zeroed = engine.update_audio_source(source).unwrap();
    let sparse = engine.export_project_json().unwrap();
    let saved: Value = serde_json::from_str(&sparse).unwrap();
    for key in CORRECTION_KEYS {
        assert!(
            saved["audio_sources"][0].get(key).is_none(),
            "{key} must be omitted"
        );
    }
    assert_eq!(
        engine.import_project_json(&sparse).unwrap().audio_sources,
        [zeroed]
    );
}
