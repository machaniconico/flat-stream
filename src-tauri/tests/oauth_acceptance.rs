//! F1 OAuth 連携 (`flat_studio::oauth`) の独立受け入れテスト(SPEC §7.1 AC-01〜AC-80)。
//!
//! モックプロバイダーはループバックの `TcpListener` だけを使い、外部ネットワークへは出ない。
//! 秘密には `SENTINEL` を含む値を使い、漏洩検査は「SENTINEL を含まない」で判定する。

use flat_studio::engine::StudioEngine;
use flat_studio::oauth::{
    pkce_challenge, production_endpoints, OAuthClientRequest, OAuthHooks, OAuthManager,
    OAuthProvider,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

const CLIENT_ID: &str = "test-client.id_1";
const CLIENT_SECRET: &str = "SENTINEL_CLIENT_SECRET";
const CODE: &str = "SENTINEL_CODE";
const BASE_MS: u64 = 1_700_000_000_000;
const WAIT: Duration = Duration::from_secs(20);
const YT_SCOPE: &str = "https://www.googleapis.com/auth/youtube.readonly";
const TW_SCOPE: &str = "channel:read:stream_key";
const YT_DEFAULT_URL: &str = "rtmp://a.rtmp.youtube.com/live2";

const CODES: [&str; 27] = [
    "OAUTH_CLIENT_REQUIRED",
    "OAUTH_CLIENT_INVALID",
    "OAUTH_CLIENT_LOCKED",
    "OAUTH_BUSY",
    "OAUTH_ALREADY_CONNECTED",
    "OAUTH_RNG",
    "OAUTH_START",
    "OAUTH_BROWSER",
    "OAUTH_CANCELLED",
    "OAUTH_TIMEOUT",
    "OAUTH_DENIED",
    "OAUTH_CALLBACK_FAILED",
    "OAUTH_NETWORK",
    "OAUTH_HTTP",
    "OAUTH_RESPONSE",
    "OAUTH_SCOPE",
    "OAUTH_NO_CHANNEL",
    "OAUTH_STORE",
    "OAUTH_NOT_CONNECTED",
    "OAUTH_REAUTH",
    "OAUTH_API_NETWORK",
    "OAUTH_API_HTTP",
    "OAUTH_API_RESPONSE",
    "OAUTH_NO_STREAM",
    "OAUTH_STREAM_NOT_FOUND",
    "OAUTH_NO_BROADCAST",
    "OAUTH_TASK",
];

// ---------------------------------------------------------------- モックプロバイダー

#[derive(Clone)]
struct Req {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Req {
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn form(&self) -> HashMap<String, String> {
        self.body
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| {
                (
                    percent_decode(&k.replace('+', " ")),
                    percent_decode(&v.replace('+', " ")),
                )
            })
            .collect()
    }

    fn query(&self) -> HashMap<String, String> {
        query_pairs(&self.target).into_iter().collect()
    }
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay: Duration,
}

impl Reply {
    fn raw(status: u16, body: Vec<u8>) -> Self {
        Reply {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body,
            delay: Duration::ZERO,
        }
    }

    fn json(status: u16, value: Value) -> Self {
        Self::raw(status, value.to_string().into_bytes())
    }

    fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

type Override = Arc<dyn Fn(&Req) -> Option<Reply> + Send + Sync>;

struct MockState {
    log: Mutex<Vec<Req>>,
    over: Mutex<Override>,
    issued: AtomicUsize,
    messages: AtomicUsize,
    stop: AtomicBool,
}

struct Mock {
    origin: String,
    port: u16,
    state: Arc<MockState>,
}

impl Mock {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let none: Override = Arc::new(|_: &Req| None);
        let state = Arc::new(MockState {
            log: Mutex::new(Vec::new()),
            over: Mutex::new(none),
            issued: AtomicUsize::new(0),
            messages: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
        });
        let shared = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming() {
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let shared = Arc::clone(&shared);
                thread::spawn(move || serve(stream, &shared));
            }
        });
        Mock {
            origin: format!("http://127.0.0.1:{port}"),
            port,
            state,
        }
    }

    fn set(&self, over: impl Fn(&Req) -> Option<Reply> + Send + Sync + 'static) {
        *self.state.over.lock().unwrap() = Arc::new(over);
    }

    fn all(&self) -> Vec<Req> {
        self.state.log.lock().unwrap().clone()
    }

    /// パス末尾一致。
    fn hits(&self, suffix: &str) -> Vec<Req> {
        self.all()
            .into_iter()
            .filter(|r| r.path().ends_with(suffix))
            .collect()
    }

    fn refreshes(&self) -> Vec<Req> {
        self.hits("/token")
            .into_iter()
            .filter(|r| r.form().get("grant_type").map(String::as_str) == Some("refresh_token"))
            .collect()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

fn serve(stream: TcpStream, state: &MockState) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return;
    };
    let (method, target) = (method.to_string(), target.to_string());
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim_end().is_empty() {
            break;
        }
        if let Some((k, v)) = header.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; len.min(1 << 20)];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let req = Req {
        method,
        target,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    state.log.lock().unwrap().push(req.clone());
    let over = Arc::clone(&state.over.lock().unwrap());
    let reply = over(&req).unwrap_or_else(|| default_reply(&req, state));
    sleep(reply.delay);
    let mut head = format!(
        "HTTP/1.1 {} X\r\nConnection: close\r\nContent-Length: {}\r\n",
        reply.status,
        reply.body.len()
    );
    for (k, v) in &reply.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let mut stream = stream;
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&reply.body);
}

fn token_json(n: usize, scope: Value) -> Value {
    json!({
        "access_token": format!("SENTINEL_ACCESS_{n}"),
        "refresh_token": format!("SENTINEL_REFRESH_{n}"),
        "token_type": "bearer",
        "expires_in": 3600,
        "scope": scope,
    })
}

fn validate_json(client_id: &str) -> Value {
    json!({
        "client_id": client_id,
        "login": "streamer_login",
        "user_id": "12345678",
        "scopes": [TW_SCOPE],
        "expires_in": 3600,
    })
}

fn yt_stream(id: &str, key: &str, reusable: bool, address: &str) -> Value {
    json!({
        "id": id,
        "snippet": { "title": format!("title-{id}") },
        "cdn": {
            "ingestionType": "rtmp",
            "ingestionInfo": { "streamName": key, "ingestionAddress": address },
        },
        "contentDetails": { "isReusable": reusable },
    })
}

fn default_reply(req: &Req, state: &MockState) -> Reply {
    let path = req.path();
    if path == "/token" || path == "/oauth2/token" {
        let n = state.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let scope = if path == "/token" {
            json!(YT_SCOPE)
        } else {
            json!([TW_SCOPE])
        };
        return Reply::json(200, token_json(n, scope));
    }
    if path.ends_with("/revoke") {
        return Reply::json(200, json!({}));
    }
    if path == "/oauth2/validate" {
        return Reply::json(200, validate_json(CLIENT_ID));
    }
    if path.ends_with("/channels") {
        return Reply::json(
            200,
            json!({ "items": [{ "id": "UC_channel-123", "snippet": { "title": "My Channel" } }] }),
        );
    }
    if path == "/helix/streams/key" {
        return Reply::json(
            200,
            json!({ "data": [{ "stream_key": "SENTINEL_TWITCH_KEY" }] }),
        );
    }
    if path.ends_with("/liveStreams") {
        return Reply::json(
            200,
            json!({ "items": [yt_stream("s1", "SENTINEL_STREAM_KEY_1", true, YT_DEFAULT_URL)] }),
        );
    }
    if path.ends_with("/liveBroadcasts") {
        let items = if req.target.contains("part=snippet") {
            json!([{ "id": "b1", "snippet": { "liveChatId": "CHAT_1" } }])
        } else {
            json!([])
        };
        return Reply::json(200, json!({ "items": items }));
    }
    if path.ends_with("/videos") {
        return Reply::json(
            200,
            json!({ "items": [{ "liveStreamingDetails": { "activeLiveChatId": "CHAT_1" } }] }),
        );
    }
    if path.ends_with("/liveChat/messages") {
        let n = state.messages.fetch_add(1, Ordering::SeqCst) + 1;
        return Reply::json(
            200,
            json!({
                "nextPageToken": format!("page{n}"),
                "pollingIntervalMillis": 1000,
                "items": [{
                    "id": format!("msg{n}"),
                    "snippet": {
                        "type": "textMessageEvent",
                        "publishedAt": "2023-11-14T22:13:20Z",
                        "displayMessage": "hello-from-mock",
                        "textMessageDetails": { "messageText": "hello-from-mock" },
                    },
                    "authorDetails": { "displayName": "Alice" },
                }],
            }),
        );
    }
    Reply::json(404, json!({ "error": "not_found" }))
}

// ---------------------------------------------------------------- 文字列ヘルパー

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_pairs(url: &str) -> Vec<(String, String)> {
    url.split_once('?')
        .map(|(_, q)| q)
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (percent_decode(k), percent_decode(v)))
        .collect()
}

fn is_base64url_43(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn assert_fixed(error: &str) {
    let code = error.split(':').next().unwrap_or("");
    assert!(CODES.contains(&code), "固定コードでない: {error}");
    for forbidden in [
        "SENTINEL",
        "://",
        "127.0.0.1",
        "localhost",
        "/tmp",
        "os error",
    ] {
        assert!(!error.contains(forbidden), "秘密・URL・パスを含む: {error}");
    }
}

fn err<T>(result: Result<T, String>) -> String {
    match result {
        Ok(_) => panic!("失敗するはずの操作が成功した"),
        Err(e) => {
            assert_fixed(&e);
            e
        }
    }
}

#[track_caller]
fn assert_code(error: &str, code: &str) {
    assert_eq!(error.split(':').next(), Some(code), "{error}");
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "タイムアウト: {what}");
        sleep(Duration::from_millis(20));
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_port_free(port: u16) {
    wait_until("ポート解放", || {
        TcpListener::bind(("127.0.0.1", port)).is_ok()
    });
}

// ---------------------------------------------------------------- コールバッククライアント

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn open(port: u16) -> Option<TcpStream> {
    let stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    Some(stream)
}

/// EOF またはリセットまで読む。サーバーが閉じなければ失敗。
fn read_all(stream: &mut TcpStream) -> Vec<u8> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                panic!("サーバーが接続を閉じなかった")
            }
            Err(_) => break,
        }
    }
    data
}

