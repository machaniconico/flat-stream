use std::net::IpAddr;

use flat_core::browser_source::{
    check_request, check_url, is_public_address, validate_dns_answers, validate_local_html,
    BrowserDnsDenied, BrowserDocumentMode, BrowserHtmlDenied, BrowserRequestKind,
    BrowserUrlDecision, BrowserUrlDenial, BrowserUrlMode,
};
use flat_core::{import_obs_scene_collection, BrowserAudioRouting, Layer, LayerKind, PresetKind, Project};
use serde_json::{json, Value};

const EXTRA_KEYS: [&str; 4] = [
    "shutdown_when_hidden",
    "refresh_on_activate",
    "audio_routing",
    "local_html",
];

fn browser() -> Value {
    json!({
        "kind": "browser", "url": "https://example.org/overlay?k=v#f",
        "width": 96, "height": 80, "css": "body { color: red; }", "fps": 24,
    })
}

fn document(kind: Value) -> String {
    json!({"slides":[{"id":"s","name":"S","layers":[{"id":"b","name":"B","kind":kind}]}]}).to_string()
}

fn export(project: &Project) -> Value {
    serde_json::from_str(&project.to_json().unwrap()).unwrap()
}

fn first_kind(project: &Value) -> &Value {
    &project["slides"][0]["layers"][0]["kind"]
}

#[test]
fn legacy_browser_omits_new_defaults_and_keeps_fixture_roundtrip() {
    let fixture: Value = serde_json::from_str(include_str!("../../../src/test/fixtures/rust-core.json")).unwrap();
    let presets = fixture["presets"].as_object().unwrap();
    assert_eq!(presets.len(), PresetKind::all().len());
    for preset in PresetKind::all() {
        let expected = &presets[preset.as_str()];
        let project = Project::from_json(&expected.to_string()).unwrap();
        for actual in [export(&project), export(&Project::from_preset(preset))] {
            assert_eq!(&actual, expected, "{preset:?}");
            assert!(actual.get("schema_version").is_none());
            assert!(actual.get("version").is_none());
            for slide in actual["slides"].as_array().unwrap() {
                for layer in slide["layers"].as_array().unwrap() {
                    for key in EXTRA_KEYS {
                        assert!(layer["kind"].get(key).is_none(), "{preset:?}: {key}");
                    }
                }
            }
        }
    }

    let legacy = browser();
    let mut explicit = legacy.clone();
    for (key, value) in EXTRA_KEYS.into_iter().zip([json!(false), json!(false), json!("disabled"), json!(false)]) {
        explicit[key] = value;
    }
    let omitted = Project::from_json(&document(legacy.clone())).unwrap();
    let explicit = Project::from_json(&document(explicit)).unwrap();
    assert_eq!(omitted.to_json().unwrap().as_bytes(), explicit.to_json().unwrap().as_bytes());
    let output = export(&explicit);
    assert_eq!(first_kind(&output), &legacy);
    assert!(output.get("schema_version").is_none());
    assert!(output.get("version").is_none());
    assert!(matches!(BrowserAudioRouting::default(), BrowserAudioRouting::Disabled));

    let default_browser = Project::from_json(&document(json!({"kind":"browser"}))).unwrap();
    assert_eq!(first_kind(&export(&default_browser)),
        &json!({"kind":"browser","url":"","width":1280,"height":720,"css":"","fps":30}));
}

#[test]
fn browser_nondefault_fields_round_trip_without_runtime_data() {
    // Same JSON values as the Vitest vector.
    for (routing, variant) in [
        ("monitor", BrowserAudioRouting::Monitor),
        ("stream", BrowserAudioRouting::Stream),
        ("record", BrowserAudioRouting::Record),
    ] {
        let mut expected = browser();
        expected["shutdown_when_hidden"] = json!(true);
        expected["refresh_on_activate"] = json!(true);
        expected["audio_routing"] = json!(routing);
        expected["local_html"] = json!(true);
        let mut input = expected.clone();
        input["approved"] = json!(true);
        input["html"] = json!("<p>volatile</p>");
        input["generation"] = json!(77);
        input["ticket"] = json!(19);

        let loaded = Project::from_json(&document(input)).unwrap();
        let LayerKind::Browser {
            shutdown_when_hidden, refresh_on_activate, audio_routing, local_html, ..
        } = &loaded.slides[0].layers[0].kind else { panic!("expected Browser"); };
        assert!(*shutdown_when_hidden && *refresh_on_activate && *local_html);
        assert_eq!(std::mem::discriminant(audio_routing), std::mem::discriminant(&variant));
        let saved = loaded.to_json().unwrap();
        let imported = Project::from_json(&saved).unwrap();
        assert_eq!(first_kind(&export(&imported)), &expected);
        assert_eq!(export(&loaded), export(&imported));
    }
}

