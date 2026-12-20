//! A2 (URL Collab v2) 受け入れテスト: シグナリング / リレー / ゲスト音声のエンジン統合
//! (SPEC §3 / §4 / §7.2)。
//!
//! SPEC のみから書いた独立テスト。HTTP クライアントは std の `TcpStream` だけで書く。
//! TTL・タイムアウト・認証失敗の遅延は `SignalingConfig` のフィールドで短縮する。
//! 実行: `cargo test -p flat-studio --test collab_acceptance`

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use flat_core::{AudioSourceConfig, BusRouting, Layer, PresetKind};
use flat_studio::engine::{
    GuestAudioStatus, GuestMixSettings, StudioEngine, GUEST_AUDIO_MAX_B64_LEN, GUEST_AUDIO_STALE,
    GUEST_SOURCE_PREFIX, MAX_GUESTS,
};
use flat_studio::signaling::{
    validate_relay_url, validate_sdp, SignalTransport, SignalingConfig, SignalingManager,
    MAX_BODY_BYTES, MAX_CONNECTIONS, MAX_HEADER_BYTES, MAX_ROOMS, MAX_SDP_BYTES, ROOM_TOKEN_LEN,
    TOKEN_HEADER,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

// ===========================================================================
// 共通ヘルパー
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

fn is_err<T, E>(result: &Result<T, E>) -> bool {
    result.is_err()
}

fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

const OFFER: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=offer-marker\r\nt=0 0\r\n";
const OFFER_2: &str = "v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\ns=offer-two\r\nt=0 0\r\n";
const ANSWER: &str = "v=0\r\no=- 3 3 IN IP4 127.0.0.1\r\ns=answer-marker\r\nt=0 0\r\n";
const ANSWER_2: &str = "v=0\r\no=- 4 4 IN IP4 127.0.0.1\r\ns=answer-two\r\nt=0 0\r\n";

fn sdp_body(sdp: &str) -> String {
    json!({ "sdp": sdp }).to_string()
}

/// ちょうど `total` byte の SDP(`v=0` 始まり)。
fn sdp_of_len(total: usize) -> String {
    let mut sdp = String::from("v=0\r\n");
    sdp.push_str(&"a".repeat(total.saturating_sub(sdp.len())));
    sdp
}

// ---- 最小 HTTP クライアント -------------------------------------------------------

#[derive(Debug)]
struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        let wanted = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == wanted)
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        match serde_json::from_str(&self.body) {
            Ok(value) => value,
            Err(error) => panic!("response body is not JSON ({error}): {:?}", self.body),
        }
    }
}

fn parse_response(bytes: &[u8]) -> Option<Resp> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next()?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let status = parts.next()?.parse::<u16>().ok()?;
    let headers = lines
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            Some((key.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect();
    Some(Resp { status, headers, body: body.to_string() })
}

fn read_all(stream: &mut TcpStream, timeout: Duration) -> Vec<u8> {
    let _ = stream.set_read_timeout(Some(timeout));
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => data.extend_from_slice(&chunk[..count]),
            Err(_) => break,
        }
    }
    data
}

fn connect(addr: &str) -> TcpStream {
    let stream = match TcpStream::connect(addr) {
        Ok(stream) => stream,
        Err(error) => panic!("connect to {addr} failed: {error}"),
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    stream
}

/// 生のリクエストを送り、EOF までを読む。サーバーが本文を読まずに閉じて
/// 途中で RST になっても、応答ヘッダーを受け取れていれば採用する。
fn exchange(addr: &str, request: &[u8]) -> Resp {
    let mut stream = connect(addr);
    let _ = stream.write_all(request);
    let _ = stream.flush();
    let data = read_all(&mut stream, Duration::from_secs(5));
    match parse_response(&data) {
        Some(response) => response,
        None => panic!("no parsable HTTP response ({} bytes): {:?}", data.len(), String::from_utf8_lossy(&data)),
    }
}

fn request_bytes(method: &str, path: &str, headers: &[(&str, &str)], body: Option<&str>) -> Vec<u8> {
    let mut text = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
    for (key, value) in headers {
        text.push_str(&format!("{key}: {value}\r\n"));
    }
    if let Some(body) = body {
        text.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    text.push_str("\r\n");
    if let Some(body) = body {
        text.push_str(body);
    }
    text.into_bytes()
}

fn token_headers(token: Option<&str>) -> Vec<(&str, &str)> {
    token.map(|value| vec![(TOKEN_HEADER, value)]).unwrap_or_default()
}

fn http_get(addr: &str, path: &str, token: Option<&str>) -> Resp {
    exchange(addr, &request_bytes("GET", path, &token_headers(token), None))
}

fn http_post(addr: &str, path: &str, token: Option<&str>, body: &str) -> Resp {
    exchange(addr, &request_bytes("POST", path, &token_headers(token), Some(body)))
}

fn offer_path(room: &str) -> String {
    format!("/signal/{room}/offer")
}

fn answer_path(room: &str) -> String {
    format!("/signal/{room}/answer")
}

fn assert_common_headers(response: &Resp, label: &str) {
    assert_eq!(response.header("cache-control"), Some("no-store"), "{label}: Cache-Control");
    assert_eq!(response.header("x-content-type-options"), Some("nosniff"), "{label}: nosniff");
    assert_eq!(response.header("access-control-allow-origin"), Some("*"), "{label}: CORS origin");
    assert_eq!(response.header("connection"), Some("close"), "{label}: Connection");
    assert!(
        response.header("access-control-allow-credentials").is_none(),
        "{label}: Allow-Credentials must not be sent"
    );
    if response.status == 204 {
        assert!(response.header("content-type").is_none(), "{label}: 204 has no Content-Type");
    } else {
        assert_eq!(response.header("content-type"), Some("application/json"), "{label}: Content-Type");
    }
}

// ---- サーバーのフィクスチャ ----------------------------------------------------------

struct Fixture {
    manager: SignalingManager,
    addr: String,
    port: u16,
}

fn fast_config() -> SignalingConfig {
    let mut config = SignalingConfig::ephemeral();
    config.auth_failure_delay = Duration::from_millis(20);
    config.io_timeout = Duration::from_secs(2);
    config
}

fn start_with(config: SignalingConfig) -> Fixture {
    let manager = SignalingManager::default();
    let status = ok_of(manager.start(config));
    let port = match status.port {
        Some(port) if port != 0 => port,
        other => panic!("started server must report a real port, got {other:?}"),
    };
    Fixture { manager, addr: format!("127.0.0.1:{port}"), port }
}

fn start() -> Fixture {
    start_with(fast_config())
}

impl Fixture {
    fn room(&self, id: &str) -> (String, String) {
        let room = ok_of(self.manager.create_room(id, None));
        assert_eq!(room.room_id, id);
        (room.room_id, room.room_token)
    }
}

// ===========================================================================
// シグナリング
// ===========================================================================

#[test]
fn server_binds_loopback_ephemeral_port_and_reports_status() {
    let manager = SignalingManager::default();
    let before = manager.status();
    assert!(!before.running);
    assert_eq!(before.rooms, 0);

    let status = ok_of(manager.start(SignalingConfig::ephemeral()));
    assert!(status.running);
    assert!(!status.allow_lan);
    let port = status.port.unwrap_or(0);
    assert_ne!(port, 0, "ephemeral config must resolve to a concrete port");
    let address = status.address.clone().unwrap_or_default();
    assert!(address.starts_with("127.0.0.1:"), "address was {address:?}");
    assert_eq!(address, format!("127.0.0.1:{port}"));
    assert_eq!(status.rooms, 0);
    assert_eq!(status.connections, 0);
    assert!(status.last_error.is_none());

    let again = manager.status();
    assert!(again.running);
    assert_eq!(again.port, status.port);

    // 実際に接続できる。
    let response = http_get(&address, &offer_path("nobody"), None);
    assert_eq!(response.status, 404);
}

#[test]
fn config_rejects_privileged_ports_and_double_start() {
    for port in [1u16, 22, 80, 443, 1023] {
        assert!(is_err(&SignalingConfig::new(port, false)), "port {port} must be rejected");
    }
    assert!(SignalingConfig::new(0, false).is_ok());
    assert!(SignalingConfig::new(1024, false).is_ok());
    assert!(SignalingConfig::new(65535, false).is_ok());

    let manager = SignalingManager::default();
    let first = ok_of(manager.start(SignalingConfig::ephemeral()));
    assert!(first.running);
    let second = manager.start(SignalingConfig::ephemeral());
    assert!(is_err(&second), "a second start must fail");
    // 失敗しても最初のサーバーは動き続ける。
    let status = manager.status();
    assert!(status.running);
    assert_eq!(status.port, first.port);
}

#[test]
fn create_room_returns_unique_43_char_base64url_tokens() {
    assert_eq!(ROOM_TOKEN_LEN, 43);
    let fixture = start();
    let mut seen = HashSet::new();
    for _ in 0..100 {
        let room = ok_of(fixture.manager.create_room("room-x", None));
        assert_eq!(room.room_token.len(), ROOM_TOKEN_LEN);
        assert!(
            room.room_token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "token has characters outside base64url: {}",
            room.room_token
        );
        let decoded = ok_of(URL_SAFE_NO_PAD.decode(room.room_token.as_bytes()));
        assert_eq!(decoded.len(), 32, "token must carry 32 random bytes");
        assert!(seen.insert(room.room_token), "duplicate token issued");
    }
    // 別 id でも重複しない。
    for id in ["a", "b", "c"] {
        let room = ok_of(fixture.manager.create_room(id, None));
        assert!(seen.insert(room.room_token), "duplicate token across rooms");
    }
}

#[test]
fn create_room_validates_id_and_requires_server_or_relay() {
    // サーバー停止中。
    let stopped = SignalingManager::default();
    assert_eq!(err_of(stopped.create_room("room-1", None)), "Signaling server is not running");
    let relay = ok_of(stopped.create_room("room-1", Some("https://relay.example/base")));
    assert_eq!(relay.transport, SignalTransport::Relay);
    assert_eq!(relay.signal_url, "https://relay.example/base");
    assert_eq!(relay.room_token.len(), ROOM_TOKEN_LEN);
    assert_eq!(err_of(stopped.create_room("room-2", Some("http://example.com"))), "Invalid signaling relay URL");

    // サーバー起動中。
    let fixture = start();
    let long_id = "a".repeat(65);
    for bad in ["", "a b", "a/b", "日本語", "room.1", "room:1", long_id.as_str()] {
        assert_eq!(err_of(fixture.manager.create_room(bad, None)), "Invalid room id", "id {bad:?}");
    }
    let max_id = "a".repeat(64);
    assert!(fixture.manager.create_room(&max_id, None).is_ok());

    let local = ok_of(fixture.manager.create_room("room-1", None));
    assert_eq!(local.transport, SignalTransport::Local);
    assert_eq!(local.signal_url, format!("http://127.0.0.1:{}", fixture.port));
    assert!(local.expires_at_ms > 0);

    let tunneled = ok_of(fixture.manager.create_room("room-2", Some("https://relay.example/base/")));
    assert_eq!(tunneled.transport, SignalTransport::Local);
    assert_eq!(tunneled.signal_url, "https://relay.example/base");
    assert_eq!(err_of(fixture.manager.create_room("room-3", Some("http://192.168.0.2"))), "Invalid signaling relay URL");
}

#[test]
fn room_cap_is_four_and_recreate_replaces_token() {
    assert_eq!(MAX_ROOMS, 4);
    let fixture = start();
    let mut tokens = HashMap::new();
    for id in ["a", "b", "c", "d"] {
        let (_, token) = fixture.room(id);
        tokens.insert(id, token);
    }
    assert_eq!(fixture.manager.status().rooms, 4);
    assert_eq!(err_of(fixture.manager.create_room("e", None)), "Signal room limit reached");

    // 同じ id の再作成は置換: 数は増えず、新トークンで、旧トークンは 401。
    let old = tokens.get("a").cloned().unwrap_or_default();
    let (_, fresh) = fixture.room("a");
    assert_ne!(fresh, old);
    assert_eq!(fixture.manager.status().rooms, 4);
    let stale = http_post(&fixture.addr, &offer_path("a"), Some(&old), &sdp_body(OFFER));
    assert_eq!(stale.status, 401);
    let current = http_post(&fixture.addr, &offer_path("a"), Some(&fresh), &sdp_body(OFFER));
    assert_eq!(current.status, 200);

    // 閉じると枠が空く。
    assert!(fixture.manager.close_room("d"));
    assert!(!fixture.manager.close_room("d"));
    assert!(fixture.manager.create_room("e", None).is_ok());
    assert_eq!(fixture.manager.status().rooms, 4);
}

#[test]
fn offer_answer_round_trip_over_http() {
    let fixture = start();
    let (_, token) = fixture.room("room-1");

    let posted = http_post(&fixture.addr, &offer_path("room-1"), Some(&token), &sdp_body(OFFER));
    assert_eq!(posted.status, 200, "{posted:?}");
    let body = posted.json();
    assert_eq!(body.get("ok"), Some(&json!(true)));
    assert_eq!(body.get("revision"), Some(&json!(1)));

    let fetched = http_get(&fixture.addr, &offer_path("room-1"), Some(&token));
    assert_eq!(fetched.status, 200);
    let body = fetched.json();
    assert_eq!(body.get("sdp").and_then(Value::as_str), Some(OFFER));
    assert_eq!(body.get("revision"), Some(&json!(1)));

    let answered = http_post(&fixture.addr, &answer_path("room-1"), Some(&token), &sdp_body(ANSWER));
    assert_eq!(answered.status, 200, "{answered:?}");
    assert_eq!(answered.json().get("ok"), Some(&json!(true)));

    // poll_answer は非消費で、同じ値を返し続ける。
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), Some(ANSWER.to_string()));
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), Some(ANSWER.to_string()));
    let via_http = http_get(&fixture.addr, &answer_path("room-1"), Some(&token));
    assert_eq!(via_http.status, 200);
    assert_eq!(via_http.json().get("sdp").and_then(Value::as_str), Some(ANSWER));

    // publish_offer(ホスト API)→ GET offer(ゲスト)。
    let (_, other_token) = fixture.room("room-2");
    ok_of(fixture.manager.publish_offer("room-2", OFFER_2));
    let guest_view = http_get(&fixture.addr, &offer_path("room-2"), Some(&other_token));
    assert_eq!(guest_view.status, 200);
    assert_eq!(guest_view.json().get("sdp").and_then(Value::as_str), Some(OFFER_2));
}