fn parse(raw: &[u8]) -> Option<Resp> {
    let text = String::from_utf8_lossy(raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut lines = head.split("\r\n");
    let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Some(Resp {
        status,
        headers,
        body: body.to_string(),
    })
}

fn try_send(port: u16, bytes: &[u8]) -> Option<Resp> {
    let mut stream = open(port)?;
    // 先に応答して閉じる実装があるため、書き込み失敗は無視して読む。
    let _ = stream.write_all(bytes);
    parse(&read_all(&mut stream))
}

fn send(port: u16, bytes: &[u8]) -> Resp {
    try_send(port, bytes).expect("HTTP 応答が返る")
}

struct Auth {
    url: String,
    port: u16,
    host: String,
    params: Vec<(String, String)>,
}

impl Auth {
    fn parse(url: &str) -> Self {
        let params = query_pairs(url);
        let redirect = params
            .iter()
            .find(|(k, _)| k == "redirect_uri")
            .map(|(_, v)| v.clone())
            .expect("redirect_uri がある");
        let authority = redirect.strip_prefix("http://").expect("http の redirect");
        let (host, port) = authority.rsplit_once(':').expect("ポートがある");
        Auth {
            url: url.to_string(),
            port: port.parse().expect("パスや末尾スラッシュのない redirect_uri"),
            host: host.to_string(),
            params,
        }
    }

    fn param(&self, name: &str) -> &str {
        self.params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("認可 URL に {name} がない"))
    }

    fn request(&self, line: &str, extra: &[&str]) -> Vec<u8> {
        let mut out = format!("{line}\r\nHost: {}:{}\r\n", self.host, self.port);
        for header in extra {
            out.push_str(header);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        out.into_bytes()
    }

    fn get(&self, target: &str) -> Resp {
        send(
            self.port,
            &self.request(&format!("GET {target} HTTP/1.1"), &[]),
        )
    }

    fn approve(&self) -> Resp {
        self.get(&format!("/?state={}&code={CODE}", self.param("state")))
    }
}

// ---------------------------------------------------------------- ハーネス

#[derive(Clone, Copy, PartialEq)]
enum P {
    Yt,
    Tw,
}

impl P {
    fn api(self) -> OAuthProvider {
        match self {
            P::Yt => OAuthProvider::Youtube,
            P::Tw => OAuthProvider::Twitch,
        }
    }

    fn index(self) -> usize {
        match self {
            P::Yt => 0,
            P::Tw => 1,
        }
    }
}

struct H {
    mock: Mock,
    #[allow(dead_code)]
    tmp: tempfile::TempDir,
    store: PathBuf,
    urls: Arc<Mutex<Vec<String>>>,
    browser_fail: Arc<AtomicBool>,
    clock: Arc<AtomicU64>,
    mgr: Arc<OAuthManager>,
}

fn request(
    p: P,
    client_id: &str,
    secret: Option<&str>,
    port: Option<u16>,
) -> OAuthClientRequest {
    OAuthClientRequest {
        provider: p.api(),
        client_id: client_id.to_string(),
        client_secret: secret.map(str::to_string),
        redirect_port: port,
    }
}

fn account(mgr: &OAuthManager, p: P) -> Value {
    serde_json::to_value(mgr.status()).unwrap()["accounts"][p.index()].clone()
}

fn phase(mgr: &OAuthManager, p: P) -> String {
    account(mgr, p)["phase"].as_str().unwrap().to_string()
}

fn last_error(mgr: &OAuthManager, p: P) -> String {
    account(mgr, p)["lastError"].as_str().unwrap_or("").to_string()
}

impl H {
    fn new() -> Self {
        Self::new_with(|_| {})
    }

    fn new_with(tweak: impl FnOnce(&mut OAuthHooks)) -> Self {
        let mock = Mock::start();
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("parent").join("cfg");
        fs::create_dir_all(&store).unwrap();
        let urls = Arc::new(Mutex::new(Vec::new()));
        let browser_fail = Arc::new(AtomicBool::new(false));
        let clock = Arc::new(AtomicU64::new(BASE_MS));
        let mut hooks = make_hooks(&store, &mock.origin, &urls, &browser_fail, &clock);
        tweak(&mut hooks);
        let mgr = Arc::new(OAuthManager::with_hooks(hooks).unwrap());
        H {
            mock,
            tmp,
            store,
            urls,
            browser_fail,
            clock,
            mgr,
        }
    }

    fn hooks(&self) -> OAuthHooks {
        make_hooks(
            &self.store,
            &self.mock.origin,
            &self.urls,
            &self.browser_fail,
            &self.clock,
        )
    }

    fn reopen(&self) -> Arc<OAuthManager> {
        Arc::new(OAuthManager::with_hooks(self.hooks()).unwrap())
    }

    fn advance(&self, secs: u64) {
        self.clock.fetch_add(secs * 1000, Ordering::SeqCst);
    }

    fn credentials(&self) -> PathBuf {
        self.store.join("oauth").join("credentials.json")
    }

    fn stored(&self) -> String {
        fs::read_to_string(self.credentials()).unwrap_or_default()
    }

    fn configure(&self, p: P, secret: Option<&str>) {
        let port = (p == P::Tw).then(free_port);
        self.mgr
            .set_client(request(p, CLIENT_ID, secret, port))
            .unwrap();
    }

    fn browser_calls(&self) -> usize {
        self.urls.lock().unwrap().len()
    }

    fn last_auth(&self) -> Auth {
        let url = self.urls.lock().unwrap().last().cloned();
        Auth::parse(&url.expect("ブラウザ起動で認可 URL が渡る"))
    }

    fn begin(&self, p: P) -> Auth {
        if account(&self.mgr, p)["clientId"].is_null() {
            self.configure(p, None);
        }
        self.mgr.begin_login(p.api()).unwrap();
        assert_eq!(phase(&self.mgr, p), "pending");
        self.last_auth()
    }

    fn login(&self, p: P) -> Auth {
        let auth = self.begin(p);
        assert_eq!(auth.approve().status, 200);
        self.wait_connected(p);
        auth
    }

    fn wait_connected(&self, p: P) {
        wait_until("connected", || phase(&self.mgr, p) == "connected");
    }

    fn wait_error(&self, p: P, code: &str) -> String {
        wait_until(code, || last_error(&self.mgr, p).starts_with(code));
        let error = last_error(&self.mgr, p);
        assert_fixed(&error);
        error
    }

    /// 交換に失敗するフローを最後まで回して lastError を返す。
    fn fail_login(&self, p: P, code: &str) -> String {
        let auth = self.begin(p);
        assert_eq!(auth.approve().status, 200);
        let error = self.wait_error(p, code);
        assert_eq!(phase(&self.mgr, p), "disconnected");
        error
    }

    fn key(&self, p: P, stream_id: Option<&str>) -> Value {
        let key = self
            .mgr
            .fetch_stream_key(p.api(), stream_id.map(str::to_string))
            .unwrap();
        serde_json::to_value(key).unwrap()
    }

    fn key_error(&self, p: P, stream_id: Option<&str>) -> String {
        err(self
            .mgr
            .fetch_stream_key(p.api(), stream_id.map(str::to_string)))
    }
}

fn make_hooks(
    store: &Path,
    origin: &str,
    urls: &Arc<Mutex<Vec<String>>>,
    fail: &Arc<AtomicBool>,
    clock: &Arc<AtomicU64>,
) -> OAuthHooks {
    let mut hooks = OAuthHooks::loopback(store.to_path_buf(), origin);
    let (urls, fail, clock) = (Arc::clone(urls), Arc::clone(fail), Arc::clone(clock));
    hooks.open_browser = Arc::new(move |url: &str| {
        urls.lock().unwrap().push(url.to_string());
        if fail.load(Ordering::SeqCst) {
            Err("SENTINEL_BROWSER_FAILURE".into())
        } else {
            Ok(())
        }
    });
    hooks.now_ms = Arc::new(move || clock.load(Ordering::SeqCst));
    hooks.callback_timeout = Duration::from_secs(30);
    hooks.io_timeout = Duration::from_secs(1);
    hooks.http_timeout = Duration::from_secs(4);
    hooks
}

fn is_refresh(req: &Req) -> bool {
    req.path().ends_with("/token")
        && req.form().get("grant_type").map(String::as_str) == Some("refresh_token")
}

// ---------------------------------------------------------------- A. PKCE・認可 URL

#[test]
fn pkce_challenge_matches_rfc7636_appendix_b_vector() {
    assert_eq!(
        pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn authorize_url_has_required_params_in_fixed_order_for_youtube() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let prefix = format!("{}/o/oauth2/v2/auth?", h.mock.origin);
    assert!(auth.url.starts_with(&prefix), "{}", auth.url);
    assert!(auth.url.len() <= 2048);
    assert!(auth.url.bytes().all(|b| b.is_ascii_graphic()));
    let keys: Vec<&str> = auth.params.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "client_id",
            "redirect_uri",
            "response_type",
            "scope",
            "state",
            "code_challenge",
            "code_challenge_method",
            "access_type",
            "prompt",
        ]
    );
    assert_eq!(auth.param("client_id"), CLIENT_ID);
    assert_eq!(
        auth.param("redirect_uri"),
        format!("http://127.0.0.1:{}", auth.port)
    );
    assert_eq!(auth.param("response_type"), "code");
    assert_eq!(auth.param("scope"), YT_SCOPE);
    assert_eq!(auth.param("code_challenge_method"), "S256");
    assert_eq!(auth.param("access_type"), "offline");
    assert_eq!(auth.param("prompt"), "consent");
    assert!(is_base64url_43(auth.param("code_challenge")));
    let lower = auth.url.to_ascii_lowercase();
    assert!(lower.contains(&format!(
        "redirect_uri=http%3a%2f%2f127.0.0.1%3a{}&",
        auth.port
    )));
    h.mgr.cancel_login();
}