#[test]
fn browser_import_rejects_null_wrong_types_and_unknown_routing() {
    for key in ["shutdown_when_hidden", "refresh_on_activate", "local_html"] {
        for value in [Value::Null, json!(0), json!("true"), json!([])] {
            let mut input = browser();
            input[key] = value;
            assert!(Project::from_json(&document(input)).is_err(), "{key}");
        }
    }
    for value in [Value::Null, json!(false), json!("MONITOR"), json!("unknown")] {
        let mut input = browser();
        input["audio_routing"] = value;
        assert!(Project::from_json(&document(input)).is_err());
    }
    for key in EXTRA_KEYS {
        let error = |secret: &str| {
            let mut input = browser();
            input[key] = json!(secret);
            let error = Project::from_json(&document(input)).expect_err("invalid Browser import");
            let escaped = json!(secret).to_string();
            for form in [secret, escaped.trim_matches('"'), "routing-secret-", "quoted-marker"] {
                assert!(!error.to_string().contains(form));
                assert!(!format!("{error:?}").contains(form));
            }
            error.to_string()
        };
        assert_eq!(error("routing-secret-A\"quoted-marker\\A"), error("routing-secret-B\"quoted-marker\\B"));
    }
}

#[test]
fn browser_sanitize_preserves_old_ranges_and_obs_import() {
    let css = "body { color: red; }\n";
    for (url, size, expected_url, expected_size) in [
        ("https://ex\tample.org", (20, 4000, 0), "https://example.org", (64, 3840, 1)),
        ("file://test", (4000, 20, 61), "", (3840, 64, 60)),
        ("", (64, 64, 1), "", (64, 64, 1)),
        ("http://example.org", (3840, 3840, 60), "http://example.org", (3840, 3840, 60)),
    ] {
        let (width, height, fps) = size;
        let mut layer = Layer::new("b", "B", LayerKind::Browser {
            url: url.into(), width, height, css: css.into(), fps,
            shutdown_when_hidden: false, refresh_on_activate: false,
            audio_routing: BrowserAudioRouting::Disabled, local_html: false,
        });
        layer.sanitize();
        let (width, height, fps) = expected_size;
        assert_eq!(serde_json::to_value(&layer).unwrap()["kind"], json!({
            "kind":"browser", "url":expected_url, "width":width, "height":height, "css":css, "fps":fps,
        }));
    }

    for (input, expected) in [("https://ex\tample.org", "https://example.org"), ("file://test", "")] {
        let mut guest = Layer::new("g", "G", LayerKind::Guest {
            room_id: "room".into(), guest_name: "Guest".into(), invite_url: input.into(),
            audio_enabled: true, muted: false,
        });
        guest.sanitize();
        assert_eq!(serde_json::to_value(guest).unwrap()["kind"]["invite_url"], expected);
    }

    let imported = import_obs_scene_collection(&json!({"sources":[
        {"id":"scene","name":"Scene","settings":{"items":[{"name":"web"}]}},
        {"id":"browser_source","name":"web","settings":{
            "url":"https://example.org", "width":96,"height":80,"css":css,"fps":24
        }}
    ]}).to_string()).unwrap();
    let exported = export(&imported.project);
    assert_eq!(first_kind(&exported),
        &json!({"kind":"browser","url":"https://example.org","width":96,"height":80,"css":"","fps":30}));
}

fn assert_origin(decision: BrowserUrlDecision, expected: BrowserUrlMode, host: &str, port: u16) {
    assert_eq!(std::mem::discriminant(&decision.mode), std::mem::discriminant(&expected));
    assert_eq!(decision.host, host);
    assert_eq!(decision.port, port);
}

