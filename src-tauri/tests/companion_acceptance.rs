//! F3 Companion Deck (`flat_studio::companion`) の独立受け入れテスト。
//!
//! SPEC §8 の種別 A を網羅する。クライアントは std・base64・serde_json だけで書き、
//! 実装の内部に依存しない。

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use flat_core::{Slide, SoundPad};
use flat_studio::companion::{CompanionConfig, CompanionManager, DEFAULT_PORT};
use flat_studio::engine::StudioEngine;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Barrier};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const NOT_RUNNING: &str = "Companion Deck is not running";
const ALREADY_RUNNING: &str = "Companion Deck is already running";

// ---------------------------------------------------------------- ハーネス

fn scene_engine() -> Arc<StudioEngine> {
    let engine = Arc::new(StudioEngine::new());
    engine
        .replace_slides(
            vec![
                Slide::new("s1", "Intro"),
                Slide::new("s2", "Main"),
                Slide::new("s3", "Outro"),
            ],
            "s1",
        )
        .unwrap();
    engine
}

fn test_config(tweak: impl FnOnce(&mut CompanionConfig)) -> CompanionConfig {
    let mut config = CompanionConfig::ephemeral();
    config.auth_failure_delay = Duration::from_millis(5);
    tweak(&mut config);
    config
}

struct Srv {
    mgr: CompanionManager,
    engine: Arc<StudioEngine>,
    port: u16,
    token: String,
}

fn current_token(mgr: &CompanionManager) -> String {
    let url = mgr.access().unwrap().url;
    let (_, token) = url.split_once("#token=").expect("URL は #token= を含む");
    token.to_string()
}

fn start_with(tweak: impl FnOnce(&mut CompanionConfig)) -> Srv {
    let engine = scene_engine();
    let mgr = CompanionManager::new();
    let status = mgr.start(Arc::clone(&engine), test_config(tweak)).unwrap();
    assert!(status.running);
    let port = status.port.expect("起動後は port が入る");
    assert_ne!(port, 0);
    let token = current_token(&mgr);
    Srv {
        mgr,
        engine,
        port,
        token,
    }
}

fn srv() -> Srv {
    start_with(|_| {})
}

fn output_srv() -> Srv {
    start_with(|c| c.allow_output_control = true)
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    raw: Vec<u8>,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("本文は JSON")
    }

    fn raw_text(&self) -> String {
        String::from_utf8_lossy(&self.raw).into_owned()
    }
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("接続できる");
    stream.set_read_timeout(Some(READ_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(READ_TIMEOUT)).unwrap();
    stream
}

/// EOF またはエラーまで読む。受信済みのデータは保持する。
fn read_all(stream: &mut TcpStream) -> Vec<u8> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                panic!("サーバーが {READ_TIMEOUT:?} 以内に接続を閉じなかった")
            }
            Err(_) => break,
        }
    }
    data
}

fn parse(raw: Vec<u8>) -> Option<Resp> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8(raw[..split].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let body = raw[split + 4..].to_vec();
    Some(Resp {
        status,
        headers,
        body,
        raw,
    })
}

fn try_send(port: u16, bytes: &[u8]) -> Option<Resp> {
    let mut stream = connect(port);
    // サーバーが先に応答して閉じる場合があるので、書き込み失敗は無視して読む。
    let _ = stream.write_all(bytes);
    parse(read_all(&mut stream))
}

fn send(port: u16, bytes: &[u8]) -> Resp {
    try_send(port, bytes).expect("HTTP 応答が返る")
}