#[test]
fn get_returns_204_until_sdp_is_published() {
    let fixture = start();
    let (_, token) = fixture.room("room-1");

    let offer = http_get(&fixture.addr, &offer_path("room-1"), Some(&token));
    assert_eq!(offer.status, 204);
    assert!(offer.body.is_empty());
    let answer = http_get(&fixture.addr, &answer_path("room-1"), Some(&token));
    assert_eq!(answer.status, 204);
    assert!(answer.body.is_empty());
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), None);

    ok_of(fixture.manager.publish_offer("room-1", OFFER));
    assert_eq!(http_get(&fixture.addr, &offer_path("room-1"), Some(&token)).status, 200);
    assert_eq!(http_get(&fixture.addr, &answer_path("room-1"), Some(&token)).status, 204);
}

#[test]
fn wrong_or_missing_token_is_401_without_echo() {
    let fixture = start();
    let (_, token) = fixture.room("room-1");
    let wrong = "WRONG-TOKEN-VALUE-ECHO-CHECK";

    let responses = [
        http_get(&fixture.addr, &offer_path("room-1"), None),
        http_get(&fixture.addr, &offer_path("room-1"), Some(wrong)),
        http_get(&fixture.addr, &answer_path("room-1"), Some(wrong)),
        http_post(&fixture.addr, &offer_path("room-1"), None, &sdp_body(OFFER)),
        http_post(&fixture.addr, &offer_path("room-1"), Some(wrong), &sdp_body(OFFER)),
        http_post(
            &fixture.addr,
            &offer_path("room-1"),
            None,
            &json!({ "sdp": OFFER, "token": wrong }).to_string(),
        ),
    ];
    for (index, response) in responses.iter().enumerate() {
        assert_eq!(response.status, 401, "case {index}: {response:?}");
        assert_eq!(response.body, r#"{"error":"unauthorized"}"#, "case {index}");
        assert!(!response.body.contains(wrong));
        assert!(!response.body.contains(&token));
        assert!(!response.body.contains("offer-marker"));
    }

    // 失敗した要求は状態を変えない。
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), None);
    assert_eq!(http_get(&fixture.addr, &offer_path("room-1"), Some(&token)).status, 204);
}

#[test]
fn header_body_token_mismatch_is_401_and_body_token_alone_is_accepted() {
    let fixture = start();
    let (_, token) = fixture.room("room-1");
    let wrong = "x".repeat(43);
    let path = offer_path("room-1");

    // 9: ヘッダーが存在して不一致 → 本文が正しくても 401。
    let body_ok = json!({ "sdp": OFFER, "token": token }).to_string();
    assert_eq!(http_post(&fixture.addr, &path, Some(&wrong), &body_ok).status, 401);
    // 9 は 13(JSON 検証)より先: 壊れた本文でも 401。
    assert_eq!(http_post(&fixture.addr, &path, Some(&wrong), "{not json").status, 401);
    // 14: ヘッダーが正しく、本文の token が食い違う → 401。
    let body_bad = json!({ "sdp": OFFER, "token": wrong }).to_string();
    assert_eq!(http_post(&fixture.addr, &path, Some(&token), &body_bad).status, 401);
    // 14: ヘッダー無し + 本文の token も不一致 → 401。
    assert_eq!(http_post(&fixture.addr, &path, None, &body_bad).status, 401);
    // ヘッダーが正しければ 13 が先に評価され 400。
    assert_eq!(http_post(&fixture.addr, &path, Some(&token), "{not json").status, 400);
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), None);
    assert_eq!(http_get(&fixture.addr, &path, Some(&token)).status, 204);

    // ヘッダーと本文が両方一致 → 受理。
    assert_eq!(http_post(&fixture.addr, &path, Some(&token), &body_ok).status, 200);
    // 本文の token のみ → 受理。
    let body_only = json!({ "sdp": OFFER_2, "token": token }).to_string();
    let accepted = http_post(&fixture.addr, &path, None, &body_only);
    assert_eq!(accepted.status, 200, "{accepted:?}");
    assert_eq!(accepted.json().get("revision"), Some(&json!(2)));
}

#[test]
fn unknown_room_is_404_and_expired_room_is_purged() {
    let mut config = fast_config();
    config.room_ttl = Duration::from_millis(50);
    let fixture = start_with(config);

    let unknown = http_get(&fixture.addr, &offer_path("ghost"), Some("anything"));
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.body, r#"{"error":"not_found"}"#);

    let (_, token) = fixture.room("room-1");
    thread::sleep(Duration::from_millis(300));
    let expired = http_get(&fixture.addr, &offer_path("room-1"), Some(&token));
    assert_eq!(expired.status, 404, "{expired:?}");
    assert_eq!(fixture.manager.status().rooms, 0);
    assert_eq!(err_of(fixture.manager.poll_answer("room-1")), "Signal room not found");
    assert_eq!(err_of(fixture.manager.publish_offer("room-1", OFFER)), "Signal room not found");
    assert!(!fixture.manager.close_room("room-1"));

    // 寿命は作成時に固定で、アクセスしても延長されない。
    let mut config = fast_config();
    config.room_ttl = Duration::from_millis(500);
    let fixed = start_with(config);
    let (_, token) = fixed.room("room-2");
    thread::sleep(Duration::from_millis(200));
    assert_eq!(http_get(&fixed.addr, &offer_path("room-2"), Some(&token)).status, 204);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(http_get(&fixed.addr, &offer_path("room-2"), Some(&token)).status, 404);
    assert_eq!(fixed.manager.status().rooms, 0);
}

#[test]
fn oversized_body_or_sdp_is_413_and_state_is_unchanged() {
    assert_eq!(MAX_BODY_BYTES, 131_072);
    assert_eq!(MAX_SDP_BYTES, 65_536);
    let fixture = start();
    let (_, token) = fixture.room("room-1");
    let path = offer_path("room-1");
    assert_eq!(http_post(&fixture.addr, &path, Some(&token), &sdp_body(OFFER)).status, 200);

    // 12: Content-Length が上限超過 → 本文を読まずに 413。
    let declared = (MAX_BODY_BYTES + 1).to_string();
    let head_only = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\n{TOKEN_HEADER}: {token}\r\nContent-Type: application/json\r\nContent-Length: {declared}\r\n\r\n"
    );
    let huge = exchange(&fixture.addr, head_only.as_bytes());
    assert_eq!(huge.status, 413, "{huge:?}");
    assert_eq!(huge.body, r#"{"error":"payload_too_large"}"#);

    // 9 は 12 より先: ヘッダーが誤りなら 401。
    let wrong_head = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\n{TOKEN_HEADER}: {}\r\nContent-Length: {declared}\r\n\r\n",
        "z".repeat(43)
    );
    assert_eq!(exchange(&fixture.addr, wrong_head.as_bytes()).status, 401);

    // 15: sdp が上限 + 1 → 413。
    let too_long = sdp_body(&sdp_of_len(MAX_SDP_BYTES + 1));
    assert!(too_long.len() < MAX_BODY_BYTES);
    let oversized = http_post(&fixture.addr, &path, Some(&token), &too_long);
    assert_eq!(oversized.status, 413, "{oversized:?}");
    assert_eq!(oversized.body, r#"{"error":"payload_too_large"}"#);

    // 状態は不変: revision は 1 のまま、SDP も元のまま。
    let state = http_get(&fixture.addr, &path, Some(&token));
    assert_eq!(state.status, 200);
    assert_eq!(state.json().get("revision"), Some(&json!(1)));
    assert_eq!(state.json().get("sdp").and_then(Value::as_str), Some(OFFER));

    // 境界ちょうどは受理される。
    let boundary = http_post(&fixture.addr, &path, Some(&token), &sdp_body(&sdp_of_len(MAX_SDP_BYTES)));
    assert_eq!(boundary.status, 200, "{boundary:?}");
    assert_eq!(boundary.json().get("revision"), Some(&json!(2)));

    // ホスト API でも上限を超える SDP は拒否され、SDP は文言に出ない。
    let message = err_of(fixture.manager.publish_offer("room-1", &sdp_of_len(MAX_SDP_BYTES + 1)));
    assert!(!message.contains("aaaa"));
}

