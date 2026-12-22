//! F4 (ICE サーバー) シグナリング受け入れテスト RS-01〜RS-21(SPEC §9.1)。
//!
//! SPEC のみから書いた独立テスト。HTTP クライアントと偽リレーは std だけで書く。
//! 実行: `cargo test -p flat-studio --test collab_f4_acceptance`

use flat_studio::signaling::{
    parse_ice_servers, IceServer, SignalTransport, SignalingConfig, SignalingManager,
    MAX_ICE_CREDENTIAL_BYTES, MAX_ICE_SERVERS, MAX_ICE_URLS, MAX_ICE_URLS_PER_SERVER,
    MAX_ICE_URL_BYTES, MAX_ICE_USERNAME_BYTES, TOKEN_HEADER,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt::Display;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

const OFFER: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=offer-one\r\nt=0 0\r\n";
const OFFER_2: &str = "v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\ns=offer-two\r\nt=0 0\r\n";
const ANSWER: &str = "v=0\r\no=- 3 3 IN IP4 127.0.0.1\r\ns=answer-one\r\nt=0 0\r\n";

const INVALID_ICE: &str = "Invalid ICE server configuration";
const CONSENT: &str = "ICE relay consent required";
const PUBLISHED: &str = "Signal offer already published";
const MISSING: &str = "Signal room not found";

const CANARY_HOST: &str = "canary-host.example";
const CANARY_USER: &str = "CANARY-USERNAME-7f3a";
const CANARY_PASS: &str = "CANARY-CREDENTIAL-9b1c";
const CANARIES: [&str; 3] = [CANARY_HOST, CANARY_USER, CANARY_PASS];

// ===========================================================================
// ヘルパー
// ===========================================================================

fn lk<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn ok_of<T, E: Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("expected Ok, got Err({error})"),
    }
}

fn err_of<T, E: Display>(result: Result<T, E>) -> String {
    match result {
        Ok(_) => panic!("expected Err, got Ok"),
        Err(error) => error.to_string(),
    }
}

fn assert_clean(text: &str, label: &str) {
    for canary in CANARIES {
        assert!(!text.contains(canary), "{label}: leaks {canary}: {text}");
    }
}

fn canary_json() -> Value {
    json!([{
        "urls": [format!("turn:{CANARY_HOST}:3478")],
        "username": CANARY_USER,
        "credential": CANARY_PASS,
    }])
}

fn stun_json() -> Value {
    json!([{ "urls": [format!("stun:{CANARY_HOST}:3478")] }])
}

fn servers(value: &Value) -> Vec<IceServer> {
    ok_of(parse_ice_servers(value))
}

/// fixture の `{"$cat": [[文字列, 回数], ...]}` を 1 本の文字列へ展開する。
fn expand(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(expand).collect()),
        Value::Object(map) => {
            if let Some(Value::Array(parts)) = map.get("$cat") {
                let mut text = String::new();
                for part in parts {
                    let piece = part[0].as_str().expect("$cat piece");
                    let count = part[1].as_u64().expect("$cat count") as usize;
                    text.push_str(&piece.repeat(count));
                }
                Value::String(text)
            } else {
                Value::Object(map.iter().map(|(k, v)| (k.clone(), expand(v))).collect())
            }
        }
        other => other.clone(),
    }
}

// ---- 最小 HTTP クライアント -----------------------------------------------------

#[derive(Debug)]
struct Resp {
    status: u16,
    head: String,
    body: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("body is not JSON ({e}): {:?}", self.body))
    }
    fn raw(&self) -> String {
        format!("{}\n{}", self.head, self.body)
    }
}

fn exchange(addr: &str, request: &[u8]) -> Resp {
    let mut stream = TcpStream::connect(addr).expect("connect");
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.write_all(request);
    let mut data = Vec::new();
    let _ = stream.read_to_end(&mut data);
    let text = String::from_utf8_lossy(&data).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("HTTP response");
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("status");
    Resp { status, head: head.to_string(), body: body.to_string() }
}

