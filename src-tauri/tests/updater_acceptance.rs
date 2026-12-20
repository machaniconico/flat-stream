//! D3 macOS CI Build & Safe Auto-Updater Foundation: flat-studio 受け入れテスト。
//!
//! 仕様書 (/tmp/d3_spec.md) §10 だけに基づく独立テスト。使うのは仕様書が公開と定めた契約のみ。
//!
//! - `flat_studio::updater::*`(定数・エラー文字列・純関数・内部型)
//! - `StudioEngine::{check_for_updates_with, prepare_update_install, on_air_snapshot, is_on_air,
//!   update_release_page_url}`
//! - 出力の起動は `multi_stream_acceptance.rs` と同じ偽 `StreamEncoder` / `StreamSpawner`
//! - HTTP は `127.0.0.1:0` の自前サーバー(受信リクエストと接続数を記録)。外部ネットワークと ffmpeg には依存しない
//!
//! 注意: `check_for_updates_with` は仕様書で `#[doc(hidden)] pub`。結果の型は JSON 表現(§3.1)で検証し、
//! Rust 側のフィールド名には依存しない。

use flat_core::{StreamOrientation, StreamPlatform};
use flat_output::{FfmpegConfig, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
use flat_studio::engine::StudioEngine;
use flat_studio::multistream::{StreamEncoder, StreamSpawner};
use flat_studio::updater::*;
use flat_studio::StreamTargetRequest;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

// ---------------------------------------------------------------------------
// 共通ヘルパー
// ---------------------------------------------------------------------------

const TARGET: &str = "darwin-aarch64";
/// base64(STANDARD) として妥当な署名(中身の暗号検証は D3 の非目標)
const SIG: &str = "c2lnbmF0dXJl";
const DL: &str =
    "https://github.com/machaniconico/flat-stream/releases/download/v0.4.0/flat-stream_0.4.0_aarch64.dmg";
const TAG_PAGE: &str = "https://github.com/machaniconico/flat-stream/releases/tag/v0.4.0";

fn lk<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn ok_of<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("expected Ok, got Err({error})"),
    }
}

fn err_of<T, E: std::fmt::Display>(result: Result<T, E>) -> String {
    match result {
        Ok(_) => panic!("expected Err, got Ok"),
        Err(error) => error.to_string(),
    }
}

fn sv(text: &str) -> SemVer {
    text.parse::<SemVer>()
        .unwrap_or_else(|_| panic!("{text:?} must parse as SemVer"))
}

fn sv_rejects(text: &str) -> bool {
    text.parse::<SemVer>().is_err()
}