#[test]
fn malformed_requests_map_to_400_405_411_431() {
    assert_eq!(MAX_HEADER_BYTES, 8_192);
    let fixture = start();
    let (_, token) = fixture.room("room-1");
    let path = offer_path("room-1");
    let post = |body: &str| http_post(&fixture.addr, &path, Some(&token), body);

    // 400: 不正 JSON、sdp が非文字列、v=0 で始まらない、NUL 入り、空。
    for (label, body) in [
        ("invalid json", "{not json".to_string()),
        ("sdp not a string", r#"{"sdp":123}"#.to_string()),
        ("sdp missing", r#"{"foo":"bar"}"#.to_string()),
        ("not v=0", sdp_body("hello world")),
        ("nul byte", sdp_body("v=0\r\ns=\u{0}x\r\n")),
        ("empty sdp", sdp_body("")),
    ] {
        let response = post(&body);
        assert_eq!(response.status, 400, "{label}: {response:?}");
        assert_eq!(response.body, r#"{"error":"bad_request"}"#, "{label}");
        assert!(!response.body.contains("hello world"));
    }

    // 400: Transfer-Encoding(Content-Length があっても拒否)。
    let chunked = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\n{TOKEN_HEADER}: {token}\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n0\r\n\r\n"
    );
    let response = exchange(&fixture.addr, chunked.as_bytes());
    assert_eq!(response.status, 400, "{response:?}");

    // 400: リクエスト行が不正。
    let garbage = exchange(&fixture.addr, b"GARBAGE\r\n\r\n");
    assert_eq!(garbage.status, 400, "{garbage:?}");

    // 405: GET / POST / OPTIONS 以外。
    for method in ["PUT", "DELETE", "PATCH"] {
        let response = exchange(&fixture.addr, &request_bytes(method, &path, &token_headers(Some(&token)), None));
        assert_eq!(response.status, 405, "{method}: {response:?}");
        assert_eq!(response.body, r#"{"error":"method_not_allowed"}"#);
        assert_eq!(response.header("allow"), Some("GET, POST, OPTIONS"));
    }

    // 411: POST で Content-Length がない。
    let no_length = exchange(&fixture.addr, &request_bytes("POST", &path, &token_headers(Some(&token)), None));
    assert_eq!(no_length.status, 411, "{no_length:?}");
    assert_eq!(no_length.body, r#"{"error":"length_required"}"#);

    // 431: ヘッダーが 8192 byte 超。
    let padding = "a".repeat(MAX_HEADER_BYTES + 1000);
    let big_header = request_bytes("GET", &path, &[("X-Pad", padding.as_str())], None);
    let response = exchange(&fixture.addr, &big_header);
    assert_eq!(response.status, 431, "{response:?}");
    assert_eq!(response.body, r#"{"error":"header_too_large"}"#);

    // 404: パス不一致(完全一致のみ・パーセントデコードなし)。
    for bad_path in [
        "/other",
        "/signal/room-1/offer/",
        "/signal/room-1/other",
        "/signal/room-1",
        "/signal//offer",
        "/signal/room%2D1/offer",
        "/signal/room-1/offer/extra",
    ] {
        let response = http_get(&fixture.addr, bad_path, Some(&token));
        assert_eq!(response.status, 404, "{bad_path}: {response:?}");
        assert_eq!(response.body, r#"{"error":"not_found"}"#);
    }

    // これらの失敗の後でも、ルームは何も受け取っていない。
    assert_eq!(http_get(&fixture.addr, &path, Some(&token)).status, 204);
}

#[test]
fn answer_before_offer_or_duplicate_answer_is_409() {
    let fixture = start();
    let (_, token) = fixture.room("room-1");
    let answer = answer_path("room-1");

    let early = http_post(&fixture.addr, &answer, Some(&token), &sdp_body(ANSWER));
    assert_eq!(early.status, 409, "{early:?}");
    assert_eq!(early.body, r#"{"error":"conflict"}"#);
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), None);

    ok_of(fixture.manager.publish_offer("room-1", OFFER));
    assert_eq!(http_post(&fixture.addr, &answer, Some(&token), &sdp_body(ANSWER)).status, 200);

    let duplicate = http_post(&fixture.addr, &answer, Some(&token), &sdp_body(ANSWER_2));
    assert_eq!(duplicate.status, 409, "{duplicate:?}");
    assert_eq!(duplicate.body, r#"{"error":"conflict"}"#);
    // 最初の answer が保持される。
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), Some(ANSWER.to_string()));

    // 新しい offer の後は再び answer を受け付ける。
    ok_of(fixture.manager.publish_offer("room-1", OFFER_2));
    assert_eq!(http_post(&fixture.addr, &answer, Some(&token), &sdp_body(ANSWER_2)).status, 200);
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), Some(ANSWER_2.to_string()));
}

#[test]
fn republished_offer_bumps_revision_and_clears_answer() {
    let fixture = start();
    let (_, token) = fixture.room("room-1");
    let offer = offer_path("room-1");

    ok_of(fixture.manager.publish_offer("room-1", OFFER));
    let first = http_get(&fixture.addr, &offer, Some(&token)).json();
    assert_eq!(first.get("revision"), Some(&json!(1)));
    assert_eq!(http_post(&fixture.addr, &answer_path("room-1"), Some(&token), &sdp_body(ANSWER)).status, 200);
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), Some(ANSWER.to_string()));

    ok_of(fixture.manager.publish_offer("room-1", OFFER_2));
    let second = http_get(&fixture.addr, &offer, Some(&token)).json();
    assert_eq!(second.get("revision"), Some(&json!(2)));
    assert_eq!(second.get("sdp").and_then(Value::as_str), Some(OFFER_2));
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), None);
    assert_eq!(http_get(&fixture.addr, &answer_path("room-1"), Some(&token)).status, 204);

    // HTTP 経由の再公開でも revision が進み、answer が消える。
    assert_eq!(http_post(&fixture.addr, &answer_path("room-1"), Some(&token), &sdp_body(ANSWER_2)).status, 200);
    let third = http_post(&fixture.addr, &offer, Some(&token), &sdp_body(OFFER));
    assert_eq!(third.status, 200);
    assert_eq!(third.json().get("revision"), Some(&json!(3)));
    assert_eq!(ok_of(fixture.manager.poll_answer("room-1")), None);
}

#[test]
fn cors_preflight_is_unauthenticated_with_exact_headers() {
    let fixture = start();
    // ルームは存在しない。トークンも付けない。
    for path in [offer_path("ghost"), answer_path("ghost"), "/signal/whatever/offer".to_string()] {
        let request = request_bytes(
            "OPTIONS",
            &path,
            &[
                ("Origin", "https://guest.example"),
                ("Access-Control-Request-Method", "POST"),
                ("Access-Control-Request-Headers", "content-type, x-room-token"),
                ("Access-Control-Request-Private-Network", "true"),
            ],
            None,
        );
        let response = exchange(&fixture.addr, &request);
        assert_eq!(response.status, 204, "{path}: {response:?}");
        assert!(response.body.is_empty());
        assert_eq!(response.header("access-control-allow-origin"), Some("*"));
        assert_eq!(response.header("access-control-allow-methods"), Some("GET, POST, OPTIONS"));
        assert_eq!(response.header("access-control-allow-headers"), Some("Content-Type, X-Room-Token"));
        assert_eq!(response.header("access-control-allow-private-network"), Some("true"));
        assert_eq!(response.header("access-control-max-age"), Some("600"));
        assert!(response.header("access-control-allow-credentials").is_none());
        assert_common_headers(&response, "preflight");
    }
}

#[test]
fn every_response_is_no_store_nosniff_cors_and_closes() {
    let fixture = start();
    let (_, token) = fixture.room("room-1");
    let offer = offer_path("room-1");
    let answer = answer_path("room-1");
    let wrong = "w".repeat(43);

    let post_offer = http_post(&fixture.addr, &offer, Some(&token), &sdp_body(OFFER));
    let get_offer = http_get(&fixture.addr, &offer, Some(&token));
    let get_answer = http_get(&fixture.addr, &answer, Some(&token));
    let preflight = exchange(&fixture.addr, &request_bytes("OPTIONS", &offer, &[], None));
    let bad_json = http_post(&fixture.addr, &offer, Some(&token), "{nope");
    let unauthorized = http_get(&fixture.addr, &offer, Some(&wrong));
    let not_found = http_get(&fixture.addr, "/nope", None);
    let wrong_method = exchange(&fixture.addr, &request_bytes("PUT", &offer, &[], None));
    let conflict = {
        // answer を一度受理してから二重 POST する。
        assert_eq!(http_post(&fixture.addr, &answer, Some(&token), &sdp_body(ANSWER)).status, 200);
        http_post(&fixture.addr, &answer, Some(&token), &sdp_body(ANSWER))
    };
    let no_length = exchange(&fixture.addr, &request_bytes("POST", &offer, &token_headers(Some(&token)), None));
    let padding = "p".repeat(MAX_HEADER_BYTES + 100);
    let too_big_header = exchange(&fixture.addr, &request_bytes("GET", &offer, &[("X-Pad", padding.as_str())], None));
    let head_only = format!(
        "POST {offer} HTTP/1.1\r\nHost: localhost\r\n{TOKEN_HEADER}: {token}\r\nContent-Length: {}\r\n\r\n",
        MAX_BODY_BYTES + 1
    );
    let payload_too_large = exchange(&fixture.addr, head_only.as_bytes());

    let cases = [
        ("200 POST offer", post_offer, 200),
        ("200 GET offer", get_offer, 200),
        ("204 GET answer", get_answer, 204),
        ("204 OPTIONS", preflight, 204),
        ("400", bad_json, 400),
        ("401", unauthorized, 401),
        ("404", not_found, 404),
        ("405", wrong_method, 405),
        ("409", conflict, 409),
        ("411", no_length, 411),
        ("413", payload_too_large, 413),
        ("431", too_big_header, 431),
    ];
    for (label, response, expected_status) in cases {
        assert_eq!(response.status, expected_status, "{label}: {response:?}");
        assert_common_headers(&response, label);
    }
}