fn http(addr: &str, method: &str, path: &str, token: Option<&str>, body: Option<&str>) -> Resp {
    let mut text = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
    if let Some(token) = token {
        text.push_str(&format!("{TOKEN_HEADER}: {token}\r\n"));
    }
    if let Some(body) = body {
        text.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    text.push_str("\r\n");
    text.push_str(body.unwrap_or(""));
    exchange(addr, text.as_bytes())
}

struct Fixture {
    manager: SignalingManager,
    addr: String,
}

fn config() -> SignalingConfig {
    let mut config = SignalingConfig::ephemeral();
    config.auth_failure_delay = Duration::from_millis(5);
    config.io_timeout = Duration::from_secs(2);
    config
}

fn addr_of(manager: &SignalingManager) -> String {
    let port = ok_of(manager.start(config())).port.expect("port");
    format!("127.0.0.1:{port}")
}

fn start() -> Fixture {
    let manager = SignalingManager::default();
    let addr = addr_of(&manager);
    Fixture { manager, addr }
}

impl Fixture {
    fn room(&self, id: &str) -> String {
        ok_of(self.manager.create_room(id, None)).room_token
    }
    fn get_offer(&self, id: &str, token: Option<&str>) -> Resp {
        http(&self.addr, "GET", &format!("/signal/{id}/offer"), token, None)
    }
    fn get_answer(&self, id: &str, token: Option<&str>) -> Resp {
        http(&self.addr, "GET", &format!("/signal/{id}/answer"), token, None)
    }
    fn post_offer(&self, id: &str, token: &str, body: &Value) -> Resp {
        let path = format!("/signal/{id}/offer");
        http(&self.addr, "POST", &path, Some(token), Some(&body.to_string()))
    }
    fn post_answer(&self, id: &str, token: &str) -> Resp {
        let path = format!("/signal/{id}/answer");
        let body = json!({ "sdp": ANSWER }).to_string();
        http(&self.addr, "POST", &path, Some(token), Some(&body))
    }
    /// ICE を設定して公開したルームを作る。
    fn published(&self, id: &str, ice: &Value) -> String {
        let token = self.room(id);
        ok_of(self.manager.set_room_ice(id, servers(ice), false));
        ok_of(self.manager.publish_offer(id, OFFER));
        token
    }
}

// ---- 偽リレー -------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

struct FakeServer {
    base: String,
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl FakeServer {
    fn requests(&self) -> Vec<Seen> {
        lk(&self.seen).clone()
    }
    fn posts(&self) -> Vec<Seen> {
        self.requests().into_iter().filter(|r| r.method == "POST").collect()
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(position) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break position;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(count) => data.extend_from_slice(&chunk[..count]),
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut parts = lines.next()?.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => body.extend_from_slice(&chunk[..count]),
        }
    }
    Some(Seen { method, path, headers, body: String::from_utf8_lossy(&body).into_owned() })
}

/// ハンドラーが空の応答を返すと、何も書かずに接続を切る。
fn spawn_fake(handler: impl Fn(&Seen) -> Vec<u8> + Send + Sync + 'static) -> FakeServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    listener.set_nonblocking(true).expect("nonblocking");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let handler = Arc::new(handler);
    {
        let seen = Arc::clone(&seen);
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let seen = Arc::clone(&seen);
                        let handler = Arc::clone(&handler);
                        thread::spawn(move || {
                            if let Some(request) = read_request(&mut stream) {
                                lk(&seen).push(request.clone());
                                let _ = stream.write_all(&handler(&request));
                                let _ = stream.flush();
                            }
                        });
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
    }
    FakeServer { base: format!("http://127.0.0.1:{port}/relay"), port, seen, stop }
}

fn reply(status: u16, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn relay_ok(request: &Seen) -> Vec<u8> {
    if request.method == "POST" {
        reply(200, r#"{"ok":true,"revision":1}"#)
    } else {
        reply(204, "")
    }
}

fn relay_room(relay: &FakeServer) -> (SignalingManager, String) {
    let host = SignalingManager::default();
    let room = ok_of(host.create_room("room1", Some(&relay.base)));
    assert_eq!(room.transport, SignalTransport::Relay);
    (host, room.room_token)
}

fn body_json(seen: &Seen) -> Value {
    serde_json::from_str(&seen.body).expect("relay body is JSON")
}

// ===========================================================================
// RS-01〜RS-06: 検証器
// ===========================================================================

#[test]
fn ice_shared_fixture_matches_validator() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../src/test/fixtures/ice-servers.json"))
            .expect("fixture JSON");
    let cases = fixture["cases"].as_array().expect("cases");
    assert!(cases.len() >= 100, "fixture was truncated: {}", cases.len());
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let valid = case["valid"].as_bool().expect("valid");
        let result = parse_ice_servers(&expand(&case["value"]));
        assert_eq!(result.is_ok(), valid, "case {name:?}");
        if let Err(error) = result {
            assert_eq!(error.to_string(), INVALID_ICE, "case {name:?}");
        }
    }
}

#[test]
fn ice_limits_accept_boundary_and_reject_plus_one() {
    assert_eq!(
        (MAX_ICE_SERVERS, MAX_ICE_URLS_PER_SERVER, MAX_ICE_URLS),
        (4, 4, 8)
    );
    assert_eq!(
        (MAX_ICE_URL_BYTES, MAX_ICE_USERNAME_BYTES, MAX_ICE_CREDENTIAL_BYTES),
        (256, 256, 512)
    );
    let ok = |v: Value| parse_ice_servers(&v).is_ok();
    let server = |urls: usize| {
        json!({ "urls": (0..urls).map(|i| format!("stun:h{i}.example")).collect::<Vec<_>>() })
    };
    let list = |counts: &[usize]| Value::Array(counts.iter().map(|&n| server(n)).collect());

    assert!(ok(list(&[1, 1, 1, 1])));
    assert!(!ok(list(&[1, 1, 1, 1, 1])));
    assert!(ok(list(&[4])));
    assert!(!ok(list(&[5])));
    assert!(ok(list(&[4, 4])));
    assert!(!ok(list(&[4, 4, 1])));

    // DNS ラベルは 63 以下にして、URL 長だけを境界にする。
    let url = |total: usize| {
        let label = "a".repeat(63);
        let head = format!("stun:{label}.{label}.{label}.");
        let url = format!("{head}{}", "b".repeat(total - head.len()));
        assert_eq!(url.len(), total);
        json!([{ "urls": [url] }])
    };
    assert!(ok(url(256)));
    assert!(!ok(url(257)));

    let turn = |user: usize, pass: usize| {
        json!([{ "urls": ["turn:t.example"], "username": "u".repeat(user), "credential": "p".repeat(pass) }])
    };
    assert!(ok(turn(256, 1)));
    assert!(!ok(turn(257, 1)));
    assert!(ok(turn(1, 512)));
    assert!(!ok(turn(1, 513)));
}

#[test]
fn ice_length_limits_count_utf8_bytes() {
    let turn = |user: String, pass: String| {
        parse_ice_servers(&json!([{ "urls": ["turn:t.example"], "username": user, "credential": pass }]))
    };
    let user_ok = format!("{}a", "あ".repeat(85));
    let user_ng = format!("{}aa", "あ".repeat(85));
    assert_eq!((user_ok.len(), user_ng.len()), (256, 257));
    assert!(turn(user_ok, "p".into()).is_ok());
    assert_eq!(err_of(turn(user_ng, "p".into())), INVALID_ICE);

    let pass_ok = format!("{}aa", "あ".repeat(170));
    let pass_ng = "あ".repeat(171);
    assert_eq!((pass_ok.len(), pass_ng.len()), (512, 513));
    assert!(turn("u".into(), pass_ok).is_ok());
    assert_eq!(err_of(turn("u".into(), pass_ng)), INVALID_ICE);

    // 4 byte 文字: 文字数は上限内でも byte 長で拒否する。
    assert!(turn("😀".repeat(64), "p".into()).is_ok());
    assert_eq!(err_of(turn("😀".repeat(65), "p".into())), INVALID_ICE);
}

#[test]
fn ice_turn_requires_both_credentials_and_stun_rejects_them() {
    for scheme in ["turn", "turns"] {
        let url = format!("{scheme}:t.example");
        assert!(parse_ice_servers(&json!([{ "urls": [url], "username": "u", "credential": "p" }])).is_ok());
        for bad in [
            json!([{ "urls": [url] }]),
            json!([{ "urls": [url], "username": "u" }]),
            json!([{ "urls": [url], "credential": "p" }]),
            json!([{ "urls": [url], "username": "", "credential": "p" }]),
            json!([{ "urls": [url], "username": "u", "credential": "" }]),
        ] {
            assert_eq!(err_of(parse_ice_servers(&bad)), INVALID_ICE, "{bad}");
        }
    }
    for scheme in ["stun", "stuns"] {
        let url = format!("{scheme}:s.example");
        assert!(parse_ice_servers(&json!([{ "urls": [url] }])).is_ok());
        for bad in [
            json!([{ "urls": [url], "username": "u" }]),
            json!([{ "urls": [url], "credential": "p" }]),
            json!([{ "urls": [url], "username": "u", "credential": "p" }]),
            json!([{ "urls": [url], "username": "" }]),
        ] {
            assert_eq!(err_of(parse_ice_servers(&bad)), INVALID_ICE, "{bad}");
        }
    }
}

#[test]
fn ice_rejects_malformed_json_shapes() {
    for bad in [
        json!(null),
        json!(1),
        json!("stun:a.example"),
        json!(true),
        json!({ "urls": ["stun:a.example"] }),
        json!([null]),
        json!([1]),
        json!(["stun:a.example"]),
        json!([{}]),
        json!([{ "urls": null }]),
        json!([{ "urls": 1 }]),
        json!([{ "urls": "stun:a.example" }]),
        json!([{ "urls": [] }]),
        json!([{ "urls": [null] }]),
        json!([{ "urls": [1] }]),
        json!([{ "urls": ["stun:a.example"], "extra": 1 }]),
    ] {
        assert_eq!(err_of(parse_ice_servers(&bad)), INVALID_ICE, "{bad}");
    }
}

#[test]
fn ice_errors_and_debug_never_contain_secrets() {
    let url = format!("turn:{CANARY_HOST}");
    for bad in [
        json!(CANARY_PASS),
        json!([CANARY_PASS]),
        json!([{ "urls": [url], "username": CANARY_USER }]),
        json!([{ "urls": [url], "username": CANARY_USER, "credential": format!("{CANARY_PASS}\n") }]),
        json!([{ "urls": [format!("{url}/x")], "username": CANARY_USER, "credential": CANARY_PASS }]),
        json!([{ "urls": [url], "username": CANARY_USER, "credential": CANARY_PASS, (CANARY_PASS): 1 }]),
        json!([{ "urls": [format!("stun:{CANARY_HOST}")], "credential": CANARY_PASS }]),
    ] {
        let message = err_of(parse_ice_servers(&bad));
        assert_eq!(message, INVALID_ICE);
        assert_clean(&message, "parse error");
    }

    let parsed = servers(&canary_json());
    assert_clean(&format!("{parsed:?}"), "Debug");
    assert_clean(&format!("{parsed:#?}"), "pretty Debug");

    let fixture = start();
    let message = err_of(fixture.manager.set_room_ice("missing", parsed.clone(), false));
    assert_clean(&message, "unknown room");
    fixture.room("room-1");
    ok_of(fixture.manager.set_room_ice("room-1", parsed.clone(), false));
    let status = fixture.manager.status();
    assert_clean(&ok_of(serde_json::to_string(&status)), "status JSON");
    assert_clean(&format!("{status:?}"), "status Debug");
    ok_of(fixture.manager.publish_offer("room-1", OFFER));
    assert_clean(&err_of(fixture.manager.set_room_ice("room-1", parsed.clone(), false)), "published");
    let room = ok_of(fixture.manager.create_room("room-2", None));
    assert_clean(&ok_of(serde_json::to_string(&room)), "SignalRoom JSON");

    let relay = spawn_fake(relay_ok);
    let (host, _) = relay_room(&relay);
    assert_clean(&err_of(host.set_room_ice("room1", parsed, false)), "consent");
}

// ===========================================================================
// RS-07〜RS-14: 内蔵サーバー
// ===========================================================================

#[test]
fn authenticated_offer_includes_ice_with_same_revision() {
    let fixture = start();
    let ice = json!([
        { "urls": [format!("stun:{CANARY_HOST}:3478")] },
        { "urls": [format!("turn:{CANARY_HOST}:3478?transport=udp")], "username": CANARY_USER, "credential": CANARY_PASS },
    ]);
    let token = fixture.published("room-1", &ice);
    let response = fixture.get_offer("room-1", Some(&token));
    assert_eq!(response.status, 200);
    assert_eq!(response.json(), json!({ "sdp": OFFER, "revision": 1, "iceServers": ice }));
}

#[test]
fn offer_without_ice_keeps_legacy_json_shape() {
    let fixture = start();
    let token = fixture.room("room-1");
    ok_of(fixture.manager.publish_offer("room-1", OFFER));
    let body = fixture.get_offer("room-1", Some(&token)).json();
    assert_eq!(body, json!({ "sdp": OFFER, "revision": 1 }));
    // 空配列を設定しても同じ形。
    let token = fixture.published("room-2", &json!([]));
    let body = fixture.get_offer("room-2", Some(&token)).json();
    assert_eq!(body, json!({ "sdp": OFFER, "revision": 1 }));
}

#[test]
fn ice_is_absent_from_unauthorized_missing_and_answer_responses() {
    let fixture = start();
    let token = fixture.published("room-1", &canary_json());
    let wrong = "w".repeat(43);

    for (response, status) in [
        (fixture.get_offer("room-1", None), 401),
        (fixture.get_offer("room-1", Some(&wrong)), 401),
        (fixture.get_answer("room-1", Some(&wrong)), 401),
        (fixture.get_offer("ghost", Some(&token)), 404),
        (fixture.get_answer("room-1", Some(&token)), 204),
    ] {
        assert_eq!(response.status, status);
        assert_clean(&response.raw(), "response");
        assert!(!response.body.contains("iceServers"));
    }
    // ここまでで ICE が消費されていないことを確認してから answer を送る。
    assert!(fixture.get_offer("room-1", Some(&token)).body.contains(CANARY_PASS));
    assert_eq!(fixture.post_answer("room-1", &token).status, 200);
    let answer = fixture.get_answer("room-1", Some(&token));
    assert_eq!(answer.status, 200);
    assert_clean(&answer.raw(), "GET answer");
    assert!(!answer.body.contains("iceServers"));
    let conflict = fixture.post_answer("room-1", &token);
    assert_eq!(conflict.status, 409);
    assert_clean(&conflict.raw(), "409");
}

#[test]
fn answer_acceptance_drops_ice() {
    let fixture = start();
    let token = fixture.published("room-1", &canary_json());
    assert_eq!(fixture.get_offer("room-1", Some(&token)).json()["iceServers"], canary_json());
    assert_eq!(fixture.post_answer("room-1", &token).status, 200);
    let after = fixture.get_offer("room-1", Some(&token));
    assert_eq!(after.status, 200);
    assert_eq!(after.json(), json!({ "sdp": OFFER, "revision": 1 }));
    assert_eq!(fixture.post_answer("room-1", &token).status, 409);
}

#[test]
fn replacing_room_never_serves_previous_ice() {
    let fixture = start();
    let old = fixture.published("room-1", &canary_json());
    let fresh = fixture.room("room-1");
    assert_ne!(old, fresh);
    assert_eq!(fixture.get_offer("room-1", Some(&old)).status, 401);
    let empty = fixture.get_offer("room-1", Some(&fresh));
    assert_eq!(empty.status, 204);
    assert_clean(&empty.raw(), "new room before publish");
    ok_of(fixture.manager.publish_offer("room-1", OFFER_2));
    let body = fixture.get_offer("room-1", Some(&fresh)).json();
    assert_eq!(body, json!({ "sdp": OFFER_2, "revision": 1 }));
    let stale = fixture.get_offer("room-1", Some(&old));
    assert_eq!(stale.status, 401);
    assert_clean(&stale.raw(), "old token");
}

#[test]
fn close_and_stop_drop_ice() {
    let mut fixture = start();
    let token = fixture.published("room-1", &canary_json());
    assert!(fixture.get_offer("room-1", Some(&token)).body.contains(CANARY_PASS));
    assert!(fixture.manager.close_room("room-1"));
    let token = fixture.room("room-1");
    ok_of(fixture.manager.publish_offer("room-1", OFFER));
    let body = fixture.get_offer("room-1", Some(&token)).json();
    assert_eq!(body, json!({ "sdp": OFFER, "revision": 1 }));

    fixture.published("room-2", &canary_json());
    fixture.manager.stop();
    fixture.addr = addr_of(&fixture.manager);
    let token = fixture.room("room-2");
    ok_of(fixture.manager.publish_offer("room-2", OFFER));
    let body = fixture.get_offer("room-2", Some(&token)).json();
    assert_eq!(body, json!({ "sdp": OFFER, "revision": 1 }));
}

#[test]
fn set_ice_rejects_unknown_room_and_published_offer() {
    let fixture = start();
    assert_eq!(
        err_of(fixture.manager.set_room_ice("ghost", servers(&canary_json()), false)),
        MISSING
    );
    let token = fixture.published("room-1", &canary_json());
    for attempt in [servers(&stun_json()), Vec::new()] {
        assert_eq!(err_of(fixture.manager.set_room_ice("room-1", attempt, false)), PUBLISHED);
    }
    assert_eq!(fixture.get_offer("room-1", Some(&token)).json()["iceServers"], canary_json());
}

#[test]
fn empty_ice_clears_before_publish() {
    let fixture = start();
    let token = fixture.room("room-1");
    ok_of(fixture.manager.set_room_ice("room-1", servers(&canary_json()), false));
    // 置換は丸ごと。
    ok_of(fixture.manager.set_room_ice("room-1", servers(&stun_json()), false));
    ok_of(fixture.manager.set_room_ice("room-1", Vec::new(), false));
    ok_of(fixture.manager.publish_offer("room-1", OFFER));
    let response = fixture.get_offer("room-1", Some(&token));
    assert_eq!(response.json(), json!({ "sdp": OFFER, "revision": 1 }));
    assert_clean(&response.raw(), "cleared");
}

// ===========================================================================
// RS-15〜RS-18: 外部リレー
// ===========================================================================

#[test]
fn relay_ice_requires_explicit_consent() {
    let relay = spawn_fake(relay_ok);
    let (host, _) = relay_room(&relay);
    for ice in [canary_json(), stun_json()] {
        assert_eq!(err_of(host.set_room_ice("room1", servers(&ice), false)), CONSENT);
    }
    ok_of(host.publish_offer("room1", OFFER));
    let posts = relay.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(body_json(&posts[0]), json!({ "sdp": OFFER }));
    for request in relay.requests() {
        assert_clean(&format!("{request:?}"), "relay request");
    }
}

#[test]
fn relay_with_consent_sends_ice_only_in_offer_body() {
    let relay = spawn_fake(relay_ok);
    let (host, _) = relay_room(&relay);
    ok_of(host.set_room_ice("room1", servers(&canary_json()), true));
    assert!(relay.requests().is_empty(), "setting ICE must not contact the relay");
    ok_of(host.publish_offer("room1", OFFER));
    assert_eq!(ok_of(host.poll_answer("room1")), None);

    let requests = relay.requests();
    let posts = relay.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].path, "/relay/signal/room1/offer");
    assert_eq!(body_json(&posts[0]), json!({ "sdp": OFFER, "iceServers": canary_json() }));
    assert!(requests.iter().any(|r| r.method == "GET" && r.path == "/relay/signal/room1/answer"));
    for request in &requests {
        assert_clean(&request.path, "path");
        assert_clean(&format!("{:?}", request.headers), "headers");
        if request.method == "GET" {
            assert_clean(&request.body, "answer poll body");
        }
    }
    // 送信試行で room から取り出すので、再公開では送らない。
    ok_of(host.publish_offer("room1", OFFER_2));
    assert_eq!(body_json(&relay.posts()[1]), json!({ "sdp": OFFER_2 }));
}