#[test]
fn browser_url_policy_checks_syntax_and_localhost_approval() {
    let _: fn(&str, bool) -> Result<BrowserUrlDecision, BrowserUrlDenial> = check_url;
    for url in [
        "https://Example.ORG:443/a?q=v#f", "https://example.org",
        "https://example.org:443", "https://example.org/a%20b", "https://example.org?q=v#f",
    ] {
        assert_origin(check_url(url, false).expect(url), BrowserUrlMode::PublicHttps, "example.org", 443);
        assert_eq!(first_kind(&export(&Project::from_json(&document(json!({
            "kind":"browser", "url":url
        }))).unwrap()))["url"], url);
    }
    for (url, port) in [
        ("http://localhost", 80), ("http://localhost:8080/a", 8080),
        ("http://localhost:1", 1), ("http://localhost:65535", 65535),
    ] {
        assert!(matches!(check_url(url, false), Err(BrowserUrlDenial::LocalhostApprovalRequired)));
        assert_origin(check_url(url, true).expect(url), BrowserUrlMode::Localhost, "127.0.0.1", port);
    }
    let label_63 = "a".repeat(63);
    let label_64 = "a".repeat(64);
    let dns_253 = format!("{label_63}.{label_63}.{label_63}.{}", "z".repeat(61));
    let dns_254 = format!("{dns_253}z");
    let url_4096 = format!("https://example.org/{}", "p".repeat(4096 - "https://example.org/".len()));
    for url in [format!("https://{label_63}.org"), format!("https://{dns_253}"), url_4096.clone(),
        "https://x.org".into(), "https://xn--bcher-kva.example".into()] {
        assert!(check_url(&url, false).is_ok(), "{url}");
    }

    let mut denied = [
        "", "HTTPS://example.org", "https://example.org:", "https://example.org:0443", "https://example.org:8443",
        "http://localhost:", "http://localhost:080", "http://localhost:0", "http://localhost:65536",
        "http://localhost:+80", "http://LOCALHOST", "http://Localhost", "http://localhost.",
        "http://localhost.localdomain", "http://127.0.0.1", "https://localhost", "https://localhost.example.internal",
        "http://example.org", "https://user:password@example.org", "https://example%2eorg",
        "https://example.org\\x", "https://", "https:///x", "https://example.org.",
        "https://example", "https://.org", "https://example..org", "https://-example.org",
        "https://example-.org", "https://ex_ample.org", "https://example.123", "https://bücher.example",
        "https://127.0.0.1", "https://8.8.8.8", "https://127.1", "https://2130706433",
        "https://0x7f000001", "https://0177.0.0.1", "https://0x7f.0.0.1",
        "https://[::1]", "https://[2606:4700::1111]", "https://[::ffff:127.0.0.1]",
        "https://test.localhost", "https://test.local", "https://test.internal", "https://test.home.arpa",
        "https://test.LoCaL", "file:///tmp/test.html", "javascript:alert(1)", "data:text/html,test",
        "blob:https://example.org/id", "ftp://example.org", "about:blank", "custom:example.org",
        "/tmp/test.html", "C:/test.html", "\\\\server\\share\\test.html", "//example.org/a",
        "https://example.org/a b", "https://example.org/\"b", "https://example.org/<b>",
        "https://example.org/\t", "https://example.org/\n", "https://example.org/\u{7f}",
        "https://example.org/%00", "https://example.org/%7f", "https://example.org/%5C",
        "https://example.org/%G0", "https://example.org/%0", "https://example.org/%",
    ].map(str::to_owned).to_vec();
    denied.extend([format!("https://{label_64}.org"), format!("https://{dns_254}"), format!("{url_4096}p")]);
    denied.extend((0..=31).map(|byte| format!("https://example.org/%{byte:02X}")));
    for url in denied {
        for approved in [false, true] {
            assert!(matches!(check_url(&url, approved), Err(BrowserUrlDenial::Denied)), "{url:?}");
        }
    }
}

#[test]
fn browser_dns_and_local_html_boundaries_are_fail_closed() {
    let _: fn(IpAddr) -> bool = is_public_address;
    let _: fn(&[IpAddr]) -> Result<Vec<IpAddr>, BrowserDnsDenied> = validate_dns_answers;
    let _: fn(&[u8]) -> Result<(), BrowserHtmlDenied> = validate_local_html;
    let ips = |addresses: &[&str]| addresses.iter().map(|ip| ip.parse::<IpAddr>().unwrap()).collect::<Vec<_>>();
    let public = ips(&["8.8.8.8", "2606:4700::1111", "::ffff:8.8.8.8"]);
    assert!(public.iter().copied().all(is_public_address));
    assert_eq!(validate_dns_answers(&public[..2]).ok().unwrap(), public[..2]);
    assert_eq!(validate_dns_answers(&public).ok().unwrap(), public);
    assert!(validate_dns_answers(&[]).is_err());

    for denied in ips(&[
        "0.0.0.1", "10.1.2.3", "100.64.0.1", "127.0.0.1", "169.254.1.1",
        "172.16.1.1", "192.0.0.1", "192.0.2.1", "192.88.99.1", "192.168.1.1",
        "198.18.1.1", "198.51.100.1", "203.0.113.1", "224.0.0.1", "240.0.0.1",
        "255.255.255.255", "::", "::1", "fc00::1", "fe80::1", "ff00::1",
        "1fff:ffff::1", "4000::1", "2001:1::1", "2001:db8::1", "2002::1", "3fff::1",
        "::ffff:127.0.0.1", "::ffff:192.0.2.1",
    ]) {
        assert!(!is_public_address(denied), "{denied}");
        assert!(validate_dns_answers(&[denied]).is_err());
        for good in &public {
            assert!(validate_dns_answers(&[*good, denied]).is_err());
            assert!(validate_dns_answers(&[denied, *good]).is_err());
        }
    }

    let max = "é".repeat(1_048_576 / 2);
    assert_eq!(max.len(), 1_048_576);
    assert!(validate_local_html(b"x").is_ok());
    assert!(validate_local_html(max.as_bytes()).is_ok());
    for bad in [&b""[..], b"x\0y", &[0xff], &[0xc3], format!("{max}x").as_bytes()] {
        assert!(validate_local_html(bad).is_err());
    }
}

