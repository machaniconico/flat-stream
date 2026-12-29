use flat_core::{AudioSourceConfig, PresetKind, Project};
use serde_json::{json, Value};

const CORRECTION_KEYS: [&str; 4] = ["sync_offset_ms", "eq_low_db", "eq_mid_db", "eq_high_db"];

fn offset_json(token: &str) -> String {
    format!(r#"{{"id":"mic","name":"Mic","sync_offset_ms":{token}}}"#)
}

fn project_with_source_json(source: &str) -> String {
    let mut project = serde_json::to_value(Project::new("Audio Theme 3")).unwrap();
    project["audio_sources"] = json!([serde_json::from_str::<Value>(source).unwrap()]);
    project.to_string()
}

fn assert_sparse(source: &Value) {
    for key in CORRECTION_KEYS {
        assert!(source.get(key).is_none(), "{key} was saved in {source}");
    }
}

#[test]
fn sync_offset_ms_field_type_is_u32_and_zero_omits_sparsely() {
    let missing: AudioSourceConfig = serde_json::from_str(r#"{"id":"mic","name":"Mic"}"#).unwrap();
    let zeros: AudioSourceConfig = serde_json::from_str(
        r#"{"id":"mic","name":"Mic","sync_offset_ms":0,"eq_low_db":0,"eq_mid_db":0,"eq_high_db":0}"#,
    )
    .unwrap();
    let negative_zeros = AudioSourceConfig {
        eq_low_db: -0.0,
        eq_mid_db: -0.0,
        eq_high_db: -0.0,
        ..zeros.clone()
    };

    let expected = serde_json::to_string(&missing).unwrap();
    assert_sparse(&serde_json::from_str(&expected).unwrap());
    for source in [&zeros, &negative_zeros] {
        assert_eq!(serde_json::to_string(source).unwrap(), expected);
    }

    let mut cfg = AudioSourceConfig {
        sync_offset_ms: 3000,
        ..missing
    };
    cfg.sanitize();
    assert_eq!(cfg.sync_offset_ms, 2000);
    assert_eq!(std::any::type_name_of_val(&cfg.sync_offset_ms), "u32");
}

#[test]
fn legacy_negative_and_u32_boundary_offsets_clamp_on_load_and_save_sparsely() {
    let cases = [
        (i64::from(i32::MIN), 0),
        (-500, 0),
        (-1, 0),
        (0, 0),
        (2001, 2000),
        (i64::from(i32::MAX as u32 + 1), 2000),
        (i64::from(u32::MAX), 2000),
    ]
    .into_iter()
    .chain((1..=2000).map(|offset| (i64::from(offset), offset)));

    for (input, expected) in cases {
        let source_json = offset_json(&input.to_string());
        let source: AudioSourceConfig = serde_json::from_str(&source_json)
            .unwrap_or_else(|err| panic!("source offset {input}: {err}"));
        let project = Project::from_json(&project_with_source_json(&source_json))
            .unwrap_or_else(|err| panic!("project offset {input}: {err}"));
        let saved_project: Value = serde_json::from_str(&project.to_json().unwrap()).unwrap();

        for (actual, saved) in [
            (
                i64::from(source.sync_offset_ms),
                serde_json::to_value(source).unwrap(),
            ),
            (
                i64::from(project.audio_sources[0].sync_offset_ms),
                saved_project["audio_sources"][0].clone(),
            ),
        ] {
            assert_eq!(actual, i64::from(expected), "input offset {input}");
            assert_eq!(
                saved.get("sync_offset_ms"),
                (expected != 0).then(|| json!(expected)).as_ref(),
                "saved offset for input {input}"
            );
        }
    }
}

#[test]
fn invalid_sync_offset_tokens_and_overflow_are_rejected() {
    for token in [
        (i64::from(i32::MIN) - 1).to_string(),
        (u64::from(u32::MAX) + 1).to_string(),
        "1.5".into(),
        "0.5".into(),
        "1.0".into(),
        r#""100""#.into(),
        "true".into(),
        "false".into(),
        "null".into(),
    ] {
        let source = offset_json(&token);
        assert!(
            serde_json::from_str::<AudioSourceConfig>(&source).is_err(),
            "accepted source token {token}"
        );
        assert!(
            Project::from_json(&project_with_source_json(&source)).is_err(),
            "accepted project token {token}"
        );
    }
}

#[test]
fn eq_bands_round_trip_clamp_and_sanitize_non_finite_values() {
    for (input, expected) in [
        ([0.02, -0.05, 4.5], [0.02, -0.05, 4.5]),
        ([18.0, -24.0, 90.0], [12.0, -12.0, 12.0]),
        ([-18.0, 24.0, -90.0], [-12.0, 12.0, -12.0]),
    ] {
        let source = AudioSourceConfig {
            eq_low_db: input[0],
            eq_mid_db: input[1],
            eq_high_db: input[2],
            ..AudioSourceConfig::new("mic", "Mic")
        };
        let mut project = Project::new("Audio Theme 3");
        project.audio_sources.push(source.clone());
        let loaded = Project::from_json(&project.to_json().unwrap()).unwrap();
        let mut sanitized = source;
        sanitized.sanitize();
        for source in [&loaded.audio_sources[0], &sanitized] {
            let saved = serde_json::to_string(source).unwrap();
            let restored: AudioSourceConfig = serde_json::from_str(&saved).unwrap();
            assert_eq!(
                [restored.eq_low_db, restored.eq_mid_db, restored.eq_high_db],
                expected
            );
        }
    }

    for db in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0] {
        let mut source = AudioSourceConfig {
            eq_low_db: db,
            eq_mid_db: db,
            eq_high_db: db,
            ..AudioSourceConfig::new("mic", "Mic")
        };
        source.sanitize();
        assert_eq!(
            [
                source.eq_low_db.to_bits(),
                source.eq_mid_db.to_bits(),
                source.eq_high_db.to_bits()
            ],
            [0; 3],
            "sanitizing {db}"
        );
        assert_sparse(&serde_json::to_value(source).unwrap());
    }
}

#[test]
fn presets_and_pinned_rust_core_fixture_remain_byte_identical() {
    let bytes = include_bytes!("../../../src/test/fixtures/rust-core.json");
    assert_eq!(bytes.len(), 33_237);
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    assert_eq!(hash, 0xcf1f_2b4e_bb8c_1be4);

    let fixture: Value = serde_json::from_slice(bytes).unwrap();
    for preset in PresetKind::all() {
        let pinned = &fixture["presets"][preset.as_str()];
        let pinned_project: Project = serde_json::from_value(pinned.clone()).unwrap();
        let actual = Project::from_preset(preset).to_json().unwrap();
        assert_eq!(
            actual.as_bytes(),
            pinned_project.to_json().unwrap().as_bytes(),
            "{preset:?}"
        );
        let saved: Value = serde_json::from_str(&actual).unwrap();
        assert_eq!(saved, *pinned, "{preset:?}");
        for source in saved["audio_sources"].as_array().unwrap() {
            assert_sparse(source);
        }
    }
}
