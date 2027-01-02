use flat_core::browser_source::{validate_browser_css, BrowserCssDenied, MAX_BROWSER_CSS_BYTES};
use flat_core::Project;
use serde_json::{json, Value};

#[test]
fn browser_css_validates_utf8_nul_and_byte_limits() {
    let validate: fn(&[u8]) -> Result<(), BrowserCssDenied> = validate_browser_css;
    assert_eq!(MAX_BROWSER_CSS_BYTES, 65_536);
    for valid in [
        String::new(),
        "a".repeat(65_536),
        "é".repeat(32_768),
        "\u{feff}  a { color: red }\r\n ".to_owned(),
    ] {
        assert_eq!(validate(valid.as_bytes()), Ok(()));
    }

    let oversized_ascii = vec![b'a'; 65_537];
    let oversized_utf8 = format!("a{}", "é".repeat(32_768));
    let denied = validate(&oversized_ascii).expect_err("65,537 ASCII bytes");
    let fixed_message = denied.to_string();
    assert!(!fixed_message.is_empty());
    for invalid in [
        oversized_utf8.as_bytes(),
        b"a{color:red}\0",
        b"a{color:\xff}",
        b"\xed\xa0\x80",
        b"\xc3",
    ] {
        let error = validate(invalid).expect_err("invalid CSS bytes");
        assert_eq!(error, denied);
        assert_eq!(error.to_string(), fixed_message);
    }
}

#[test]
fn legacy_browser_json_and_audio_routing_remain_sparse() {
    let legacy = json!({
        "slides": [{
            "id": "slide",
            "name": "Slide",
            "layers": [{
                "id": "browser",
                "name": "Browser",
                "transform": {},
                "kind": { "kind": "browser", "url": "https://example.com", "css": "" }
            }]
        }]
    });
    let mut baseline: Option<Value> = None;
    for css in [
        None,
        Some("a".repeat(65_537)),
        Some("\u{feff}a\r\n ".into()),
    ] {
        for routing in [
            None,
            Some("disabled"),
            Some("monitor"),
            Some("stream"),
            Some("record"),
        ] {
            let mut input = legacy.clone();
            let kind = input["slides"][0]["layers"][0]["kind"]
                .as_object_mut()
                .expect("kind");
            if let Some(css) = &css {
                kind.insert("css".into(), json!(css));
            }
            if let Some(routing) = routing {
                kind.insert("audio_routing".into(), json!(routing));
            }

            let project: Project =
                serde_json::from_value(input).expect("legacy project remains readable");
            let encoded = serde_json::to_value(&project).expect("serialize project");
            let encoded_kind = &encoded["slides"][0]["layers"][0]["kind"];
            let mut expected_kind = legacy["slides"][0]["layers"][0]["kind"].clone();
            if let Some(css) = &css {
                expected_kind["css"] = json!(css);
            }
            if let Some(routing @ ("monitor" | "stream" | "record")) = routing {
                expected_kind["audio_routing"] = json!(routing);
            }
            // The legacy serializer may emit other pre-existing default fields.
            if baseline.is_none() {
                baseline = Some(encoded_kind.clone());
            }
            let mut expected = baseline.clone().expect("default browser serialization");
            let default_kind = expected.as_object_mut().expect("browser fields");
            assert!(!default_kind.contains_key("audio_routing"));
            assert_eq!(default_kind.get("css"), Some(&json!("")));
            for key in [
                "muted",
                "audio_epoch",
                "epoch",
                "audio_state",
                "video_format",
                "audio_ring",
            ] {
                assert!(
                    !default_kind.contains_key(key),
                    "{key} escaped into the project"
                );
            }
            default_kind.extend(
                expected_kind
                    .as_object()
                    .expect("expected browser fields")
                    .clone(),
            );
            assert_eq!(*encoded_kind, expected);

            let decoded: Project =
                serde_json::from_value(encoded.clone()).expect("read saved project");
            assert_eq!(serde_json::to_value(decoded).expect("save again"), encoded);
        }
    }
}
