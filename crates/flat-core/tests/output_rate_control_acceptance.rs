use flat_core::{
    AudioCodec, OutputConfig, Project, RateControlMode, RecordFormat, RecordingEncoderConfig,
    VideoCodec, VideoEncoderKind,
};
use serde_json::{json, Value};

const NEW_KEYS: [&str; 5] = [
    "rate_control",
    "max_bitrate_kbps",
    "bufsize_kbps",
    "crf_or_qp",
    "recording_encoder",
];

fn saved_output(project: &Project) -> Value {
    serde_json::from_str::<Value>(&project.to_json().unwrap()).unwrap()["output"].clone()
}

fn assert_rate_fields_omitted(output: &Value) {
    for key in NEW_KEYS {
        assert!(
            output.get(key).is_none(),
            "unexpected persisted key {key}: {output}"
        );
    }
}

#[test]
fn output_rate_control_legacy_json_uses_defaults_and_omits_new_keys() {
    for output in [
        json!({"video_bitrate_kbps": 4500, "record_path": "custom recording.mp4"}),
        json!({
            "video_bitrate_kbps": 4500, "record_path": "custom recording.mp4",
            "rate_control": "cbr", "max_bitrate_kbps": null, "bufsize_kbps": null,
            "crf_or_qp": null, "recording_encoder": null,
        }),
    ] {
        let project = Project::from_json(&json!({"output": output}).to_string()).unwrap();
        let config = &project.output;
        assert_eq!(config.rate_control, RateControlMode::Cbr);
        assert_eq!(
            (
                config.max_bitrate_kbps,
                config.bufsize_kbps,
                config.crf_or_qp
            ),
            (None, None, None)
        );
        assert_eq!(config.recording_encoder, None);
        assert_eq!(config.video_bitrate_kbps, 4500);
        assert_eq!(config.record_path, "custom recording.mp4");
        let saved = saved_output(&project);
        assert_rate_fields_omitted(&saved);
        assert_eq!(saved["video_bitrate_kbps"], 4500);
        assert_eq!(saved["record_path"], "custom recording.mp4");
    }
    let default = OutputConfig::default();
    assert_eq!((default.video_bitrate_kbps, default.fps), (6000, 60));
    assert_rate_fields_omitted(&serde_json::to_value(default).unwrap());
}

#[test]
fn output_rate_control_sanitizes_stream_and_recording_independently() {
    let recording = RecordingEncoderConfig {
        rate_control: RateControlMode::Vbr,
        video_bitrate_kbps: 200_000,
        max_bitrate_kbps: Some(200_000),
        bufsize_kbps: Some(50),
        crf_or_qp: Some(0),
        audio_bitrate_kbps: 3000,
        keyframe_interval_secs: 20,
        encoder_preset: " SLOW ".into(),
        ..Default::default()
    };
    let expected_recording = RecordingEncoderConfig {
        video_bitrate_kbps: 199_999,
        bufsize_kbps: Some(100),
        audio_bitrate_kbps: 2048,
        keyframe_interval_secs: 10,
        encoder_preset: "veryfast".into(),
        ..recording.clone()
    };
    let mut standalone = recording.clone();
    standalone.sanitize();
    assert_eq!(standalone, expected_recording);

    let mut output = OutputConfig {
        rate_control: RateControlMode::Cbr,
        video_bitrate_kbps: 0,
        max_bitrate_kbps: Some(2),
        bufsize_kbps: Some(500_000),
        crf_or_qp: Some(255),
        audio_bitrate_kbps: 0,
        keyframe_interval_secs: 0,
        encoder_preset: "VERYFAST".into(),
        recording_encoder: Some(recording),
        ..Default::default()
    };
    let expected = OutputConfig {
        video_bitrate_kbps: 100,
        max_bitrate_kbps: Some(100),
        bufsize_kbps: Some(400_000),
        crf_or_qp: Some(51),
        audio_bitrate_kbps: 16,
        keyframe_interval_secs: 1,
        encoder_preset: "veryfast".into(),
        recording_encoder: Some(expected_recording),
        ..output.clone()
    };
    output.sanitize();
    assert_eq!(output, expected);
    output.sanitize();
    assert_eq!(output, expected);

    let mut project = Project::new("rate control");
    project.output = output;
    let restored = Project::from_json(&project.to_json().unwrap()).unwrap();
    assert_eq!(restored.output, expected);

    for peak in [10, 6000] {
        let mut output = OutputConfig {
            rate_control: RateControlMode::Vbr,
            video_bitrate_kbps: 6000,
            max_bitrate_kbps: Some(peak),
            recording_encoder: Some(RecordingEncoderConfig {
                rate_control: RateControlMode::Vbr,
                video_bitrate_kbps: 6000,
                max_bitrate_kbps: Some(peak),
                ..Default::default()
            }),
            ..Default::default()
        };
        output.sanitize();
        assert_eq!(output.max_bitrate_kbps, Some(6001));
        assert_eq!(
            output.recording_encoder.unwrap().max_bitrate_kbps,
            Some(6001)
        );
    }
}