#[test]
fn authorize_url_for_twitch_uses_localhost_and_fixed_redirect_port() {
    let h = H::new();
    let port = free_port();
    h.mgr
        .set_client(request(P::Tw, CLIENT_ID, None, Some(port)))
        .unwrap();
    let auth = h.begin(P::Tw);
    assert!(auth
        .url
        .starts_with(&format!("{}/oauth2/authorize?", h.mock.origin)));
    assert_eq!(
        auth.param("redirect_uri"),
        format!("http://localhost:{port}")
    );
    assert_eq!(auth.param("scope"), TW_SCOPE);
    assert_eq!(auth.param("code_challenge_method"), "S256");
    let keys: Vec<&str> = auth.params.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "client_id",
            "redirect_uri",
            "response_type",
            "scope",
            "state",
            "code_challenge",
            "code_challenge_method",
        ]
    );
    h.mgr.cancel_login();
}

#[test]
fn verifier_and_state_are_43_base64url_chars_and_differ_per_flow() {
    let h = H::new();
    let first = h.login(P::Yt);
    h.mgr.logout(P::Yt.api()).unwrap();
    let second = h.begin(P::Yt);
    assert_ne!(first.param("state"), second.param("state"));
    assert_ne!(
        first.param("code_challenge"),
        second.param("code_challenge")
    );
    assert_eq!(second.approve().status, 200);
    h.wait_connected(P::Yt);
    let exchanges = h.mock.hits("/token");
    assert_eq!(exchanges.len(), 2);
    for (auth, req) in [(&first, &exchanges[0]), (&second, &exchanges[1])] {
        let verifier = req.form()["code_verifier"].clone();
        assert!(is_base64url_43(&verifier), "{verifier}");
        assert!(is_base64url_43(auth.param("state")));
        assert_ne!(auth.param("state"), verifier);
    }
}

fn failing_generate() -> Result<String, String> {
    Err("SENTINEL_RNG_FAILURE".into())
}

#[test]
fn rng_failure_fails_closed_without_listener_or_browser() {
    let h = H::new_with(|hooks| hooks.generate = failing_generate);
    h.configure(P::Yt, None);
    let error = err(h.mgr.begin_login(P::Yt.api()));
    assert_code(&error, "OAUTH_RNG");
    assert_eq!(h.browser_calls(), 0);
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
}

#[test]
fn begin_requires_configured_valid_client_id() {
    let h = H::new();
    assert_code(
        &err(h.mgr.begin_login(P::Yt.api())),
        "OAUTH_CLIENT_REQUIRED",
    );
    let too_long = "a".repeat(257);
    for invalid in ["", "bad id", "bad/id", "bad&id", "クライアント", &too_long] {
        let error = err(h.mgr.set_client(request(P::Yt, invalid, None, None)));
        assert_code(&error, "OAUTH_CLIENT_INVALID");
    }
    assert!(account(&h.mgr, P::Yt)["clientId"].is_null());
    let max = "a".repeat(256);
    h.mgr
        .set_client(request(P::Yt, &max, None, None))
        .unwrap();
    assert_eq!(account(&h.mgr, P::Yt)["clientId"], json!(max));
}

#[test]
fn hooks_reject_non_loopback_endpoint_origin() {
    let tmp = tempfile::tempdir().unwrap();
    for origin in [
        "https://example.test",
        "http://127.0.0.1.evil.test:1",
        "http://user:pass@127.0.0.1:1",
        "http://127.0.0.1:1@evil.test",
        "http://evil.test@127.0.0.1:1",
    ] {
        let hooks = OAuthHooks::loopback(tmp.path().to_path_buf(), origin);
        let error = match OAuthManager::with_hooks(hooks) {
            Ok(_) => panic!("ループバック以外を受理した: {origin}"),
            Err(e) => e,
        };
        assert_code(&error, "OAUTH_CLIENT_INVALID");
    }
    for origin in ["http://127.0.0.1:1", "http://localhost:1"] {
        let hooks = OAuthHooks::loopback(tmp.path().to_path_buf(), origin);
        assert!(OAuthManager::with_hooks(hooks).is_ok(), "{origin}");
    }
}

#[test]
fn production_endpoints_are_https_and_pinned() {
    let yt = production_endpoints(OAuthProvider::Youtube);
    assert_eq!(yt.authorize, "https://accounts.google.com/o/oauth2/v2/auth");
    assert_eq!(yt.token, "https://oauth2.googleapis.com/token");
    assert_eq!(yt.revoke, "https://oauth2.googleapis.com/revoke");
    assert_eq!(yt.validate, "");
    assert_eq!(yt.api_origin, "https://www.googleapis.com");
    assert_eq!(yt.scope, YT_SCOPE);
    assert_eq!(yt.redirect_host, "127.0.0.1");
    let tw = production_endpoints(OAuthProvider::Twitch);
    assert_eq!(tw.authorize, "https://id.twitch.tv/oauth2/authorize");
    assert_eq!(tw.token, "https://id.twitch.tv/oauth2/token");
    assert_eq!(tw.revoke, "https://id.twitch.tv/oauth2/revoke");
    assert_eq!(tw.validate, "https://id.twitch.tv/oauth2/validate");
    assert_eq!(tw.api_origin, "https://api.twitch.tv");
    assert_eq!(tw.scope, TW_SCOPE);
    assert_eq!(tw.redirect_host, "localhost");
}

#[test]
fn browser_open_failure_aborts_flow_with_fixed_error() {
    let h = H::new();
    h.configure(P::Yt, None);
    h.browser_fail.store(true, Ordering::SeqCst);
    assert_code(&err(h.mgr.begin_login(P::Yt.api())), "OAUTH_BROWSER");
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
    wait_port_free(h.last_auth().port);
    h.browser_fail.store(false, Ordering::SeqCst);
    h.login(P::Yt);
}

#[test]
fn set_client_is_locked_while_pending_or_connected() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let change = || request(P::Yt, "other-client", None, None);
    assert_code(&err(h.mgr.set_client(change())), "OAUTH_CLIENT_LOCKED");
    assert_eq!(auth.approve().status, 200);
    h.wait_connected(P::Yt);
    assert_code(&err(h.mgr.set_client(change())), "OAUTH_CLIENT_LOCKED");
    assert_eq!(account(&h.mgr, P::Yt)["clientId"], json!(CLIENT_ID));
}

// ---------------------------------------------------------------- B. コールバックサーバー・排他

#[test]
fn valid_callback_exchanges_code_with_verifier_and_connects() {
    let h = H::new();
    let auth = h.login(P::Yt);
    let exchange = h.mock.hits("/token").remove(0);
    let form = exchange.form();
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], CODE);
    assert_eq!(form["client_id"], CLIENT_ID);
    assert_eq!(form["redirect_uri"], auth.param("redirect_uri"));
    assert_eq!(
        pkce_challenge(&form["code_verifier"]),
        auth.param("code_challenge")
    );
    let status = account(&h.mgr, P::Yt);
    assert_eq!(status["phase"], "connected");
    assert_eq!(status["accountName"], "My Channel");
    assert_eq!(status["accountId"], "UC_channel-123");
    assert!(status["lastError"].is_null());
}

#[test]
fn state_mismatch_is_rejected_and_flow_keeps_waiting() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let response = auth.get(&format!("/?state=wrong&code={CODE}"));
    assert_eq!(response.status, 400);
    assert!(response.body.contains("bad_request"), "{}", response.body);
    assert_eq!(phase(&h.mgr, P::Yt), "pending");
    assert_eq!(auth.approve().status, 200);
    h.wait_connected(P::Yt);
}

#[test]
fn missing_or_duplicate_state_code_error_params_are_rejected() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let s = auth.param("state").to_string();
    for target in [
        "/".to_string(),
        format!("/?code={CODE}"),
        format!("/?state={s}"),
        format!("/?state={s}&state={s}&code={CODE}"),
        format!("/?state={s}&code={CODE}&code={CODE}"),
        format!("/?state={s}&error=a&error=b"),
    ] {
        assert_eq!(auth.get(&target).status, 400, "{target}");
    }
    assert!(h.mock.hits("/token").is_empty());
    assert_eq!(phase(&h.mgr, P::Yt), "pending");
    h.mgr.cancel_login();
}

#[test]
fn error_param_without_valid_state_does_not_abort_flow() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    assert_eq!(auth.get("/?error=access_denied").status, 400);
    assert_eq!(auth.get("/?error=access_denied&state=wrong").status, 400);
    assert_eq!(phase(&h.mgr, P::Yt), "pending");
    assert_eq!(auth.approve().status, 200);
    h.wait_connected(P::Yt);
}

#[test]
fn access_denied_with_valid_state_ends_flow_as_denied() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let response = auth.get(&format!(
        "/?state={}&error=access_denied&error_description=SENTINEL_DESC",
        auth.param("state")
    ));
    assert_eq!(response.status, 200);
    assert!(!response.body.contains("SENTINEL"));
    h.wait_error(P::Yt, "OAUTH_DENIED");
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
    let status = serde_json::to_string(&h.mgr.status()).unwrap();
    assert!(!status.contains("SENTINEL"), "{status}");
    assert!(!h.stored().contains("SENTINEL_DESC"));
    assert!(h.mock.hits("/token").is_empty());
}