#[test]
fn relay_without_ice_sends_legacy_body() {
    let relay = spawn_fake(relay_ok);
    let (host, _) = relay_room(&relay);
    // 空の設定は同意が無くても通り、本文に iceServers を足さない。
    ok_of(host.set_room_ice("room1", Vec::new(), false));
    ok_of(host.publish_offer("room1", OFFER));
    let posts = relay.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(body_json(&posts[0]), json!({ "sdp": OFFER }));
}

#[test]
fn relay_failure_does_not_leak_or_retain_ice() {
    for mode in ["500", "disconnect", "302"] {
        let target = spawn_fake(relay_ok);
        let location = format!("http://127.0.0.1:{}/relay/signal/room1/offer", target.port);
        let count = Arc::new(AtomicUsize::new(0));
        let handler_count = Arc::clone(&count);
        let relay = spawn_fake(move |request| {
            if handler_count.fetch_add(1, Ordering::SeqCst) > 0 {
                return relay_ok(request);
            }
            match mode {
                "500" => reply(500, &request.body),
                "disconnect" => Vec::new(),
                _ => format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes(),
            }
        });
        let (host, token) = relay_room(&relay);
        ok_of(host.set_room_ice("room1", servers(&canary_json()), true));
        let message = err_of(host.publish_offer("room1", OFFER));
        assert_clean(&message, mode);
        assert!(!message.contains(&token), "{mode}: {message}");
        assert!(relay.posts()[0].body.contains(CANARY_PASS), "{mode}: first attempt carries ICE");

        ok_of(host.publish_offer("room1", OFFER_2));
        let posts = relay.posts();
        assert_eq!(posts.len(), 2, "{mode}");
        assert_eq!(body_json(&posts[1]), json!({ "sdp": OFFER_2 }), "{mode}");
        thread::sleep(Duration::from_millis(100));
        assert!(target.requests().is_empty(), "{mode}: redirect must not be followed");
    }
}

