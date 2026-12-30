use flat_core::*;
use serde_json::json;

#[test]
fn transition_and_codec_json() {
    assert_eq!(
        serde_json::from_value::<MagicMoveTransition>(json!({})).unwrap(),
        MagicMoveTransition::default()
    );
    assert!(serde_json::from_value::<MagicMoveTransition>(json!({"kind":"unknown"})).is_err());
    for kind in [
        "magic_move",
        "cut",
        "fade",
        "swipe_left",
        "swipe_right",
        "swipe_up",
        "swipe_down",
        "slide_left",
        "slide_right",
        "slide_up",
        "slide_down",
        "zoom_in",
        "zoom_out",
        "cross_zoom",
        "iris_open",
        "iris_close",
        "diamond_wipe",
        "clock_wipe",
        "barn_door_open",
        "barn_door_close",
        "diagonal_wipe",
        "blinds_horizontal",
        "blinds_vertical",
        "pixelate",
        "flash",
        "glitch",
        "fade_to_color",
    ] {
        let timing: MagicMoveTransition =
            serde_json::from_value(json!({"kind":kind,"fade_color":[1,2,255]})).unwrap();
        let encoded = serde_json::to_value(&timing).unwrap();
        assert_eq!(
            encoded
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("magic_move"),
            kind
        );
        assert_eq!(encoded["fade_color"], json!([1, 2, 255]));
        assert_eq!(
            serde_json::from_value::<MagicMoveTransition>(encoded).unwrap(),
            timing
        );
    }
    for video in ["h264", "h265", "av1", "vp9"] {
        for audio in ["aac", "opus", "flac", "alac", "pcm"] {
            let config: OutputConfig =
                serde_json::from_value(json!({"video_codec":video,"audio_codec":audio})).unwrap();
            let encoded = serde_json::to_value(&config).unwrap();
            assert_eq!(encoded["video_codec"].as_str().unwrap_or("h264"), video);
            assert_eq!(encoded["audio_codec"].as_str().unwrap_or("aac"), audio);
            assert_eq!(
                serde_json::from_value::<OutputConfig>(encoded).unwrap(),
                config
            );
        }
    }
}

#[test]
fn fixture_presets_omit_new_defaults() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../src/test/fixtures/rust-core.json")).unwrap();
    for preset in PresetKind::all() {
        let original = &fixture["presets"][preset.as_str()];
        let project: Project = serde_json::from_value(original.clone()).unwrap();
        assert_eq!(serde_json::to_value(project).unwrap(), *original);
    }
}