#[test]
fn callback_rejects_non_get_bad_host_origin_body_and_transfer_encoding() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let target = format!("/?state={}&code={CODE}", auth.param("state"));
    let line = format!("GET {target} HTTP/1.1");
    let port = auth.port;

    let post = auth.request(&format!("POST {target} HTTP/1.1"), &[]);
    assert_eq!(send(port, &post).status, 405);
    let bad_host = format!("{line}\r\nHost: evil.test:{port}\r\n\r\n");
    assert_eq!(send(port, bad_host.as_bytes()).status, 403);
    let wrong_port = format!(
        "{line}\r\nHost: 127.0.0.1:{}\r\n\r\n",
        port.wrapping_add(1)
    );
    assert_eq!(send(port, wrong_port.as_bytes()).status, 403);
    let duplicate_host = auth.request(&line, &[&format!("Host: 127.0.0.1:{port}")]);
    assert_eq!(send(port, &duplicate_host).status, 400);
    let origin = auth.request(&line, &["Origin: http://evil.test"]);
    assert_eq!(send(port, &origin).status, 403);
    let body = auth.request(&line, &["Content-Length: 1"]);
    assert_eq!(send(port, &body).status, 400);
    let chunked = auth.request(&line, &["Transfer-Encoding: chunked"]);
    assert_eq!(send(port, &chunked).status, 400);
    let other = auth.get(&format!("/other?state={}&code={CODE}", auth.param("state")));
    assert_eq!(other.status, 404);

    assert!(h.mock.hits("/token").is_empty());
    assert_eq!(phase(&h.mgr, P::Yt), "pending");
    let localhost = format!("{line}\r\nHost: localhost:{port}\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(send(port, localhost.as_bytes()).status, 200);
    h.wait_connected(P::Yt);
}

#[test]
fn callback_rejects_oversized_header_with_431() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let mut request = format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Pad: ",
        auth.port
    )
    .into_bytes();
    request.resize(8193, b'a');
    assert_eq!(send(auth.port, &request).status, 431);
    assert_eq!(phase(&h.mgr, P::Yt), "pending");
    h.mgr.cancel_login();
}

#[test]
fn slow_client_times_out_and_does_not_block_cancel() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let mut slow = open(auth.port).unwrap();
    slow.write_all(b"GET / HT").unwrap();
    let started = Instant::now();
    let response = read_all(&mut slow);
    assert!(started.elapsed() < Duration::from_secs(4));
    if let Some(response) = parse(&response) {
        assert_eq!(response.status, 408);
    }

    let mut second = open(auth.port).unwrap();
    second.write_all(b"GET / HT").unwrap();
    sleep(Duration::from_millis(100));
    let started = Instant::now();
    h.mgr.cancel_login();
    assert!(started.elapsed() <= Duration::from_secs(2), "{:?}", started.elapsed());
    wait_port_free(auth.port);
}

#[test]
fn callback_response_is_static_and_never_reflects_query() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let rejected = auth.get("/?state=SENTINEL_BAD_STATE&x=SENTINEL_QUERY");
    let accepted = auth.get(&format!(
        "/?state={}&code={CODE}&x=SENTINEL_QUERY",
        auth.param("state")
    ));
    assert_eq!(rejected.status, 400);
    assert_eq!(accepted.status, 200);
    for response in [&rejected, &accepted] {
        assert!(!response.body.contains("SENTINEL"), "{}", response.body);
        for (name, value) in [
            ("connection", "close"),
            ("cache-control", "no-store"),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
            ("x-frame-options", "DENY"),
            ("content-security-policy", "default-src 'none'"),
        ] {
            assert_eq!(response.header(name), Some(value), "{name}");
        }
        assert!(response.headers.iter().all(|(k, v)| {
            !k.to_ascii_lowercase().starts_with("access-control-") && !v.contains("SENTINEL")
        }));
    }
}

#[test]
fn callback_is_single_use_and_listener_closes_after_success() {
    let h = H::new();
    let auth = h.login(P::Yt);
    wait_until("接続拒否", || {
        TcpStream::connect(("127.0.0.1", auth.port)).is_err()
    });
    assert_eq!(h.mock.hits("/token").len(), 1);
}

#[test]
fn callback_connection_cap_aborts_flow() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    for _ in 0..32 {
        let request = auth.request("GET /?state=wrong HTTP/1.1", &[]);
        let _ = try_send(auth.port, &request);
    }
    h.wait_error(P::Yt, "OAUTH_CALLBACK_FAILED");
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
    wait_port_free(auth.port);
}

#[test]
fn flow_times_out_and_releases_port() {
    let h = H::new_with(|hooks| hooks.callback_timeout = Duration::from_millis(500));
    let auth = h.begin(P::Yt);
    h.wait_error(P::Yt, "OAUTH_TIMEOUT");
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
    wait_port_free(auth.port);
}

#[test]
fn cancel_is_idempotent_and_releases_port() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let first = serde_json::to_value(h.mgr.cancel_login()).unwrap();
    let second = serde_json::to_value(h.mgr.cancel_login()).unwrap();
    assert_eq!(first["accounts"], second["accounts"]);
    assert_code(&last_error(&h.mgr, P::Yt), "OAUTH_CANCELLED");
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
    wait_port_free(auth.port);
}

#[test]
fn second_begin_fails_busy_and_keeps_first_flow_valid() {
    let h = H::new();
    h.configure(P::Tw, None);
    let auth = h.begin(P::Yt);
    assert_code(&err(h.mgr.begin_login(P::Yt.api())), "OAUTH_BUSY");
    assert_code(&err(h.mgr.begin_login(P::Tw.api())), "OAUTH_BUSY");
    assert_eq!(h.browser_calls(), 1);
    assert_eq!(auth.approve().status, 200);
    h.wait_connected(P::Yt);
}