#[test]
fn browser_request_policy_covers_redirects_subresources_and_websocket() {
    use BrowserDocumentMode::{LocalHtml, Localhost, PublicHttps};
    use BrowserRequestKind::{Navigation, Subresource, WebSocket};
    let _: fn(BrowserDocumentMode, BrowserRequestKind, &str, &str, u8)
        -> Result<BrowserUrlDecision, BrowserUrlDenial> = check_request;

    for (document, kind, method, url, redirects, mode, host, port) in [
        (PublicHttps, Navigation, "GET", "https://other.example/a", 5, BrowserUrlMode::PublicHttps, "other.example", 443),
        (PublicHttps, Subresource, "HEAD", "https://other.example/a", 0, BrowserUrlMode::PublicHttps, "other.example", 443),
        (PublicHttps, WebSocket, "GET", "wss://example.org/s", 0, BrowserUrlMode::PublicHttps, "example.org", 443),
        (Localhost { port: 8080 }, Subresource, "GET", "http://localhost:8080/a", 5, BrowserUrlMode::Localhost, "127.0.0.1", 8080),
        (Localhost { port: 8080 }, WebSocket, "GET", "ws://localhost:8080/s", 0, BrowserUrlMode::Localhost, "127.0.0.1", 8080),
        (Localhost { port: 80 }, Navigation, "HEAD", "http://localhost/a", 0, BrowserUrlMode::Localhost, "127.0.0.1", 80),
    ] {
        assert_origin(check_request(document, kind, method, url, redirects).expect(url), mode, host, port);
    }

    for (document, kind, method, url, redirects) in [
        (PublicHttps, Navigation, "GET", "https://other.example/a", 6),
        (PublicHttps, Navigation, "POST", "https://example.org", 0),
        (PublicHttps, Subresource, "get", "https://example.org", 0),
        (PublicHttps, Subresource, "GET", "http://localhost:8080/", 0),
        (PublicHttps, Navigation, "GET", "file:///document.html", 0),
        (PublicHttps, WebSocket, "GET", "ws://example.org", 0),
        (PublicHttps, WebSocket, "GET", "wss://example.org:8443", 0),
        (PublicHttps, WebSocket, "HEAD", "wss://example.org/s", 0),
        (PublicHttps, WebSocket, "GET", "https://example.org/s", 0),
        (Localhost { port: 8080 }, Navigation, "GET", "http://localhost:8081/", 0),
        (Localhost { port: 8080 }, Subresource, "GET", "http://localhost/", 0),
        (Localhost { port: 8080 }, Subresource, "GET", "https://example.org/", 0),
        (Localhost { port: 8080 }, WebSocket, "GET", "ws://localhost:8081/s", 0),
        (Localhost { port: 8080 }, WebSocket, "GET", "ws://localhost/s", 0),
        (Localhost { port: 8080 }, WebSocket, "GET", "wss://example.org/s", 0),
    ] {
        assert!(matches!(check_request(document, kind, method, url, redirects), Err(BrowserUrlDenial::Denied)), "{url}");
    }
    for kind in [Navigation, Subresource, WebSocket] {
        for url in ["https://example.org/a", "http://localhost:8080/a", "wss://example.org/s",
            "file:///sibling.html", "data:text/html,x", "blob:https://example.org/x", "about:blank"] {
            assert!(matches!(
                check_request(LocalHtml, match &kind { Navigation => Navigation, Subresource => Subresource, WebSocket => WebSocket }, "GET", url, 0),
                Err(BrowserUrlDenial::Denied)
            ), "{url}");
        }
    }
}
