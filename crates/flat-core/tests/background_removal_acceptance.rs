//! F2 (S7) 受け入れテスト: `LayerFilterKind::BackgroundRemoval` の永続フォーマット(AC-01〜AC-08)。

use flat_core::*;
use serde_json::{json, Value};

const FIELDS: [&str; 6] = [
    "mode",
    "strength",
    "edge_feather",
    "temporal_smoothing",
    "background_blur",
    "background_color",
];

fn project_with(filters: Vec<Value>) -> String {
    let mut slide = Slide::new("s", "Slide");
    slide.layers.push(Layer::new(
        "l",
        "Layer",
        LayerKind::Screen { source_id: "src".into() },
    ));
    let mut project = Project::new("p");
    project.slides = vec![slide];
    let mut value: Value = serde_json::from_str(&project.to_json().unwrap()).unwrap();
    value["slides"][0]["layers"][0]["filters"] = Value::Array(filters);
    value.to_string()
}

fn removal(extra: Value) -> Value {
    let mut filter = json!({"id": "bg", "kind": {"type": "background_removal"}});
    for (key, value) in extra.as_object().unwrap() {
        filter["kind"][key.as_str()] = value.clone();
    }
    filter
}

fn saved_filter(json_text: &str) -> Value {
    let project = Project::from_json(json_text).expect("project must load");
    let value: Value = serde_json::from_str(&project.to_json().unwrap()).unwrap();
    value["slides"][0]["layers"][0]["filters"][0]["kind"].clone()
}

fn load(extra: Value) -> Value {
    saved_filter(&project_with(vec![removal(extra)]))
}

fn number(filter: &Value, key: &str) -> f64 {
    filter[key].as_f64().unwrap_or_else(|| panic!("{key} must be a number: {filter}"))
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    assert!((actual - expected).abs() < 1e-6, "{what}: {actual} != {expected}");
}

fn assert_defaults(filter: &Value) {
    assert_eq!(filter["type"], "background_removal");
    assert_eq!(filter["mode"], "transparent");
    assert_close(number(filter, "strength"), 1.0, "strength");
    assert_close(number(filter, "edge_feather"), 0.25, "edge_feather");
    assert_close(number(filter, "temporal_smoothing"), 0.5, "temporal_smoothing");
    assert_close(number(filter, "background_blur"), 0.5, "background_blur");
    assert_eq!(filter["background_color"], "#00b140");
}

#[test]
fn background_removal_minimal_json_uses_defaults() {
    assert_defaults(&load(json!({})));
}

#[test]
fn background_removal_clamps_out_of_range_and_non_finite_fields() {
    let cases = [
        ("strength", 0.0, 1.0, 1.0),
        ("edge_feather", 0.0, 1.0, 0.25),
        ("temporal_smoothing", 0.0, 0.95, 0.5),
        ("background_blur", 0.0, 1.0, 0.5),
    ];
    for (key, min, max, default) in cases {
        assert_close(number(&load(json!({ key: -3.0 })), key), min, key);
        assert_close(number(&load(json!({ key: 7.0 })), key), max, key);
        // f32 に収まらない値は既定値に戻る
        assert_close(number(&load(json!({ key: 1e39 })), key), default, key);
    }
}

#[test]
fn background_removal_invalid_color_falls_back_to_default() {
    for color in ["#oops", "#1234567", "", "#12345", "123456", "#gggggg"] {
        let filter = load(json!({"mode": "color", "background_color": color}));
        assert_eq!(filter["background_color"], "#00b140", "{color:?}");
    }
    for color in ["#112233", "#AbCdEf"] {
        let filter = load(json!({"background_color": color}));
        let saved = filter["background_color"].as_str().unwrap();
        // ChromaKey と同じ受理範囲(同じ入力に対する ChromaKey の保存値と一致する)
        let chroma = saved_filter(&project_with(vec![
            json!({"id": "k", "kind": {"type": "chroma_key", "key_color": color}}),
        ]));
        assert_eq!(saved, chroma["key_color"].as_str().unwrap(), "{color:?}");
    }
}

#[test]
fn background_removal_unknown_mode_or_wrong_type_is_rejected() {
    // 正しい指定は読めることを先に確認する
    assert_eq!(load(json!({"mode": "blur"}))["mode"], "blur");
    for bad in [
        json!({"mode": "replace"}),
        json!({"mode": 1}),
        json!({"strength": "1"}),
        json!({"edge_feather": true}),
        json!({"temporal_smoothing": []}),
        json!({"background_blur": {}}),
        json!({"background_color": 7}),
    ] {
        let text = project_with(vec![removal(bad.clone())]);
        assert!(Project::from_json(&text).is_err(), "must be rejected: {bad}");
    }
}

#[test]
fn background_removal_round_trips_and_is_a_fixed_point() {
    let text = project_with(vec![removal(json!({
        "mode": "color", "strength": 0.75, "edge_feather": 0.5,
        "temporal_smoothing": 0.25, "background_blur": 0.125, "background_color": "#123456"
    }))]);
    let once = Project::from_json(&text).unwrap().to_json().unwrap();
    let twice = Project::from_json(&once).unwrap().to_json().unwrap();
    assert_eq!(once, twice);
    let defaults = load(json!({}));
    for key in FIELDS {
        assert!(!defaults[key].is_null(), "{key} must always be serialized");
    }
    let filter = saved_filter(&once);
    assert_eq!(filter["mode"], "color");
    assert_close(number(&filter, "strength"), 0.75, "strength");
    assert_eq!(filter["background_color"], "#123456");
}

#[test]
fn legacy_projects_serialize_without_background_removal() {
    // 新形式が読めることを前提に、旧データには現れないことを確認する
    assert_defaults(&load(json!({})));
    let fixture: Value =
        serde_json::from_str(include_str!("../../../src/test/fixtures/rust-core.json")).unwrap();
    for kind in PresetKind::all() {
        let source = fixture["presets"][kind.as_str()].to_string();
        let saved = Project::from_json(&source).unwrap().to_json().unwrap();
        assert!(!saved.contains("background_removal"), "{}", kind.as_str());
        assert!(!Project::from_preset(kind)
            .to_json()
            .unwrap()
            .contains("background_removal"));
    }
}

#[test]
fn background_removal_does_not_change_privacy_classification() {
    let filter: LayerFilter = serde_json::from_value(removal(json!({
        "mode": "blur", "background_blur": 1.0
    })))
    .expect("background_removal must deserialize");
    for (group, blur_radius) in [(None, 0.0), (Some(PRIVACY_GROUP), 0.0), (None, 12.0)] {
        let mut plain = Layer::new("l", "Layer", LayerKind::Screen { source_id: "s".into() });
        plain.group_id = group.map(Into::into);
        plain.transform.blur_radius = blur_radius;
        let mut filtered = plain.clone();
        filtered.filters.push(filter.clone());
        assert_eq!(filtered.is_privacy_mask(), plain.is_privacy_mask());
        assert_eq!(filtered.privacy_priority(), plain.privacy_priority());
    }
}

#[test]
fn duplicate_filter_ids_with_background_removal_are_rejected() {
    let single = project_with(vec![removal(json!({}))]);
    assert!(Project::from_json(&single).is_ok());
    let text = project_with(vec![
        removal(json!({})),
        json!({"id": "bg", "kind": {"type": "flip", "horizontal": true, "vertical": false}}),
    ]);
    assert!(matches!(Project::from_json(&text), Err(CoreError::Invalid(..))));
}