#[test]
fn concurrent_begins_leave_exactly_one_flow() {
    let h = H::new();
    h.configure(P::Yt, None);
    let barrier = Arc::new(Barrier::new(8));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let (mgr, barrier) = (Arc::clone(&h.mgr), Arc::clone(&barrier));
            thread::spawn(move || {
                barrier.wait();
                mgr.begin_login(OAuthProvider::Youtube).map(|_| ())
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let busy = results
        .iter()
        .filter(|r| matches!(r, Err(e) if e.starts_with("OAUTH_BUSY")))
        .count();
    assert_eq!(busy, 7);
    assert_eq!(h.browser_calls(), 1);
    h.mgr.cancel_login();
}

#[test]
fn begin_while_connected_is_rejected() {
    let h = H::new();
    h.login(P::Yt);
    assert_code(
        &err(h.mgr.begin_login(P::Yt.api())),
        "OAUTH_ALREADY_CONNECTED",
    );
    assert_eq!(h.browser_calls(), 1);
}

#[test]
fn fixed_redirect_port_in_use_returns_fixed_error() {
    let h = H::new();
    let holder = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = holder.local_addr().unwrap().port();
    h.mgr
        .set_client(request(P::Tw, CLIENT_ID, None, Some(port)))
        .unwrap();
    let error = err(h.mgr.begin_login(P::Tw.api()));
    assert_code(&error, "OAUTH_START");
    assert!(!error.contains("Address"), "{error}");
    assert_eq!(h.browser_calls(), 0);
}

// ---------------------------------------------------------------- C. トークン交換

#[test]
fn token_exchange_posts_form_and_does_not_follow_redirects() {
    let h = H::new();
    let location = format!("{}/redirected", h.mock.origin);
    h.mock.set(move |req| {
        (req.path() == "/token").then(|| {
            let mut reply = Reply::json(302, json!({}));
            reply.headers.push(("Location".into(), location.clone()));
            reply
        })
    });
    let error = h.fail_login(P::Yt, "OAUTH_HTTP");
    assert!(error.contains("302"), "{error}");
    let exchange = h.mock.hits("/token").remove(0);
    assert_eq!(exchange.method, "POST");
    assert!(exchange
        .header("content-type")
        .unwrap()
        .starts_with("application/x-www-form-urlencoded"));
    assert!(h.mock.hits("/redirected").is_empty());
}

#[test]
fn client_secret_is_sent_only_when_configured() {
    let without = H::new();
    without.login(P::Yt);
    let form = without.mock.hits("/token").remove(0).form();
    assert!(!form.contains_key("client_secret"));

    let with = H::new();
    with.configure(P::Yt, Some(CLIENT_SECRET));
    with.login(P::Yt);
    let form = with.mock.hits("/token").remove(0).form();
    assert_eq!(form["client_secret"], CLIENT_SECRET);
}

#[test]
fn oversized_or_malformed_token_response_is_rejected() {
    let mut oversized = token_json(1, json!(YT_SCOPE)).to_string().into_bytes();
    oversized.resize(65_537, b' ');
    let mut missing = token_json(1, json!(YT_SCOPE));
    missing.as_object_mut().unwrap().remove("access_token");
    let mut mac = token_json(1, json!(YT_SCOPE));
    mac["token_type"] = json!("mac");
    let cases = [
        oversized,
        b"SENTINEL not json".to_vec(),
        missing.to_string().into_bytes(),
        mac.to_string().into_bytes(),
    ];
    for body in cases {
        let h = H::new();
        h.mock
            .set(move |req| (req.path() == "/token").then(|| Reply::raw(200, body.clone())));
        h.fail_login(P::Yt, "OAUTH_RESPONSE");
        assert!(!h.stored().contains("SENTINEL_ACCESS"));
        assert!(!h.stored().contains("SENTINEL_REFRESH"));
    }
}

#[test]
fn token_endpoint_error_maps_to_fixed_code_without_body() {
    let h = H::new();
    h.mock.set(|req| {
        (req.path() == "/token").then(|| {
            Reply::json(
                400,
                json!({ "error": "SENTINEL_BODY", "error_description": "SENTINEL_DESC" }),
            )
        })
    });
    let error = h.fail_login(P::Yt, "OAUTH_HTTP");
    assert!(error.contains("400"), "{error}");
    assert!(!error.contains("SENTINEL"));
}

#[test]
fn missing_required_scope_discards_tokens_and_revokes() {
    let h = H::new();
    h.mock
        .set(|req| (req.path() == "/token").then(|| Reply::json(200, token_json(1, json!("openid")))));
    h.fail_login(P::Yt, "OAUTH_SCOPE");
    assert!(!h.stored().contains("SENTINEL_ACCESS"));
    assert!(!h.stored().contains("SENTINEL_REFRESH"));
    wait_until("revoke", || !h.mock.hits("/revoke").is_empty());
    sleep(Duration::from_millis(200));
    assert_eq!(h.mock.hits("/revoke").len(), 1);
}

#[test]
fn scope_is_accepted_as_string_or_array() {
    for (p, path, scope, expected) in [
        (P::Yt, "/token", json!(format!("{YT_SCOPE} openid")), YT_SCOPE),
        (P::Yt, "/token", json!([YT_SCOPE]), YT_SCOPE),
        (P::Tw, "/oauth2/token", json!([TW_SCOPE]), TW_SCOPE),
        (P::Tw, "/oauth2/token", json!(TW_SCOPE), TW_SCOPE),
    ] {
        let h = H::new();
        h.mock.set(move |req| {
            (req.path() == path).then(|| Reply::json(200, token_json(1, scope.clone())))
        });
        h.login(p);
        let scopes = account(&h.mgr, p)["scopes"].clone();
        assert!(scopes.as_array().unwrap().contains(&json!(expected)), "{scopes}");
    }
}

#[test]
fn expires_in_missing_or_zero_defaults_to_one_hour() {
    for expires in [None, Some(0)] {
        let h = H::new();
        h.mock.set(move |req| {
            (req.path() == "/token" && !is_refresh(req)).then(|| {
                let mut body = token_json(1, json!(YT_SCOPE));
                match expires {
                    Some(v) => body["expires_in"] = json!(v),
                    None => {
                        body.as_object_mut().unwrap().remove("expires_in");
                    }
                }
                Reply::json(200, body)
            })
        });
        h.login(P::Yt);
        h.advance(3000);
        h.key(P::Yt, None);
        assert_eq!(h.mock.refreshes().len(), 0);
        h.advance(541);
        h.key(P::Yt, None);
        assert_eq!(h.mock.refreshes().len(), 1);
    }
}

#[test]
fn cancel_after_code_discards_exchanged_tokens() {
    let h = H::new();
    h.mock.set(|req| {
        (req.path() == "/token").then(|| {
            Reply::json(200, token_json(1, json!(YT_SCOPE))).delayed(Duration::from_millis(800))
        })
    });
    let auth = h.begin(P::Yt);
    assert_eq!(auth.approve().status, 200);
    wait_until("token 要求", || !h.mock.hits("/token").is_empty());
    h.mgr.cancel_login();
    sleep(Duration::from_millis(1200));
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
    assert!(!h.stored().contains("SENTINEL_ACCESS"));
    assert!(!h.stored().contains("SENTINEL_REFRESH"));
}

#[test]
fn twitch_validate_client_id_mismatch_is_rejected() {
    let h = H::new();
    h.mock.set(|req| {
        (req.path() == "/oauth2/validate")
            .then(|| Reply::json(200, validate_json("someone-else")))
    });
    h.fail_login(P::Tw, "OAUTH_RESPONSE");
    assert!(!h.stored().contains("SENTINEL_ACCESS"));
    assert!(!h.stored().contains("SENTINEL_REFRESH"));
}

// ---------------------------------------------------------------- D. ストア

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn credentials_file_is_0600_in_0700_dir() {
    let h = H::new();
    h.login(P::Yt);
    assert_eq!(mode_of(&h.credentials()), 0o600);
    assert_eq!(mode_of(&h.store.join("oauth")), 0o700);
}

#[cfg(unix)]
#[test]
fn loose_permissions_are_tightened_on_load() {
    use std::os::unix::fs::PermissionsExt;
    let h = H::new();
    h.login(P::Yt);
    fs::set_permissions(h.credentials(), fs::Permissions::from_mode(0o644)).unwrap();
    let reopened = h.reopen();
    assert_eq!(phase(&reopened, P::Yt), "connected");
    assert_eq!(mode_of(&h.credentials()), 0o600);
}

#[cfg(unix)]
#[test]
fn symlinked_credentials_file_is_refused() {
    let h = H::new();
    h.login(P::Yt);
    let target = h.tmp.path().join("elsewhere.json");
    fs::rename(h.credentials(), &target).unwrap();
    std::os::unix::fs::symlink(&target, h.credentials()).unwrap();
    let before = fs::read(&target).unwrap();
    let reopened = h.reopen();
    assert_eq!(phase(&reopened, P::Yt), "disconnected");
    assert_eq!(phase(&reopened, P::Tw), "disconnected");
    assert!(account(&reopened, P::Yt)["clientId"].is_null());
    let _ = reopened.set_client(request(P::Yt, "new-client", None, None));
    assert_eq!(fs::read(&target).unwrap(), before);
}

#[test]
fn save_is_atomic_and_leaves_no_temp_files() {
    let h = H::new();
    h.configure(P::Yt, Some(CLIENT_SECRET));
    h.login(P::Yt);
    h.login(P::Tw);
    h.mgr.logout(P::Yt.api()).unwrap();
    let names: Vec<String> = fs::read_dir(h.store.join("oauth"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["credentials.json"]);
}

#[test]
fn corrupt_unknown_version_or_oversized_store_loads_as_disconnected() {
    let h = H::new();
    h.login(P::Yt);
    let good = h.stored();
    let mut unknown: Value = serde_json::from_str(&good).unwrap();
    assert_eq!(unknown["version"], json!(1));
    unknown["version"] = json!(999);
    let oversized = format!("{good}{}", " ".repeat(65_537));
    for content in [
        "{SENTINEL broken".to_string(),
        unknown.to_string(),
        oversized,
    ] {
        fs::write(h.credentials(), content).unwrap();
        let reopened = h.reopen();
        assert_eq!(phase(&reopened, P::Yt), "disconnected");
        assert_eq!(phase(&reopened, P::Tw), "disconnected");
        let status = serde_json::to_string(&reopened.status()).unwrap();
        assert!(!status.contains("SENTINEL"), "{status}");
    }
}

#[test]
fn session_and_client_config_survive_manager_restart() {
    let h = H::new();
    h.configure(P::Yt, Some(CLIENT_SECRET));
    h.login(P::Yt);
    let reopened = h.reopen();
    let status = account(&reopened, P::Yt);
    assert_eq!(status["phase"], "connected");
    assert_eq!(status["clientId"], json!(CLIENT_ID));
    assert_eq!(status["clientSecretSet"], json!(true));
    assert_eq!(status["accountName"], "My Channel");
}

#[test]
fn store_write_failure_never_reports_connected() {
    let h = H::new();
    let parent = h.store.parent().unwrap().to_path_buf();
    h.mock.set(move |req| {
        if req.path() == "/token" {
            fs::remove_dir_all(&parent).unwrap();
            fs::write(&parent, "not a directory").unwrap();
        }
        None
    });
    let auth = h.begin(P::Yt);
    assert_eq!(auth.approve().status, 200);
    h.wait_error(P::Yt, "OAUTH_STORE");
    assert_ne!(phase(&h.mgr, P::Yt), "connected");
}

#[test]
fn store_dir_unset_fails_closed() {
    let mgr = OAuthManager::new();
    assert_code(
        &err(mgr.set_client(request(P::Yt, CLIENT_ID, None, None))),
        "OAUTH_STORE",
    );
    assert_code(&err(mgr.begin_login(P::Yt.api())), "OAUTH_STORE");
}

// ---------------------------------------------------------------- E. 更新

#[test]
fn expired_access_token_is_refreshed_before_use() {
    let h = H::new();
    h.login(P::Yt);
    h.advance(3600);
    h.key(P::Yt, None);
    let refresh = h.mock.refreshes();
    assert_eq!(refresh.len(), 1);
    assert_eq!(refresh[0].form()["refresh_token"], "SENTINEL_REFRESH_1");
    assert_eq!(refresh[0].form()["client_id"], CLIENT_ID);
    let api = h.mock.hits("/liveStreams").remove(0);
    assert_eq!(api.header("authorization"), Some("Bearer SENTINEL_ACCESS_2"));
}

#[test]
fn refresh_rotates_refresh_token_when_returned_and_keeps_old_otherwise() {
    let h = H::new();
    h.login(P::Yt);
    let count = Arc::new(AtomicUsize::new(0));
    h.mock.set(move |req| {
        is_refresh(req).then(|| {
            let n = count.fetch_add(1, Ordering::SeqCst);
            let mut body = token_json(10 + n, json!(YT_SCOPE));
            if n == 0 {
                body["refresh_token"] = json!("SENTINEL_REFRESH_ROTATED");
            } else {
                body.as_object_mut().unwrap().remove("refresh_token");
            }
            Reply::json(200, body)
        })
    });
    for _ in 0..3 {
        h.advance(3600);
        h.reopen()
            .fetch_stream_key(OAuthProvider::Youtube, None)
            .unwrap();
    }
    let sent: Vec<String> = h
        .mock
        .refreshes()
        .iter()
        .map(|r| r.form()["refresh_token"].clone())
        .collect();
    assert_eq!(
        sent,
        [
            "SENTINEL_REFRESH_1",
            "SENTINEL_REFRESH_ROTATED",
            "SENTINEL_REFRESH_ROTATED"
        ]
    );
}

#[test]
fn concurrent_callers_trigger_single_refresh() {
    let h = H::new();
    h.login(P::Yt);
    h.advance(3600);
    h.mock.set(|req| {
        is_refresh(req).then(|| {
            Reply::json(200, token_json(2, json!(YT_SCOPE))).delayed(Duration::from_millis(400))
        })
    });
    let barrier = Arc::new(Barrier::new(8));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let (mgr, barrier) = (Arc::clone(&h.mgr), Arc::clone(&barrier));
            thread::spawn(move || {
                barrier.wait();
                mgr.fetch_stream_key(OAuthProvider::Youtube, None)
                    .map(|k| k.stream_key)
            })
        })
        .collect();
    for worker in workers {
        assert_eq!(worker.join().unwrap().unwrap(), "SENTINEL_STREAM_KEY_1");
    }
    assert_eq!(h.mock.refreshes().len(), 1);
    for api in h.mock.hits("/liveStreams") {
        assert_eq!(api.header("authorization"), Some("Bearer SENTINEL_ACCESS_2"));
    }
}

#[test]
fn invalid_grant_moves_to_needs_reauth_and_deletes_tokens() {
    let h = H::new();
    h.login(P::Yt);
    h.advance(3600);
    h.mock
        .set(|req| is_refresh(req).then(|| Reply::json(400, json!({ "error": "invalid_grant" }))));
    assert_code(&h.key_error(P::Yt, None), "OAUTH_REAUTH");
    let status = account(&h.mgr, P::Yt);
    assert_eq!(status["phase"], "needsReauth");
    assert_eq!(status["clientId"], json!(CLIENT_ID));
    assert!(!h.stored().contains("SENTINEL_ACCESS"));
    assert!(!h.stored().contains("SENTINEL_REFRESH"));
    assert!(h.stored().contains(CLIENT_ID));
}

#[test]
fn transient_refresh_failure_keeps_session() {
    let h = H::new();
    h.login(P::Yt);
    h.mock
        .set(|req| is_refresh(req).then(|| Reply::json(503, json!({}))));
    // 期限の 60 秒前に入ったが未失効: 既存の access token を使う
    h.advance(3570);
    h.key(P::Yt, None);
    assert_eq!(
        h.mock.hits("/liveStreams")[0].header("authorization"),
        Some("Bearer SENTINEL_ACCESS_1")
    );
    h.advance(100);
    let error = h.key_error(P::Yt, None);
    assert_code(&error, "OAUTH_HTTP");
    assert!(error.contains("503"), "{error}");
    assert_eq!(phase(&h.mgr, P::Yt), "connected");

    let mut hooks = h.hooks();
    hooks.endpoint_origin = format!("http://127.0.0.1:{}", free_port());
    let offline = OAuthManager::with_hooks(hooks).unwrap();
    let error = err(offline.fetch_stream_key(OAuthProvider::Youtube, None));
    assert_code(&error, "OAUTH_NETWORK");
    assert_eq!(phase(&offline, P::Yt), "connected");

    h.mock.set(|_| None);
    h.key(P::Yt, None);
    assert_eq!(phase(&h.mgr, P::Yt), "connected");
}

#[test]
fn api_401_forces_one_refresh_and_one_retry() {
    let h = H::new();
    h.login(P::Yt);
    let first = Arc::new(AtomicBool::new(true));
    h.mock.set(move |req| {
        (req.path().ends_with("/liveStreams") && first.swap(false, Ordering::SeqCst))
            .then(|| Reply::json(401, json!({})))
    });
    h.key(P::Yt, None);
    assert_eq!(h.mock.refreshes().len(), 1);
    assert_eq!(h.mock.hits("/liveStreams").len(), 2);

    h.mock.set(|req| {
        req.path()
            .ends_with("/liveStreams")
            .then(|| Reply::json(401, json!({})))
    });
    assert_code(&h.key_error(P::Yt, None), "OAUTH_REAUTH");
    assert_eq!(phase(&h.mgr, P::Yt), "needsReauth");
    assert_eq!(h.mock.refreshes().len(), 2);
    assert_eq!(h.mock.hits("/liveStreams").len(), 4);
}

#[test]
fn twitch_validate_runs_at_most_hourly_and_401_triggers_refresh() {
    let h = H::new();
    h.mock.set(|req| {
        (req.path() == "/oauth2/token" && !is_refresh(req)).then(|| {
            let mut body = token_json(1, json!([TW_SCOPE]));
            body["expires_in"] = json!(86_400);
            Reply::json(200, body)
        })
    });
    h.login(P::Tw);
    let baseline = h.mock.hits("/oauth2/validate").len();
    h.advance(59 * 60);
    h.key(P::Tw, None);
    assert_eq!(h.mock.hits("/oauth2/validate").len(), baseline);
    h.advance(2 * 60);
    h.key(P::Tw, None);
    assert_eq!(h.mock.hits("/oauth2/validate").len(), baseline + 1);
    h.key(P::Tw, None);
    assert_eq!(h.mock.hits("/oauth2/validate").len(), baseline + 1);
    assert_eq!(h.mock.refreshes().len(), 0);

    let first = Arc::new(AtomicBool::new(true));
    h.mock.set(move |req| {
        (req.path() == "/oauth2/validate" && first.swap(false, Ordering::SeqCst))
            .then(|| Reply::json(401, json!({})))
    });
    h.advance(61 * 60);
    h.key(P::Tw, None);
    assert_eq!(h.mock.refreshes().len(), 1);
}

#[test]
fn status_returns_promptly_during_slow_refresh() {
    let h = H::new();
    h.login(P::Yt);
    h.advance(3600);
    h.mock.set(|req| {
        is_refresh(req).then(|| {
            Reply::json(200, token_json(2, json!(YT_SCOPE))).delayed(Duration::from_millis(1500))
        })
    });
    let mgr = Arc::clone(&h.mgr);
    let worker = thread::spawn(move || {
        mgr.fetch_stream_key(OAuthProvider::Youtube, None)
            .map(|_| ())
    });
    wait_until("refresh 要求", || !h.mock.refreshes().is_empty());
    let started = Instant::now();
    let _ = h.mgr.status();
    assert!(started.elapsed() < Duration::from_millis(100), "{:?}", started.elapsed());
    worker.join().unwrap().unwrap();
}

// ---------------------------------------------------------------- F. ログアウト

#[test]
fn logout_deletes_local_tokens_before_revoke() {
    let h = H::new();
    h.login(P::Yt);
    let seen = Arc::new(Mutex::new(None));
    let (slot, path) = (Arc::clone(&seen), h.credentials());
    h.mock.set(move |req| {
        if req.path() == "/revoke" {
            let content = fs::read_to_string(&path).unwrap_or_default();
            *slot.lock().unwrap() = Some(content);
        }
        None
    });
    h.mgr.logout(P::Yt.api()).unwrap();
    wait_until("revoke", || seen.lock().unwrap().is_some());
    let content = seen.lock().unwrap().clone().unwrap();
    assert!(!content.contains("SENTINEL_ACCESS"), "{content}");
    assert!(!content.contains("SENTINEL_REFRESH"), "{content}");
}

#[test]
fn logout_succeeds_when_revoke_fails_or_times_out() {
    for delay in [Duration::ZERO, Duration::from_secs(8)] {
        let h = H::new();
        h.login(P::Yt);
        h.mock.set(move |req| {
            (req.path() == "/revoke").then(|| Reply::json(500, json!({})).delayed(delay))
        });
        let started = Instant::now();
        h.mgr.logout(P::Yt.api()).unwrap();
        assert!(started.elapsed() < Duration::from_secs(7), "{:?}", started.elapsed());
        assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
        assert!(account(&h.mgr, P::Yt)["lastError"].is_null());
        assert!(!h.stored().contains("SENTINEL_ACCESS"));
    }
}

#[test]
fn revoke_sends_token_in_post_body_not_url() {
    let h = H::new();
    h.login(P::Yt);
    h.login(P::Tw);
    h.mgr.logout(P::Yt.api()).unwrap();
    h.mgr.logout(P::Tw.api()).unwrap();
    wait_until("revoke", || h.mock.hits("/revoke").len() == 2);
    for req in h.mock.hits("/revoke") {
        assert_eq!(req.method, "POST");
        assert!(!req.target.contains("SENTINEL"), "{}", req.target);
        assert!(!req.target.contains("token="), "{}", req.target);
        if req.path() == "/revoke" {
            assert_eq!(req.form()["token"], "SENTINEL_REFRESH_1");
        } else {
            assert_eq!(req.form()["client_id"], CLIENT_ID);
            assert!(req.form()["token"].starts_with("SENTINEL_"));
        }
    }
}

#[test]
fn logout_is_idempotent_and_keeps_client_config() {
    let h = H::new();
    h.mgr.logout(P::Tw.api()).unwrap();
    h.configure(P::Yt, Some(CLIENT_SECRET));
    h.login(P::Yt);
    h.mgr.logout(P::Yt.api()).unwrap();
    h.mgr.logout(P::Yt.api()).unwrap();
    for mgr in [Arc::clone(&h.mgr), h.reopen()] {
        let status = account(&mgr, P::Yt);
        assert_eq!(status["phase"], "disconnected");
        assert_eq!(status["clientId"], json!(CLIENT_ID));
        assert_eq!(status["clientSecretSet"], json!(true));
    }
}

#[test]
fn logout_during_pending_cancels_flow() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    h.mgr.logout(P::Yt.api()).unwrap();
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
    wait_port_free(auth.port);
}