fn j<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("value must serialize")
}

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .expect("JSON object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

fn sorted(items: &[&str]) -> Vec<String> {
    let mut items: Vec<String> = items.iter().map(|item| (*item).to_string()).collect();
    items.sort();
    items
}

fn sha_lower() -> String {
    "a1".repeat(32)
}

fn manifest_with(version: &str, entry: &Value) -> Value {
    json!({
        "version": version,
        "notes": "Bug fixes",
        "pub_date": "2026-12-20T00:00:00Z",
        "platforms": { "darwin-aarch64": entry }
    })
}

/// 署名と sha256 の両方がある検証済みマニフェスト(0.4.0)
fn verified_manifest() -> Value {
    manifest_with(
        "0.4.0",
        &json!({ "url": DL, "signature": SIG, "sha256": sha_lower() }),
    )
}

/// 検証情報のないマニフェスト(0.4.0)
fn bare_manifest() -> Value {
    manifest_with("0.4.0", &json!({ "url": DL }))
}

fn mac_assets() -> Value {
    json!([{ "name": "flat-stream_0.4.0_aarch64.dmg", "browser_download_url": DL }])
}

fn github_release(tag: &str, assets: &Value) -> Value {
    json!({
        "tag_name": tag,
        "html_url": TAG_PAGE,
        "body": "Release body",
        "published_at": "2026-12-20T00:00:00Z",
        "prerelease": false,
        "draft": false,
        "assets": assets
    })
}

fn parse(body: &Value) -> ParsedUpdate {
    ok_of(parse_update_response(body, TARGET))
}

fn check_of(current: &str, body: &Value) -> UpdateCheck {
    evaluate_update(&sv(current), parse(body), TARGET)
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for: {what}");
}

// ---------------------------------------------------------------------------
// ループバック HTTP サーバー(受信リクエストと接続数を記録する)
// ---------------------------------------------------------------------------

struct Resp {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn json(value: &Value) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: value.to_string().into_bytes(),
        }
    }

    fn raw(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body,
        }
    }

    fn status(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn header(mut self, name: &str, value: String) -> Self {
        self.headers.push((name.into(), value));
        self
    }

    fn write_to(&self, stream: &mut TcpStream) {
        let mut head = format!("HTTP/1.1 {} {}\r\n", self.status, self.reason);
        for (name, value) in &self.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            self.body.len()
        ));
        // クライアントが本文の途中で切断しても構わない(上限超過テスト)
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&self.body);
        let _ = stream.flush();
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut chunk = [0u8; 2048];
    while request.len() < 16 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                request.extend_from_slice(&chunk[..n]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

struct Srv {
    port: u16,
    conns: Arc<AtomicUsize>,
    reqs: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Srv {
    /// n 番目(0 始まり)の接続に `responses[min(n, len-1)]` を返す
    fn start(responses: Vec<Resp>) -> Self {
        assert!(!responses.is_empty());
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("addr").port();
        listener.set_nonblocking(true).expect("nonblocking");
        let conns = Arc::new(AtomicUsize::new(0));
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (c, r, s) = (Arc::clone(&conns), Arc::clone(&reqs), Arc::clone(&stop));
        let thread = thread::spawn(move || {
            while !s.load(SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let n = c.fetch_add(1, SeqCst);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let request = read_request(&mut stream);
                        lk(&r).push(request);
                        let index = n.min(responses.len() - 1);
                        if let Some(response) = responses.get(index) {
                            response.write_to(&mut stream);
                        }
                    }
                    Err(_) => thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        Self {
            port,
            conns,
            reqs,
            stop,
            thread: Some(thread),
        }
    }

    fn one(response: Resp) -> Self {
        Self::start(vec![response])
    }

    fn json(value: &Value) -> Self {
        Self::one(Resp::json(value))
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// 接続数。遅れて届く接続を取りこぼさないよう少し待ってから読む
    fn conn_count(&self) -> usize {
        thread::sleep(Duration::from_millis(150));
        self.conns.load(SeqCst)
    }

    fn requests(&self) -> Vec<String> {
        lk(&self.reqs).clone()
    }
}

impl Drop for Srv {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.local_addr().expect("addr").port()
}

fn check(engine: &StudioEngine, endpoint: &str) -> Result<UpdateCheckResult, String> {
    engine.check_for_updates_with(endpoint, "0.3.0", TARGET)
}

// ---------------------------------------------------------------------------
// 偽エンコーダ(multi_stream_acceptance.rs と同じ方式)
// ---------------------------------------------------------------------------

struct Fake;

impl StreamEncoder for Fake {
    fn write(&mut self, _frame: &Frame, _audio: &[&[f32]]) -> Result<(), OutputError> {
        Ok(())
    }

    fn stats(&self) -> OutputStats {
        OutputStats {
            started_at_ms: 1,
            live: true,
            ..OutputStats::default()
        }
    }

    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        Ok(OutputStats {
            started_at_ms: 1,
            ..OutputStats::default()
        })
    }
}

fn spawner() -> Arc<StreamSpawner> {
    Arc::new(
        |_config: &FfmpegConfig, _url: &StreamUrl| -> Result<Box<dyn StreamEncoder>, OutputError> {
            Ok(Box::new(Fake))
        },
    )
}

fn stream_engine() -> Arc<StudioEngine> {
    let engine = StudioEngine::new();
    let project = engine.get_project();
    let mut dual = project.dual_canvas.clone();
    (dual.landscape.width, dual.landscape.height) = (320, 180);
    (dual.portrait.width, dual.portrait.height) = (180, 320);
    engine.update_dual_canvas(dual);
    let mut output = project.output.clone();
    output.width = 160;
    output.height = 90;
    output.fps = 20;
    output.video_bitrate_kbps = 3000;
    engine
        .update_output_config(output)
        .expect("small output config must be accepted");
    Arc::new(engine)
}

fn stream_request(n: u32, orientation: StreamOrientation) -> StreamTargetRequest {
    StreamTargetRequest {
        id: format!("t{n}"),
        platform: StreamPlatform::Custom,
        name: format!("Target {n}"),
        orientation,
        enabled: true,
        url_base: Some("rtmp://127.0.0.1/live".into()),
        stream_key: Some(format!("KEY_t{n}")),
        url: None,
        video_bitrate_kbps: Some(1000 + n),
    }
}

fn stop_streams(engine: &StudioEngine) {
    let _ = engine.stop_streaming();
    wait_for("streams stop", || !engine.is_on_air());
}

/// 検証済みマニフェストを check 済みのエンジン(`Srv` を生かしたまま返す)
fn checked_engine(engine: Arc<StudioEngine>) -> (Arc<StudioEngine>, Srv) {
    let srv = Srv::json(&verified_manifest());
    let result = check(&engine, &srv.url("/latest.json"));
    assert_eq!(j(&ok_of(result))["installAllowed"], json!(true));
    (engine, srv)
}

fn plan_json(engine: &StudioEngine, version: &str) -> Value {
    j(&ok_of(engine.prepare_update_install(version)))
}

/// `evaluate_update` を通した検証済みキャッシュ(current 0.3.0 / latest 0.4.0)
fn verified_check() -> UpdateCheck {
    check_of("0.3.0", &verified_manifest())
}

// ===========================================================================
// A. SemVer
// ===========================================================================

#[test]
fn semver_parses_core_versions_with_optional_v_prefix() {
    assert!(sv("0.3.0") == sv("v0.3.0"));
    let parsed = sv("10.20.30");
    assert_eq!(parsed.major, 10);
    assert_eq!(parsed.minor, 20);
    assert_eq!(parsed.patch, 30);
    assert!(parsed.pre.is_empty());
    assert_eq!(parsed.to_string(), "10.20.30");
}

#[test]
fn semver_rejects_malformed_inputs() {
    let over_long = format!("1.2.3-{}", "a".repeat(123));
    assert_eq!(over_long.len(), 129);
    let inputs = [
        "",
        "1.2",
        "1.2.3.4",
        "1.2.x",
        "V1.2.3",
        "vv1.2.3",
        " 1.2.3",
        "1.2.3 ",
        "1.2.3\n",
        "=1.2.3",
        "1.2.3-",
        "1.2.3-a..b",
        "1.2.3+",
        "1.2.3-β",
        over_long.as_str(),
    ];
    for input in inputs {
        assert!(sv_rejects(input), "{input:?} must be rejected");
    }
}

#[test]
fn semver_rejects_leading_zeros_and_numeric_overflow() {
    for input in [
        "01.2.3",
        "1.02.3",
        "1.2.03",
        "1.2.3-01",
        "18446744073709551616.0.0",
    ] {
        assert!(sv_rejects(input), "{input:?} must be rejected");
    }
    for input in ["1.2.3-0", "1.2.3-0a", "18446744073709551615.0.0"] {
        assert!(!sv_rejects(input), "{input:?} must be accepted");
    }
}

#[test]
fn semver_orders_required_vector() {
    let ordered = ["0.3.0-rc.1", "0.3.0", "0.3.1", "0.10.0"].map(sv);
    for (i, low) in ordered.iter().enumerate() {
        for high in &ordered[i + 1..] {
            assert!(low < high, "{low} must be < {high}");
            assert!(high > low, "{high} must be > {low}");
            assert!(low != high);
        }
    }
}

#[test]
fn semver_orders_prerelease_identifiers_per_spec_section_11() {
    let ordered = [
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
    ]
    .map(sv);
    for (i, low) in ordered.iter().enumerate() {
        for high in &ordered[i + 1..] {
            assert!(low < high, "{low} must be < {high}");
            assert!(high >= low, "{high} must not be < {low}");
        }
    }
}

#[test]
fn semver_ignores_build_metadata_and_normalizes_display() {
    assert!(sv("1.2.3+a") == sv("1.2.3+b.c"));
    assert_eq!(sv("v1.2.3-rc.1+build").to_string(), "1.2.3-rc.1");
    assert_eq!(sv("v1.2.3+build").to_string(), "1.2.3");
}

// ===========================================================================
// B. URL 検証
// ===========================================================================

#[test]
fn endpoint_accepts_https_remote_urls() {
    for url in [
        DEFAULT_UPDATE_ENDPOINT,
        "https://example.com",
        "https://example.com:8443/a/latest.json?channel=stable",
        "https://intranet/x",
        "https://localhost/x",
    ] {
        ok_of(validate_endpoint_url(url));
    }
}

#[test]
fn endpoint_accepts_http_only_for_exact_loopback_hosts() {
    for url in [
        "http://127.0.0.1:8080/x",
        "http://localhost:1/x",
        "http://LOCALHOST/x",
        "http://[::1]:9/x",
    ] {
        ok_of(validate_endpoint_url(url));
    }
}

#[test]
fn endpoint_rejects_http_for_non_loopback_and_lookalikes() {
    for host in [
        "example.com",
        "127.0.0.2",
        "127.1",
        "2130706433",
        "0x7f.0.0.1",
        "0177.0.0.1",
        "0.0.0.0",
        "localhost.evil.com",
        "127.0.0.1.evil.com",
        "localhost.",
        "[::ffff:127.0.0.1]",
        "[::]",
    ] {
        let url = format!("http://{host}/x");
        assert_eq!(err_of(validate_endpoint_url(&url)), ERR_ENDPOINT_INVALID, "{url}");
    }
}

#[test]
fn endpoint_rejects_userinfo_fragment_backslash_whitespace_and_controls() {
    for url in [
        "https://u:p@example.com/",
        "https://example.com/a@b",
        "https://example.com/x#f",
        "https://example.com\\@evil.com/",
        "https://example.com/a b",
        "https://example.com/a\tb",
        "https://example.com/a\rb",
        "https://example.com/a\nb",
        "https://example.com/a\0b",
        "https://example.com/a\u{7f}b",
    ] {
        assert_eq!(err_of(validate_endpoint_url(url)), ERR_ENDPOINT_INVALID, "{url:?}");
    }
}

#[test]
fn endpoint_rejects_other_schemes_and_scheme_tricks() {
    for url in [
        "file:///etc/passwd",
        "ftp://h/x",
        "javascript:alert(1)",
        "data:text/plain;base64,AAAA",
        "HTTPS://h/x",
        "Http://127.0.0.1/",
        "//h/x",
        "https:/h/x",
        "https:h",
    ] {
        assert_eq!(err_of(validate_endpoint_url(url)), ERR_ENDPOINT_INVALID, "{url:?}");
    }
}

#[test]
fn endpoint_rejects_bad_hosts_ports_and_non_ascii() {
    for url in [
        "https://",
        "https:///x",
        "https://.a.com",
        "https://a..com",
        "https://-a.com",
        "https://a.com.",
        "https://a.com:",
        "https://a.com:0",
        "https://a.com:65536",
        "https://a.com:080",
        "https://1.2.3",
        "https://999.1.1.1",
        "https://exämple.com",
        "https://ex%61mple.com/",
    ] {
        assert_eq!(err_of(validate_endpoint_url(url)), ERR_ENDPOINT_INVALID, "{url:?}");
    }
}

#[test]
fn endpoint_rejects_overlong_urls() {
    let prefix = "https://example.com/";
    let at_limit = format!("{prefix}{}", "a".repeat(2048 - prefix.len()));
    let over_limit = format!("{prefix}{}", "a".repeat(2049 - prefix.len()));
    assert_eq!(at_limit.len(), 2048);
    assert_eq!(over_limit.len(), 2049);
    ok_of(validate_endpoint_url(&at_limit));
    assert_eq!(err_of(validate_endpoint_url(&over_limit)), ERR_ENDPOINT_INVALID);
}

#[test]
fn endpoint_errors_never_echo_rejected_input() {
    let error = err_of(validate_endpoint_url(
        "https://user:S3CRET_TOKEN@example.com/?k=S3CRET_TOKEN",
    ));
    assert_eq!(error, ERR_ENDPOINT_INVALID);
    assert!(!error.contains("S3CRET_TOKEN"));
}

#[test]
fn resolve_endpoint_uses_default_for_none_or_empty_and_validates_override() {
    assert_eq!(ok_of(resolve_endpoint(None)), DEFAULT_UPDATE_ENDPOINT);
    assert_eq!(ok_of(resolve_endpoint(Some(""))), DEFAULT_UPDATE_ENDPOINT);
    assert_eq!(
        ok_of(resolve_endpoint(Some("https://updates.example.com/latest.json"))),
        "https://updates.example.com/latest.json"
    );
    assert_eq!(
        err_of(resolve_endpoint(Some("http://example.com"))),
        ERR_ENDPOINT_INVALID
    );
    // trim はしない: 空白入りは検証で拒否される
    assert_eq!(
        err_of(resolve_endpoint(Some(" https://a.com"))),
        ERR_ENDPOINT_INVALID
    );
}

#[test]
fn download_url_requires_https_without_loopback_exception() {
    ok_of(validate_download_url(DL));
    for url in [
        "http://127.0.0.1/x.dmg",
        "http://example.com/x",
        "file:///x",
    ] {
        assert_eq!(err_of(validate_download_url(url)), ERR_RESPONSE_INVALID, "{url}");
    }
}

#[test]
fn release_page_url_accepts_only_this_repository_release_pages() {
    for url in [
        RELEASES_PAGE_URL.to_string(),
        format!("{RELEASES_PAGE_URL}/latest"),
        format!("{RELEASES_PAGE_URL}/tag/v0.4.0"),
        format!("{RELEASES_PAGE_URL}/tag/v0.4.0-rc.1"),
    ] {
        ok_of(validate_release_page_url(&url));
    }
}

#[test]
fn release_page_url_rejects_other_hosts_repos_queries_and_traversal() {
    let too_long_tag = format!("{RELEASES_PAGE_URL}/tag/{}", "a".repeat(65));
    for url in [
        "https://github.com.evil.com/machaniconico/flat-stream/releases".to_string(),
        "https://evil.com/machaniconico/flat-stream/releases".to_string(),
        "https://github.com/other/repo/releases".to_string(),
        "http://github.com/machaniconico/flat-stream/releases".to_string(),
        format!("{RELEASES_PAGE_URL}?x=1"),
        format!("{RELEASES_PAGE_URL}/tag/../../x"),
        format!("{RELEASES_PAGE_URL}/tag/a%2Fb"),
        format!("{RELEASES_PAGE_URL}/tag/"),
        format!("{RELEASES_PAGE_URL}/download/v1/x.dmg"),
        format!("{RELEASES_PAGE_URL}/"),
        too_long_tag,
    ] {
        assert_eq!(
            err_of(validate_release_page_url(&url)),
            ERR_RESPONSE_INVALID,
            "{url}"
        );
    }
}

// ===========================================================================
// C. 応答の解釈
// ===========================================================================

#[test]
fn manifest_with_signature_for_target_is_verified() {
    let body = manifest_with("0.4.0", &json!({ "url": DL, "signature": SIG }));
    let parsed = parse(&body);
    let artifact = parsed.artifact.as_ref().expect("artifact for the target");
    assert_eq!(artifact.download_url, DL);
    assert_eq!(artifact.signature.as_deref(), Some(SIG));
    assert_eq!(artifact.sha256, None);
    let result = j(&evaluate_update(&sv("0.3.0"), parsed, TARGET).result);
    assert_eq!(result["integrity"], json!("verified"));
}

#[test]
fn manifest_with_sha256_is_verified_and_lowercased() {
    let upper = "A1".repeat(32);
    let body = manifest_with("0.4.0", &json!({ "url": DL, "sha256": upper }));
    let parsed = parse(&body);
    let artifact = parsed.artifact.as_ref().expect("artifact");
    assert_eq!(artifact.sha256.as_deref(), Some(sha_lower().as_str()));
    assert_eq!(artifact.signature, None);
    let result = j(&evaluate_update(&sv("0.3.0"), parsed, TARGET).result);
    assert_eq!(result["integrity"], json!("verified"));
}

#[test]
fn manifest_without_signature_or_sha256_is_unverified() {
    let check = check_of("0.3.0", &bare_manifest());
    let artifact = check.artifact.as_ref().expect("artifact stays Some");
    assert_eq!(artifact.download_url, DL);
    assert_eq!(artifact.sha256, None);
    assert_eq!(artifact.signature, None);
    let result = j(&check.result);
    assert_eq!(result["integrity"], json!("unverified"));
    assert_eq!(result["installAllowed"], json!(false));
}

#[test]
fn manifest_with_malformed_signature_or_sha256_is_unverified() {
    let signatures = [
        json!(""),
        json!("***"),
        json!("A".repeat(4097)),
        json!(123),
    ];
    for signature in signatures {
        let body = manifest_with("0.4.0", &json!({ "url": DL, "signature": signature }));
        let check = check_of("0.3.0", &body);
        let artifact = check.artifact.as_ref().expect("artifact");
        assert_eq!(artifact.signature, None, "signature {signature}");
        assert_eq!(j(&check.result)["integrity"], json!("unverified"));
    }
    let hashes = [json!("a".repeat(63)), json!("g".repeat(64)), json!(123)];
    for sha256 in hashes {
        let body = manifest_with("0.4.0", &json!({ "url": DL, "sha256": sha256 }));
        let check = check_of("0.3.0", &body);
        let artifact = check.artifact.as_ref().expect("artifact");
        assert_eq!(artifact.sha256, None, "sha256 {sha256}");
        assert_eq!(j(&check.result)["integrity"], json!("unverified"));
    }
}

#[test]
fn manifest_missing_current_target_has_no_artifact() {
    let entry = json!({ "url": DL, "signature": SIG });
    let bodies = [
        // 別 target のみ
        json!({ "version": "0.4.0", "platforms": { "windows-x86_64": entry } }),
        // platforms 欠落
        json!({ "version": "0.4.0" }),
        // platforms が object でない
        json!({ "version": "0.4.0", "platforms": "darwin-aarch64" }),
        json!({ "version": "0.4.0", "platforms": [entry] }),
        json!({ "version": "0.4.0", "platforms": null }),
    ];
    for body in bodies {
        let check = check_of("0.3.0", &body);
        assert!(check.artifact.is_none(), "{body}");
        let result = j(&check.result);
        assert_eq!(result["integrity"], json!("unverified"), "{body}");
        assert_eq!(result["installAllowed"], json!(false), "{body}");
    }
}

#[test]
fn manifest_with_non_https_download_url_has_no_artifact() {
    let urls = [
        json!("http://example.com/x.dmg"),
        json!("ftp://example.com/x.dmg"),
        json!("javascript:alert(1)"),
        json!(5),
    ];
    for url in urls {
        let body = manifest_with("0.4.0", &json!({ "url": url, "signature": SIG }));
        assert!(check_of("0.3.0", &body).artifact.is_none(), "url {url}");
    }
}

#[test]
fn manifest_reports_v_prefixed_version_notes_and_pub_date() {
    let body = manifest_with("v0.4.0", &json!({ "url": DL, "signature": SIG }));
    let parsed = parse(&body);
    assert_eq!(parsed.release_url, RELEASES_PAGE_URL);
    let result = j(&evaluate_update(&sv("0.3.0"), parsed, TARGET).result);
    assert_eq!(result["latestVersion"], json!("0.4.0"));
    assert_eq!(result["source"], json!("manifest"));
    assert_eq!(result["releaseUrl"], json!(RELEASES_PAGE_URL));
    assert_eq!(result["notes"], json!("Bug fixes"));
    assert_eq!(result["publishedAt"], json!("2026-12-20T00:00:00Z"));
}

#[test]
fn github_release_is_parsed_and_always_unverified() {
    let body = github_release("v0.4.0", &mac_assets());
    let check = check_of("0.3.0", &body);
    let result = j(&check.result);
    assert_eq!(result["source"], json!("githubRelease"));
    assert_eq!(result["latestVersion"], json!("0.4.0"));
    assert_eq!(result["releaseUrl"], json!(TAG_PAGE));
    assert_eq!(result["integrity"], json!("unverified"));
    assert_eq!(result["installAllowed"], json!(false));
    assert_eq!(result["notes"], json!("Release body"));
    assert_eq!(result["publishedAt"], json!("2026-12-20T00:00:00Z"));
}

#[test]
fn github_release_selects_first_matching_asset_and_skips_invalid_assets() {
    let third = "https://github.com/machaniconico/flat-stream/releases/download/v0.4.0/third_aarch64.dmg";
    let assets = json!([
        { "name": "first_aarch64.dmg", "browser_download_url": "http://github.com/x/first_aarch64.dmg" },
        { "name": "second_x64.dmg", "browser_download_url": "https://github.com/x/second_x64.dmg" },
        { "name": "third_aarch64.dmg", "browser_download_url": third },
        { "name": "fourth_arm64.dmg", "browser_download_url": "https://github.com/x/fourth_arm64.dmg" }
    ]);
    let parsed = parse(&github_release("v0.4.0", &assets));
    let artifact = parsed.artifact.as_ref().expect("third asset is selected");
    assert_eq!(artifact.download_url, third);
    assert_eq!(artifact.sha256, None);
    assert_eq!(artifact.signature, None);
}

#[test]
fn github_release_invalid_or_missing_html_url_falls_back_to_releases_page() {
    for html_url in [
        Some("https://evil.example/releases"),
        Some("javascript:alert(1)"),
        None,
    ] {
        let mut body = github_release("v0.4.0", &mac_assets());
        let object = body.as_object_mut().expect("object");
        match html_url {
            Some(url) => {
                object.insert("html_url".into(), json!(url));
            }
            None => {
                object.remove("html_url");
            }
        }
        let result = j(&check_of("0.3.0", &body).result);
        assert_eq!(result["releaseUrl"], json!(RELEASES_PAGE_URL), "{html_url:?}");
    }
}

#[test]
fn github_draft_release_is_rejected() {
    let mut body = github_release("v0.4.0", &mac_assets());
    body["draft"] = json!(true);
    assert_eq!(err_of(parse_update_response(&body, TARGET)), ERR_RESPONSE_INVALID);
}

#[test]
fn response_with_both_version_and_tag_name_is_rejected() {
    let body = json!({ "version": "0.4.0", "tag_name": "v0.4.0" });
    assert_eq!(err_of(parse_update_response(&body, TARGET)), ERR_RESPONSE_INVALID);
}

#[test]
fn response_without_version_fields_is_rejected() {
    for body in [json!({}), json!({ "name": "x" })] {
        assert_eq!(
            err_of(parse_update_response(&body, TARGET)),
            ERR_RESPONSE_INVALID,
            "{body}"
        );
    }
}

#[test]
fn response_with_invalid_semver_is_rejected() {
    for body in [
        json!({ "version": "latest" }),
        json!({ "version": "1.2" }),
        json!({ "version": 5 }),
        json!({ "tag_name": "release-1" }),
    ] {
        assert_eq!(
            err_of(parse_update_response(&body, TARGET)),
            ERR_RESPONSE_INVALID,
            "{body}"
        );
    }
}

#[test]
fn notes_are_control_stripped_redacted_and_truncated() {
    let notes_of = |notes: Value| -> Option<String> {
        let mut body = bare_manifest();
        body["notes"] = notes;
        parse(&body).notes
    };

    // (a) 制御文字と双方向制御を除去し、\n と \t は保持する
    assert_eq!(
        notes_of(json!("a\rb\u{1b}c\u{202e}d\ne\tf")).as_deref(),
        Some("abcd\ne\tf")
    );

    // (b) 秘密らしき文字列は伏せ字になり、元のトークンは残らない
    let token = format!("ghp_{}", "A1b2C3d4E5".repeat(3));
    assert_eq!(token.len(), 34);
    let redacted = notes_of(json!(format!("token {token} end"))).expect("notes");
    assert!(redacted.contains("[REDACTED]"), "{redacted}");
    assert!(!redacted.contains(&token), "{redacted}");
    assert!(!redacted.contains("A1b2C3d4E5"), "{redacted}");

    // (c) 9000 文字は 8000 文字 + 「…」の 8001 文字
    let truncated = notes_of(json!("x".repeat(9000))).expect("notes");
    assert_eq!(truncated.chars().count(), 8001);
    assert!(truncated.ends_with('…'));
    assert!(truncated.starts_with(&"x".repeat(8000)));

    // (d) 空白のみは None。文字列でなければ None
    assert_eq!(notes_of(json!("   \n\t  ")), None);
    assert_eq!(notes_of(json!(5)), None);
    assert_eq!(notes_of(Value::Null), None);
}

#[test]
fn published_at_is_dropped_when_not_timestamp_like() {
    let published_of = |value: Value| -> Option<String> {
        let mut body = bare_manifest();
        body["pub_date"] = value;
        parse(&body).published_at
    };
    assert_eq!(
        published_of(json!("2026-12-20T00:00:00Z")).as_deref(),
        Some("2026-12-20T00:00:00Z")
    );
    assert_eq!(published_of(json!("1".repeat(40))), Some("1".repeat(40)));
    assert_eq!(published_of(json!("<script>")), None);
    assert_eq!(published_of(json!("1".repeat(41))), None);
    assert_eq!(published_of(json!(20261220)), None);
}

#[test]
fn target_key_maps_os_and_arch_to_platform_keys() {
    assert_eq!(target_key("macos", "aarch64").as_deref(), Some("darwin-aarch64"));
    assert_eq!(target_key("windows", "x86_64").as_deref(), Some("windows-x86_64"));
    assert_eq!(target_key("linux", "x86").as_deref(), Some("linux-i686"));
    assert_eq!(target_key("freebsd", "x86_64"), None);
}

// ===========================================================================
// D. 判定
// ===========================================================================

#[test]
fn newer_stable_version_is_update_available() {
    for latest in ["0.3.1", "0.10.0"] {
        let body = manifest_with(latest, &json!({ "url": DL, "signature": SIG }));
        let result = j(&check_of("0.3.0", &body).result);
        assert_eq!(result["status"], json!("updateAvailable"), "{latest}");
        assert_eq!(result["latestVersion"], json!(latest));
    }
}

#[test]
fn equal_or_older_latest_is_up_to_date() {
    for latest in ["0.3.0", "0.2.9", "0.3.0+build"] {
        let body = manifest_with(latest, &json!({ "url": DL, "signature": SIG }));
        let result = j(&check_of("0.3.0", &body).result);
        assert_eq!(result["status"], json!("upToDate"), "{latest}");
        assert_eq!(result["installAllowed"], json!(false), "{latest}");
    }
}

#[test]
fn prerelease_is_offered_only_to_prerelease_current() {
    let signed = |version: &str| manifest_with(version, &json!({ "url": DL, "signature": SIG }));

    let result = j(&check_of("0.3.0", &signed("0.4.0-rc.1")).result);
    assert_eq!(result["status"], json!("upToDate"));
    assert_eq!(result["prerelease"], json!(true));

    let result = j(&check_of("0.4.0-rc.1", &signed("0.4.0-rc.2")).result);
    assert_eq!(result["status"], json!("updateAvailable"));
    assert_eq!(result["prerelease"], json!(true));

    // GitHub の prerelease: true は、版が安定版の形でも安定版の利用者へは出さない
    let mut github = github_release("v0.4.0", &mac_assets());
    github["prerelease"] = json!(true);
    let result = j(&check_of("0.3.0", &github).result);
    assert_eq!(result["status"], json!("upToDate"));
    assert_eq!(result["prerelease"], json!(true));
}

#[test]
fn install_allowed_requires_update_available_and_verified() {
    let verified_newer = manifest_with("0.4.0", &json!({ "url": DL, "signature": SIG }));
    let unverified_newer = bare_manifest();
    let verified_same = manifest_with("0.3.0", &json!({ "url": DL, "signature": SIG }));
    let unverified_same = manifest_with("0.3.0", &json!({ "url": DL }));

    let cases = [
        (&verified_newer, "updateAvailable", "verified", true),
        (&unverified_newer, "updateAvailable", "unverified", false),
        (&verified_same, "upToDate", "verified", false),
        (&unverified_same, "upToDate", "unverified", false),
    ];
    for (body, status, integrity, allowed) in cases {
        let result = j(&check_of("0.3.0", body).result);
        assert_eq!(result["status"], json!(status));
        assert_eq!(result["integrity"], json!(integrity));
        assert_eq!(result["installAllowed"], json!(allowed), "{status}/{integrity}");
    }
}

// ===========================================================================
// E. HTTP(ループバック実サーバー)
// ===========================================================================

#[test]
fn check_fetches_manifest_over_loopback_and_returns_result() {
    let srv = Srv::json(&verified_manifest());
    let engine = StudioEngine::new();
    let result = j(&ok_of(check(&engine, &srv.url("/latest.json"))));
    assert_eq!(result["status"], json!("updateAvailable"));
    assert_eq!(result["integrity"], json!("verified"));
    assert_eq!(result["currentVersion"], json!("0.3.0"));
    assert_eq!(result["latestVersion"], json!("0.4.0"));
    assert_eq!(result["target"], json!(TARGET));
    assert_eq!(result["source"], json!("manifest"));
}

#[test]
fn check_fetches_github_release_json_over_loopback() {
    let srv = Srv::json(&github_release("v0.4.0", &mac_assets()));
    let engine = StudioEngine::new();
    let result = j(&ok_of(check(&engine, &srv.url("/repos/x/releases/latest"))));
    assert_eq!(result["source"], json!("githubRelease"));
    assert_eq!(result["integrity"], json!("unverified"));
    assert_eq!(result["status"], json!("updateAvailable"));
    assert_eq!(result["installAllowed"], json!(false));
}

#[test]
fn check_sends_get_with_fixed_headers_and_no_credentials() {
    let srv = Srv::json(&verified_manifest());
    let engine = StudioEngine::new();
    ok_of(check(&engine, &srv.url("/latest.json?channel=stable")));

    let requests = srv.requests();
    assert_eq!(requests.len(), 1);
    let request = requests.first().expect("one request");
    let mut lines = request.split("\r\n");
    let request_line = lines.next().expect("request line");
    assert!(
        request_line.starts_with("GET /latest.json?channel=stable "),
        "{request_line:?}"
    );

    let headers: Vec<(String, String)> = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(header("user-agent"), Some(USER_AGENT));
    assert_eq!(header("user-agent"), Some("flat-stream-updater"));
    assert_eq!(header("accept"), Some("application/json"));
    assert_eq!(header("authorization"), None);
    assert_eq!(header("cookie"), None);
}

#[test]
fn check_does_not_follow_redirects() {
    let target = Srv::json(&verified_manifest());
    let redirect = Srv::one(
        Resp::status(302, "Found").header("Location", target.url("/x")),
    );
    let engine = StudioEngine::new();
    let error = err_of(check(&engine, &redirect.url("/latest.json")));
    assert_eq!(error, "UPDATE_HTTP: Update server returned HTTP 302");
    assert_eq!(redirect.conn_count(), 1);
    assert_eq!(target.conn_count(), 0, "redirect target must never be contacted");
}

#[test]
fn check_reports_http_errors_without_leaking_endpoint() {
    let cases = [
        (404, "Not Found", err_http(404)),
        (500, "Internal Server Error", err_http(500)),
        (304, "Not Modified", err_http(304)),
    ];
    for (code, reason, expected) in cases {
        let srv = Srv::one(Resp::status(code, reason));
        let engine = StudioEngine::new();
        let error = err_of(check(&engine, &srv.url("/latest.json?token=SECRET_TOKEN_123")));
        assert_eq!(error, expected, "HTTP {code}");
        assert!(!error.contains("SECRET_TOKEN_123"), "{error}");
        assert!(!error.contains("127.0.0.1"), "{error}");
        assert!(!error.contains(&srv.port.to_string()), "{error}");
    }
}

#[test]
fn check_reports_network_errors_without_leaking_endpoint() {
    let port = closed_port();
    let engine = StudioEngine::new();
    let error = err_of(check(
        &engine,
        &format!("http://127.0.0.1:{port}/latest.json?token=SECRET_TOKEN_123"),
    ));
    assert_eq!(error, ERR_NETWORK);
    assert!(!error.contains("SECRET_TOKEN_123"));
    assert!(!error.contains("127.0.0.1"));
}

#[test]
fn check_rejects_invalid_json_non_object_and_oversized_bodies() {
    assert_eq!(MAX_RESPONSE_BYTES, 1_048_576);
    let bodies: [Vec<u8>; 4] = [
        b"not json".to_vec(),
        b"[]".to_vec(),
        b"\"x\"".to_vec(),
        // MAX_RESPONSE_BYTES + 1
        vec![b'a'; 1_048_577],
    ];
    for body in bodies {
        let len = body.len();
        let srv = Srv::one(Resp::raw(body));
        let engine = StudioEngine::new();
        let error = err_of(check(&engine, &srv.url("/latest.json")));
        assert_eq!(error, ERR_RESPONSE_INVALID, "body of {len} bytes");
    }
}

#[test]
fn check_rejects_invalid_endpoint_before_any_network_io() {
    let srv = Srv::json(&verified_manifest());
    let engine = StudioEngine::new();
    for endpoint in [
        format!("http://127.0.0.1:{}/x#frag", srv.port),
        format!("http://user@127.0.0.1:{}/", srv.port),
    ] {
        assert_eq!(err_of(check(&engine, &endpoint)), ERR_ENDPOINT_INVALID, "{endpoint}");
    }
    assert_eq!(srv.conn_count(), 0);
}

#[test]
fn check_rejects_invalid_current_version_before_network_io() {
    let srv = Srv::json(&verified_manifest());
    let engine = StudioEngine::new();
    let error = err_of(engine.check_for_updates_with(&srv.url("/latest.json"), "dev", TARGET));
    assert_eq!(error, ERR_VERSION_INVALID);
    assert_eq!(srv.conn_count(), 0);
}

#[test]
fn failed_check_clears_cached_result() {
    let good = Srv::json(&verified_manifest());
    let missing = Srv::one(Resp::status(404, "Not Found"));
    let engine = StudioEngine::new();

    ok_of(check(&engine, &good.url("/latest.json")));
    assert_eq!(plan_json(&engine, "0.4.0")["version"], json!("0.4.0"));

    assert_eq!(err_of(check(&engine, &missing.url("/latest.json"))), err_http(404));
    assert_eq!(
        err_of(engine.prepare_update_install("0.4.0")),
        ERR_NOT_CHECKED
    );
}

#[test]
fn check_result_serializes_exact_camel_case_keys() {
    let expected = sorted(&[
        "status",
        "currentVersion",
        "latestVersion",
        "source",
        "integrity",
        "installAllowed",
        "notes",
        "publishedAt",
        "releaseUrl",
        "target",
        "prerelease",
    ]);

    let srv = Srv::json(&verified_manifest());
    let engine = StudioEngine::new();
    let result = j(&ok_of(check(&engine, &srv.url("/latest.json"))));
    assert_eq!(keys(&result), expected);
    assert_eq!(result["status"], json!("updateAvailable"));
    assert_eq!(result["integrity"], json!("verified"));
    assert_eq!(result["source"], json!("manifest"));

    // notes と publishedAt は欠落しても null として出力する(キーを省かない)
    let sparse = Srv::json(&json!({
        "version": "0.3.0",
        "platforms": { "darwin-aarch64": { "url": DL } }
    }));
    let result = j(&ok_of(check(&engine, &sparse.url("/latest.json"))));
    assert_eq!(keys(&result), expected);
    assert_eq!(result["notes"], Value::Null);
    assert_eq!(result["publishedAt"], Value::Null);
    assert_eq!(result["status"], json!("upToDate"));
    assert_eq!(result["integrity"], json!("unverified"));

    let github = Srv::json(&github_release("v0.4.0", &mac_assets()));
    let result = j(&ok_of(check(&engine, &github.url("/latest.json"))));
    assert_eq!(keys(&result), expected);
    assert_eq!(result["source"], json!("githubRelease"));
}

#[test]
fn check_result_json_never_contains_endpoint_or_secrets() {
    let srv = Srv::json(&verified_manifest());
    let engine = StudioEngine::new();
    let result = ok_of(check(&engine, &srv.url("/latest.json?token=SECRET_TOKEN_123")));
    let text = serde_json::to_string(&result).expect("serializes");
    for forbidden in ["SECRET_TOKEN_123", "127.0.0.1", "token=", "downloadUrl"] {
        assert!(!text.contains(forbidden), "{forbidden} leaked into {text}");
    }
}

// ===========================================================================
// F. インストールゲートとオンエアロック
// ===========================================================================

#[test]
fn prepare_returns_plan_for_verified_update_when_idle() {
    let (engine, _srv) = checked_engine(Arc::new(StudioEngine::new()));
    for version in ["0.4.0", "v0.4.0"] {
        let plan = plan_json(&engine, version);
        assert_eq!(plan["version"], json!("0.4.0"), "{version}");
        assert_eq!(plan["target"], json!(TARGET));
        assert_eq!(plan["downloadUrl"], json!(DL));
        assert_eq!(plan["sha256"], json!(sha_lower()));
        assert_eq!(plan["signature"], json!(SIG));
        assert_eq!(plan["integrity"], json!("verified"));
    }
}

#[test]
fn install_plan_serializes_exact_camel_case_keys() {
    let expected = sorted(&[
        "version",
        "target",
        "downloadUrl",
        "sha256",
        "signature",
        "integrity",
    ]);
    let engine = StudioEngine::new();

    let signature_only = Srv::json(&manifest_with(
        "0.4.0",
        &json!({ "url": DL, "signature": SIG }),
    ));
    ok_of(check(&engine, &signature_only.url("/latest.json")));
    let plan = plan_json(&engine, "0.4.0");
    assert_eq!(keys(&plan), expected);
    assert_eq!(plan["sha256"], Value::Null);
    assert_eq!(plan["signature"], json!(SIG));

    let sha_only = Srv::json(&manifest_with(
        "0.4.0",
        &json!({ "url": DL, "sha256": sha_lower() }),
    ));
    ok_of(check(&engine, &sha_only.url("/latest.json")));
    let plan = plan_json(&engine, "0.4.0");
    assert_eq!(keys(&plan), expected);
    assert_eq!(plan["sha256"], json!(sha_lower()));
    assert_eq!(plan["signature"], Value::Null);
}

#[test]
fn prepare_requires_prior_successful_check() {
    let engine = StudioEngine::new();
    assert_eq!(
        err_of(engine.prepare_update_install("0.4.0")),
        ERR_NOT_CHECKED
    );
}

#[test]
fn prepare_rejects_version_mismatch_and_invalid_version() {
    let (engine, _srv) = checked_engine(Arc::new(StudioEngine::new()));
    for version in ["0.4.1", "latest", ""] {
        assert_eq!(
            err_of(engine.prepare_update_install(version)),
            ERR_VERSION_MISMATCH,
            "{version:?}"
        );
    }
}

#[test]
fn prepare_rejects_when_up_to_date() {
    let srv = Srv::json(&manifest_with(
        "0.3.0",
        &json!({ "url": DL, "signature": SIG }),
    ));
    let engine = StudioEngine::new();
    ok_of(check(&engine, &srv.url("/latest.json")));
    assert_eq!(
        err_of(engine.prepare_update_install("0.3.0")),
        ERR_NOT_AVAILABLE
    );
}

#[test]
fn prepare_refuses_unverified_github_release() {
    let srv = Srv::json(&github_release("v0.4.0", &mac_assets()));
    let engine = StudioEngine::new();
    let result = j(&ok_of(check(&engine, &srv.url("/latest.json"))));
    assert_eq!(result["status"], json!("updateAvailable"));
    assert_eq!(
        err_of(engine.prepare_update_install("0.4.0")),
        ERR_UNVERIFIED
    );
}

#[test]
fn prepare_refuses_manifest_without_integrity_material() {
    let bodies = [
        bare_manifest(),
        manifest_with("0.4.0", &json!({ "url": DL, "signature": "***", "sha256": "xyz" })),
        manifest_with("0.4.0", &json!({ "url": DL, "signature": "", "sha256": "a".repeat(63) })),
    ];
    for body in bodies {
        let srv = Srv::json(&body);
        let engine = StudioEngine::new();
        ok_of(check(&engine, &srv.url("/latest.json")));
        assert_eq!(
            err_of(engine.prepare_update_install("0.4.0")),
            ERR_UNVERIFIED,
            "{body}"
        );
    }
}

#[test]
fn install_gate_blocks_each_on_air_source() {
    let cached = verified_check();
    let blocked = [
        OnAirSnapshot { recording: true, ..OnAirSnapshot::default() },
        OnAirSnapshot { streaming: true, ..OnAirSnapshot::default() },
        OnAirSnapshot { multistream: true, ..OnAirSnapshot::default() },
        OnAirSnapshot { replay: true, ..OnAirSnapshot::default() },
        OnAirSnapshot { virtual_camera: true, ..OnAirSnapshot::default() },
    ];
    for snapshot in blocked {
        assert!(snapshot.is_on_air(), "{snapshot:?}");
        assert_eq!(
            err_of(install_gate(snapshot, Some(&cached), "0.4.0")),
            ERR_ON_AIR,
            "{snapshot:?}"
        );
    }
    let idle = OnAirSnapshot::default();
    assert!(!idle.is_on_air());
    let plan = j(&ok_of(install_gate(idle, Some(&cached), "0.4.0")));
    assert_eq!(plan["version"], json!("0.4.0"));
    assert_eq!(plan["integrity"], json!("verified"));
}

#[test]
fn install_gate_reports_on_air_before_any_other_refusal() {
    let on_air = OnAirSnapshot { recording: true, ..OnAirSnapshot::default() };
    let verified = verified_check();
    let unverified = check_of("0.3.0", &bare_manifest());

    // キャッシュなし
    assert_eq!(err_of(install_gate(on_air, None, "0.4.0")), ERR_ON_AIR);
    // 版の不一致・不正
    assert_eq!(err_of(install_gate(on_air, Some(&verified), "0.9.9")), ERR_ON_AIR);
    assert_eq!(err_of(install_gate(on_air, Some(&verified), "latest")), ERR_ON_AIR);
    // 未検証
    assert_eq!(err_of(install_gate(on_air, Some(&unverified), "0.4.0")), ERR_ON_AIR);
}

#[test]
fn install_gate_evaluates_remaining_refusals_in_spec_order() {
    let idle = OnAirSnapshot::default();
    let verified = verified_check();
    let unverified = check_of("0.3.0", &bare_manifest());
    let up_to_date_unverified = check_of("0.3.0", &manifest_with("0.3.0", &json!({ "url": DL })));

    // 2: キャッシュなしは版が不正でも NOT_CHECKED
    assert_eq!(err_of(install_gate(idle, None, "latest")), ERR_NOT_CHECKED);
    // 3: 版の不一致は NOT_AVAILABLE / UNVERIFIED より先
    assert_eq!(
        err_of(install_gate(idle, Some(&up_to_date_unverified), "0.9.9")),
        ERR_VERSION_MISMATCH
    );
    assert_eq!(err_of(install_gate(idle, Some(&verified), "x")), ERR_VERSION_MISMATCH);
    // 4: 最新でなければ UNVERIFIED より先に NOT_AVAILABLE
    assert_eq!(
        err_of(install_gate(idle, Some(&up_to_date_unverified), "0.3.0")),
        ERR_NOT_AVAILABLE
    );
    // 5: 未検証
    assert_eq!(
        err_of(install_gate(idle, Some(&unverified), "0.4.0")),
        ERR_UNVERIFIED
    );
}

#[test]
fn prepare_is_blocked_while_single_stream_is_live_on_real_engine() {
    let (engine, _srv) = checked_engine(stream_engine());
    let spawn = spawner();
    engine
        .start_streaming_with(Some("rtmp://127.0.0.1/live/single".into()), &*spawn)
        .expect("single stream starts");

    assert!(engine.is_on_air());
    let snapshot = engine.on_air_snapshot();
    assert!(snapshot.streaming);
    assert!(!snapshot.multistream);
    assert_eq!(
        err_of(engine.prepare_update_install("0.4.0")),
        ERR_ON_AIR
    );
    stop_streams(&engine);
}

#[test]
fn prepare_is_blocked_while_multistream_is_live_on_real_engine() {
    let (engine, _srv) = checked_engine(stream_engine());
    let spawn = spawner();
    let targets = vec![
        stream_request(1, StreamOrientation::Landscape),
        stream_request(2, StreamOrientation::Portrait),
    ];
    engine
        .start_multi_stream_with(targets, &*spawn)
        .expect("multi stream starts");

    assert!(engine.is_on_air());
    let snapshot = engine.on_air_snapshot();
    assert!(snapshot.multistream);
    assert!(!snapshot.streaming);
    assert_eq!(
        err_of(engine.prepare_update_install("0.4.0")),
        ERR_ON_AIR
    );
    stop_streams(&engine);
}

#[test]
fn prepare_is_blocked_while_replay_buffer_is_active_and_check_still_works() {
    let (engine, srv) = checked_engine(Arc::new(StudioEngine::new()));
    let _ = engine.start_replay_buffer();

    assert!(engine.on_air_snapshot().replay, "replay buffer must count as on air");
    assert!(engine.is_on_air());
    assert_eq!(
        err_of(engine.prepare_update_install("0.4.0")),
        ERR_ON_AIR
    );
    // 更新チェックはオンエア中も許可される
    let result = j(&ok_of(check(&engine, &srv.url("/latest.json"))));
    assert_eq!(result["status"], json!("updateAvailable"));

    let _ = engine.stop_replay_buffer();
    wait_for("replay buffer stops", || !engine.is_on_air());
}

#[test]
fn prepare_succeeds_again_after_all_outputs_stop() {
    let (engine, _srv) = checked_engine(stream_engine());
    let spawn = spawner();

    // 単一配信
    engine
        .start_streaming_with(Some("rtmp://127.0.0.1/live/single".into()), &*spawn)
        .expect("single stream starts");
    assert_eq!(err_of(engine.prepare_update_install("0.4.0")), ERR_ON_AIR);
    stop_streams(&engine);
    assert!(!engine.is_on_air());
    assert_eq!(plan_json(&engine, "0.4.0")["version"], json!("0.4.0"));

    // マルチ配信
    let targets = vec![
        stream_request(1, StreamOrientation::Landscape),
        stream_request(2, StreamOrientation::Portrait),
    ];
    engine
        .start_multi_stream_with(targets, &*spawn)
        .expect("multi stream starts");
    assert_eq!(err_of(engine.prepare_update_install("0.4.0")), ERR_ON_AIR);
    stop_streams(&engine);
    assert!(!engine.is_on_air());
    assert_eq!(plan_json(&engine, "0.4.0")["version"], json!("0.4.0"));

    // リプレイバッファ
    let _ = engine.start_replay_buffer();
    assert_eq!(err_of(engine.prepare_update_install("0.4.0")), ERR_ON_AIR);
    let _ = engine.stop_replay_buffer();
    wait_for("replay buffer stops", || !engine.is_on_air());
    assert_eq!(plan_json(&engine, "0.4.0")["integrity"], json!("verified"));
}

#[test]
fn prepare_never_performs_network_io() {
    let (engine, srv) = checked_engine(stream_engine());
    let after_check = srv.conn_count();
    assert_eq!(after_check, 1);

    // 成功
    ok_of(engine.prepare_update_install("0.4.0"));
    assert_eq!(srv.conn_count(), after_check);

    // 失敗(版の不一致・不正)
    for version in ["0.4.1", "latest", ""] {
        err_of(engine.prepare_update_install(version));
    }
    assert_eq!(srv.conn_count(), after_check);

    // 失敗(オンエア)
    let spawn = spawner();
    engine
        .start_streaming_with(Some("rtmp://127.0.0.1/live/single".into()), &*spawn)
        .expect("single stream starts");
    assert_eq!(err_of(engine.prepare_update_install("0.4.0")), ERR_ON_AIR);
    stop_streams(&engine);
    assert_eq!(srv.conn_count(), after_check);
    assert_eq!(srv.requests().len(), after_check);
}

// ===========================================================================
// G. リリースページとエラー定数
// ===========================================================================

#[test]
fn open_command_uses_fixed_program_and_single_url_argument() {
    let url = RELEASES_PAGE_URL;
    assert_eq!(
        ok_of(open_command("macos", url)),
        ("open".to_string(), vec![url.to_string()])
    );
    assert_eq!(
        ok_of(open_command("linux", url)),
        ("xdg-open".to_string(), vec![url.to_string()])
    );
    assert_eq!(
        ok_of(open_command("windows", url)),
        (
            "rundll32".to_string(),
            vec!["url.dll,FileProtocolHandler".to_string(), url.to_string()]
        )
    );
}

#[test]
fn open_command_rejects_unknown_os_and_invalid_urls() {
    let with_query = format!("{RELEASES_PAGE_URL}?x=1&calc");
    let cases = [
        ("freebsd", RELEASES_PAGE_URL),
        ("macos", "https://evil.example/"),
        ("windows", with_query.as_str()),
    ];
    for (os, url) in cases {
        assert_eq!(err_of(open_command(os, url)), ERR_OPEN_FAILED, "{os} {url}");
    }
}

#[test]
fn engine_release_page_defaults_to_constant_and_follows_cached_check() {
    let engine = StudioEngine::new();
    assert_eq!(engine.update_release_page_url(), RELEASES_PAGE_URL);

    let github = Srv::json(&github_release("v0.4.0", &mac_assets()));
    ok_of(check(&engine, &github.url("/latest.json")));
    assert_eq!(engine.update_release_page_url(), TAG_PAGE);

    let missing = Srv::one(Resp::status(404, "Not Found"));
    assert_eq!(err_of(check(&engine, &missing.url("/latest.json"))), err_http(404));
    assert_eq!(engine.update_release_page_url(), RELEASES_PAGE_URL);
}

#[test]
fn error_constants_match_spec_strings() {
    let table = [
        (ERR_ENDPOINT_INVALID, "UPDATE_ENDPOINT_INVALID: Update endpoint URL is not allowed"),
        (ERR_NETWORK, "UPDATE_NETWORK: Update server could not be reached"),
        (
            ERR_RESPONSE_INVALID,
            "UPDATE_RESPONSE_INVALID: Update server response is not a valid update manifest",
        ),
        (ERR_VERSION_INVALID, "UPDATE_VERSION_INVALID: Current version is not valid SemVer"),
        (
            ERR_ON_AIR,
            "UPDATE_ON_AIR: Stop recording, streaming, replay and virtual camera before installing an update",
        ),
        (ERR_NOT_CHECKED, "UPDATE_NOT_CHECKED: Check for updates before installing"),
        (
            ERR_VERSION_MISMATCH,
            "UPDATE_VERSION_MISMATCH: Requested version does not match the latest checked version",
        ),
        (ERR_NOT_AVAILABLE, "UPDATE_NOT_AVAILABLE: No newer version is available"),
        (
            ERR_UNVERIFIED,
            "UPDATE_UNVERIFIED: Update has no verifiable signature or checksum; install it from the release page",
        ),
        (ERR_OPEN_FAILED, "UPDATE_OPEN_FAILED: Could not open the release page"),
    ];
    for (actual, expected) in table {
        assert_eq!(actual, expected);
        assert!(actual.starts_with("UPDATE_"), "{actual}");
    }
    let http = err_http(503);
    assert_eq!(http, "UPDATE_HTTP: Update server returned HTTP 503");
    assert!(http.starts_with("UPDATE_"));

    // 付随する公開定数
    assert_eq!(
        DEFAULT_UPDATE_ENDPOINT,
        "https://api.github.com/repos/machaniconico/flat-stream/releases/latest"
    );
    assert_eq!(
        RELEASES_PAGE_URL,
        "https://github.com/machaniconico/flat-stream/releases"
    );
    assert_eq!(UPDATE_ENDPOINT_ENV, "FLAT_STREAM_UPDATE_ENDPOINT");
    assert_eq!(USER_AGENT, "flat-stream-updater");
}
