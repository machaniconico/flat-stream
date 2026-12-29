use flat_core::{preset_project, PresetKind, Project, RecordFormat};
use serde_json::{json, Value};

fn legacy_project() -> Value {
    json!({ "name": "Legacy recording", "output": { "record_path": "recording.mp4" } })
}

fn parse(value: &Value) -> Project {
    Project::from_json(&value.to_string()).unwrap()
}

fn saved(project: &Project) -> Value {
    serde_json::from_str(&project.to_json().unwrap()).unwrap()
}

#[test]
fn legacy_json_loads_mp4_defaults_and_omits_new_keys_on_save() {
    let project = parse(&legacy_project());
    assert_eq!(project.output.record_format, RecordFormat::Mp4);
    assert!(!project.output.auto_remux_mp4);
    assert_eq!(
        (project.output.split_minutes, project.output.split_size_mb),
        (0, 0)
    );

    let serialized = saved(&project);
    for key in ["auto_remux_mp4", "split_minutes", "split_size_mb"] {
        assert!(
            !serialized["output"].as_object().unwrap().contains_key(key),
            "{key}"
        );
    }

    let fixture: Value =
        serde_json::from_str(include_str!("../../../src/test/fixtures/rust-core.json")).unwrap();
    for kind in PresetKind::all() {
        let expected = &fixture["presets"][kind.as_str()];
        assert_eq!(
            &saved(&parse(expected)),
            expected,
            "legacy {}",
            kind.as_str()
        );
        assert_eq!(
            &saved(&preset_project(kind)),
            expected,
            "preset {}",
            kind.as_str()
        );
    }
}

#[test]
fn fmp4_remux_and_split_thresholds_round_trip_and_clamp_bounds() {
    let mut raw = legacy_project();
    raw["output"] = json!({
        "record_format": "fmp4",
        "auto_remux_mp4": true,
        "split_minutes": 17,
        "split_size_mb": 321
    });
    let project = parse(&raw);
    assert_eq!(project.output.record_format, RecordFormat::Fmp4);
    assert!(project.output.auto_remux_mp4);
    assert_eq!(
        (project.output.split_minutes, project.output.split_size_mb),
        (17, 321)
    );
    let encoded = saved(&project);
    for (key, value) in raw["output"].as_object().unwrap() {
        assert_eq!(&encoded["output"][key], value, "{key}");
    }
    assert_eq!(saved(&parse(&encoded)), encoded);

    raw["output"]["split_minutes"] = json!(1441);
    raw["output"]["split_size_mb"] = json!(1_048_577);
    let clamped = parse(&raw);
    assert_eq!(clamped.output.split_minutes, 1440);
    assert_eq!(clamped.output.split_size_mb, 1_048_576);
    assert_eq!(saved(&clamped)["output"]["split_minutes"], 1440);
    assert_eq!(saved(&clamped)["output"]["split_size_mb"], 1_048_576);
}

#[test]
fn invalid_split_types_and_negative_values_rejected_and_dormant_remux_preserved() {
    for key in ["split_minutes", "split_size_mb"] {
        for invalid in [
            json!(-1),
            json!(1.5),
            json!("123"),
            json!("abc"),
            json!(true),
            json!(4_294_967_296_u64),
        ] {
            let mut raw = legacy_project();
            raw["output"][key] = invalid.clone();
            assert!(
                Project::from_json(&raw.to_string()).is_err(),
                "{key} accepted {invalid}"
            );
        }
    }

    let mut raw = legacy_project();
    raw["output"]["record_format"] = json!("mkv");
    raw["output"]["auto_remux_mp4"] = json!(true);
    let mut project = parse(&raw);
    assert!(project.output.auto_remux_mp4);
    for format in [
        RecordFormat::Mp4,
        RecordFormat::Fmp4,
        RecordFormat::Webm,
        RecordFormat::Flv,
        RecordFormat::Mkv,
    ] {
        project.output.record_format = format;
        project.output.sanitize();
        let serialized = saved(&project);
        assert_eq!(serialized["output"]["auto_remux_mp4"], true, "{format:?}");
        assert!(parse(&serialized).output.auto_remux_mp4, "{format:?}");
    }
}

#[test]
fn record_format_extension_maps_mp4_and_fmp4_to_mp4() {
    for (format, ext) in [
        (RecordFormat::Mp4, "mp4"),
        (RecordFormat::Fmp4, "mp4"),
        (RecordFormat::Mkv, "mkv"),
        (RecordFormat::Webm, "webm"),
        (RecordFormat::Flv, "flv"),
    ] {
        assert_eq!(format.extension(), ext, "{format:?}");
    }
}