#[test]
fn logout_racing_refresh_never_resurrects_session() {
    let h = H::new();
    h.login(P::Yt);
    h.advance(3600);
    h.mock.set(|req| {
        is_refresh(req).then(|| {
            Reply::json(200, token_json(2, json!(YT_SCOPE))).delayed(Duration::from_millis(800))
        })
    });
    let mgr = Arc::clone(&h.mgr);
    let worker = thread::spawn(move || {
        mgr.fetch_stream_key(OAuthProvider::Youtube, None)
            .map(|_| ())
    });
    wait_until("refresh 要求", || !h.mock.refreshes().is_empty());
    h.mgr.logout(P::Yt.api()).unwrap();
    let _ = worker.join().unwrap();
    sleep(Duration::from_millis(1000));
    assert_eq!(phase(&h.mgr, P::Yt), "disconnected");
    assert!(!h.stored().contains("SENTINEL_ACCESS"));
    assert!(!h.stored().contains("SENTINEL_REFRESH"));
    assert_eq!(phase(&h.reopen(), P::Yt), "disconnected");
}

#[test]
fn shutdown_cancels_pending_flow_keeps_tokens_and_skips_revoke() {
    let h = H::new();
    h.login(P::Yt);
    let auth = h.begin(P::Tw);
    h.mgr.shutdown();
    h.mgr.shutdown();
    wait_port_free(auth.port);
    sleep(Duration::from_millis(200));
    assert!(h.mock.hits("/revoke").is_empty());
    assert_eq!(phase(&h.reopen(), P::Yt), "connected");
}

