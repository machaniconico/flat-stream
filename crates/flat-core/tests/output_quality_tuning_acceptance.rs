use flat_core::{
    AudioCodec, ColorMetadataMode, H264Profile, NvencMultipass, OutputConfig, Project,
    RecordFormat, RecordingEncoderConfig, VideoCodec, VideoEncoderKind,
};
use serde_json::{json, Value};

const QUALITY_KEYS: [&str; 9] = [
    "h264_profile",
    "b_frames",
    "nvenc_multipass",
    "nvenc_lookahead",
    "nvenc_spatial_aq",
    "nvenc_temporal_aq",
    "color_metadata",
    "output_width",
    "output_height",
];

fn saved_output(project: &Project) -> Value {
    serde_json::from_str::<Value>(&project.to_json().unwrap()).unwrap()["output"].clone()
}

fn assert_sparse(profile: &Value) {
    for key in QUALITY_KEYS {
        assert!(profile.get(key).is_none(), "unexpected {key} in {profile}");
    }
}

fn load(output: Value) -> Project {
    Project::from_json(&json!({ "output": output }).to_string()).unwrap()
}

#[test]
fn quality_json_legacy_and_explicit_defaults_are_sparse() {
    let explicit_defaults = json!({
        "h264_profile": null, "b_frames": null, "nvenc_multipass": null,
        "nvenc_lookahead": null, "nvenc_spatial_aq": false, "nvenc_temporal_aq": false,
        "color_metadata": "auto", "output_width": null, "output_height": null
    });
    for nested in [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(explicit_defaults.clone()),
    ] {
        for mut output in [json!({}), explicit_defaults.clone()] {
            output["video_bitrate_kbps"] = json!(4500);
            output["record_path"] = json!("legacy recording.mp4");
            if let Some(value) = &nested {
                output["recording_encoder"] = value.clone();
            }
            let project = load(output);
            assert_eq!(project.output.video_bitrate_kbps, 4500);
            assert_eq!(project.output.record_path, "legacy recording.mp4");
            let defaults = RecordingEncoderConfig::default();
            let streaming = RecordingEncoderConfig::from(&project.output);
            assert_eq!(streaming.color_metadata, ColorMetadataMode::Auto);
            assert_eq!(streaming.h264_profile, None);
            assert_eq!(streaming.b_frames, None);
            assert_eq!(streaming.nvenc_multipass, None);
            assert_eq!(streaming.nvenc_lookahead, None);
            assert!(!streaming.nvenc_spatial_aq && !streaming.nvenc_temporal_aq);
            assert_eq!(
                (streaming.output_width, streaming.output_height),
                (None, None)
            );
            let saved = saved_output(&project);
            assert_sparse(&saved);
            if nested.as_ref().is_some_and(Value::is_object) {
                assert_eq!(project.output.recording_encoder, Some(defaults));
                assert_eq!(saved["recording_encoder"], json!({}));
            } else {
                assert_eq!(project.output.recording_encoder, None);
                assert!(saved.get("recording_encoder").is_none());
            }
        }
    }
    assert_sparse(&serde_json::to_value(OutputConfig::default()).unwrap());
    assert_sparse(&serde_json::to_value(RecordingEncoderConfig::default()).unwrap());

    let zeros = json!({ "b_frames": 0, "nvenc_lookahead": 0, "nvenc_multipass": "disabled" });
    let mut output = zeros.clone();
    output["recording_encoder"] = zeros.clone();
    let project = load(output);
    for profile in [
        RecordingEncoderConfig::from(&project.output),
        project.output.recording_encoder.clone().unwrap(),
    ] {
        assert_eq!(profile.b_frames, Some(0));
        assert_eq!(profile.nvenc_lookahead, Some(0));
        assert_eq!(profile.nvenc_multipass, Some(NvencMultipass::Disabled));
    }
    let saved = saved_output(&project);
    assert_eq!(saved["recording_encoder"], zeros);
    for (key, value) in zeros.as_object().unwrap() {
        assert_eq!(&saved[key], value);
    }
}