fn build(method: &str, path: &str, headers: &[String], body: &[u8]) -> Vec<u8> {
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    for header in headers {
        head.push_str(header);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    out
}

impl Srv {
    fn host(&self) -> String {
        format!("Host: 127.0.0.1:{}", self.port)
    }

    fn auth(&self) -> String {
        format!("X-Deck-Token: {}", self.token)
    }

    /// Host だけを自動で付けるリクエスト。
    fn request(&self, method: &str, path: &str, extra: &[String], body: &[u8]) -> Resp {
        let mut headers = vec![self.host()];
        headers.extend_from_slice(extra);
        send(self.port, &build(method, path, &headers, body))
    }

    fn state_with(&self, extra: &[String]) -> Resp {
        self.request("GET", "/api/state", extra, b"")
    }

    fn state(&self) -> Value {
        let resp = self.state_with(&[self.auth()]);
        assert_eq!(resp.status, 200, "{}", resp.raw_text());
        resp.json()
    }

    fn post_headers(len: usize) -> Vec<String> {
        vec![
            "Content-Type: application/json".to_string(),
            format!("Content-Length: {len}"),
        ]
    }

    fn post_with(&self, extra: &[String], body: &[u8]) -> Resp {
        let mut headers = Self::post_headers(body.len());
        headers.extend_from_slice(extra);
        self.request("POST", "/api/action", &headers, body)
    }

    fn action_bytes(&self, body: &[u8]) -> Resp {
        self.post_with(&[self.auth()], body)
    }

    fn action(&self, body: Value) -> Resp {
        self.action_bytes(body.to_string().as_bytes())
    }

    fn ok(&self, body: Value) -> u64 {
        let resp = self.action(body);
        assert_eq!(resp.status, 200, "{}", resp.raw_text());
        let value = resp.json();
        assert_eq!(value["ok"], json!(true));
        assert_keys(&value, &["ok", "revision"]);
        value["revision"].as_u64().expect("revision は整数")
    }

    fn revision(&self) -> u64 {
        self.mgr.status().revision
    }
}

fn assert_error(resp: &Resp, status: u16, code: &str) {
    assert_eq!(resp.status, status, "{}", resp.raw_text());
    assert_eq!(resp.json(), json!({ "error": code }));
}

fn assert_keys(value: &Value, expected: &[&str]) {
    let actual: BTreeSet<&str> = value
        .as_object()
        .unwrap_or_else(|| panic!("オブジェクトでない: {value}"))
        .keys()
        .map(String::as_str)
        .collect();
    let expected: BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(actual, expected);
}

fn assert_common_headers(resp: &Resp) {
    assert_eq!(resp.header("connection"), Some("close"));
    assert_eq!(resp.header("cache-control"), Some("no-store"));
    assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(resp.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(
        resp.header("cross-origin-resource-policy"),
        Some("same-origin")
    );
    assert_eq!(
        resp.header("content-length"),
        Some(resp.body.len().to_string().as_str())
    );
    assert!(
        !resp
            .headers
            .iter()
            .any(|(k, _)| k.to_ascii_lowercase().starts_with("access-control-")),
        "CORS ヘッダーがある: {}",
        resp.raw_text()
    );
}

/// プロジェクト JSON を書き換えて読み込み直し、任意の固定データを作る。
fn mutate_project(engine: &StudioEngine, mutate: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_str(&engine.export_project_json().unwrap()).unwrap();
    if value.get("slides").is_some() {
        mutate(&mut value);
    } else {
        mutate(&mut value["project"]);
    }
    engine.import_project_json(&value.to_string()).unwrap();
}

fn comment(id: &str, message: &str, pinned: bool) -> Value {
    json!({
        "id": id, "author": "A", "message": message,
        "platform": "youtube", "timestamp_ms": 0, "pinned": pinned
    })
}

fn add_chime(engine: &StudioEngine, id: &str, name: &str) {
    let pad: SoundPad = serde_json::from_value(json!({
        "id": id, "name": name, "kind": { "type": "chime" }, "gain_db": 0.0,
        "routing": { "monitor": true, "stream": false, "record": false }
    }))
    .unwrap();
    engine.upsert_sound_pad(pad).unwrap();
}

fn pinned_ids(engine: &StudioEngine) -> Vec<String> {
    engine
        .get_project()
        .comments
        .iter()
        .filter(|c| c.pinned)
        .map(|c| c.id.to_string())
        .collect()
}

fn program_is(engine: &StudioEngine, id: &str) -> bool {
    format!("{:?}", engine.get_studio_mode().program_slide_id).contains(&format!("\"{id}\""))
}

// ---------------------------------------------------------------- 8.1 ライフサイクルと設定

#[test]
fn config_defaults_to_loopback_without_output_control() {
    let config = CompanionConfig::ephemeral();
    assert_eq!(DEFAULT_PORT, 4466);
    assert_eq!(config.port, 0);
    assert!(!config.allow_lan);
    assert!(!config.allow_output_control);
    assert_eq!(config.io_timeout, Duration::from_secs(5));
    assert_eq!(config.auth_failure_delay, Duration::from_millis(200));
    let mgr = CompanionManager::new();
    let status = mgr.start(scene_engine(), config).unwrap();
    assert!(!status.allow_lan);
    assert!(!status.allow_output_control);
    let address = status.address.expect("address が入る");
    assert!(address.starts_with("127.0.0.1:"), "{address}");
}

#[test]
fn config_accepts_port_boundaries() {
    for port in [0u16, 1024, 65535] {
        let config = CompanionConfig::new(port, false, false).unwrap();
        assert_eq!(config.port, port);
    }
    for port in [1u16, 1023] {
        assert!(CompanionConfig::new(port, false, false).is_err(), "{port}");
    }
}

#[test]
fn start_rejects_reserved_port_set_directly() {
    let mgr = CompanionManager::new();
    let config = test_config(|c| c.port = 80);
    assert!(mgr.start(scene_engine(), config).is_err());
    let status = mgr.status();
    assert!(!status.running);
    assert_eq!(status.port, None);
    assert_eq!(status.address, None);
    assert!(!status.allow_lan);
    assert!(!status.allow_output_control);
    assert!(!status.client_active);
}

#[test]
fn second_start_fails_and_keeps_first_token_valid() {
    let s = srv();
    let error = s
        .mgr
        .start(Arc::clone(&s.engine), test_config(|_| {}))
        .unwrap_err();
    assert_eq!(error, ALREADY_RUNNING);
    assert_eq!(current_token(&s.mgr), s.token);
    assert_eq!(s.state_with(&[s.auth()]).status, 200);
}

#[test]
fn concurrent_starts_leave_exactly_one_server() {
    let mgr = Arc::new(CompanionManager::new());
    let engine = scene_engine();
    let barrier = Arc::new(Barrier::new(8));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let (mgr, engine, barrier) =
                (Arc::clone(&mgr), Arc::clone(&engine), Arc::clone(&barrier));
            thread::spawn(move || {
                barrier.wait();
                mgr.start(engine, test_config(|_| {}))
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    for result in &results {
        if let Err(error) = result {
            assert_eq!(error, ALREADY_RUNNING);
        }
    }
    let port = mgr.status().port.unwrap();
    mgr.stop();
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[test]
fn bind_failure_returns_fixed_message() {
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let mgr = CompanionManager::new();
    let error = mgr
        .start(scene_engine(), test_config(|c| c.port = port))
        .unwrap_err();
    assert_eq!(error, "Cannot start companion server");
    assert!(!mgr.status().running);
}

#[test]
fn stop_is_idempotent_and_releases_port() {
    let s = srv();
    assert!(!s.mgr.stop().running);
    let second = s.mgr.stop();
    assert!(!second.running);
    assert_eq!(second.port, None);
    assert_eq!(second.address, None);
    let restarted = s
        .mgr
        .start(Arc::clone(&s.engine), test_config(|c| c.port = s.port))
        .unwrap();
    assert_eq!(restarted.port, Some(s.port));
}

#[test]
fn drop_stops_server() {
    let s = srv();
    let port = s.port;
    drop(s);
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[test]
fn restart_issues_new_token_and_keeps_revision() {
    let mut s = srv();
    let before = s.ok(json!({ "type": "select_slide", "slideId": "s2" }));
    assert!(before > 0);
    let old = s.auth();
    s.mgr.stop();
    assert!(s.mgr.status().revision >= before);
    let status = s
        .mgr
        .start(Arc::clone(&s.engine), test_config(|_| {}))
        .unwrap();
    assert!(status.revision >= before);
    s.port = status.port.unwrap();
    let new_token = current_token(&s.mgr);
    assert_ne!(new_token, s.token);
    s.token = new_token;
    assert_error(&s.state_with(&[old]), 401, "unauthorized");
    assert!(s.state()["revision"].as_u64().unwrap() >= before);
}

#[test]
fn access_and_rotate_fail_when_stopped() {
    let mgr = CompanionManager::new();
    assert_eq!(mgr.access().unwrap_err(), NOT_RUNNING);
    assert_eq!(mgr.rotate_token().unwrap_err(), NOT_RUNNING);
    mgr.start(scene_engine(), test_config(|_| {})).unwrap();
    mgr.stop();
    assert_eq!(mgr.access().unwrap_err(), NOT_RUNNING);
    assert_eq!(mgr.rotate_token().unwrap_err(), NOT_RUNNING);
}

// ---------------------------------------------------------------- 8.2 認証とセキュリティ

#[test]
fn access_url_has_fragment_token_of_43_base64url_chars() {
    let s = srv();
    let prefix = format!("http://127.0.0.1:{}/#token=", s.port);
    let url = s.mgr.access().unwrap().url;
    assert!(url.starts_with(&prefix), "URL の形式が違う");
    let mut seen = HashSet::new();
    let check = |token: &str| {
        assert_eq!(token.len(), 43);
        assert!(token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    };
    check(&s.token);
    seen.insert(s.token.clone());
    for _ in 0..100 {
        s.mgr.rotate_token().unwrap();
        let token = current_token(&s.mgr);
        check(&token);
        assert!(seen.insert(token), "トークンが重複した");
    }
}

#[test]
fn api_requires_token() {
    let s = srv();
    let mut one_off = s.token.clone();
    let last = one_off.pop().unwrap();
    one_off.push(if last == 'A' { 'B' } else { 'A' });
    let variants: Vec<Vec<String>> = vec![
        vec![],
        vec!["X-Deck-Token: ".to_string()],
        vec!["Authorization: Bearer ".to_string()],
        vec![format!("X-Deck-Token: {one_off}")],
        vec![format!("X-Deck-Token: {}", &s.token[..42])],
        vec![format!("X-Deck-Token: {}A", s.token)],
        vec![format!("Authorization: Bearer {one_off}")],
    ];
    let body = json!({ "type": "select_slide", "slideId": "s2" }).to_string();
    for headers in &variants {
        assert_error(&s.state_with(headers), 401, "unauthorized");
        assert_error(&s.post_with(headers, body.as_bytes()), 401, "unauthorized");
    }
    assert_eq!(s.engine.selected_slide_id().as_deref(), Some("s1"));
    assert_eq!(s.revision(), 0);
}

#[test]
fn accepts_deck_header_or_bearer() {
    let s = srv();
    for header in [
        format!("X-Deck-Token: {}", s.token),
        format!("Authorization: Bearer {}", s.token),
        format!("authorization: bearer {}", s.token),
        format!("Authorization: BEARER {}", s.token),
    ] {
        assert_eq!(s.state_with(&[header]).status, 200);
    }
}

#[test]
fn conflicting_credentials_are_rejected() {
    let s = srv();
    let wrong = "A".repeat(43);
    let good_deck = s.auth();
    let good_bearer = format!("Authorization: Bearer {}", s.token);
    assert_eq!(
        s.state_with(&[good_deck.clone(), good_bearer.clone()]).status,
        200
    );
    assert_error(
        &s.state_with(&[good_deck.clone(), format!("Authorization: Bearer {wrong}")]),
        401,
        "unauthorized",
    );
    assert_error(
        &s.state_with(&[format!("X-Deck-Token: {wrong}"), good_bearer.clone()]),
        401,
        "unauthorized",
    );
    assert_error(
        &s.state_with(&[good_deck.clone(), good_deck]),
        400,
        "bad_request",
    );
    assert_error(
        &s.state_with(&[good_bearer.clone(), good_bearer]),
        400,
        "bad_request",
    );
}

#[test]
fn token_in_query_cookie_or_body_is_not_accepted() {
    let s = srv();
    let query = format!("/api/state?token={}", s.token);
    assert_error(&s.request("GET", &query, &[], b""), 401, "unauthorized");
    assert_error(
        &s.state_with(&[format!(
            "Cookie: token={t}; X-Deck-Token={t}",
            t = s.token
        )]),
        401,
        "unauthorized",
    );
    let body = json!({ "type": "add_marker", "token": s.token }).to_string();
    assert_error(&s.post_with(&[], body.as_bytes()), 401, "unauthorized");
    assert!(s.engine.get_project().highlights.is_empty());
}

#[test]
fn unauthorized_response_is_delayed_and_never_echoes_token() {
    let delay = Duration::from_millis(300);
    let s = start_with(|c| c.auth_failure_delay = delay);
    let wrong = "Z9".repeat(21) + "q";
    let started = Instant::now();
    let resp = s.state_with(&[format!("X-Deck-Token: {wrong}")]);
    assert!(started.elapsed() >= delay, "{:?}", started.elapsed());
    assert_error(&resp, 401, "unauthorized");
    assert!(!resp.raw_text().contains(&wrong));
    assert!(!resp.raw_text().contains(&s.token));
}

#[test]
fn unknown_api_path_is_401_without_token_and_404_with_token() {
    let s = srv();
    assert_error(
        &s.request("GET", "/api/unknown", &[], b""),
        401,
        "unauthorized",
    );
    assert_error(
        &s.request("GET", "/api/unknown", &[s.auth()], b""),
        404,
        "not_found",
    );
}

#[test]
fn foreign_and_null_origin_are_forbidden() {
    let s = srv();
    let body = json!({ "type": "select_slide", "slideId": "s2" }).to_string();
    for origin in [
        "http://evil.example".to_string(),
        "null".to_string(),
        format!("http://127.0.0.1:{}", s.port.wrapping_add(1)),
        format!("https://127.0.0.1:{}", s.port),
        format!("http://localhost:{}", s.port),
    ] {
        let headers = [s.auth(), format!("Origin: {origin}")];
        assert_error(&s.state_with(&headers), 403, "forbidden");
        assert_error(&s.post_with(&headers, body.as_bytes()), 403, "forbidden");
    }
    assert_eq!(s.engine.selected_slide_id().as_deref(), Some("s1"));
    assert_eq!(s.revision(), 0);
}

#[test]
fn same_origin_and_missing_origin_are_allowed() {
    let s = srv();
    assert_eq!(s.state_with(&[s.auth()]).status, 200);
    let origin = format!("Origin: http://127.0.0.1:{}", s.port);
    assert_eq!(s.state_with(&[s.auth(), origin]).status, 200);
    let localhost = build(
        "GET",
        "/api/state",
        &[
            format!("Host: localhost:{}", s.port),
            format!("Origin: http://localhost:{}", s.port),
            s.auth(),
        ],
        b"",
    );
    assert_eq!(send(s.port, &localhost).status, 200);
}

#[test]
fn no_response_contains_cors_headers() {
    let s = srv();
    let origin = "Origin: http://evil.example".to_string();
    let responses = [
        (200, s.state_with(&[s.auth()])),
        (200, s.request("GET", "/", &[], b"")),
        (401, s.state_with(&[])),
        (403, s.state_with(&[s.auth(), origin])),
        (404, s.request("GET", "/nope", &[], b"")),
        (405, s.request("POST", "/", &[], b"")),
        (405, s.request("OPTIONS", "/api/state", &[s.auth()], b"")),
        (405, s.request("OPTIONS", "/", &[], b"")),
    ];
    for (status, resp) in &responses {
        assert_eq!(resp.status, *status, "{}", resp.raw_text());
        assert_common_headers(resp);
    }
}

#[test]
fn host_header_is_validated() {
    let s = srv();
    let get = |hosts: &[String]| {
        let mut headers = hosts.to_vec();
        headers.push(s.auth());
        send(s.port, &build("GET", "/api/state", &headers, b""))
    };
    assert_eq!(get(&[s.host()]).status, 200);
    assert_eq!(get(&[format!("Host: localhost:{}", s.port)]).status, 200);
    assert_error(
        &get(&[format!("Host: evil.example:{}", s.port)]),
        403,
        "forbidden",
    );
    assert_error(
        &get(&[format!("Host: 127.0.0.1:{}", s.port.wrapping_add(1))]),
        403,
        "forbidden",
    );
    assert_error(&get(&["Host: 127.0.0.1".to_string()]), 403, "forbidden");
    assert_error(&get(&[]), 400, "bad_request");
    assert_error(&get(&[s.host(), s.host()]), 400, "bad_request");
}

#[test]
fn rotate_invalidates_previous_token_immediately() {
    let mut s = srv();
    let old = s.auth();
    let status = s.mgr.rotate_token().unwrap();
    assert!(status.running);
    assert_error(&s.state_with(std::slice::from_ref(&old)), 401, "unauthorized");
    s.token = current_token(&s.mgr);
    assert_ne!(s.auth(), old);
    assert_eq!(s.state_with(&[s.auth()]).status, 200);
}

#[test]
fn rotate_during_body_upload_rejects_old_token_action() {
    let s = srv();
    let body = json!({ "type": "select_slide", "slideId": "s2" }).to_string();
    let mut headers = vec![s.host(), s.auth()];
    headers.extend(Srv::post_headers(body.len()));
    let head = build("POST", "/api/action", &headers, b"");
    let (first, rest) = body.as_bytes().split_at(10);
    let mut stream = connect(s.port);
    stream.write_all(&head).unwrap();
    stream.write_all(first).unwrap();
    sleep(Duration::from_millis(200));
    s.mgr.rotate_token().unwrap();
    stream.write_all(rest).unwrap();
    let resp = parse(read_all(&mut stream)).expect("応答が返る");
    assert_error(&resp, 401, "unauthorized");
    assert_eq!(s.engine.selected_slide_id().as_deref(), Some("s1"));
    assert_eq!(s.revision(), 0);
}

#[test]
fn status_debug_and_errors_never_contain_token() {
    let s = srv();
    s.state();
    let status = s.mgr.status();
    let json_value = serde_json::to_value(&status).unwrap();
    assert_keys(
        &json_value,
        &[
            "running",
            "port",
            "address",
            "allowLan",
            "allowOutputControl",
            "clientActive",
            "revision",
            "lastRecordingPath",
            "lastError",
        ],
    );
    assert_eq!(json_value["clientActive"], json!(true));
    assert!(!json_value.to_string().contains(&s.token));
    assert!(!format!("{status:?}").contains(&s.token));

    let debug = format!("{:?}", s.mgr.access().unwrap());
    assert!(!debug.contains(&s.token));
    assert!(debug.contains("***"));

    let error = s
        .mgr
        .start(Arc::clone(&s.engine), test_config(|_| {}))
        .unwrap_err();
    assert!(!error.contains(&s.token));
    let not_found = s.action(json!({ "type": "play_sound", "padId": "none" }));
    assert!(!not_found.raw_text().contains(&s.token));
    s.mgr.stop();
    assert!(!s.mgr.access().unwrap_err().contains(&s.token));
    assert!(!s.mgr.rotate_token().unwrap_err().contains(&s.token));
    assert!(!format!("{:?}", s.mgr.status()).contains(&s.token));
}

#[test]
fn project_json_never_contains_companion_data() {
    let s = output_srv();
    s.ok(json!({ "type": "select_slide", "slideId": "s2" }));
    s.ok(json!({ "type": "add_marker", "label": "見せ場" }));
    let project = s.engine.export_project_json().unwrap();
    assert!(!project.contains(&s.token));
    let lower = project.to_ascii_lowercase();
    for needle in [
        "companion",
        "allowoutputcontrol",
        "allow_output_control",
        "allowlan",
        "allow_lan",
    ] {
        assert!(!lower.contains(needle), "{needle}");
    }
}

#[test]
fn companion_source_has_no_print_macros() {
    let source = include_str!("../src/companion.rs");
    for needle in ["println!", "eprintln!", "dbg!"] {
        assert!(!source.contains(needle), "{needle}");
    }
}

// ---------------------------------------------------------------- 8.3 HTTP の境界

#[test]
fn header_limit_boundary() {
    let s = srv();
    // リクエスト行から終端の空行までを含めて指定の長さにする。
    let request = |total: usize| {
        let base = build(
            "GET",
            "/api/state",
            &[s.host(), s.auth(), "X-Pad: ".to_string()],
            b"",
        );
        let pad = "a".repeat(total - base.len());
        let out = build(
            "GET",
            "/api/state",
            &[s.host(), s.auth(), format!("X-Pad: {pad}")],
            b"",
        );
        assert_eq!(out.len(), total);
        out
    };
    assert_eq!(send(s.port, &request(8192)).status, 200);
    assert_error(&send(s.port, &request(8193)), 431, "header_too_large");
}

#[test]
fn body_limit_boundary() {
    let s = srv();
    let padded = |len: usize| {
        let mut body = r#"{"type":"add_marker"}"#.to_string();
        body.push_str(&" ".repeat(len - body.len()));
        body.into_bytes()
    };
    assert_eq!(s.action_bytes(&padded(4096)).status, 200);
    assert_error(&s.action_bytes(&padded(4097)), 413, "payload_too_large");
    assert_eq!(s.engine.get_project().highlights.len(), 1);
}

#[test]
fn malformed_requests_are_rejected() {
    let s = srv();
    let host = s.host();
    let auth = s.auth();
    let port = s.port;
    let mut non_utf8 = format!("GET /api/state HTTP/1.1\r\n{host}\r\n{auth}\r\nX-Bad: ").into_bytes();
    non_utf8.extend_from_slice(&[0xff, 0xfe]);
    non_utf8.extend_from_slice(b"\r\n\r\n");
    let cases: Vec<Vec<u8>> = vec![
        format!("GET /api/state HTTP/1.0\r\n{host}\r\n{auth}\r\n\r\n").into_bytes(),
        format!("GARBAGE\r\n{host}\r\n\r\n").into_bytes(),
        format!("GET /api/state HTTP/1.1\r\n{host}\r\nNoColonHere\r\n{auth}\r\n\r\n").into_bytes(),
        non_utf8,
        build(
            "POST",
            "/api/action",
            &[
                host.clone(),
                auth.clone(),
                "Content-Type: application/json".to_string(),
                "Content-Length: 2".to_string(),
                "Content-Length: 2".to_string(),
            ],
            b"{}",
        ),
        build(
            "POST",
            "/api/action",
            &[
                host.clone(),
                auth.clone(),
                "Content-Type: application/json".to_string(),
                "Transfer-Encoding: chunked".to_string(),
            ],
            b"0\r\n\r\n",
        ),
    ];
    for case in &cases {
        assert_error(&send(port, case), 400, "bad_request");
    }
}

#[test]
fn post_requires_length_and_json_content_type() {
    let s = srv();
    let body = br#"{"type":"add_marker"}"#;
    let length = format!("Content-Length: {}", body.len());
    let no_length = s.request(
        "POST",
        "/api/action",
        &[s.auth(), "Content-Type: application/json".to_string()],
        b"",
    );
    assert_error(&no_length, 411, "length_required");
    let wrong_type = s.request(
        "POST",
        "/api/action",
        &[
            s.auth(),
            "Content-Type: text/plain".to_string(),
            length.clone(),
        ],
        body,
    );
    assert_error(&wrong_type, 415, "unsupported_media_type");
    let no_type = s.request("POST", "/api/action", &[s.auth(), length.clone()], body);
    assert_error(&no_type, 415, "unsupported_media_type");
    assert!(s.engine.get_project().highlights.is_empty());
    let with_charset = s.request(
        "POST",
        "/api/action",
        &[
            s.auth(),
            "Content-Type: application/json; charset=utf-8".to_string(),
            length,
        ],
        body,
    );
    assert_eq!(with_charset.status, 200);
}

#[test]
fn wrong_method_returns_405_with_allow() {
    let s = srv();
    for (method, path, headers, allow) in [
        ("POST", "/", vec![], "GET"),
        ("POST", "/api/state", vec![s.auth()], "GET"),
        ("GET", "/api/action", vec![s.auth()], "POST"),
    ] {
        let resp = s.request(method, path, &headers, b"");
        assert_error(&resp, 405, "method_not_allowed");
        assert_eq!(resp.header("allow"), Some(allow), "{method} {path}");
    }
}

#[test]
fn slow_request_hits_absolute_deadline() {
    let s = start_with(|c| c.io_timeout = Duration::from_millis(500));
    let mut stream = connect(s.port);
    let mut writer = stream.try_clone().unwrap();
    let started = Instant::now();
    let trickle = thread::spawn(move || {
        if writer.write_all(b"GET /api/state HTTP/1.1\r\nX-Slow: ").is_err() {
            return;
        }
        for _ in 0..50 {
            sleep(Duration::from_millis(100));
            if writer.write_all(b"a").is_err() {
                break;
            }
        }
    });
    let data = read_all(&mut stream);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(2500), "{elapsed:?}");
    if !data.is_empty() {
        let resp = parse(data).expect("HTTP 応答");
        assert_error(&resp, 408, "timeout");
    }
    let _ = stream.shutdown(Shutdown::Both);
    trickle.join().unwrap();
}

#[test]
fn connection_limit_per_ip_returns_429_and_recovers() {
    let s = start_with(|c| c.io_timeout = Duration::from_secs(10));
    let idle: Vec<TcpStream> = (0..8).map(|_| connect(s.port)).collect();
    sleep(Duration::from_millis(300));
    let mut ninth = connect(s.port);
    let resp = parse(read_all(&mut ninth)).expect("429 が返る");
    assert_error(&resp, 429, "too_many_requests");
    assert_eq!(resp.header("retry-after"), Some("1"));
    drop(ninth);
    drop(idle);

    let request = build("GET", "/api/state", &[s.host(), s.auth()], b"");
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        if try_send(s.port, &request).is_some_and(|r| r.status == 200) {
            break;
        }
        assert!(Instant::now() < end, "接続枠が解放されない");
        sleep(Duration::from_millis(50));
    }
}

#[test]
fn rejected_large_body_still_receives_response() {
    let s = srv();
    let length = 1024 * 1024;
    let mut headers = vec![s.host(), s.auth()];
    headers.extend(Srv::post_headers(length));
    let head = build("POST", "/api/action", &headers, b"");
    let mut stream = connect(s.port);
    stream.write_all(&head).unwrap();
    let mut writer = stream.try_clone().unwrap();
    let upload = thread::spawn(move || {
        let chunk = [b' '; 1024];
        for _ in 0..1024 {
            if writer.write_all(&chunk).is_err() {
                break;
            }
        }
    });
    let resp = parse(read_all(&mut stream)).expect("413 を読める");
    assert_error(&resp, 413, "payload_too_large");
    let _ = stream.shutdown(Shutdown::Both);
    upload.join().unwrap();
}

#[test]
fn stop_with_idle_connections_finishes_promptly() {
    let long = |c: &mut CompanionConfig| {
        c.io_timeout = Duration::from_secs(10);
        c.auth_failure_delay = Duration::from_secs(10);
    };
    // (無通信の接続数, 認証遅延中の接続数)
    for (idle_count, delayed_count) in [(8, 0), (4, 4), (0, 8)] {
        let s = start_with(long);
        let idle: Vec<TcpStream> = (0..idle_count).map(|_| connect(s.port)).collect();
        let request = build("GET", "/api/state", &[s.host()], b"");
        let delayed: Vec<TcpStream> = (0..delayed_count)
            .map(|_| {
                let mut stream = connect(s.port);
                stream.write_all(&request).unwrap();
                stream
            })
            .collect();
        sleep(Duration::from_millis(300));
        let started = Instant::now();
        assert!(!s.mgr.stop().running);
        assert!(
            started.elapsed() <= Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert!(TcpStream::connect(("127.0.0.1", s.port)).is_err());
        drop(idle);
        drop(delayed);
    }
}

fn root_page(s: &Srv) -> (Resp, String) {
    let resp = s.request("GET", "/", &[], b"");
    assert_eq!(resp.status, 200, "{}", resp.raw_text());
    let html = String::from_utf8(resp.body.clone()).expect("UTF-8");
    (resp, html)
}

fn csp_directives(resp: &Resp) -> Vec<(String, Vec<String>)> {
    resp.header("content-security-policy")
        .expect("CSP がある")
        .split(';')
        .filter_map(|part| {
            let mut words = part.split_whitespace();
            let name = words.next()?.to_string();
            Some((name, words.map(str::to_string).collect()))
        })
        .collect()
}

fn directive<'a>(directives: &'a [(String, Vec<String>)], name: &str) -> &'a [String] {
    directives
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_slice())
        .unwrap_or_else(|| panic!("CSP に {name} がない"))
}

/// `<tag ...>` の中身を取り出し、残りの HTML(開始タグは保持)も返す。
fn split_blocks(html: &str, tag: &str) -> (Vec<String>, String) {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut blocks = Vec::new();
    let mut outside = String::new();
    let mut cursor = 0;
    while let Some(found) = lower[cursor..].find(&open) {
        let start = cursor + found;
        let content = start + lower[start..].find('>').expect("開始タグが閉じる") + 1;
        let end = content + lower[content..].find(&close).expect("終了タグがある");
        outside.push_str(&html[cursor..content]);
        blocks.push(html[content..end].to_string());
        cursor = end;
    }
    outside.push_str(&html[cursor..]);
    (blocks, outside)
}

#[test]
fn root_serves_self_contained_html_with_strict_csp() {
    let s = srv();
    let (resp, html) = root_page(&s);
    assert_common_headers(&resp);
    assert_eq!(
        resp.header("content-type").map(str::to_ascii_lowercase),
        Some("text/html; charset=utf-8".to_string())
    );
    assert_eq!(resp.header("x-frame-options"), Some("DENY"));

    let csp = csp_directives(&resp);
    for (name, value) in [
        ("default-src", "'none'"),
        ("connect-src", "'self'"),
        ("img-src", "data:"),
        ("base-uri", "'none'"),
        ("form-action", "'none'"),
        ("frame-ancestors", "'none'"),
    ] {
        assert_eq!(directive(&csp, name), [value], "{name}");
    }
    for name in ["script-src", "style-src"] {
        let sources = directive(&csp, name);
        assert_eq!(sources.len(), 1, "{name}");
        assert!(sources[0].starts_with("'sha256-"), "{name}");
    }
    assert_eq!(csp.len(), 8);

    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("http://"));
    assert!(!lower.contains("https://"));
    assert!(!html.contains(&s.token));
    let (_, without_script) = split_blocks(&html, "script");
    let (_, markup) = split_blocks(&without_script, "style");
    let markup = markup.to_ascii_lowercase();
    for attr in ["src=", "href="] {
        for (index, _) in markup.match_indices(attr) {
            let value = markup[index + attr.len()..].trim_start_matches(['"', '\'']);
            assert!(
                value.starts_with('#') || value.starts_with("data:"),
                "外部参照がある: {attr}{}",
                value.chars().take(40).collect::<String>()
            );
        }
    }
}

/// 依存を追加できないため、テスト側で SHA-256 を実装する。
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in message.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let [a, b, c, d, e, f, g, hh] = v;
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (state, value) in h.iter_mut().zip(v) {
            *state = state.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, word) in out.chunks_mut(4).zip(h) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[test]
fn csp_hashes_match_inline_blocks() {
    assert_eq!(
        B64.encode(sha256(b"abc")),
        "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0="
    );
    let s = srv();
    let (resp, html) = root_page(&s);
    let csp = csp_directives(&resp);
    for (tag, name) in [("script", "script-src"), ("style", "style-src")] {
        let (blocks, _) = split_blocks(&html, tag);
        assert_eq!(blocks.len(), 1, "{tag}");
        let expected = format!("'sha256-{}'", B64.encode(sha256(blocks[0].as_bytes())));
        assert_eq!(directive(&csp, name), [expected], "{name}");
    }
}

// ---------------------------------------------------------------- 8.4 state

fn set_comments(engine: &StudioEngine, comments: Vec<Value>) {
    mutate_project(engine, |p| p["comments"] = Value::Array(comments));
}

fn ids(items: &Value) -> Vec<String> {
    items
        .as_array()
        .expect("配列")
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn state_has_exact_shape() {
    let s = srv();
    add_chime(&s.engine, "p1", "拍手");
    set_comments(&s.engine, vec![comment("c1", "こんにちは", false)]);
    let state = s.state();
    assert_keys(
        &state,
        &[
            "revision",
            "permissions",
            "slides",
            "audio",
            "soundboard",
            "output",
            "chat",
            "truncated",
        ],
    );
    assert_keys(&state["permissions"], &["outputControl"]);
    assert_eq!(state["permissions"]["outputControl"], json!(false));
    assert_keys(&state["slides"], &["activeId", "items"]);
    assert_eq!(ids(&state["slides"]["items"]), ["s1", "s2", "s3"]);
    for item in state["slides"]["items"].as_array().unwrap() {
        assert_keys(item, &["id", "name"]);
    }
    let audio = state["audio"].as_array().unwrap();
    assert!(!audio.is_empty());
    for item in audio {
        assert_keys(item, &["id", "name", "muted"]);
        assert!(item["muted"].is_boolean());
    }
    let pads = state["soundboard"].as_array().unwrap();
    assert!(pads.iter().any(|p| p["id"] == "p1" && p["name"] == "拍手"));
    for item in pads {
        assert_keys(item, &["id", "name"]);
    }
    assert_keys(&state["output"], &["recording", "streaming"]);
    assert_keys(
        &state["output"]["recording"],
        &[
            "live",
            "paused",
            "elapsedMs",
            "droppedFrames",
            "dropRatePercent",
        ],
    );
    assert_keys(
        &state["output"]["streaming"],
        &[
            "live",
            "startable",
            "elapsedMs",
            "droppedFrames",
            "dropRatePercent",
        ],
    );
    assert_eq!(state["output"]["recording"]["live"], json!(false));
    assert_eq!(
        state["output"]["recording"]["dropRatePercent"].as_f64(),
        Some(0.0)
    );
    assert_keys(
        &state["chat"][0],
        &[
            "id",
            "author",
            "message",
            "platform",
            "timestampMs",
            "pinned",
        ],
    );
    assert_eq!(state["truncated"], json!(false));
    assert_eq!(state["revision"], json!(0));
}

#[test]
fn state_never_exposes_secrets_or_paths() {
    let s = srv();
    mutate_project(&s.engine, |p| {
        p["output"]["rtmp_url"] = json!("rtmp://CANARY-RTMP.invalid/live/CANARY-KEY");
        p["output"]["record_path"] = json!("/tmp/CANARY-RECORD/out.mp4");
        p["audio_sources"][0]["device_spec"] = json!("CANARY-DEVICE");
        p["slides"][0]["layers"] = json!([{
            "id": "layer-1", "name": "CANARY-LAYER-NAME", "group_id": null,
            "transform": {
                "x": 0.0, "y": 0.0, "width": 100.0, "height": 100.0, "opacity": 1.0,
                "corner_radius": 0.0, "rotation": 0.0, "z_index": 0, "visible": true,
                "locked": false, "blur_radius": 0.0,
                "crop": { "left": 0.0, "top": 0.0, "right": 0.0, "bottom": 0.0 }
            },
            "kind": { "kind": "text", "text": "CANARY-LAYER-TEXT", "font_size": 32.0, "color": "#ffffff" }
        }]);
    });
    let pad: SoundPad = serde_json::from_value(json!({
        "id": "p-file", "name": "効果音",
        "kind": { "type": "file", "path": "/tmp/CANARY-SOUND.wav" }, "gain_db": 0.0,
        "routing": { "monitor": true, "stream": false, "record": false }
    }))
    .unwrap();
    s.engine.upsert_sound_pad(pad).unwrap();
    let source = s.engine.export_project_json().unwrap();
    for canary in [
        "CANARY-RTMP",
        "CANARY-RECORD",
        "CANARY-DEVICE",
        "CANARY-LAYER-TEXT",
        "CANARY-SOUND",
    ] {
        assert!(source.contains(canary), "前提データが入っていない: {canary}");
    }
    let resp = s.state_with(&[s.auth()]);
    assert_eq!(resp.status, 200);
    assert!(!resp.raw_text().contains("CANARY"), "{}", resp.raw_text());
}

#[test]
fn active_slide_follows_program_in_studio_mode() {
    let s = srv();
    s.engine.select_slide("s2").unwrap();
    assert_eq!(s.state()["slides"]["activeId"], json!("s2"));
    s.engine.set_studio_mode(true);
    s.engine.select_slide("s3").unwrap();
    assert_eq!(s.state()["slides"]["activeId"], json!("s2"));
    s.engine.transition_to_program(None, None);
    assert_eq!(s.state()["slides"]["activeId"], json!("s3"));
}

#[test]
fn chat_returns_latest_50_plus_older_pin_in_order() {
    let s = srv();
    let comments = (0..60)
        .map(|i| comment(&format!("c{i}"), "m", i == 0))
        .collect();
    set_comments(&s.engine, comments);
    let chat = s.state()["chat"].clone();
    let mut expected = vec!["c0".to_string()];
    expected.extend((10..60).map(|i| format!("c{i}")));
    assert_eq!(ids(&chat), expected);
    assert_eq!(chat[0]["pinned"], json!(true));

    // 範囲内のピンは重複させない。
    let comments = (0..60)
        .map(|i| comment(&format!("c{i}"), "m", i == 59))
        .collect();
    set_comments(&s.engine, comments);
    let expected: Vec<String> = (10..60).map(|i| format!("c{i}")).collect();
    assert_eq!(ids(&s.state()["chat"]), expected);
}

#[test]
fn text_limits_count_unicode_scalars() {
    let s = srv();
    let exact_emoji = "😀".repeat(500);
    let exact_japanese = "あ".repeat(500);
    let over = format!("{}超過", "😀".repeat(500));
    set_comments(
        &s.engine,
        vec![
            comment("e", &exact_emoji, false),
            comment("j", &exact_japanese, false),
            json!({
                "id": "o", "author": "名".repeat(65), "message": over,
                "platform": "p".repeat(33), "timestamp_ms": 0, "pinned": false
            }),
        ],
    );
    mutate_project(&s.engine, |p| {
        p["slides"][0]["name"] = json!("ス".repeat(128));
        p["slides"][1]["name"] = json!("ス".repeat(129));
        p["audio_sources"][0]["name"] = json!("🎤".repeat(129));
    });
    add_chime(&s.engine, "p1", &"音".repeat(129));
    let state = s.state();
    assert_eq!(state["chat"][0]["message"], json!(exact_emoji));
    assert_eq!(state["chat"][1]["message"], json!(exact_japanese));
    assert_eq!(state["chat"][2]["message"], json!("😀".repeat(500)));
    assert_eq!(state["chat"][2]["author"], json!("名".repeat(64)));
    assert_eq!(state["chat"][2]["platform"], json!("p".repeat(32)));
    assert_eq!(state["slides"]["items"][0]["name"], json!("ス".repeat(128)));
    assert_eq!(state["slides"]["items"][1]["name"], json!("ス".repeat(128)));
    assert_eq!(state["audio"][0]["name"], json!("🎤".repeat(128)));
    let pad = state["soundboard"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "p1")
        .unwrap();
    assert_eq!(pad["name"], json!("音".repeat(128)));
}

fn set_slide_count(engine: &StudioEngine, count: usize) {
    let slides = (0..count)
        .map(|i| {
            let id = format!("n{i}");
            Slide::new(&id, &id)
        })
        .collect();
    engine.replace_slides(slides, "n0").unwrap();
}

fn set_audio_count(engine: &StudioEngine, count: usize) {
    mutate_project(engine, |p| {
        let template = p["audio_sources"][0].clone();
        p["audio_sources"] = (0..count)
            .map(|i| {
                let mut source = template.clone();
                source["id"] = json!(format!("a{i}"));
                source
            })
            .collect();
    });
}

#[test]
fn list_limits_and_oversized_ids_set_truncated() {
    let s = srv();
    set_slide_count(&s.engine, 500);
    set_audio_count(&s.engine, 500);
    let state = s.state();
    assert_eq!(state["slides"]["items"].as_array().unwrap().len(), 500);
    assert_eq!(state["audio"].as_array().unwrap().len(), 500);
    assert_eq!(state["truncated"], json!(false));

    set_slide_count(&s.engine, 501);
    let state = s.state();
    let expected: Vec<String> = (0..500).map(|i| format!("n{i}")).collect();
    assert_eq!(ids(&state["slides"]["items"]), expected);
    assert_eq!(state["truncated"], json!(true));

    set_slide_count(&s.engine, 2);
    set_audio_count(&s.engine, 501);
    let state = s.state();
    let expected: Vec<String> = (0..500).map(|i| format!("a{i}")).collect();
    assert_eq!(ids(&state["audio"]), expected);
    assert_eq!(state["truncated"], json!(true));

    set_audio_count(&s.engine, 1);
    let at_limit = "i".repeat(256);
    set_comments(&s.engine, vec![comment(&at_limit, "m", false)]);
    let state = s.state();
    assert_eq!(ids(&state["chat"]), [at_limit]);
    assert_eq!(state["truncated"], json!(false));

    let oversized = "i".repeat(257);
    set_comments(
        &s.engine,
        vec![comment(&oversized, "m", false), comment("ok", "m", false)],
    );
    let state = s.state();
    assert_eq!(ids(&state["chat"]), ["ok"]);
    assert_eq!(state["truncated"], json!(true));

    set_comments(&s.engine, vec![]);
    mutate_project(&s.engine, |p| p["slides"][1]["id"] = json!(oversized));
    let state = s.state();
    assert_eq!(ids(&state["slides"]["items"]), ["n0"]);
    assert_eq!(state["truncated"], json!(true));
}

#[test]
fn streaming_startable_reflects_nonblank_url_only() {
    let s = srv();
    for (url, startable) in [
        (Value::Null, false),
        (json!("   "), false),
        (json!("rtmp://CANARY.invalid/live/key"), true),
    ] {
        mutate_project(&s.engine, |p| p["output"]["rtmp_url"] = url.clone());
        let resp = s.state_with(&[s.auth()]);
        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.json()["output"]["streaming"]["startable"],
            json!(startable),
            "{url}"
        );
        assert!(!resp.raw_text().contains("CANARY"));
    }
}

// ---------------------------------------------------------------- 8.5 action

#[test]
fn select_slide_changes_engine_and_transitions_in_studio_mode() {
    let s = srv();
    let first = s.ok(json!({ "type": "select_slide", "slideId": "s2" }));
    assert_eq!(first, 1);
    assert_eq!(s.engine.selected_slide_id().as_deref(), Some("s2"));
    assert_eq!(s.state()["slides"]["activeId"], json!("s2"));

    s.engine.set_studio_mode(true);
    let second = s.ok(json!({ "type": "select_slide", "slideId": "s3" }));
    assert_eq!(second, 2);
    assert_eq!(s.engine.selected_slide_id().as_deref(), Some("s3"));
    assert!(s.engine.get_studio_mode().enabled);
    assert!(program_is(&s.engine, "s3"));
    assert_eq!(s.state()["slides"]["activeId"], json!("s3"));
}

#[test]
fn set_audio_muted_is_idempotent() {
    let s = srv();
    let id = s.engine.get_audio_state()[0].id.to_string();
    let mut revision = 0;
    for muted in [true, true, false, false] {
        let next = s.ok(json!({ "type": "set_audio_muted", "sourceId": id, "muted": muted }));
        assert_eq!(next, revision + 1);
        revision = next;
        assert_eq!(s.engine.get_audio_state()[0].muted, muted);
    }
}

#[test]
fn play_sound_succeeds_without_revision_bump() {
    let s = srv();
    add_chime(&s.engine, "p1", "拍手");
    let before = s.ok(json!({ "type": "select_slide", "slideId": "s2" }));
    assert_eq!(s.ok(json!({ "type": "play_sound", "padId": "p1" })), before);
    assert_eq!(s.revision(), before);
}

#[test]
fn add_marker_fills_defaults_and_unique_ids() {
    let s = srv();
    for _ in 0..20 {
        s.ok(json!({ "type": "add_marker" }));
    }
    let project = s.engine.get_project();
    assert_eq!(project.highlights.len(), 20);
    let duration = project.output.replay_buffer_seconds as u64 * 1000;
    let mut seen = HashSet::new();
    for marker in &project.highlights {
        let id = marker.id.to_string();
        let rest = id.strip_prefix("deck-").expect("deck- で始まる");
        let (epoch, sequence) = rest.split_once('-').expect("epoch と連番");
        assert!(epoch.parse::<u64>().unwrap() > 1_600_000_000_000);
        assert!(sequence.parse::<u64>().is_ok());
        assert!(seen.insert(id), "ID が重複した");
        assert_eq!(marker.duration_ms, duration);
    }
    let labels: BTreeSet<String> = project
        .highlights
        .iter()
        .map(|m| m.label.to_string())
        .collect();
    let expected: BTreeSet<String> = (1..=20).map(|n| format!("ハイライト {n}")).collect();
    assert_eq!(labels, expected);
    assert_eq!(s.revision(), 20);
}

#[test]
fn marker_label_boundary() {
    let s = srv();
    let labels = |s: &Srv| -> Vec<String> {
        s.engine
            .get_project()
            .highlights
            .iter()
            .map(|m| m.label.to_string())
            .collect()
    };
    let exact = "あ".repeat(80);
    s.ok(json!({ "type": "add_marker", "label": exact }));
    assert_eq!(labels(&s), [exact]);
    let over = s.action(json!({ "type": "add_marker", "label": "あ".repeat(81) }));
    assert_error(&over, 400, "bad_request");
    assert_eq!(labels(&s).len(), 1);
    assert_eq!(s.revision(), 1);
    s.ok(json!({ "type": "add_marker", "label": " \u{3000} " }));
    assert_eq!(labels(&s)[1], "ハイライト 2");
    s.ok(json!({ "type": "add_marker", "label": "  見せ場  " }));
    assert_eq!(labels(&s)[2], "見せ場");
}

#[test]
fn pin_comment_keeps_single_pin() {
    let s = srv();
    set_comments(
        &s.engine,
        vec![
            comment("a", "1", false),
            comment("b", "2", false),
            comment("c", "3", false),
        ],
    );
    s.engine.pin_comment("b", true).unwrap();
    s.engine.pin_comment("c", true).unwrap();
    assert_eq!(pinned_ids(&s.engine), ["b", "c"]);
    s.ok(json!({ "type": "pin_comment", "commentId": "a", "pinned": true }));
    assert_eq!(pinned_ids(&s.engine), ["a"]);
    s.ok(json!({ "type": "pin_comment", "commentId": "a", "pinned": false }));
    assert!(pinned_ids(&s.engine).is_empty());
}

#[test]
fn unknown_ids_return_404_without_echo() {
    let s = srv();
    let missing = "zz-missing-4f2a9c";
    for body in [
        json!({ "type": "select_slide", "slideId": missing }),
        json!({ "type": "set_audio_muted", "sourceId": missing, "muted": true }),
        json!({ "type": "play_sound", "padId": missing }),
        json!({ "type": "pin_comment", "commentId": missing, "pinned": true }),
    ] {
        let resp = s.action(body);
        assert_error(&resp, 404, "not_found");
        assert!(!resp.raw_text().contains(missing));
    }
    assert_eq!(s.revision(), 0);
    assert_eq!(s.engine.selected_slide_id().as_deref(), Some("s1"));
}

#[test]
fn invalid_action_payloads_return_400() {
    let s = srv();
    let long = "i".repeat(257);
    let cases = [
        r#"{"type":"explode"}"#.to_string(),
        r#"{"type":"select_slide","slideId":"s2","extra":1}"#.to_string(),
        r#"{"type":"select_slide","slide_id":"s2"}"#.to_string(),
        r#"{"type":"select_slide","slideId":2}"#.to_string(),
        r#"{"type":"set_audio_muted","sourceId":"mic","muted":"true"}"#.to_string(),
        r#"{"type":"set_audio_muted","sourceId":"mic"}"#.to_string(),
        r#"{"type":"select_slide"}"#.to_string(),
        r#"{"slideId":"s2"}"#.to_string(),
        r#"{"type":"select_slide","slideId":""}"#.to_string(),
        r#"{"type":"play_sound","padId":""}"#.to_string(),
        format!(r#"{{"type":"select_slide","slideId":"{long}"}}"#),
        format!(r#"{{"type":"pin_comment","commentId":"{long}","pinned":true}}"#),
        r#"[{"type":"add_marker"}]"#.to_string(),
        "{".to_string(),
        String::new(),
    ];
    for case in &cases {
        let resp = s.action_bytes(case.as_bytes());
        assert_eq!(resp.status, 400, "{case}: {}", resp.raw_text());
        assert_eq!(resp.json(), json!({ "error": "bad_request" }), "{case}");
    }
    assert_eq!(s.revision(), 0);
    assert_eq!(s.engine.selected_slide_id().as_deref(), Some("s1"));
    assert!(s.engine.get_project().highlights.is_empty());
}

const OUTPUT_ACTIONS: [&str; 4] = [
    "start_recording",
    "stop_recording",
    "start_streaming",
    "stop_streaming",
];

#[test]
fn output_actions_are_forbidden_by_default() {
    let s = srv();
    for kind in OUTPUT_ACTIONS {
        for body in [
            json!({ "type": kind, "confirm": true }),
            json!({ "type": kind }),
        ] {
            assert_error(&s.action(body), 403, "output_control_disabled");
        }
    }
    assert!(!s.engine.get_output_stats().recording.live);
    assert_eq!(s.mgr.status().last_recording_path, None);
    assert_eq!(s.revision(), 0);
}

#[test]
fn output_actions_require_confirmation() {
    let s = output_srv();
    assert_eq!(s.state()["permissions"]["outputControl"], json!(true));
    for kind in OUTPUT_ACTIONS {
        for body in [
            json!({ "type": kind }),
            json!({ "type": kind, "confirm": false }),
        ] {
            assert_error(&s.action(body), 400, "confirmation_required");
        }
    }
    assert!(!s.engine.get_output_stats().recording.live);
    assert_eq!(s.mgr.status().last_recording_path, None);
    assert_eq!(s.revision(), 0);
}

#[test]
fn output_actions_reject_url_and_path_fields() {
    let s = output_srv();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("phone.mp4");
    for kind in OUTPUT_ACTIONS {
        for (field, value) in [
            ("url", json!("rtmp://evil.invalid/live/key")),
            ("path", json!(target.to_string_lossy())),
        ] {
            let mut body = json!({ "type": kind, "confirm": true });
            body[field] = value;
            assert_error(&s.action(body), 400, "bad_request");
        }
    }
    assert!(!target.exists());
    assert!(!s.engine.get_output_stats().recording.live);
    assert_eq!(s.revision(), 0);
}

#[test]
fn stop_when_idle_and_unconfigured_stream_return_409() {
    let s = output_srv();
    mutate_project(&s.engine, |p| p["output"]["rtmp_url"] = Value::Null);
    for kind in ["stop_recording", "stop_streaming"] {
        assert_error(
            &s.action(json!({ "type": kind, "confirm": true })),
            409,
            "conflict",
        );
    }
    assert_error(
        &s.action(json!({ "type": "start_streaming", "confirm": true })),
        409,
        "stream_not_configured",
    );
    assert_eq!(s.revision(), 0);
}