#[test]
fn drop_releases_listener() {
    let h = H::new();
    let auth = h.begin(P::Yt);
    let H { mgr, .. } = h;
    drop(mgr);
    wait_port_free(auth.port);
}

// ---------------------------------------------------------------- G. 配信キー

#[test]
fn twitch_stream_key_uses_helix_with_client_id_and_bearer() {
    let h = H::new();
    h.login(P::Tw);
    let key = h.key(P::Tw, None);
    let req = h.mock.hits("/helix/streams/key").remove(0);
    assert_eq!(req.method, "GET");
    assert_eq!(req.query()["broadcaster_id"], "12345678");
    assert_eq!(req.header("authorization"), Some("Bearer SENTINEL_ACCESS_1"));
    assert_eq!(req.header("client-id"), Some(CLIENT_ID));
    assert_eq!(key["streamKey"], "SENTINEL_TWITCH_KEY");
    assert_eq!(key["urlBase"], "rtmp://live.twitch.tv/app");
    assert_eq!(key["platform"], "twitch");
    assert_eq!(key["provider"], "twitch");
    assert_eq!(key["alternatives"], json!([]));
}

fn streams(items: Vec<Value>, bound: Option<&'static str>) -> impl Fn(&Req) -> Option<Reply> {
    move |req| {
        if req.path().ends_with("/liveStreams") {
            return Some(Reply::json(200, json!({ "items": items })));
        }
        if req.path().ends_with("/liveBroadcasts") {
            let found: Vec<Value> = bound
                .map(|id| json!({ "id": "b1", "contentDetails": { "boundStreamId": id } }))
                .into_iter()
                .collect();
            return Some(Reply::json(200, json!({ "items": found })));
        }
        None
    }
}

#[test]
fn youtube_stream_key_selects_single_bound_reusable_then_first() {
    let h = H::new();
    h.login(P::Yt);
    let item = |id: &str, reusable: bool| {
        yt_stream(id, &format!("SENTINEL_KEY_{id}"), reusable, YT_DEFAULT_URL)
    };
    let mut dash = item("dash", true);
    dash["cdn"]["ingestionType"] = json!("dash");

    // 規則 2: rtmp の候補が 1 件
    h.mock
        .set(streams(vec![dash.clone(), item("only", false)], None));
    let key = h.key(P::Yt, None);
    assert_eq!(key["streamKey"], "SENTINEL_KEY_only");
    assert_eq!(key["streamId"], "only");
    assert_eq!(key["platform"], "youtube");
    assert_eq!(key["alternatives"], json!([]));

    // 規則 3: 配信中ブロードキャストに紐づく候補
    let three = vec![item("s1", false), item("s2", false), item("s3", true)];
    h.mock.set(streams(three.clone(), Some("s2")));
    let key = h.key(P::Yt, None);
    assert_eq!(key["streamKey"], "SENTINEL_KEY_s2");
    let alternatives = key["alternatives"].as_array().unwrap();
    let ids: BTreeSet<&str> = alternatives.iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(ids, BTreeSet::from(["s1", "s3"]));
    assert!(!key["alternatives"].to_string().contains("SENTINEL"));
    let broadcast = h.mock.hits("/liveBroadcasts").remove(0);
    assert_eq!(broadcast.query()["broadcastStatus"], "active");

    // 規則 4: 該当なしなら reusable、それもなければ先頭
    h.mock.set(streams(three, None));
    assert_eq!(h.key(P::Yt, None)["streamKey"], "SENTINEL_KEY_s3");
    h.mock
        .set(streams(vec![item("s1", false), item("s2", false)], None));
    assert_eq!(h.key(P::Yt, None)["streamKey"], "SENTINEL_KEY_s1");
}

#[test]
fn youtube_stream_id_selection_and_not_found() {
    let h = H::new();
    h.login(P::Yt);
    h.mock.set(streams(
        vec![
            yt_stream("s1", "SENTINEL_KEY_s1", true, YT_DEFAULT_URL),
            yt_stream("s2", "SENTINEL_KEY_s2", false, YT_DEFAULT_URL),
        ],
        None,
    ));
    let key = h.key(P::Yt, Some("s2"));
    assert_eq!(key["streamKey"], "SENTINEL_KEY_s2");
    assert_eq!(key["streamId"], "s2");
    assert_code(&h.key_error(P::Yt, Some("missing")), "OAUTH_STREAM_NOT_FOUND");
}

#[test]
fn youtube_ingestion_address_is_validated_or_defaulted() {
    let h = H::new();
    h.login(P::Yt);
    let with = |address: &str| {
        h.mock.set(streams(
            vec![yt_stream("s1", "SENTINEL_KEY_s1", true, address)],
            None,
        ));
        h.key(P::Yt, None)["urlBase"].as_str().unwrap().to_string()
    };
    assert_eq!(
        with("rtmp://b.rtmp.youtube.com/live2"),
        "rtmp://b.rtmp.youtube.com/live2"
    );
    for invalid in [
        "rtmp://evil.test/x",
        "http://a.rtmp.youtube.com/live2",
        "rtmp://youtube.com.evil.test/x",
        "rtmp://evilyoutube.com/x",
        "",
    ] {
        assert_eq!(with(invalid), YT_DEFAULT_URL, "{invalid}");
    }
}

#[test]
fn stream_key_with_invalid_characters_or_no_stream_is_rejected() {
    let h = H::new();
    h.login(P::Yt);
    let long = "k".repeat(257);
    for bad in ["a/b", "a?b", "a#b", "a@b", "a b", "", &long] {
        h.mock.set(streams(
            vec![yt_stream("s1", bad, true, YT_DEFAULT_URL)],
            None,
        ));
        assert_code(&h.key_error(P::Yt, None), "OAUTH_API_RESPONSE");
    }
    h.mock.set(streams(Vec::new(), None));
    assert_code(&h.key_error(P::Yt, None), "OAUTH_NO_STREAM");
}

#[test]
fn stream_key_requires_connected_account() {
    let h = H::new();
    h.configure(P::Yt, None);
    assert_code(&h.key_error(P::Yt, None), "OAUTH_NOT_CONNECTED");
    assert_code(&h.key_error(P::Tw, None), "OAUTH_NOT_CONNECTED");
    assert!(h.mock.all().is_empty());
}

#[test]
fn oversized_api_response_is_rejected() {
    let h = H::new();
    h.login(P::Yt);
    let mut body = json!({ "items": [yt_stream("s1", "SENTINEL_KEY", true, YT_DEFAULT_URL)] })
        .to_string()
        .into_bytes();
    body.resize(1_048_577, b' ');
    h.mock.set(move |req| {
        req.path()
            .ends_with("/liveStreams")
            .then(|| Reply::raw(200, body.clone()))
    });
    assert_code(&h.key_error(P::Yt, None), "OAUTH_API_RESPONSE");
}

// ---------------------------------------------------------------- H. チャット

/// `ChatStatus`(または `Result<ChatStatus, _>`)を JSON として読む。
fn chat_json(value: impl serde::Serialize) -> Value {
    let value = serde_json::to_value(value).unwrap();
    value.get("Ok").cloned().unwrap_or(value)
}

fn chat_status(engine: &StudioEngine) -> Value {
    chat_json(engine.chat_status())
}

fn chat_error(engine: &StudioEngine) -> String {
    chat_status(engine)["lastError"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn youtube_chat() -> (H, Arc<StudioEngine>) {
    let h = H::new_with(|hooks| hooks.chat_endpoint_override = Some(hooks.endpoint_origin.clone()));
    h.login(P::Yt);
    (h, Arc::new(StudioEngine::new()))
}

fn polls(h: &H) -> Vec<Req> {
    h.mock.hits("/liveChat/messages")
}

fn polled_with(h: &H, token: &str) -> bool {
    let expected = format!("Bearer {token}");
    polls(h)
        .iter()
        .any(|r| r.header("authorization") == Some(expected.as_str()))
}

#[test]
fn twitch_oauth_chat_joins_account_login_without_sending_token() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&lines);
    thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            if line.starts_with("NICK") {
                let _ = writer.write_all(b":tmi.twitch.tv 001 justinfan :Welcome\r\n");
            }
            log.lock().unwrap().push(line);
        }
    });
    let h = H::new_with(|hooks| hooks.chat_endpoint_override = Some(addr.to_string()));
    h.login(P::Tw);
    let engine = Arc::new(StudioEngine::new());
    let started = engine
        .connect_chat_with_oauth(&h.mgr, OAuthProvider::Twitch)
        .unwrap();
    assert_eq!(chat_json(started)["target"], "streamer_login");
    wait_until("JOIN", || {
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.trim_end() == "JOIN #streamer_login")
    });
    sleep(Duration::from_millis(200));
    let lines = lines.lock().unwrap().join("\n");
    assert!(!lines.lines().any(|l| l.starts_with("PASS")), "{lines}");
    assert!(!lines.contains("SENTINEL"), "{lines}");
    assert!(!lines.contains("oauth:"), "{lines}");
    assert_eq!(chat_status(&engine)["target"], "streamer_login");
}

#[test]
fn youtube_oauth_chat_resolves_active_broadcast_and_polls_with_bearer() {
    let (h, engine) = youtube_chat();
    engine
        .connect_chat_with_oauth(&h.mgr, OAuthProvider::Youtube)
        .unwrap();
    wait_until("コメント反映", || {
        engine
            .get_project()
            .comments
            .iter()
            .any(|c| c.message == "hello-from-mock")
    });
    let all = h.mock.all();
    let broadcast = all
        .iter()
        .position(|r| r.path().ends_with("/liveBroadcasts"))
        .expect("liveBroadcasts を呼ぶ");
    let messages = all
        .iter()
        .position(|r| r.path().ends_with("/liveChat/messages"))
        .expect("liveChat/messages を呼ぶ");
    assert!(broadcast < messages);
    assert_eq!(all[broadcast].query()["broadcastStatus"], "active");
    assert_eq!(all[messages].query()["liveChatId"], "CHAT_1");
    for req in [&all[broadcast], &all[messages]] {
        assert_eq!(req.header("authorization"), Some("Bearer SENTINEL_ACCESS_1"));
    }
    h.mgr.logout(OAuthProvider::Youtube).unwrap();
}