fn project_with_profile(nested: bool, fields: &str) -> String {
    if nested {
        format!(r#"{{"output":{{"recording_encoder":{{{fields}}}}}}}"#)
    } else {
        format!(r#"{{"output":{{{fields}}}}}"#)
    }
}

#[test]
fn output_rate_control_rejects_invalid_json_before_clamping() {
    let u32_fields = [
        ("video_bitrate_kbps", 200_000),
        ("max_bitrate_kbps", 200_000),
        ("bufsize_kbps", 400_000),
        ("audio_bitrate_kbps", 2048),
        ("keyframe_interval_secs", 10),
    ];
    for nested in [false, true] {
        for invalid in [r#""CBR""#, r#""unknown""#, "null"] {
            let raw = project_with_profile(nested, &format!(r#""rate_control":{invalid}"#));
            assert!(Project::from_json(&raw).is_err(), "{raw}");
        }
        for (field, overflow) in u32_fields
            .map(|(field, _)| (field, "4294967296"))
            .into_iter()
            .chain([("crf_or_qp", "256")])
        {
            for invalid in [r#""23""#, "-1", "23.5", overflow, "true", "[]", "{}"] {
                let raw = project_with_profile(nested, &format!(r#""{field}":{invalid}"#));
                assert!(Project::from_json(&raw).is_err(), "{raw}");
            }
        }
        for (field, expected) in u32_fields {
            let raw = project_with_profile(nested, &format!(r#""{field}":4294967295"#));
            let project = Project::from_json(&raw).unwrap();
            let output = saved_output(&project);
            let profile = if nested {
                &output["recording_encoder"]
            } else {
                &output
            };
            assert_eq!(profile[field].as_u64(), Some(expected), "{raw}");
        }
        for (raw_quality, expected) in [("23.0", 23), ("23e0", 23), ("-0", 0)] {
            let raw = project_with_profile(nested, &format!(r#""crf_or_qp":{raw_quality}"#));
            let project = Project::from_json(&raw).unwrap();
            let quality = if nested {
                project.output.recording_encoder.as_ref().unwrap().crf_or_qp
            } else {
                project.output.crf_or_qp
            };
            assert_eq!(quality, Some(expected), "{raw}");
            let output = saved_output(&project);
            let profile = if nested {
                &output["recording_encoder"]
            } else {
                &output
            };
            assert_eq!(
                profile["crf_or_qp"].as_u64(),
                Some(u64::from(expected)),
                "{raw}"
            );
        }
    }

    for invalid in ["[]", "1", "true"] {
        let raw = project_with_profile(false, &format!(r#""recording_encoder":{invalid}"#));
        assert!(Project::from_json(&raw).is_err(), "{raw}");
    }
    assert!(
        Project::from_json(&project_with_profile(true, r#""video_bitrate_kbps":null"#)).is_err()
    );
    let project = Project::from_json(&project_with_profile(
        true,
        r#""max_bitrate_kbps":null,"bufsize_kbps":null,"crf_or_qp":null,"unknown_key":42"#,
    ))
    .unwrap();
    assert_eq!(
        project.output.recording_encoder,
        Some(RecordingEncoderConfig::default())
    );
    assert_eq!(saved_output(&project)["recording_encoder"], json!({}));
}

#[test]
fn effective_recording_config_resolves_override_and_preserves_legacy_webm() {
    use AudioCodec::{Aac, Opus};
    use VideoCodec::{Av1, Vp9, H264, H265};
    use VideoEncoderKind::{Auto, Nvenc, X264};

    let inherited = OutputConfig {
        record_format: RecordFormat::Webm,
        record_path: "independent recording.webm".into(),
        record_audio_tracks: 0x21,
        width: 1280,
        height: 720,
        fps: 30,
        audio_sample_rate: 44_100,
        audio_channels: 1,
        encoder: Nvenc,
        video_codec: H264,
        audio_codec: Aac,
        encoder_preset: "slow".into(),
        rate_control: RateControlMode::Vbr,
        video_bitrate_kbps: 4500,
        max_bitrate_kbps: Some(7200),
        bufsize_kbps: Some(7100),
        crf_or_qp: Some(27),
        audio_bitrate_kbps: 192,
        keyframe_interval_secs: 3,
        ..Default::default()
    };
    let expected_inherited = OutputConfig {
        video_codec: Vp9,
        audio_codec: Opus,
        ..inherited.clone()
    };
    let mut raw = serde_json::to_value(&inherited).unwrap();
    for null_override in [false, true] {
        if null_override {
            raw["recording_encoder"] = Value::Null;
        }
        let input: OutputConfig = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(input, inherited);
        assert_eq!(input.effective_recording_config(), expected_inherited);
    }

    raw["recording_encoder"] = json!({});
    let mut project = Project::from_json(&json!({"output": raw}).to_string()).unwrap();
    assert_eq!(
        project.output.recording_encoder,
        Some(RecordingEncoderConfig::default())
    );
    let expected_defaults = OutputConfig {
        encoder: Auto,
        video_codec: H264,
        audio_codec: Aac,
        encoder_preset: "veryfast".into(),
        rate_control: RateControlMode::Cbr,
        video_bitrate_kbps: 6000,
        max_bitrate_kbps: None,
        bufsize_kbps: None,
        crf_or_qp: None,
        audio_bitrate_kbps: 160,
        keyframe_interval_secs: 2,
        ..inherited.clone()
    };
    assert_eq!(
        project.output.effective_recording_config(),
        expected_defaults
    );
    assert_eq!(saved_output(&project)["recording_encoder"], json!({}));
    assert_eq!(
        Project::from_json(&project.to_json().unwrap())
            .unwrap()
            .output
            .recording_encoder,
        Some(RecordingEncoderConfig::default()),
    );

    project.output.recording_encoder =
        Some(serde_json::from_value(json!({"crf_or_qp": 19})).unwrap());
    assert_eq!(
        project.output.effective_recording_config(),
        OutputConfig {
            crf_or_qp: Some(19),
            ..expected_defaults
        }
    );

    let input = OutputConfig {
        recording_encoder: Some(RecordingEncoderConfig {
            encoder: X264,
            video_codec: Av1,
            audio_codec: Opus,
            encoder_preset: "fast".into(),
            rate_control: RateControlMode::Cqp,
            video_bitrate_kbps: 3000,
            max_bitrate_kbps: Some(5000),
            bufsize_kbps: Some(5500),
            crf_or_qp: Some(0),
            audio_bitrate_kbps: 112,
            keyframe_interval_secs: 5,
            ..Default::default()
        }),
        ..inherited.clone()
    };
    let before = input.clone();
    assert_eq!(
        input.effective_recording_config(),
        OutputConfig {
            encoder: X264,
            video_codec: Av1,
            audio_codec: Opus,
            encoder_preset: "fast".into(),
            rate_control: RateControlMode::Cqp,
            video_bitrate_kbps: 3000,
            max_bitrate_kbps: Some(5000),
            bufsize_kbps: Some(5500),
            crf_or_qp: Some(0),
            audio_bitrate_kbps: 112,
            keyframe_interval_secs: 5,
            ..inherited.clone()
        }
    );
    assert_eq!(input, before);

    let other_pair = OutputConfig {
        video_codec: H265,
        ..inherited
    };
    assert_eq!(other_pair.effective_recording_config(), other_pair);

    let unsanitized = OutputConfig {
        recording_encoder: Some(RecordingEncoderConfig {
            video_bitrate_kbps: 0,
            ..Default::default()
        }),
        ..other_pair
    };
    assert_eq!(
        unsanitized.effective_recording_config().video_bitrate_kbps,
        0
    );
}