#[test]
fn connection_cap_returns_429_with_retry_after() {
    assert_eq!(MAX_CONNECTIONS, 16);
    let mut config = fast_config();
    config.io_timeout = Duration::from_secs(20);
    let fixture = start_with(config);

    let mut idle = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        idle.push(connect(&fixture.addr));
    }
    assert!(
        wait_until(Duration::from_secs(5), || fixture.manager.status().connections == MAX_CONNECTIONS),
        "the server must account for {MAX_CONNECTIONS} held connections, saw {}",
        fixture.manager.status().connections
    );

    // 17 本目: サーバーが即座に 429 を書く。届かなければリクエストを送って読む。
    let mut extra = connect(&fixture.addr);
    let _ = extra.set_read_timeout(Some(Duration::from_secs(1)));
    let mut head = [0u8; 2048];
    let mut data = Vec::new();
    match extra.read(&mut head) {
        Ok(count) => data.extend_from_slice(&head[..count]),
        Err(_) => {
            let _ = extra.write_all(&request_bytes("GET", &offer_path("any"), &[], None));
        }
    }
    data.extend(read_all(&mut extra, Duration::from_secs(5)));
    let response = match parse_response(&data) {
        Some(response) => response,
        None => panic!("no response for the 17th connection: {:?}", String::from_utf8_lossy(&data)),
    };
    assert_eq!(response.status, 429, "{response:?}");
    assert_eq!(response.header("retry-after"), Some("1"));
    assert_eq!(response.body, r#"{"error":"too_many_requests"}"#);
    assert_common_headers(&response, "429");

    // 解放後は通常どおり処理できる。
    drop(extra);
    drop(idle);
    assert!(
        wait_until(Duration::from_secs(25), || fixture.manager.status().connections == 0),
        "held connections must be released"
    );
    assert_eq!(http_get(&fixture.addr, &offer_path("any"), None).status, 404);
}

#[test]
fn slow_client_times_out_with_408_and_frees_worker() {
    let mut config = fast_config();
    config.io_timeout = Duration::from_millis(200);
    let fixture = start_with(config);

    let mut slow = connect(&fixture.addr);
    let started = Instant::now();
    let _ = slow.write_all(b"GET /signal/x/off");
    let data = read_all(&mut slow, Duration::from_secs(5));
    let elapsed = started.elapsed();
    let response = match parse_response(&data) {
        Some(response) => response,
        None => panic!("no 408 response: {:?}", String::from_utf8_lossy(&data)),
    };
    assert_eq!(response.status, 408, "{response:?}");
    assert_eq!(response.body, r#"{"error":"timeout"}"#);
    assert!(elapsed >= Duration::from_millis(150), "answered too early: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "answered too late: {elapsed:?}");
    assert_common_headers(&response, "408");

    // ワーカーは解放される。
    drop(slow);
    assert!(wait_until(Duration::from_secs(3), || fixture.manager.status().connections == 0));
    assert_eq!(http_get(&fixture.addr, &offer_path("any"), None).status, 404);
}

#[test]
fn auth_failure_is_delayed_and_compare_is_length_independent() {
    let mut config = fast_config();
    config.auth_failure_delay = Duration::from_millis(150);
    let fixture = start_with(config);
    let (_, token) = fixture.room("room-1");

    for presented in ["", "a", &"b".repeat(43), &"c".repeat(1000)] {
        let started = Instant::now();
        let response = if presented.is_empty() {
            exchange(
                &fixture.addr,
                format!("GET {} HTTP/1.1\r\nHost: localhost\r\n{TOKEN_HEADER}:\r\n\r\n", offer_path("room-1")).as_bytes(),
            )
        } else {
            http_get(&fixture.addr, &offer_path("room-1"), Some(presented))
        };
        let elapsed = started.elapsed();
        assert_eq!(response.status, 401, "token of length {}: {response:?}", presented.len());
        assert_eq!(response.body, r#"{"error":"unauthorized"}"#);
        assert!(
            elapsed >= Duration::from_millis(150),
            "401 for a token of length {} came back after only {elapsed:?}",
            presented.len()
        );
        assert!(elapsed < Duration::from_secs(3), "401 delay too long: {elapsed:?}");
    }

    // 正しいトークンには遅延がない。
    let started = Instant::now();
    assert_eq!(http_get(&fixture.addr, &offer_path("room-1"), Some(&token)).status, 204);
    assert!(started.elapsed() < Duration::from_millis(140));
}

#[test]
fn stop_joins_workers_with_half_open_connection_and_frees_port() {
    let mut config = fast_config();
    config.io_timeout = Duration::from_millis(500);
    let fixture = start_with(config);
    let port = fixture.port;
    fixture.room("room-1");

    // 半開き接続(リクエスト行の途中で止まる)と、ただ繋いだだけの接続。
    let mut half_open = connect(&fixture.addr);
    let _ = half_open.write_all(b"POST /signal/room-1/offer HTTP/1.1\r\nHost: x\r\nContent-Le");
    let _idle = connect(&fixture.addr);
    thread::sleep(Duration::from_millis(100));

    let started = Instant::now();
    let status = fixture.manager.stop();
    let elapsed = started.elapsed();
    assert!(
        elapsed <= Duration::from_millis(500) + Duration::from_secs(1),
        "stop() took {elapsed:?}, expected io_timeout + 1s at most"
    );
    assert!(!status.running);
    assert_eq!(fixture.manager.status().rooms, 0);

    // ポートは即時に再バインドできる。
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(listener) => drop(listener),
        Err(error) => panic!("port {port} was not released: {error}"),
    }
    // 再起動もできる。
    assert!(fixture.manager.start(fast_config()).is_ok());
}

#[test]
fn drop_stops_server_without_explicit_stop() {
    let port;
    {
        let fixture = start();
        port = fixture.port;
        fixture.room("room-1");
        let mut half_open = connect(&fixture.addr);
        let _ = half_open.write_all(b"GET /signal/room-1/off");
        thread::sleep(Duration::from_millis(50));
        // fixture(= SignalingManager)をここで Drop する。
    }
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(listener) => drop(listener),
        Err(error) => panic!("port {port} still bound after drop: {error}"),
    }
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "no listener must remain after drop");
}

#[test]
fn stop_discards_rooms_and_status_never_contains_tokens() {
    let fixture = start();
    let (_, token_a) = fixture.room("room-a");
    let (_, token_b) = fixture.room("room-b");
    ok_of(fixture.manager.publish_offer("room-a", OFFER));

    let running = fixture.manager.status();
    assert_eq!(running.rooms, 2);
    let serialized = ok_of(serde_json::to_string(&running));
    for key in ["running", "port", "address", "allowLan", "rooms", "connections", "lastError"] {
        assert!(serialized.contains(&format!("\"{key}\"")), "status JSON lacks {key}: {serialized}");
    }
    for secret in [token_a.as_str(), token_b.as_str(), "offer-marker"] {
        assert!(!serialized.contains(secret), "status JSON leaks a secret");
        assert!(!format!("{running:?}").contains(secret), "status Debug leaks a secret");
    }

    let stopped = fixture.manager.stop();
    assert!(!stopped.running);
    assert_eq!(stopped.rooms, 0);
    assert_eq!(fixture.manager.status().rooms, 0);
    let serialized = ok_of(serde_json::to_string(&stopped));
    assert!(!serialized.contains(&token_a) && !serialized.contains(&token_b));

    assert_eq!(err_of(fixture.manager.create_room("room-a", None)), "Signaling server is not running");
    assert_eq!(err_of(fixture.manager.poll_answer("room-a")), "Signal room not found");
    assert_eq!(err_of(fixture.manager.publish_offer("room-a", OFFER)), "Signal room not found");
    assert!(!fixture.manager.close_room("room-a"));
}

#[test]
fn debug_and_errors_redact_token_and_sdp() {
    const SECRET_SDP: &str = "v=0\r\ns=SECRETSDPMARKER\r\n";
    let fixture = start();
    let room = ok_of(fixture.manager.create_room("room-1", None));
    let token = room.room_token.clone();

    let debug = format!("{room:?}");
    assert!(!debug.contains(&token), "Debug leaks the room token: {debug}");
    assert!(debug.contains("[redacted]"), "Debug must show the redaction marker: {debug}");
    assert!(debug.contains("room-1"));
    let pretty = format!("{room:#?}");
    assert!(!pretty.contains(&token));

    // あらゆる Err 文字列。
    let mut messages = vec![
        err_of(fixture.manager.create_room("bad id!", None)),
        err_of(fixture.manager.create_room("room-2", Some("http://example.com/SECRETSDPMARKER"))),
        err_of(fixture.manager.publish_offer("missing", SECRET_SDP)),
        err_of(fixture.manager.poll_answer("missing")),
        err_of(fixture.manager.publish_offer("room-1", "v=0\u{0}SECRETSDPMARKER")),
        err_of(fixture.manager.publish_offer("room-1", "SECRETSDPMARKER")),
        err_of(fixture.manager.publish_offer("room-1", &format!("v=0\r\n{}SECRETSDPMARKER", "a".repeat(MAX_SDP_BYTES)))),
        err_of(validate_sdp("SECRETSDPMARKER")),
        err_of(validate_sdp("")),
        err_of(validate_relay_url("http://example.com/SECRETSDPMARKER")),
    ];
    let second = SignalingManager::default();
    messages.push(err_of(second.create_room("room-1", None)));
    messages.push(err_of(fixture.manager.start(SignalingConfig::ephemeral())));
    for message in &messages {
        assert!(!message.contains(&token), "error leaks the token: {message}");
        assert!(!message.contains("SECRETSDPMARKER"), "error leaks SDP: {message}");
        assert!(!message.contains("v=0"), "error leaks SDP: {message}");
    }

    // サーバー側で拒否した要求の後でも last_error / Debug にトークンも SDP も出ない。
    let wrong = "WRONGTOKENMARKER".to_string() + &"0".repeat(27);
    let _ = http_post(&fixture.addr, &offer_path("room-1"), Some(&wrong), &sdp_body(SECRET_SDP));
    let _ = http_post(&fixture.addr, &offer_path("room-1"), Some(&token), &sdp_body("SECRETSDPMARKER"));
    let _ = http_post(&fixture.addr, &offer_path("room-1"), Some(&token), "{SECRETSDPMARKER");
    let status = fixture.manager.status();
    let rendered = format!("{status:?} {}", ok_of(serde_json::to_string(&status)));
    for secret in [token.as_str(), "SECRETSDPMARKER", "WRONGTOKENMARKER"] {
        assert!(!rendered.contains(secret), "status leaks {secret}: {rendered}");
    }
    if let Some(last_error) = &status.last_error {
        assert!(!last_error.contains(&token) && !last_error.contains("SECRETSDPMARKER"));
    }
}