#[test]
fn youtube_oauth_chat_never_puts_token_or_key_in_url() {
    let (h, engine) = youtube_chat();
    engine
        .connect_chat_with_oauth(&h.mgr, OAuthProvider::Youtube)
        .unwrap();
    wait_until("2 回のポーリング", || polls(&h).len() >= 2);
    for req in h.mock.all() {
        let target = req.target;
        assert!(!target.contains("?key=") && !target.contains("&key="), "{target}");
        assert!(!target.contains("access_token="), "{target}");
        assert!(!target.contains("SENTINEL"), "{target}");
    }
    h.mgr.logout(OAuthProvider::Youtube).unwrap();
}

#[test]
fn youtube_oauth_chat_without_active_broadcast_reports_fixed_error() {
    let (h, engine) = youtube_chat();
    h.mock.set(|req| {
        req.path()
            .ends_with("/liveBroadcasts")
            .then(|| Reply::json(200, json!({ "items": [] })))
    });
    let _ = engine.connect_chat_with_oauth(&h.mgr, OAuthProvider::Youtube);
    wait_until("OAUTH_NO_BROADCAST", || {
        chat_error(&engine).starts_with("OAUTH_NO_BROADCAST")
    });
    assert_eq!(chat_status(&engine)["connected"], json!(false));
    assert_fixed(&chat_error(&engine));
    assert!(polls(&h).is_empty());
}

#[test]
fn youtube_oauth_chat_refreshes_token_mid_session() {
    let (h, engine) = youtube_chat();
    engine
        .connect_chat_with_oauth(&h.mgr, OAuthProvider::Youtube)
        .unwrap();
    wait_until("初回ポーリング", || polled_with(&h, "SENTINEL_ACCESS_1"));
    h.advance(3600);
    wait_until("更新後のポーリング", || polled_with(&h, "SENTINEL_ACCESS_2"));
    assert_eq!(h.mock.refreshes().len(), 1);

    let first = Arc::new(AtomicBool::new(true));
    h.mock.set(move |req| {
        (req.path().ends_with("/liveChat/messages") && first.swap(false, Ordering::SeqCst))
            .then(|| Reply::json(401, json!({})))
    });
    wait_until("401 後の再試行", || polled_with(&h, "SENTINEL_ACCESS_3"));
    assert_eq!(h.mock.refreshes().len(), 2);
    assert_eq!(phase(&h.mgr, P::Yt), "connected");
    h.mgr.logout(OAuthProvider::Youtube).unwrap();
}

#[test]
fn logout_stops_oauth_chat_within_one_poll() {
    let (h, engine) = youtube_chat();
    engine
        .connect_chat_with_oauth(&h.mgr, OAuthProvider::Youtube)
        .unwrap();
    wait_until("初回ポーリング", || !polls(&h).is_empty());
    h.mgr.logout(OAuthProvider::Youtube).unwrap();
    let at_logout = polls(&h).len();
    wait_until("チャット停止", || {
        chat_status(&engine)["connected"] == json!(false) && !chat_error(&engine).is_empty()
    });
    sleep(Duration::from_secs(2));
    assert!(polls(&h).len() <= at_logout + 1);
    let error = chat_error(&engine);
    assert!(!error.contains("SENTINEL") && !error.contains("://"), "{error}");
}

#[test]
fn oauth_chat_requires_connected_account() {
    let h = H::new();
    let engine = Arc::new(StudioEngine::new());
    for provider in [OAuthProvider::Youtube, OAuthProvider::Twitch] {
        let error = err(engine.connect_chat_with_oauth(&h.mgr, provider));
        assert_code(&error, "OAUTH_NOT_CONNECTED");
    }
    assert!(h.mock.all().is_empty());
}

#[test]
fn chat_connect_config_wire_format_is_unchanged() {
    let mock = Mock::start();
    let engine = Arc::new(StudioEngine::new());
    let config = json!({
        "platform": "youtube",
        "target": "dQw4w9WgXcQ",
        "apiKey": "TEST_API_KEY",
        "endpointOverride": mock.origin,
    });
    let _ = engine.connect_chat(serde_json::from_value(config).unwrap());
    wait_until("API キー経路のリクエスト", || {
        mock.all()
            .iter()
            .any(|r| r.target.contains("key=TEST_API_KEY"))
    });
    assert!(mock.all().iter().all(|r| r.header("authorization").is_none()));
}

// ---------------------------------------------------------------- I. 非漏洩

#[test]
fn debug_output_of_public_types_redacts_secrets() {
    let h = H::new();
    let client = request(P::Yt, CLIENT_ID, Some(CLIENT_SECRET), None);
    assert!(!format!("{client:?}").contains("SENTINEL"));
    h.mgr.set_client(client).unwrap();
    h.login(P::Yt);
    let key = h
        .mgr
        .fetch_stream_key(OAuthProvider::Youtube, None)
        .unwrap();
    assert_eq!(key.stream_key, "SENTINEL_STREAM_KEY_1");
    for text in [
        format!("{key:?}"),
        format!("{key:#?}"),
        format!("{:?}", h.mgr),
        format!("{:?}", h.hooks()),
    ] {
        assert!(!text.contains("SENTINEL"), "{text}");
    }
}

fn assert_status_shape(h: &H, expected_phase: &str) -> u64 {
    let status = serde_json::to_value(h.mgr.status()).unwrap();
    assert!(!status.to_string().contains("SENTINEL"), "{status}");
    let top: BTreeSet<&str> = status.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(top, BTreeSet::from(["accounts", "revision"]));
    let accounts = status["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0]["provider"], "youtube");
    assert_eq!(accounts[1]["provider"], "twitch");
    assert_eq!(accounts[0]["phase"], expected_phase);
    for account in accounts {
        let keys: BTreeSet<&str> = account.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "provider",
                "phase",
                "clientId",
                "clientSecretSet",
                "redirectPort",
                "accountId",
                "accountName",
                "scopes",
                "lastError",
            ])
        );
    }
    status["revision"].as_u64().unwrap()
}

#[test]
fn status_json_never_contains_secrets_in_any_phase() {
    let h = H::new();
    h.configure(P::Yt, Some(CLIENT_SECRET));
    let disconnected = assert_status_shape(&h, "disconnected");
    let auth = h.begin(P::Yt);
    let pending = assert_status_shape(&h, "pending");
    assert_eq!(auth.approve().status, 200);
    h.wait_connected(P::Yt);
    let connected = assert_status_shape(&h, "connected");
    h.advance(3600);
    h.mock
        .set(|req| is_refresh(req).then(|| Reply::json(400, json!({ "error": "SENTINEL_BODY" }))));
    assert_code(&h.key_error(P::Yt, None), "OAUTH_REAUTH");
    let reauth = assert_status_shape(&h, "needsReauth");
    assert!(disconnected < pending && pending < connected && connected < reauth);
}

#[test]
fn all_error_strings_are_fixed_and_secret_free() {
    let h = H::new();
    // `err` と `wait_error` が固定コードと非漏洩を検査する。
    err(h.mgr.begin_login(P::Yt.api()));
    err(h
        .mgr
        .set_client(request(P::Yt, "SENTINEL bad id", Some(CLIENT_SECRET), None)));
    let long_secret = format!("SENTINEL{}", "s".repeat(512));
    err(h
        .mgr
        .set_client(request(P::Yt, CLIENT_ID, Some(&long_secret), None)));
    err(h
        .mgr
        .set_client(request(P::Tw, CLIENT_ID, None, Some(80))));
    h.key_error(P::Yt, None);
    h.configure(P::Yt, Some(CLIENT_SECRET));
    h.browser_fail.store(true, Ordering::SeqCst);
    err(h.mgr.begin_login(P::Yt.api()));
    h.browser_fail.store(false, Ordering::SeqCst);
    h.mock.set(|req| {
        (req.path() == "/token")
            .then(|| Reply::raw(500, b"SENTINEL_BODY http://evil.test/tmp".to_vec()))
    });
    h.fail_login(P::Yt, "OAUTH_HTTP");
    let auth = h.begin(P::Yt);
    err(h.mgr.begin_login(P::Yt.api()));
    err(h
        .mgr
        .set_client(request(P::Yt, "other-client", None, None)));
    h.mgr.cancel_login();
    h.wait_error(P::Yt, "OAUTH_CANCELLED");
    wait_port_free(auth.port);
    h.mock.set(|_| None);
    h.login(P::Yt);
    err(h.mgr.begin_login(P::Yt.api()));
    h.mock.set(|req| {
        req.path()
            .ends_with("/liveStreams")
            .then(|| Reply::raw(403, b"SENTINEL_BODY".to_vec()))
    });
    let error = h.key_error(P::Yt, None);
    assert_code(&error, "OAUTH_API_HTTP");
    assert!(error.contains("403"), "{error}");
}

#[test]
fn project_json_never_contains_tokens_or_stream_key() {
    let (h, engine) = youtube_chat();
    h.key(P::Yt, None);
    engine
        .connect_chat_with_oauth(&h.mgr, OAuthProvider::Youtube)
        .unwrap();
    wait_until("コメント反映", || !engine.get_project().comments.is_empty());
    let project = engine.export_project_json().unwrap();
    assert!(!project.contains("SENTINEL"), "{project}");
    assert!(!chat_status(&engine).to_string().contains("SENTINEL"));
    h.mgr.logout(OAuthProvider::Youtube).unwrap();
}

#[test]
fn client_request_rejects_unknown_fields() {
    let ok: Result<OAuthClientRequest, _> = serde_json::from_value(
        json!({ "provider": "youtube", "clientId": "abc", "clientSecret": "s", "redirectPort": 4455 }),
    );
    assert!(ok.is_ok());
    let extra: Result<OAuthClientRequest, _> = serde_json::from_value(
        json!({ "provider": "youtube", "clientId": "abc", "endpoint": "http://evil.test" }),
    );
    assert!(extra.is_err());
}