fn profile_json(nested: bool, members: &str) -> String {
    if nested {
        format!(r#"{{"output":{{"recording_encoder":{{{members}}}}}}}"#)
    } else {
        format!(r#"{{"output":{{{members}}}}}"#)
    }
}

fn normalized_profile(nested: bool, members: &str) -> Value {
    let project = Project::from_json(&profile_json(nested, members)).unwrap();
    let mut sanitized = project.output.clone();
    sanitized.sanitize();
    assert_eq!(sanitized, project.output, "{members}");
    assert_eq!(
        Project::from_json(&project.to_json().unwrap())
            .unwrap()
            .output,
        project.output,
        "{members}"
    );
    let saved = saved_output(&project);
    if nested {
        saved["recording_encoder"].clone()
    } else {
        saved
    }
}

#[test]
fn quality_json_checks_types_before_clamping_and_normalizes_pairs() {
    for nested in [false, true] {
        let rejects = |field: &str, raw: &str| {
            let json = profile_json(nested, &format!(r#""{field}":{raw}"#));
            assert!(Project::from_json(&json).is_err(), "{json}");
        };
        for (field, largest, overflow, cap) in [
            ("b_frames", "255", "256", 3),
            ("nvenc_lookahead", "255", "256", 32),
            ("output_width", "4294967295", "4294967296", 7680),
            ("output_height", "4294967295", "4294967296", 7680),
        ] {
            for invalid in ["-1", "2.5", r#""2""#, "true", "{}", "[]", overflow] {
                rejects(field, invalid);
            }
            let partner = match field {
                "output_width" => r#","output_height":1080"#,
                "output_height" => r#","output_width":1080"#,
                _ => "",
            };
            for (raw, expected) in [
                ("2.0", 2),
                ("2e0", 2),
                ("-0", if partner.is_empty() { 0 } else { 2 }),
                (largest, cap),
            ] {
                let saved = normalized_profile(nested, &format!(r#""{field}":{raw}{partner}"#));
                assert_eq!(saved[field], expected, "{field}: {raw}");
            }
        }

        for (field, values) in [
            (
                "h264_profile",
                [r#""High""#, r#""unknown""#, r#""constrained_baseline""#],
            ),
            ("nvenc_multipass", [r#""Qres""#, r#""unknown""#, "1"]),
            ("color_metadata", [r#""BT709""#, r#""unknown""#, "null"]),
            ("nvenc_spatial_aq", ["1", r#""true""#, "null"]),
            ("nvenc_temporal_aq", ["0", r#""false""#, "null"]),
        ] {
            for raw in values {
                rejects(field, raw);
            }
        }

        for members in [
            r#""output_width":1920"#,
            r#""output_height":1080"#,
            r#""output_width":1920,"output_height":null"#,
            r#""output_width":null,"output_height":1080"#,
        ] {
            let saved = normalized_profile(nested, members);
            assert!(saved.get("output_width").is_none() && saved.get("output_height").is_none());
        }
        for members in [
            r#""output_width":1920,"output_height":"1080""#,
            r#""output_width":"1920","output_height":null"#,
            r#""output_width":null,"output_height":4294967296"#,
        ] {
            let raw = profile_json(nested, members);
            assert!(Project::from_json(&raw).is_err(), "{raw}");
        }
        for ((w, h), (expected_w, expected_h)) in [
            ((1921, 1081), (1920, 1080)),
            ((0, 1), (2, 2)),
            ((8001, 6001), (7680, 4320)),
            ((4321, 7681), (4320, 7680)),
            ((6000, 6000), (6000, 4320)),
        ] {
            let saved = normalized_profile(
                nested,
                &format!(r#""output_width":{w},"output_height":{h}"#),
            );
            assert_eq!(
                (&saved["output_width"], &saved["output_height"]),
                (&json!(expected_w), &json!(expected_h))
            );
        }
    }

    let mut project = load(json!({
        "width": 1920, "height": 1080, "output_width": 1920, "output_height": 1080,
        "recording_encoder": { "output_width": 1920, "output_height": 1080 }
    }));
    project = Project::from_json(&project.to_json().unwrap()).unwrap();
    project.output.width = 3840;
    project.output.height = 2160;
    project.output.sanitize();
    let saved = saved_output(&project);
    for profile in [&saved, &saved["recording_encoder"]] {
        assert_eq!(profile["output_width"], 1920);
        assert_eq!(profile["output_height"], 1080);
    }
}

#[test]
fn effective_recording_copies_all_quality_fields_with_whole_profile_inheritance() {
    let stream = OutputConfig {
        width: 3840,
        height: 2160,
        fps: 30,
        audio_sample_rate: 44100,
        audio_channels: 1,
        record_audio_tracks: 0x21,
        record_path: "quality recording.mp4".into(),
        record_format: RecordFormat::Mp4,
        encoder: VideoEncoderKind::Nvenc,
        video_codec: VideoCodec::H264,
        audio_codec: AudioCodec::Aac,
        h264_profile: Some(H264Profile::High),
        b_frames: Some(3),
        nvenc_multipass: Some(NvencMultipass::Fullres),
        nvenc_lookahead: Some(24),
        nvenc_spatial_aq: true,
        nvenc_temporal_aq: true,
        color_metadata: ColorMetadataMode::Bt709,
        output_width: Some(1920),
        output_height: Some(1080),
        ..Default::default()
    };
    let raw = serde_json::to_value(&stream).unwrap();
    for nested in [None, Some(Value::Null)] {
        let mut wire = raw.clone();
        if let Some(value) = nested {
            wire["recording_encoder"] = value;
        }
        let project = load(wire);
        assert_eq!(project.output, stream);
        assert_eq!(project.output.effective_recording_config(), stream);
    }

    let mut wire = raw.clone();
    wire["recording_encoder"] = json!({});
    let resolved = load(wire).output.effective_recording_config();
    let defaults = OutputConfig {
        h264_profile: None,
        b_frames: None,
        nvenc_multipass: None,
        nvenc_lookahead: None,
        nvenc_spatial_aq: false,
        nvenc_temporal_aq: false,
        color_metadata: ColorMetadataMode::Auto,
        output_width: None,
        output_height: None,
        encoder: VideoEncoderKind::Auto,
        ..stream.clone()
    };
    assert_eq!(resolved, defaults);

    let mut wire = raw;
    wire["recording_encoder"] = json!({
        "encoder": "nvenc", "h264_profile": "baseline", "b_frames": 2, "nvenc_multipass": "qres",
        "nvenc_lookahead": 8, "nvenc_spatial_aq": false, "nvenc_temporal_aq": true,
        "color_metadata": "auto", "output_width": 2560, "output_height": 1440
    });
    let project = load(wire);
    let before = project.output.clone();
    assert_eq!(
        project.output.effective_recording_config(),
        OutputConfig {
            h264_profile: Some(H264Profile::Baseline),
            b_frames: Some(2),
            nvenc_multipass: Some(NvencMultipass::Qres),
            nvenc_lookahead: Some(8),
            nvenc_spatial_aq: false,
            nvenc_temporal_aq: true,
            color_metadata: ColorMetadataMode::Auto,
            output_width: Some(2560),
            output_height: Some(1440),
            ..stream.clone()
        }
    );
    assert_eq!(project.output, before);

    let webm = OutputConfig {
        record_format: RecordFormat::Webm,
        record_path: "quality recording.webm".into(),
        ..stream
    };
    assert_eq!(
        webm.effective_recording_config(),
        OutputConfig {
            video_codec: VideoCodec::Vp9,
            audio_codec: AudioCodec::Opus,
            ..webm.clone()
        }
    );
}