#[test]
fn signaling_source_has_no_print_macros() {
    let source = include_str!("../src/signaling.rs");
    for forbidden in ["println!", "eprintln!", "dbg!"] {
        assert!(!source.contains(forbidden), "signaling.rs must not contain {forbidden}");
    }
}

#[test]
fn four_rooms_with_concurrent_clients_do_not_cross_talk() {
    let fixture = start();
    let ids = ["room-0", "room-1", "room-2", "room-3"];
    let tokens: Vec<String> = ids.iter().map(|id| fixture.room(id).1).collect();

    let mut workers = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let addr = fixture.addr.clone();
        let id = id.to_string();
        let token = tokens.get(index).cloned().unwrap_or_default();
        let foreign_token = tokens.get((index + 1) % ids.len()).cloned().unwrap_or_default();
        let marker = format!("MARKER-OF-ROOM-{index}-END");
        workers.push(thread::spawn(move || -> Result<(), String> {
            let offer = format!("v=0\r\ns={marker}\r\nt=0 0\r\n");
            let answer = format!("v=0\r\ns=ANSWER-{marker}\r\nt=0 0\r\n");
            for round in 0..10 {
                let posted = http_post(&addr, &offer_path(&id), Some(&token), &sdp_body(&offer));
                if posted.status != 200 {
                    return Err(format!("{id} round {round}: POST offer -> {}", posted.status));
                }
                let fetched = http_get(&addr, &offer_path(&id), Some(&token));
                if fetched.status != 200 || !fetched.body.contains(&marker) {
                    return Err(format!("{id} round {round}: GET offer -> {} {}", fetched.status, fetched.body));
                }
                for other in 0..4 {
                    if other != index_of(&marker) && fetched.body.contains(&format!("MARKER-OF-ROOM-{other}-END")) {
                        return Err(format!("{id}: saw another room's SDP"));
                    }
                }
                // 他ルームのトークンは 401。
                let crossed = http_get(&addr, &offer_path(&id), Some(&foreign_token));
                if crossed.status != 401 {
                    return Err(format!("{id}: foreign token accepted with {}", crossed.status));
                }
            }
            let answered = http_post(&addr, &answer_path(&id), Some(&token), &sdp_body(&answer));
            if answered.status != 200 {
                return Err(format!("{id}: POST answer -> {}", answered.status));
            }
            Ok(())
        }));
    }
    for worker in workers {
        match worker.join() {
            Ok(Ok(())) => {}
            Ok(Err(message)) => panic!("{message}"),
            Err(_) => panic!("a client thread panicked"),
        }
    }
    for (index, id) in ids.iter().enumerate() {
        let answer = ok_of(fixture.manager.poll_answer(id)).unwrap_or_default();
        assert!(answer.contains(&format!("ANSWER-MARKER-OF-ROOM-{index}-END")), "room {id} answer: {answer}");
        for other in 0..4 {
            if other != index {
                assert!(!answer.contains(&format!("MARKER-OF-ROOM-{other}-END")));
            }
        }
    }
}

fn index_of(marker: &str) -> usize {
    marker
        .trim_start_matches("MARKER-OF-ROOM-")
        .trim_end_matches("-END")
        .parse()
        .unwrap_or(usize::MAX)
}

// ===========================================================================
// リレー
// ===========================================================================

#[test]
fn relay_url_validator_accepts_https_and_loopback_http_only() {
    assert_eq!(ok_of(validate_relay_url("https://relay.example/x/")), "https://relay.example/x");
    assert_eq!(ok_of(validate_relay_url("https://relay.example")), "https://relay.example");
    assert_eq!(ok_of(validate_relay_url("https://relay.example/")), "https://relay.example");
    assert_eq!(ok_of(validate_relay_url("https://relay.example:8443/a/b")), "https://relay.example:8443/a/b");
    assert_eq!(ok_of(validate_relay_url("http://127.0.0.1:9000/")), "http://127.0.0.1:9000");
    assert_eq!(ok_of(validate_relay_url("http://localhost:9000/relay")), "http://localhost:9000/relay");
    assert_eq!(ok_of(validate_relay_url("http://[::1]:9000/")), "http://[::1]:9000");

    for bad in [
        "http://192.168.0.2",
        "http://example.com",
        "http://10.0.0.1:80/x",
        "ftp://relay.example",
        "ws://relay.example",
        "relay.example",
        "",
        "https://",
    ] {
        assert_eq!(err_of(validate_relay_url(bad)), "Invalid signaling relay URL", "url {bad:?}");
    }
}

#[test]
fn relay_url_validator_rejects_userinfo_query_fragment_control_and_long_urls() {
    let long = format!("https://relay.example/{}", "a".repeat(4000));
    let cases = [
        "https://user:secret@relay.example/x".to_string(),
        "https://user@relay.example".to_string(),
        "https://relay.example/?token=1".to_string(),
        "https://relay.example/x?".to_string(),
        "https://relay.example/#fragment".to_string(),
        "https://relay.example/a\u{7}b".to_string(),
        "https://relay.example/a\nb".to_string(),
        "https://relay.example/a\r\nHost: evil".to_string(),
        "https://relay.example/a b".to_string(),
        "https://relay.example/a\\b".to_string(),
        "https://relay.example/\u{0}".to_string(),
        long,
    ];
    for bad in &cases {
        let message = err_of(validate_relay_url(bad));
        assert_eq!(message, "Invalid signaling relay URL", "url {bad:?}");
        assert!(!message.contains("secret"));
    }
}

// ---- 偽リレー(std のみ) --------------------------------------------------------------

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

fn http_response(status: u16, body: &str) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        302 => "Found",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Status",
    };
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(position) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(count) => data.extend_from_slice(&chunk[..count]),
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let headers: HashMap<String, String> = lines
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            Some((key.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect();
    let length = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => body.extend_from_slice(&chunk[..count]),
        }
    }
    Some(Seen { method, path, headers, body: String::from_utf8_lossy(&body).into_owned() })
}

/// `prefix` はリレー URL のパス部(例 `/relay`)。ハンドラーは 1 リクエストごとに生の応答を返す。
fn spawn_fake(
    prefix: &str,
    handler: impl Fn(&Seen) -> Vec<u8> + Send + Sync + 'static,
) -> FakeServer {
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(error) => panic!("fake relay bind failed: {error}"),
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let _ = listener.set_nonblocking(true);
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
                                let response = handler(&request);
                                let _ = stream.write_all(&response);
                                let _ = stream.flush();
                            }
                        });
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
    }
    FakeServer { base: format!("http://127.0.0.1:{port}{prefix}"), port, seen, stop }
}

impl FakeServer {
    fn requests(&self) -> Vec<Seen> {
        lk(&self.seen).clone()
    }
}

#[derive(Default)]
struct RelayState {
    token: Option<String>,
    offer: Option<(String, u64)>,
    answer: Option<String>,
}