// ===========================================================================
// RS-19〜RS-21: HTTP POST offer と並行性
// ===========================================================================

#[test]
fn posted_offer_replaces_sdp_and_ice_together() {
    let fixture = start();
    let token = fixture.published("room-1", &canary_json());

    let other = json!([{ "urls": ["stun:other.example"] }]);
    let posted = fixture.post_offer("room-1", &token, &json!({ "sdp": OFFER_2, "iceServers": other }));
    assert_eq!(posted.status, 200, "{posted:?}");
    let body = fixture.get_offer("room-1", Some(&token)).json();
    assert_eq!(body, json!({ "sdp": OFFER_2, "revision": 2, "iceServers": other }));

    let posted = fixture.post_offer("room-1", &token, &json!({ "sdp": OFFER }));
    assert_eq!(posted.status, 200, "{posted:?}");
    let body = fixture.get_offer("room-1", Some(&token)).json();
    assert_eq!(body, json!({ "sdp": OFFER, "revision": 3 }));
}

#[test]
fn invalid_posted_ice_returns_400_without_mutation() {
    let fixture = start();
    let token = fixture.published("room-1", &canary_json());
    let before = fixture.get_offer("room-1", Some(&token)).json();
    for bad in [
        json!(null),
        json!("stun:a.example"),
        json!([{ "urls": [] }]),
        json!([{ "urls": ["turn:a.example"] }]),
        json!([{ "urls": ["stun:a.example"] }, { "urls": ["http://a.example"] }]),
    ] {
        let response = fixture.post_offer("room-1", &token, &json!({ "sdp": OFFER_2, "iceServers": bad }));
        assert_eq!(response.status, 400, "{bad}: {response:?}");
        assert_eq!(response.body, r#"{"error":"bad_request"}"#);
        assert_eq!(fixture.get_offer("room-1", Some(&token)).json(), before, "{bad}");
    }
    assert_eq!(before, json!({ "sdp": OFFER, "revision": 1, "iceServers": canary_json() }));
}

#[test]
fn concurrent_replace_and_get_never_mix_generations() {
    let fixture = start();
    let ice = |generation: usize| {
        json!([{ "urls": ["turn:t.example"], "username": format!("user-{generation}"), "credential": format!("pass-{generation}") }])
    };
    let latest: Mutex<Option<(usize, String)>> = Mutex::new(None);
    let done = AtomicBool::new(false);
    let hits = AtomicUsize::new(0);

    thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                // writer が panic しても scope が終わるように期限を持つ。
                let deadline = std::time::Instant::now() + Duration::from_secs(20);
                while !done.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                    let Some((generation, token)) = lk(&latest).clone() else {
                        thread::yield_now();
                        continue;
                    };
                    let response = fixture.get_offer("room-1", Some(&token));
                    match response.status {
                        200 => {
                            let body = response.json();
                            assert_eq!(body["sdp"], json!(format!("v=0\r\ns=gen-{generation}\r\n")));
                            assert_eq!(body["iceServers"], ice(generation));
                            hits.fetch_add(1, Ordering::SeqCst);
                        }
                        // 作成直後(未公開)か、置換後の旧トークン。
                        204 | 401 => assert!(!response.body.contains("pass-")),
                        other => panic!("unexpected status {other}: {response:?}"),
                    }
                }
            });
        }
        // reader が panic しても writer は終了するよう、待ちは固定時間にする(応答を待たない)。
        for generation in 0..100 {
            let token = fixture.room("room-1");
            *lk(&latest) = Some((generation, token));
            ok_of(fixture.manager.set_room_ice("room-1", servers(&ice(generation)), false));
            ok_of(fixture.manager.publish_offer("room-1", &format!("v=0\r\ns=gen-{generation}\r\n")));
            thread::sleep(Duration::from_millis(2));
        }
        done.store(true, Ordering::SeqCst);
    });
    assert!(hits.load(Ordering::SeqCst) > 0, "no successful GET raced with replacement");
}