#[test]
fn relay_room_round_trips_against_loopback_server() {
    // 内蔵サーバーは未知ルームを自動作成せず、トークンも Manager ごとに発行されるため、
    // 「ルームを最初の認証付き POST offer で作る外部リレー」(R-4)を std で偽装する。
    let state = Arc::new(Mutex::new(RelayState::default()));
    let handler_state = Arc::clone(&state);
    let relay = spawn_fake("/relay", move |request| {
        let Some(rest) = request.path.strip_prefix("/relay/signal/") else {
            return http_response(404, r#"{"error":"not_found"}"#);
        };
        let Some((room, kind)) = rest.split_once('/') else {
            return http_response(404, r#"{"error":"not_found"}"#);
        };
        if room != "room1" {
            return http_response(404, r#"{"error":"not_found"}"#);
        }
        let presented = request.headers.get("x-room-token").cloned().unwrap_or_default();
        let mut state = lk(&handler_state);
        match (request.method.as_str(), kind) {
            ("POST", "offer") => {
                if state.token.is_none() {
                    state.token = Some(presented.clone());
                }
                if state.token.as_deref() != Some(presented.as_str()) {
                    return http_response(401, r#"{"error":"unauthorized"}"#);
                }
                let body: Value = serde_json::from_str(&request.body).unwrap_or(Value::Null);
                let sdp = body.get("sdp").and_then(Value::as_str).unwrap_or("").to_string();
                let revision = state.offer.as_ref().map_or(1, |(_, r)| r + 1);
                state.offer = Some((sdp, revision));
                state.answer = None;
                http_response(200, &json!({ "ok": true, "revision": revision }).to_string())
            }
            ("GET", "answer") => {
                if state.token.as_deref() != Some(presented.as_str()) {
                    return http_response(401, r#"{"error":"unauthorized"}"#);
                }
                match (&state.answer, &state.offer) {
                    (Some(answer), Some((_, revision))) => {
                        http_response(200, &json!({ "sdp": answer, "revision": revision }).to_string())
                    }
                    _ => http_response(204, ""),
                }
            }
            _ => http_response(404, r#"{"error":"not_found"}"#),
        }
    });

    let host = SignalingManager::default();
    let room = ok_of(host.create_room("room1", Some(&relay.base)));
    assert_eq!(room.transport, SignalTransport::Relay);
    assert_eq!(room.signal_url, relay.base);
    assert!(!host.status().running, "relay rooms do not need the local server");

    ok_of(host.publish_offer("room1", OFFER));
    {
        let state = lk(&state);
        assert_eq!(state.token.as_deref(), Some(room.room_token.as_str()));
        assert_eq!(state.offer.as_ref().map(|(sdp, _)| sdp.as_str()), Some(OFFER));
    }
    let requests = relay.requests();
    let first = requests.first().cloned();
    let first = match first {
        Some(first) => first,
        None => panic!("the relay saw no request"),
    };
    assert_eq!(first.method, "POST");
    assert_eq!(first.path, "/relay/signal/room1/offer");
    assert_eq!(first.headers.get("x-room-token").map(String::as_str), Some(room.room_token.as_str()));
    assert!(first
        .headers
        .get("content-type")
        .is_some_and(|value| value.starts_with("application/json")));
    let sent: Value = serde_json::from_str(&first.body).unwrap_or(Value::Null);
    assert_eq!(sent.get("sdp").and_then(Value::as_str), Some(OFFER));

    // 未着 → None。到着 → 非消費で同じ値。
    assert_eq!(ok_of(host.poll_answer("room1")), None);
    lk(&state).answer = Some(ANSWER.to_string());
    assert_eq!(ok_of(host.poll_answer("room1")), Some(ANSWER.to_string()));
    assert_eq!(ok_of(host.poll_answer("room1")), Some(ANSWER.to_string()));
    let polls: Vec<Seen> = relay.requests().into_iter().filter(|r| r.method == "GET").collect();
    assert!(!polls.is_empty());
    assert!(polls.iter().all(|r| r.path == "/relay/signal/room1/answer"));
    assert!(polls
        .iter()
        .all(|r| r.headers.get("x-room-token").map(String::as_str) == Some(room.room_token.as_str())));

    // 再公開で revision が進み answer が消える(リレー側の挙動に従う)。
    ok_of(host.publish_offer("room1", OFFER_2));
    assert_eq!(ok_of(host.poll_answer("room1")), None);

    // 同じ id を別トークンで再作成すると、リレーは 401 を返し、固定文言のエラーになる。
    let replaced = ok_of(host.create_room("room1", Some(&relay.base)));
    assert_ne!(replaced.room_token, room.room_token);
    assert_eq!(err_of(host.publish_offer("room1", OFFER)), "Signaling relay HTTP 401");
    let _ = relay.port;
}

#[test]
fn relay_client_does_not_follow_redirects() {
    let target = spawn_fake("", |_| http_response(200, r#"{"ok":true,"revision":1}"#));
    let target_url = format!("http://127.0.0.1:{}/signal/room1/offer", target.port);
    let redirector = spawn_fake("", move |_| {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {target_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    });

    let host = SignalingManager::default();
    ok_of(host.create_room("room1", Some(&redirector.base)));
    assert_eq!(err_of(host.publish_offer("room1", OFFER)), "Signaling relay HTTP 302");
    assert_eq!(err_of(host.poll_answer("room1")), "Signaling relay HTTP 302");
    thread::sleep(Duration::from_millis(300));
    assert!(!redirector.requests().is_empty(), "the redirecting relay must have been contacted");
    assert!(target.requests().is_empty(), "the redirect target must never be contacted");
}

#[test]
fn relay_errors_contain_no_url_token_or_sdp() {
    const SECRET_OFFER: &str = "v=0\r\ns=SECRETSDPMARKER\r\n";
    let check = |label: &str, message: &str, token: &str, expected: &str| {
        assert_eq!(message, expected, "{label}");
        for secret in [token, "SECRETSDPMARKER", "127.0.0.1", "http://", "ureq", "refused", "timed out"] {
            assert!(!message.contains(secret), "{label}: error leaks {secret:?}: {message}");
        }
    };

    // 500
    let broken = spawn_fake("", |_| http_response(500, r#"{"error":"boom SECRETSDPMARKER"}"#));
    let host = SignalingManager::default();
    let room = ok_of(host.create_room("room1", Some(&broken.base)));
    check("500 publish", &err_of(host.publish_offer("room1", SECRET_OFFER)), &room.room_token, "Signaling relay HTTP 500");
    check("500 poll", &err_of(host.poll_answer("room1")), &room.room_token, "Signaling relay HTTP 500");

    // 接続拒否: 一度 bind したポートを閉じる。
    let closed_port = {
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(listener) => listener,
            Err(error) => panic!("bind failed: {error}"),
        };
        listener.local_addr().map(|a| a.port()).unwrap_or(1)
    };
    let refused_host = SignalingManager::default();
    let refused_room = ok_of(refused_host.create_room("room1", Some(&format!("http://127.0.0.1:{closed_port}"))));
    check(
        "refused publish",
        &err_of(refused_host.publish_offer("room1", SECRET_OFFER)),
        &refused_room.room_token,
        "Signaling relay request failed",
    );
    check(
        "refused poll",
        &err_of(refused_host.poll_answer("room1")),
        &refused_room.room_token,
        "Signaling relay request failed",
    );

    // タイムアウト: 受け付けたまま応答しない(クライアントは 5 秒で打ち切る)。
    let silent = spawn_fake("", |_| {
        thread::sleep(Duration::from_secs(7));
        http_response(200, "{}")
    });
    let slow_host = SignalingManager::default();
    let slow_room = ok_of(slow_host.create_room("room1", Some(&silent.base)));
    let started = Instant::now();
    let message = err_of(slow_host.publish_offer("room1", SECRET_OFFER));
    let elapsed = started.elapsed();
    check("timeout publish", &message, &slow_room.room_token, "Signaling relay request failed");
    assert!(elapsed >= Duration::from_secs(3), "gave up too early: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(7), "no client timeout was applied: {elapsed:?}");
}

#[test]
fn relay_client_rejects_oversized_or_invalid_answer() {
    let serve = |body: String| {
        spawn_fake("", move |request| {
            if request.method == "GET" {
                http_response(200, &body)
            } else {
                http_response(200, r#"{"ok":true,"revision":1}"#)
            }
        })
    };
    let poll = |relay: &FakeServer| {
        let host = SignalingManager::default();
        ok_of(host.create_room("room1", Some(&relay.base)));
        host.poll_answer("room1")
    };

    // 正常な answer(対照)。
    let valid = serve(json!({ "sdp": ANSWER, "revision": 1 }).to_string());
    assert_eq!(ok_of(poll(&valid)), Some(ANSWER.to_string()));

    // 128KiB を超える本文。
    let huge_sdp = sdp_of_len(MAX_BODY_BYTES + 4096);
    let oversized = serve(json!({ "sdp": huge_sdp, "revision": 1 }).to_string());
    let result = poll(&oversized);
    assert!(is_err(&result), "an oversized relay answer must be rejected");
    assert!(!err_of(result).contains("aaaa"));

    // 本文は小さいが SDP が v=0 で始まらない。
    let invalid = serve(json!({ "sdp": "hello world", "revision": 1 }).to_string());
    let result = poll(&invalid);
    assert!(is_err(&result), "an answer that does not start with v=0 must be rejected");
    assert!(!err_of(result).contains("hello world"));

    // sdp が文字列でない。
    let not_string = serve(json!({ "sdp": 42, "revision": 1 }).to_string());
    assert!(is_err(&poll(&not_string)));

    // SDP 上限(65536 byte)超過。
    let over_sdp = serve(json!({ "sdp": sdp_of_len(MAX_SDP_BYTES + 1), "revision": 1 }).to_string());
    assert!(is_err(&poll(&over_sdp)));
}

// ===========================================================================
// ゲスト音声(エンジン統合)
// ===========================================================================

fn guest_layer(room: &str, name: &str) -> Layer {
    let value = json!({
        "id": format!("layer-{room}"),
        "name": name,
        "kind": {
            "kind": "guest",
            "room_id": room,
            "guest_name": name,
            "invite_url": "",
            "audio_enabled": true,
            "muted": false
        }
    });
    match serde_json::from_value::<Layer>(value) {
        Ok(layer) => layer,
        Err(error) => panic!("guest layer JSON was rejected: {error}"),
    }
}

fn clear_audio_sources(engine: &StudioEngine) {
    for source in engine.get_audio_state() {
        ok_of(engine.remove_audio_source(&source.id));
    }
}

fn engine_with_guests(rooms: &[&str]) -> (StudioEngine, String) {
    let engine = StudioEngine::new();
    clear_audio_sources(&engine);
    let slide = match engine.selected_slide_id() {
        Some(slide) => slide,
        None => panic!("the default project must have a selected slide"),
    };
    for room in rooms {
        ok_of(engine.add_layer(&slide, guest_layer(room, "Guest")));
    }
    (engine, slide)
}

fn pcm_b64(samples: &[f32]) -> String {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    STANDARD.encode(bytes)
}

fn dc_stereo(value: f32, frames: usize) -> String {
    pcm_b64(&vec![value; frames * 2])
}

fn push_dc(engine: &StudioEngine, room: &str, value: f32) -> GuestAudioStatus {
    ok_of(engine.push_guest_audio_pcm(room, &dc_stereo(value, 4800), 48_000, 2))
}

fn push_err(result: Result<GuestAudioStatus, String>) -> String {
    match result {
        Err(error) => error,
        Ok(status) => panic!("expected an error, got {status:?}"),
    }
}

fn mix_settings(gain_db: f32, monitor: bool, stream: bool, record: bool, tracks: u8, muted: bool) -> GuestMixSettings {
    GuestMixSettings {
        muted,
        gain_db,
        buses: BusRouting { monitor, stream, record },
        record_tracks: tracks,
    }
}

fn assert_level(samples: &[f32], expected: f32, tolerance: f32, label: &str) {
    assert!(!samples.is_empty(), "{label}: no samples");
    for (index, value) in samples.iter().enumerate() {
        assert!(
            (value - expected).abs() <= tolerance,
            "{label}: sample {index} = {value}, expected {expected} ± {tolerance}"
        );
    }
}

fn meter_ids(engine: &StudioEngine) -> Vec<String> {
    ok_of(engine.poll_audio_meters()).sources.keys().cloned().collect()
}

#[test]
fn push_registers_guest_source_and_reaches_all_three_buses() {
    let (engine, _) = engine_with_guests(&["room-a"]);
    let status = push_dc(&engine, "room-a", 0.5);
    assert_eq!(status.room_id, "room-a");
    assert_eq!(status.source_id, "guest:room-a");
    assert!(!status.muted);
    assert!((95..=100).contains(&status.buffered_ms), "buffered_ms was {}", status.buffered_ms);
    assert_eq!(status.dropped_frames, 0);
    assert_eq!(status.underruns, 0);

    let (buses, tracks) = ok_of(engine.mix_probe(480, 0));
    assert!(tracks.is_empty());
    assert_level(&buses.monitor, 0.5, 1e-3, "monitor");
    assert_level(&buses.stream, 0.5, 1e-3, "stream");
    assert_level(&buses.record, 0.5, 1e-3, "record");

    assert!(meter_ids(&engine).iter().any(|id| id == "guest:room-a"), "meters: {:?}", meter_ids(&engine));
}

#[test]
fn push_validates_in_documented_order() {
    assert_eq!(GUEST_AUDIO_MAX_B64_LEN, 102_400);
    assert_eq!(STANDARD.encode(vec![0u8; 9600 * 2 * 4]).len(), GUEST_AUDIO_MAX_B64_LEN);

    let (engine, slide) = engine_with_guests(&["room-a"]);
    let valid = dc_stereo(0.1, 480);
    let long_id = "r".repeat(65);

    // 1: room id が不正(以降のどの条件も同時に満たしていても最初に判定される)。
    for bad_room in ["", "bad room", "room/1", "日本語", "room.1", long_id.as_str()] {
        assert_eq!(
            push_err(engine.push_guest_audio_pcm(bad_room, "!!!", 1, 9)),
            "Invalid room id",
            "room {bad_room:?}"
        );
    }

    // 2: 形式が不正(room は未知でもよい)。
    for (rate, channels) in [(48_000, 0u16), (48_000, 3), (7_999, 2), (96_001, 2), (0, 1)] {
        assert_eq!(
            push_err(engine.push_guest_audio_pcm("ghost", &"A".repeat(GUEST_AUDIO_MAX_B64_LEN + 1), rate, channels)),
            "Unsupported guest audio format",
            "rate {rate} channels {channels}"
        );
    }

    // 3: base64 が長すぎる(中身が不正でもこのエラー)。
    assert_eq!(
        push_err(engine.push_guest_audio_pcm("ghost", &"A".repeat(GUEST_AUDIO_MAX_B64_LEN + 1), 48_000, 2)),
        "Guest audio chunk too large"
    );
    assert_eq!(
        push_err(engine.push_guest_audio_pcm("room-a", &"!".repeat(GUEST_AUDIO_MAX_B64_LEN + 1), 48_000, 1)),
        "Guest audio chunk too large"
    );

    // 4: 復号失敗、空、アラインメント違反。
    for (label, payload, channels) in [
        ("not base64", "!!!!".to_string(), 2u16),
        ("empty", String::new(), 2),
        ("stereo misaligned", STANDARD.encode([0u8; 4]), 2),
        ("mono misaligned", STANDARD.encode([0u8; 3]), 1),
        ("stereo odd frames", STANDARD.encode([0u8; 12]), 2),
    ] {
        assert_eq!(
            push_err(engine.push_guest_audio_pcm("ghost", &payload, 48_000, channels)),
            "Invalid guest audio chunk",
            "{label}"
        );
    }

    // 5: フレーム数が 9600 を超える(room は未知でもこのエラーが先)。
    let too_many_mono = pcm_b64(&vec![0.0f32; 9601]);
    assert!(too_many_mono.len() <= GUEST_AUDIO_MAX_B64_LEN);
    assert_eq!(
        push_err(engine.push_guest_audio_pcm("ghost", &too_many_mono, 48_000, 1)),
        "Guest audio chunk too large"
    );
    assert_eq!(
        push_err(engine.push_guest_audio_pcm("room-a", &too_many_mono, 48_000, 1)),
        "Guest audio chunk too large"
    );

    // 6: ゲストレイヤーがない room。
    assert_eq!(push_err(engine.push_guest_audio_pcm("ghost", &valid, 48_000, 2)), "Unknown guest room");

    // 7: 枠が埋まっている状態で未登録の room。
    for room in ["room-b", "room-c", "room-d", "room-e"] {
        ok_of(engine.add_layer(&slide, guest_layer(room, "Guest")));
    }
    for room in ["room-a", "room-b", "room-c", "room-d"] {
        ok_of(engine.push_guest_audio_pcm(room, &valid, 48_000, 2));
    }
    assert_eq!(MAX_GUESTS, 4);
    assert_eq!(push_err(engine.push_guest_audio_pcm("room-e", &valid, 48_000, 2)), "Guest limit reached");
    // 7 より前の検証が優先される。
    assert_eq!(push_err(engine.push_guest_audio_pcm("room-e", "!!!!", 48_000, 2)), "Invalid guest audio chunk");
    assert_eq!(push_err(engine.push_guest_audio_pcm("ghost", &valid, 48_000, 2)), "Unknown guest room");

    // 上限ちょうどの base64(9600 フレームのステレオ)は受理される。
    let exactly_max = pcm_b64(&vec![0.0f32; 9600 * 2]);
    assert_eq!(exactly_max.len(), GUEST_AUDIO_MAX_B64_LEN);
    assert!(engine.push_guest_audio_pcm("room-a", &exactly_max, 48_000, 2).is_ok());
}

#[test]
fn push_for_room_without_guest_layer_registers_nothing() {
    let (engine, _) = engine_with_guests(&["room-a"]);
    assert_eq!(push_err(engine.push_guest_audio_pcm("ghost", &dc_stereo(0.5, 480), 48_000, 2)), "Unknown guest room");
    assert!(engine.guest_audio_status().is_empty());
    assert!(!meter_ids(&engine).iter().any(|id| id.starts_with(GUEST_SOURCE_PREFIX)));
    assert!(!engine.stop_guest_audio("ghost"));
}

#[test]
fn fifth_guest_is_rejected_and_slot_frees_after_stop() {
    let rooms = ["room-a", "room-b", "room-c", "room-d", "room-e"];
    let (engine, _) = engine_with_guests(&rooms);
    let chunk = dc_stereo(0.1, 480);
    for room in &rooms[..4] {
        ok_of(engine.push_guest_audio_pcm(room, &chunk, 48_000, 2));
    }
    assert_eq!(engine.guest_audio_status().len(), 4);
    assert_eq!(push_err(engine.push_guest_audio_pcm("room-e", &chunk, 48_000, 2)), "Guest limit reached");

    assert!(engine.stop_guest_audio("room-a"));
    assert!(!engine.stop_guest_audio("room-a"), "stopping twice reports false");
    assert_eq!(engine.guest_audio_status().len(), 3);
    ok_of(engine.push_guest_audio_pcm("room-e", &chunk, 48_000, 2));
    assert_eq!(engine.guest_audio_status().len(), 4);
    // 枠は room-e が使っているので、room-a は再び入れない。
    assert_eq!(push_err(engine.push_guest_audio_pcm("room-a", &chunk, 48_000, 2)), "Guest limit reached");

    // 既に登録済みの room は枠が埋まっていても push できる。
    ok_of(engine.push_guest_audio_pcm("room-b", &chunk, 48_000, 2));
    // ステータスは room_id 昇順。
    let ids: Vec<String> = engine.guest_audio_status().into_iter().map(|s| s.room_id).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);
}

#[test]
fn four_guests_mix_independently_with_routing_mute_and_gain() {
    let rooms = ["room-1", "room-2", "room-3", "room-4"];
    let (engine, _) = engine_with_guests(&rooms);
    // g1: 0.1 全バス / g2: 0.2 monitor のみ / g3: 0.3 を −6.02dB で stream+record / g4: 0.4 ミュート
    ok_of(engine.set_guest_audio_mix("room-1", mix_settings(0.0, true, true, true, 1, false)));
    ok_of(engine.set_guest_audio_mix("room-2", mix_settings(0.0, true, false, false, 1, false)));
    ok_of(engine.set_guest_audio_mix("room-3", mix_settings(-6.0206, false, true, true, 1, false)));
    ok_of(engine.set_guest_audio_mix("room-4", mix_settings(0.0, true, true, true, 1, true)));
    for (room, level) in rooms.iter().zip([0.1f32, 0.2, 0.3, 0.4]) {
        push_dc(&engine, room, level);
    }
    assert_eq!(engine.guest_audio_status().len(), 4);

    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.1 + 0.2, 1e-3, "monitor = g1 + g2");
    assert_level(&buses.stream, 0.1 + 0.15, 1e-3, "stream = g1 + g3");
    assert_level(&buses.record, 0.1 + 0.15, 1e-3, "record = g1 + g3");

    // 4 人全員がメーターに載る。
    let ids = meter_ids(&engine);
    for room in rooms {
        assert!(ids.iter().any(|id| id == &format!("guest:{room}")), "missing meter for {room}: {ids:?}");
    }
}

#[test]
fn muted_guest_drops_chunks_and_never_replays_after_unmute() {
    let (engine, _) = engine_with_guests(&["room-a"]);
    ok_of(engine.set_guest_audio_mix("room-a", mix_settings(0.0, true, true, true, 1, true)));
    let status = push_dc(&engine, "room-a", 0.5);
    assert_eq!(status.buffered_ms, 0, "a muted push must discard the chunk");
    assert!(status.muted);

    ok_of(engine.set_guest_audio_mix("room-a", mix_settings(0.0, true, true, true, 1, false)));
    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.0, 0.0, "monitor right after unmute");
    assert_level(&buses.stream, 0.0, 0.0, "stream right after unmute");
    assert_level(&buses.record, 0.0, 0.0, "record right after unmute");

    // 先に溜めた音声も、ミュートした時点で破棄され、アンミュートで復活しない。
    let status = push_dc(&engine, "room-a", 0.5);
    assert!(status.buffered_ms >= 90);
    ok_of(engine.set_guest_audio_mix("room-a", mix_settings(0.0, true, true, true, 1, true)));
    ok_of(engine.set_guest_audio_mix("room-a", mix_settings(0.0, true, true, true, 1, false)));
    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.0, 0.0, "monitor after mute/unmute cycle");
    assert_level(&buses.stream, 0.0, 0.0, "stream after mute/unmute cycle");

    // その後の新しい音声は通常どおり出る。
    push_dc(&engine, "room-a", 0.5);
    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.5, 1e-3, "monitor with fresh audio");
}

#[test]
fn guest_record_tracks_follow_mix_settings() {
    let (engine, _) = engine_with_guests(&["room-a"]);
    ok_of(engine.set_guest_audio_mix("room-a", mix_settings(0.0, true, true, true, 0b100010, false)));
    push_dc(&engine, "room-a", 0.5);

    let (_, tracks) = ok_of(engine.mix_probe(480, 63));
    assert_eq!(tracks.len(), 6);
    for (index, track) in tracks.iter().enumerate() {
        let number = index + 1;
        if number == 2 || number == 6 {
            assert_level(track, 0.5, 1e-3, &format!("track {number}"));
        } else {
            assert_level(track, 0.0, 0.0, &format!("track {number}"));
        }
    }

    // マスクで選んだトラックだけが返る。
    let (_, only_two) = ok_of(engine.mix_probe(480, 0b000010));
    assert_eq!(only_two.len(), 1);
    assert_level(only_two.first().map_or(&[][..], Vec::as_slice), 0.5, 1e-3, "track 2 alone");
    let (_, only_one) = ok_of(engine.mix_probe(480, 0b000001));
    assert_eq!(only_one.len(), 1);
    assert_level(only_one.first().map_or(&[][..], Vec::as_slice), 0.0, 0.0, "track 1 is not selected by the guest");
}

#[test]
fn mix_settings_are_sanitized_and_survive_reregistration() {
    let (engine, _) = engine_with_guests(&["room-a"]);
    assert_eq!(err_of(engine.set_guest_audio_mix("ghost", GuestMixSettings::default())), "Unknown guest room");

    let defaults = GuestMixSettings::default();
    assert!(!defaults.muted);
    assert_eq!(defaults.gain_db, 0.0);
    assert_eq!(defaults.buses, BusRouting::all());
    assert_eq!(defaults.record_tracks, 1);

    let sanitized = ok_of(engine.set_guest_audio_mix("room-a", mix_settings(f32::NAN, true, true, true, 0xff, false)));
    assert_eq!(sanitized.gain_db, 0.0);
    assert_eq!(sanitized.record_tracks, 0x3f);
    assert_eq!(ok_of(engine.set_guest_audio_mix("room-a", mix_settings(30.0, true, true, true, 1, false))).gain_db, 24.0);
    assert_eq!(ok_of(engine.set_guest_audio_mix("room-a", mix_settings(-200.0, true, true, true, 1, false))).gain_db, -96.0);
    assert_eq!(ok_of(engine.set_guest_audio_mix("room-a", mix_settings(f32::INFINITY, true, true, true, 1, false))).gain_db, 0.0);
    assert_eq!(ok_of(engine.set_guest_audio_mix("room-a", mix_settings(f32::NEG_INFINITY, true, true, true, 1, false))).gain_db, 0.0);

    // 未登録のうちに保存した設定が、最初の push から効く。
    let stored = ok_of(engine.set_guest_audio_mix("room-a", mix_settings(-6.0206, true, true, true, 1, false)));
    assert!((stored.gain_db + 6.0206).abs() < 1e-4);
    assert!(engine.guest_audio_status().is_empty(), "setting the mix must not register the source");
    push_dc(&engine, "room-a", 0.5);
    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.25, 1e-3, "gain applied from the first push");

    // stop → 再 push でも設定は維持される(`guest_mix` は保持)。
    assert!(engine.stop_guest_audio("room-a"));
    assert!(engine.guest_audio_status().is_empty());
    push_dc(&engine, "room-a", 0.5);
    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.25, 1e-3, "gain kept across stop and re-push");
}

#[test]
fn stale_guest_is_pruned_and_meter_entry_disappears() {
    assert_eq!(GUEST_AUDIO_STALE, Duration::from_secs(5));
    let (engine, _) = engine_with_guests(&["room-a"]);
    push_dc(&engine, "room-a", 0.5);
    assert!(meter_ids(&engine).iter().any(|id| id == "guest:room-a"));

    // 十分新しいゲストは残る。
    assert!(engine.prune_guest_audio(Duration::from_secs(3600)).is_empty());
    assert_eq!(engine.guest_audio_status().len(), 1);

    let removed = engine.prune_guest_audio(Duration::ZERO);
    assert_eq!(removed, vec!["room-a".to_string()]);
    assert!(engine.guest_audio_status().is_empty());
    assert!(!meter_ids(&engine).iter().any(|id| id == "guest:room-a"));

    // もう一度 push すれば登録し直せる。
    push_dc(&engine, "room-a", 0.5);
    assert!(meter_ids(&engine).iter().any(|id| id == "guest:room-a"));
}

#[test]
fn deleting_layer_or_replacing_project_removes_guest_audio() {
    // レイヤー削除 → 次のミックスで掃除され、設定も破棄される。
    let (engine, slide) = engine_with_guests(&["room-a"]);
    ok_of(engine.set_guest_audio_mix("room-a", mix_settings(-12.0, true, true, true, 1, false)));
    push_dc(&engine, "room-a", 0.5);
    assert_eq!(engine.guest_audio_status().len(), 1);
    ok_of(engine.delete_layer(&slide, "layer-room-a"));
    let _ = ok_of(engine.mix_probe(480, 0));
    assert!(engine.guest_audio_status().is_empty(), "the guest of a deleted layer must be pruned");
    assert!(!meter_ids(&engine).iter().any(|id| id == "guest:room-a"));
    assert_eq!(push_err(engine.push_guest_audio_pcm("room-a", &dc_stereo(0.5, 480), 48_000, 2)), "Unknown guest room");
    // レイヤーを作り直すと設定は既定値に戻っている(−12dB が残っていない)。
    ok_of(engine.add_layer(&slide, guest_layer("room-a", "Guest")));
    push_dc(&engine, "room-a", 0.5);
    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.5, 1e-3, "settings of the deleted layer must be gone");

    // プロジェクト置換(import)→ ゲスト音声は全消去。レイヤーが復元されても設定は既定値。
    let (engine, _) = engine_with_guests(&["room-a"]);
    ok_of(engine.set_guest_audio_mix("room-a", mix_settings(-12.0, true, true, true, 1, false)));
    push_dc(&engine, "room-a", 0.5);
    let json = ok_of(engine.export_project_json());
    ok_of(engine.import_project_json(&json));
    assert!(engine.guest_audio_status().is_empty(), "replace_project clears the guests immediately");
    clear_audio_sources(&engine);
    assert!(!meter_ids(&engine).iter().any(|id| id.starts_with(GUEST_SOURCE_PREFIX)));
    push_dc(&engine, "room-a", 0.5);
    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.5, 1e-3, "settings must reset on replace_project");

    // プリセット適用でも同様。
    let (engine, _) = engine_with_guests(&["room-a"]);
    push_dc(&engine, "room-a", 0.5);
    ok_of(engine.apply_preset(PresetKind::GameStream));
    assert!(engine.guest_audio_status().is_empty());
    assert_eq!(push_err(engine.push_guest_audio_pcm("room-a", &dc_stereo(0.5, 480), 48_000, 2)), "Unknown guest room");
}

#[test]
fn output_format_change_rebuilds_guest_sources() {
    let (engine, _) = engine_with_guests(&["room-a"]);
    ok_of(engine.set_guest_audio_mix("room-a", mix_settings(-6.0206, true, true, true, 1, false)));
    push_dc(&engine, "room-a", 0.5);
    assert_eq!(engine.guest_audio_status().len(), 1);

    let mut config = engine.get_project().output.clone();
    config.audio_sample_rate = 44_100;
    config.audio_channels = 1;
    ok_of(engine.update_output_config(config));

    // 新形式の空リングで再登録される。
    let status = engine.guest_audio_status();
    assert_eq!(status.len(), 1, "the guest must survive the mixer rebuild");
    assert_eq!(status.first().map(|s| s.room_id.as_str()), Some("room-a"));
    assert_eq!(status.first().map(|s| s.buffered_ms), Some(0));

    // 48kHz ステレオで push しても、新形式(44.1kHz モノラル)の長さでミックスされる。
    push_dc(&engine, "room-a", 0.5);
    clear_audio_sources(&engine);
    let (buses, _) = ok_of(engine.mix_probe(441, 0));
    assert_eq!(buses.monitor.len(), 441);
    assert_eq!(buses.stream.len(), 441);
    assert_eq!(buses.record.len(), 441);
    // 設定(−6.02dB)は維持されている。
    assert_level(&buses.monitor, 0.25, 1e-3, "gain kept across the format change");
}

#[test]
fn guest_prefix_is_reserved_for_audio_source_commands() {
    assert_eq!(GUEST_SOURCE_PREFIX, "guest:");
    let (engine, _) = engine_with_guests(&["room-a"]);
    push_dc(&engine, "room-a", 0.5);
    let sources_before = engine.get_audio_state().len();

    assert!(is_err(&engine.add_audio_source(AudioSourceConfig::new("guest:room-a", "Imposter"))));
    assert!(is_err(&engine.add_audio_source(AudioSourceConfig::new("guest:other", "Other"))));
    assert!(is_err(&engine.remove_audio_source("guest:room-a")));
    assert!(is_err(&engine.remove_audio_source("guest:unregistered")));
    assert_eq!(engine.get_audio_state().len(), sources_before);

    // ゲストの状態は変わらない。
    let status = engine.guest_audio_status();
    assert_eq!(status.len(), 1);
    assert_eq!(status.first().map(|s| s.source_id.as_str()), Some("guest:room-a"));
    let (buses, _) = ok_of(engine.mix_probe(480, 0));
    assert_level(&buses.monitor, 0.5, 1e-3, "guest audio must be untouched by the rejected commands");

    // 接頭辞に似ているだけの id は通常どおり使える。
    ok_of(engine.add_audio_source(AudioSourceConfig::new("guests", "Guests")));
    ok_of(engine.remove_audio_source("guests"));
}

#[test]
fn guest_sources_never_appear_in_project_json_or_audio_state() {
    let (engine, _) = engine_with_guests(&["room-a", "room-b"]);
    push_dc(&engine, "room-a", 0.5);
    push_dc(&engine, "room-b", 0.5);
    let _ = ok_of(engine.mix_probe(480, 0));

    let json = ok_of(engine.export_project_json());
    assert!(!json.contains("guest:"), "project JSON must not contain guest audio sources");
    assert!(engine.get_audio_state().iter().all(|source| !source.id.starts_with("guest:")));
    assert!(engine
        .get_project()
        .audio_sources
        .iter()
        .all(|source| !source.id.starts_with("guest:")));
    // ミキサー(メーター)にだけ現れる。
    let ids = meter_ids(&engine);
    assert!(ids.iter().any(|id| id == "guest:room-a") && ids.iter().any(|id| id == "guest:room-b"));
}

#[test]
fn concurrent_pushes_and_mixes_do_not_deadlock() {
    let rooms = ["room-a", "room-b", "room-c", "room-d"];
    let (engine, _) = engine_with_guests(&rooms);
    let engine = Arc::new(engine);
    let deadline = Instant::now() + Duration::from_secs(1);
    let (tx, rx) = mpsc::channel::<Result<(), String>>();

    let mut handles = Vec::new();
    for room in rooms {
        let engine = Arc::clone(&engine);
        let tx = tx.clone();
        handles.push(thread::spawn(move || {
            let chunk = dc_stereo(0.2, 480);
            let mut outcome = Ok(());
            while Instant::now() < deadline {
                if let Err(error) = engine.push_guest_audio_pcm(room, &chunk, 48_000, 2) {
                    outcome = Err(format!("push to {room} failed: {error}"));
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
            let _ = tx.send(outcome);
        }));
    }
    {
        let engine = Arc::clone(&engine);
        let tx = tx.clone();
        handles.push(thread::spawn(move || {
            let mut outcome = Ok(());
            while Instant::now() < deadline {
                if let Err(error) = engine.mix_probe(480, 0b11) {
                    outcome = Err(format!("mix_probe failed: {error}"));
                    break;
                }
                thread::sleep(Duration::from_millis(3));
            }
            let _ = tx.send(outcome);
        }));
    }
    drop(tx);

    for _ in 0..5 {
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(Ok(())) => {}
            Ok(Err(message)) => panic!("{message}"),
            Err(_) => panic!("deadlock: a worker did not finish within 15s"),
        }
    }
    for handle in handles {
        assert!(handle.join().is_ok(), "a worker thread panicked");
    }
    let status = engine.guest_audio_status();
    assert_eq!(status.len(), 4);
    for guest in &status {
        assert!(guest.buffered_ms <= 1000, "{} buffered {}ms", guest.room_id, guest.buffered_ms);
    }
    let _ = AtomicUsize::new(0);
}
