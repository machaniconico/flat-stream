//! OBS WebSocket サーバー (`flat_studio::obs_ws`) の独立受け入れテスト。
//!
//! SPEC §2 の A〜F 群を網羅する。クライアントは std・base64・serde_json だけで書き、
//! 実装の内部に依存しない。録画系 (※) は ffmpeg が PATH にあることが前提で `cfg(unix)`。

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
#[cfg(unix)]
use flat_core::OutputConfig;
use flat_core::Slide;
use flat_studio::engine::StudioEngine;
use flat_studio::obs_ws::{
    auth_response, ObsWsConfig, ObsWsManager, ObsWsStatus, MAX_CONNECTIONS, MAX_MESSAGE_BYTES,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MASK: [u8; 4] = [0x12, 0x34, 0x56, 0x78];
const IDLE_TIMECODE: &str = "00:00:00.000";

// ---------------------------------------------------------------- サーバー側ハーネス

struct Srv {
    mgr: ObsWsManager,
    engine: Arc<StudioEngine>,
    port: u16,
}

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

fn start_for(engine: Arc<StudioEngine>, cfg: ObsWsConfig) -> Srv {
    let mgr = ObsWsManager::default();
    let status = mgr.start(Arc::clone(&engine), cfg).unwrap();
    assert!(status.running);
    let port = status.port.expect("起動後は port が入る");
    assert_ne!(port, 0);
    Srv { mgr, engine, port }
}

fn srv_cfg(password: Option<&str>, tweak: impl FnOnce(&mut ObsWsConfig)) -> Srv {
    let mut cfg = ObsWsConfig::ephemeral(password.map(String::from));
    tweak(&mut cfg);
    start_for(scene_engine(), cfg)
}

fn srv(password: Option<&str>) -> Srv {
    srv_cfg(password, |_| {})
}

fn err_of<T>(result: Result<T, String>) -> String {
    match result {
        Err(e) => e,
        Ok(_) => panic!("Err のはずが Ok だった"),
    }
}

fn wait_status(
    mgr: &ObsWsManager,
    what: &str,
    cond: impl Fn(&ObsWsStatus) -> bool,
) -> ObsWsStatus {
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        let status = mgr.status();
        if cond(&status) {
            return status;
        }
        assert!(Instant::now() < end, "状態が 2 秒以内に収束しなかった: {what}");
        sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------- HTTP 側ハーネス

struct Head {
    status: u16,
    raw: String,
}

impl Head {
    fn header(&self, name: &str) -> Option<String> {
        self.raw.lines().skip(1).find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    }
}

#[derive(Clone)]
struct Req {
    origins: Vec<String>,
    host: Option<String>,
    protocol: Option<String>,
    key: Option<String>,
    version: Option<String>,
    upgrade: bool,
}

impl Req {
    fn new(port: u16) -> Self {
        Req {
            origins: Vec::new(),
            host: Some(format!("127.0.0.1:{port}")),
            protocol: None,
            key: Some(KEY.into()),
            version: Some("13".into()),
            upgrade: true,
        }
    }
    fn origin(mut self, value: &str) -> Self {
        self.origins.push(value.into());
        self
    }
    fn host(mut self, value: Option<&str>) -> Self {
        self.host = value.map(String::from);
        self
    }
    fn protocol(mut self, value: &str) -> Self {
        self.protocol = Some(value.into());
        self
    }
    fn key(mut self, value: Option<&str>) -> Self {
        self.key = value.map(String::from);
        self
    }
    fn version(mut self, value: &str) -> Self {
        self.version = Some(value.into());
        self
    }
    fn plain(mut self) -> Self {
        self.upgrade = false;
        self
    }
    fn render(&self) -> String {
        let mut out = String::from("GET /obs HTTP/1.1\r\n");
        if let Some(host) = &self.host {
            out.push_str(&format!("Host: {host}\r\n"));
        }
        if self.upgrade {
            out.push_str("Upgrade: websocket\r\nConnection: Upgrade\r\n");
        }
        for origin in &self.origins {
            out.push_str(&format!("Origin: {origin}\r\n"));
        }
        if let Some(key) = &self.key {
            out.push_str(&format!("Sec-WebSocket-Key: {key}\r\n"));
        }
        if let Some(version) = &self.version {
            out.push_str(&format!("Sec-WebSocket-Version: {version}\r\n"));
        }
        if let Some(protocol) = &self.protocol {
            out.push_str(&format!("Sec-WebSocket-Protocol: {protocol}\r\n"));
        }
        out.push_str("\r\n");
        out
    }
}

fn tcp(port: u16) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(READ_TIMEOUT)).unwrap();
    stream.set_nodelay(true).unwrap();
    stream
}

fn parse_head(bytes: &[u8]) -> Head {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let raw = text.split("\r\n\r\n").next().unwrap_or("").to_string();
    let status = raw
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    Head { status, raw }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// ヘッド(空行まで)を読み、残りのバイトを返す。EOF・エラーでは status 0 のヘッドを返す。
fn read_head(stream: &mut TcpStream) -> (Head, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            let rest = buf.split_off(pos + 4);
            return (parse_head(&buf), rest);
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return (parse_head(&buf), Vec::new()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

/// 相手が閉じるまで読み切る。タイムアウトは「閉じられなかった」として失敗にする。
fn read_to_eof(stream: &mut TcpStream) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return out,
            Ok(n) => out.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                panic!("接続が閉じられずにタイムアウトした")
            }
            Err(_) => return out,
        }
    }
}

/// アップグレード要求を送り、サーバーが閉じるまでの応答全体を返す(拒否系の検証用)。
fn rejected(port: u16, req: &Req) -> (Head, Vec<u8>) {
    let mut stream = tcp(port);
    stream.write_all(req.render().as_bytes()).unwrap();
    let bytes = read_to_eof(&mut stream);
    (parse_head(&bytes), bytes)
}

fn assert_no_upgrade(head: &Head, bytes: &[u8]) {
    assert!(
        head.header("sec-websocket-accept").is_none(),
        "拒否応答に Sec-WebSocket-Accept が付いている"
    );
    assert!(
        find(bytes, b"obsWebSocketVersion").is_none(),
        "拒否したのに Hello が届いた"
    );
}

// ---------------------------------------------------------------- WebSocket クライアント

fn build_frame(first: u8, payload: &[u8], mask: bool) -> Vec<u8> {
    let mut frame = vec![first];
    let flag = if mask { 0x80 } else { 0 };
    let len = payload.len();
    if len < 126 {
        frame.push(flag | len as u8);
    } else if len <= 65_535 {
        frame.push(flag | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(flag | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    if mask {
        frame.extend_from_slice(&MASK);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ MASK[i % 4]));
    } else {
        frame.extend_from_slice(payload);
    }
    frame
}

/// ペイロードを送らずに「長さだけ宣言した」マスク付き text フレームのヘッダ。
fn declared_length_header(declared: u64) -> Vec<u8> {
    let mut frame = vec![0x81, 0x80 | 127];
    frame.extend_from_slice(&declared.to_be_bytes());
    frame.extend_from_slice(&MASK);
    frame
}

fn parse_server_frame(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    assert_eq!(buf[1] & 0x80, 0, "サーバーのフレームはマスクしない");
    assert_ne!(buf[0] & 0x80, 0, "サーバーのフレームは断片化しない");
    let (len, header) = match buf[1] & 0x7F {
        126 => {
            if buf.len() < 4 {
                return None;
            }
            (usize::from(u16::from_be_bytes([buf[2], buf[3]])), 4)
        }
        127 => {
            if buf.len() < 10 {
                return None;
            }
            (u64::from_be_bytes(buf[2..10].try_into().unwrap()) as usize, 10)
        }
        n => (usize::from(n), 2),
    };
    if buf.len() < header + len {
        return None;
    }
    Some((buf[0] & 0x0F, buf[header..header + len].to_vec(), header + len))
}

struct Ws {
    stream: TcpStream,
    buf: Vec<u8>,
    head: Head,
    hello: Value,
}

impl Ws {
    fn try_connect(port: u16, req: &Req) -> Result<Ws, Head> {
        let mut stream = tcp(port);
        let _ = stream.write_all(req.render().as_bytes());
        let (head, rest) = read_head(&mut stream);
        if head.status != 101 {
            return Err(head);
        }
        let mut ws = Ws { stream, buf: rest, head, hello: Value::Null };
        ws.hello = ws.recv_json();
        assert_eq!(ws.hello["op"], 0, "最初のメッセージは Hello (op 0)");
        Ok(ws)
    }

    fn connect_req(port: u16, req: &Req) -> Ws {
        match Ws::try_connect(port, req) {
            Ok(ws) => ws,
            Err(head) => panic!("101 が返らなかった: {}", head.raw),
        }
    }

    fn connect(port: u16) -> Ws {
        Ws::connect_req(port, &Req::new(port))
    }

    fn connect_identified(port: u16, password: Option<&str>) -> Ws {
        let mut ws = Ws::connect(port);
        let mut message = ws.identify_message(password);
        message["d"]["eventSubscriptions"] = json!(0);
        ws.send_json(&message);
        let reply = ws.recv_json();
        assert_eq!(reply["op"], 2, "{reply}");
        assert_eq!(reply["d"]["negotiatedRpcVersion"], 1);
        ws
    }

    fn connect_retry(port: u16, within: Duration) -> Ws {
        let end = Instant::now() + within;
        loop {
            match Ws::try_connect(port, &Req::new(port)) {
                Ok(ws) => return ws,
                Err(head) => {
                    assert!(Instant::now() < end, "{:?} 以内に 101 を得られなかった: {}", within, head.raw);
                    sleep(Duration::from_millis(50));
                }
            }
        }
    }

    fn fill(&mut self) -> std::io::Result<()> {
        let mut chunk = vec![0u8; 65_536];
        let n = self.stream.read(&mut chunk)?;
        if n == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    fn read_frame(&mut self) -> std::io::Result<(u8, Vec<u8>)> {
        loop {
            if let Some((opcode, payload, used)) = parse_server_frame(&self.buf) {
                self.buf.drain(..used);
                return Ok((opcode, payload));
            }
            self.fill()?;
        }
    }

    fn recv_json(&mut self) -> Value {
        let (opcode, payload) = self.read_frame().expect("フレームを受信できなかった");
        assert_eq!(opcode, 1, "text フレームのはず");
        serde_json::from_slice(&payload).expect("サーバーの text は JSON のはず")
    }

    fn write(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).expect("送信に失敗");
        self.stream.flush().unwrap();
    }

    /// 相手が先に閉じてもよい送信(上限超過で切断される側のテスト用)。
    fn write_lossy(&mut self, bytes: &[u8]) {
        let _ = self.stream.write_all(bytes);
        let _ = self.stream.flush();
    }

    fn send_frame(&mut self, first: u8, payload: &[u8]) {
        let frame = build_frame(first, payload, true);
        self.write(&frame);
    }

    fn send_text(&mut self, text: &str) {
        self.send_frame(0x81, text.as_bytes());
    }

    fn send_json(&mut self, value: &Value) {
        self.send_text(&value.to_string());
    }

    fn read_close(&mut self, within: Duration) -> (u16, Vec<Vec<u8>>) {
        self.stream.set_read_timeout(Some(within)).unwrap();
        let mut texts = Vec::new();
        let code = loop {
            match self.read_frame() {
                Ok((8, payload)) => {
                    break if payload.len() >= 2 {
                        u16::from_be_bytes([payload[0], payload[1]])
                    } else {
                        1005
                    }
                }
                Ok((1, payload)) => texts.push(payload),
                Ok(_) => {}
                Err(e) => panic!("close フレームを受信できなかった: {e}"),
            }
        };
        // macOS can return EINVAL from setsockopt(SO_RCVTIMEO) once the peer has closed.
        let _ = self.stream.set_read_timeout(Some(READ_TIMEOUT));
        (code, texts)
    }

    /// 2 秒以内に指定コードの close を受ける。close までに届いた text ペイロードを返す。
    fn expect_close(&mut self, code: u16) -> Vec<Vec<u8>> {
        let (actual, texts) = self.read_close(Duration::from_secs(2));
        assert_eq!(actual, code, "close コードが違う");
        texts
    }

    fn identify_message(&self, password: Option<&str>) -> Value {
        let mut data = json!({"rpcVersion": 1});
        if let (Some(password), Some(auth)) = (password, self.hello["d"].get("authentication")) {
            let salt = auth["salt"].as_str().expect("salt");
            let challenge = auth["challenge"].as_str().expect("challenge");
            data["authentication"] = json!(auth_response(password, salt, challenge));
        }
        json!({"op": 1, "d": data})
    }

    fn identify(&mut self, password: Option<&str>) {
        let message = self.identify_message(password);
        self.send_json(&message);
        let reply = self.recv_json();
        assert_eq!(reply["op"], 2, "{reply}");
        assert_eq!(reply["d"]["negotiatedRpcVersion"], 1);
    }

    fn request(&mut self, kind: &str, id: &str, data: Option<Value>) -> Value {
        let mut d = json!({"requestType": kind, "requestId": id});
        if let Some(data) = data {
            d["requestData"] = data;
        }
        self.send_json(&json!({"op": 6, "d": d}));
        let end = Instant::now() + READ_TIMEOUT;
        let reply = loop {
            self.stream
                .set_read_timeout(Some(end.duration_since(Instant::now())))
                .unwrap();
            let frame = self.recv_json();
            assert!(Instant::now() <= end, "response deadline exceeded");
            if frame["op"] == 7 {
                break frame;
            }
            assert_eq!(frame["op"], 5, "{frame}");
            assert!(frame["d"]["eventType"].is_string());
            assert!(frame["d"]["eventIntent"]
                .as_u64()
                .is_some_and(u64::is_power_of_two));
            assert!(frame["d"]["eventData"].is_object());
        };
        let _ = self.stream.set_read_timeout(Some(READ_TIMEOUT));
        assert_eq!(reply["d"]["requestType"], kind);
        assert_eq!(reply["d"]["requestId"], id);
        reply["d"].clone()
    }

    fn call(&mut self, kind: &str, data: Value) -> Value {
        self.request(kind, "t", Some(data))
    }

    fn call0(&mut self, kind: &str) -> Value {
        self.request(kind, "t", None)
    }
}

fn code(response: &Value) -> i64 {
    response["requestStatus"]["code"].as_i64().expect("requestStatus.code")
}

fn result_of(response: &Value) -> bool {
    response["requestStatus"]["result"].as_bool().expect("requestStatus.result")
}

fn data(response: &Value) -> &Value {
    &response["responseData"]
}

fn hello_auth(hello: &Value) -> (String, String) {
    let auth = &hello["d"]["authentication"];
    (
        auth["salt"].as_str().expect("salt").to_string(),
        auth["challenge"].as_str().expect("challenge").to_string(),
    )
}

#[cfg(unix)]
fn is_timecode(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 12
        && b.iter().enumerate().all(|(i, c)| match i {
            2 | 5 => *c == b':',
            8 => *c == b'.',
            _ => c.is_ascii_digit(),
        })
}

fn scene_list(ws: &mut Ws) -> Value {
    let response = ws.call0("GetSceneList");
    assert_eq!(code(&response), 100);
    data(&response).clone()
}

// ================================================================ A. 起動・停止・バインド

#[test]
fn start_binds_loopback_and_reports_status() {
    let engine = scene_engine();
    let mgr = ObsWsManager::default();
    let status = mgr.start(engine, ObsWsConfig::ephemeral(None)).unwrap();
    assert!(status.running);
    let port = status.port.unwrap();
    assert_ne!(port, 0);
    assert_eq!(status.address, Some(format!("127.0.0.1:{port}")));
    assert!(!status.auth_required);
    assert_eq!(status.connections, 0);
    TcpStream::connect(("127.0.0.1", port)).expect("ループバックへ TCP 接続できる");
}

#[test]
fn config_new_validates_port_range() {
    for port in [0, 80, 1023] {
        assert!(ObsWsConfig::new(port, None).is_err(), "port {port} は Err のはず");
    }
    for port in [1024, 4455, 65535] {
        assert!(ObsWsConfig::new(port, None).is_ok(), "port {port} は Ok のはず");
    }
}

#[test]
fn config_empty_password_disables_auth_and_overlong_is_rejected() {
    let s = srv(Some(""));
    assert!(!s.mgr.status().auth_required);
    let ws = Ws::connect(s.port);
    assert!(ws.hello["d"].get("authentication").is_none());

    let mgr = ObsWsManager::default();
    let long = "p".repeat(257);
    let error = err_of(mgr.start(scene_engine(), ObsWsConfig::ephemeral(Some(long))));
    assert!(!error.contains(&"p".repeat(257)), "エラー文にパスワードを含めない");
    let status = mgr.status();
    assert!(!status.running);
    assert!(status.port.is_none());
}

#[test]
fn start_twice_errors_and_keeps_first_server() {
    let s = srv(None);
    let error = err_of(s.mgr.start(Arc::clone(&s.engine), ObsWsConfig::ephemeral(None)));
    assert!(error.contains("already running"), "{error}");
    assert_eq!(s.mgr.status().port, Some(s.port));
    let ws = Ws::connect(s.port);
    assert_eq!(ws.hello["op"], 0);
}

#[test]
fn start_on_occupied_port_fails_and_stays_stopped() {
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    let mut cfg = ObsWsConfig::ephemeral(None);
    cfg.port = port;
    let mgr = ObsWsManager::default();
    assert!(mgr.start(scene_engine(), cfg).is_err());
    assert!(!mgr.status().running);
    drop(occupied);
}

#[test]
fn stop_is_idempotent_closes_clients_and_frees_port() {
    let s = srv(None);
    let mut ws = Ws::connect_identified(s.port, None);
    let first = s.mgr.stop();
    let second = s.mgr.stop();
    for status in [&first, &second] {
        assert!(!status.running);
        assert!(status.port.is_none());
        assert_eq!(status.connections, 0);
    }
    match ws.read_frame() {
        Ok((8, payload)) => {
            assert_eq!(u16::from_be_bytes([payload[0], payload[1]]), 1001, "停止時の close は 1001")
        }
        Ok((opcode, _)) => panic!("close 以外のフレームを受信: {opcode}"),
        Err(_) => {} // EOF も許容
    }
    let status = s.mgr.status();
    assert!(!status.running && status.port.is_none() && status.connections == 0);

    let listener = TcpListener::bind(("127.0.0.1", s.port)).expect("停止後は同じポートに bind できる");
    drop(listener);
    let mut cfg = ObsWsConfig::ephemeral(None);
    cfg.port = s.port;
    let restarted = s.mgr.start(Arc::clone(&s.engine), cfg).unwrap();
    assert!(restarted.running);
    assert_eq!(restarted.port, Some(s.port));
}

#[test]
fn drop_manager_stops_server() {
    let mgr = ObsWsManager::default();
    let status = mgr.start(scene_engine(), ObsWsConfig::ephemeral(None)).unwrap();
    let port = status.port.unwrap();
    drop(mgr);
    let end = Instant::now() + Duration::from_secs(2);
    while TcpStream::connect(("127.0.0.1", port)).is_ok() {
        assert!(Instant::now() < end, "drop 後も接続を受け付けている");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn status_serializes_camel_case_without_secret() {
    let s = srv(Some("hunter2-xyz"));
    let _client = Ws::connect(s.port);
    let status = s.mgr.status();
    let value = serde_json::to_value(&status).unwrap();
    let keys: BTreeSet<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = [
        "running", "port", "address", "authRequired", "connections", "identified", "revision",
        "lastError",
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected);
    assert_eq!(value["authRequired"], true);
    assert!(!value.to_string().contains("hunter2-xyz"));
}

#[test]
fn source_has_no_wildcard_bind_address() {
    let source = include_str!("../src/obs_ws.rs");
    for forbidden in ["0.0.0.0", "UNSPECIFIED", "Ipv6Addr", "[::]"] {
        assert!(!source.contains(forbidden), "obs_ws.rs に {forbidden} が含まれる");
    }
}

#[test]
fn status_counts_connections_and_identified() {
    let s = srv(None);
    let mut first = Ws::connect(s.port);
    let second = Ws::connect(s.port);
    first.identify(None);
    wait_status(&s.mgr, "connections==2, identified==1", |st| {
        st.connections == 2 && st.identified == 1
    });
    drop(first);
    drop(second);
    wait_status(&s.mgr, "connections==0, identified==0", |st| {
        st.connections == 0 && st.identified == 0
    });
}

// ================================================================ B. HTTP Upgrade・Origin・Host

#[test]
fn handshake_returns_101_with_rfc6455_accept() {
    let s = srv(None);
    let ws = Ws::connect(s.port);
    assert_eq!(ws.head.status, 101);
    assert_eq!(
        ws.head.header("sec-websocket-accept").as_deref(),
        Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
    );
    assert!(ws
        .head
        .header("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket")));
}

#[test]
fn handshake_echoes_only_json_subprotocol() {
    let s = srv(None);
    let json_proto = Ws::connect_req(s.port, &Req::new(s.port).protocol("obswebsocket.json"));
    assert_eq!(
        json_proto.head.header("sec-websocket-protocol").as_deref(),
        Some("obswebsocket.json")
    );
    let msgpack = Ws::connect_req(s.port, &Req::new(s.port).protocol("obswebsocket.msgpack"));
    assert!(msgpack.head.header("sec-websocket-protocol").is_none());
    assert_eq!(msgpack.hello["op"], 0, "Hello は text フレームで届く");
    let none = Ws::connect(s.port);
    assert!(none.head.header("sec-websocket-protocol").is_none());
}

#[test]
fn handshake_without_origin_is_accepted() {
    let s = srv(None);
    let ws = Ws::connect_req(s.port, &Req::new(s.port));
    assert_eq!(ws.head.status, 101);
    assert_eq!(ws.hello["op"], 0);
}

#[test]
fn handshake_accepts_loopback_origins() {
    let s = srv(None);
    for origin in [
        "http://localhost",
        "http://localhost:5173",
        "http://127.0.0.1",
        "http://127.0.0.1:8080",
        "tauri://localhost",
        "HTTP://LOCALHOST",
    ] {
        let ws = Ws::try_connect(s.port, &Req::new(s.port).origin(origin));
        match ws {
            Ok(ws) => assert_eq!(ws.hello["op"], 0, "{origin}"),
            Err(head) => panic!("{origin} が拒否された: {}", head.raw),
        }
    }
}

#[test]
fn handshake_rejects_foreign_origins_with_403() {
    let s = srv(None);
    for origin in [
        "https://evil.example",
        "http://localhost.evil.example",
        "http://127.0.0.1.evil.example",
        "http://localhost@evil.example",
        "http://192.168.1.10",
        "http://127.0.0.2",
        "http://[::1]",
        "https://localhost",
        "tauri://evil",
        "null",
        "file://",
        "",
        "http://localhost/",
        "http://localhost:99999",
        "http://localhost:abc",
    ] {
        let (head, bytes) = rejected(s.port, &Req::new(s.port).origin(origin));
        assert_eq!(head.status, 403, "Origin {origin:?} は 403 のはず: {}", head.raw);
        assert_no_upgrade(&head, &bytes);
    }
}

#[test]
fn handshake_rejects_duplicate_origin_headers() {
    let s = srv(None);
    let req = Req::new(s.port).origin("http://localhost").origin("https://evil.example");
    let (head, bytes) = rejected(s.port, &req);
    assert_eq!(head.status, 403, "{}", head.raw);
    assert_no_upgrade(&head, &bytes);
}

#[test]
fn handshake_validates_host_header() {
    let s = srv(None);
    let port = s.port;

    let evil = format!("evil.example:{port}");
    let (head, bytes) = rejected(port, &Req::new(port).host(Some(evil.as_str())));
    assert_eq!(head.status, 403, "{}", head.raw);
    assert_no_upgrade(&head, &bytes);

    for host in [format!("localhost:{port}"), "127.0.0.1".to_string()] {
        let ws = Ws::connect_req(port, &Req::new(port).host(Some(host.as_str())));
        assert_eq!(ws.head.status, 101, "Host {host}");
    }

    let (head, bytes) = rejected(port, &Req::new(port).host(None));
    assert_eq!(head.status, 400, "{}", head.raw);
    assert_no_upgrade(&head, &bytes);
}

#[test]
fn plain_http_get_returns_426() {
    let s = srv(None);
    let (head, _) = rejected(s.port, &Req::new(s.port).plain());
    assert_eq!(head.status, 426, "{}", head.raw);
}

#[test]
fn handshake_rejects_unsupported_version_with_426() {
    let s = srv(None);
    let (head, bytes) = rejected(s.port, &Req::new(s.port).version("8"));
    assert_eq!(head.status, 426, "{}", head.raw);
    assert_eq!(head.header("sec-websocket-version").as_deref(), Some("13"));
    assert_no_upgrade(&head, &bytes);
}

#[test]
fn handshake_rejects_missing_or_malformed_key_with_400() {
    let s = srv(None);
    for req in [Req::new(s.port).key(None), Req::new(s.port).key(Some("abc"))] {
        let (head, bytes) = rejected(s.port, &req);
        assert_eq!(head.status, 400, "{}", head.raw);
        assert_no_upgrade(&head, &bytes);
    }
}

#[test]
fn handshake_rejects_oversized_head() {
    let s = srv(None);
    let mut stream = tcp(s.port);
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut request = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Pad: ", s.port).into_bytes();
    request.extend_from_slice(&vec![b'a'; 16 * 1024]);
    let _ = stream.write_all(&request);
    let response = read_to_eof(&mut stream);
    assert!(
        !String::from_utf8_lossy(&response).contains(" 101 "),
        "ヘッド超過で 101 が返った"
    );
}

#[test]
fn handshake_times_out_silent_client() {
    let s = srv_cfg(None, |c| c.handshake_timeout = Duration::from_millis(300));
    let mut stream = tcp(s.port);
    stream.set_read_timeout(Some(Duration::from_millis(1500))).unwrap();
    let started = Instant::now();
    let received = read_to_eof(&mut stream);
    assert!(started.elapsed() < Duration::from_millis(1500));
    assert!(find(&received, b"101").is_none());
    wait_status(&s.mgr, "connections==0", |st| st.connections == 0);
}

#[test]
fn rejected_handshakes_do_not_leak_slots() {
    let s = srv(None);
    for _ in 0..20 {
        let (head, _) = rejected(s.port, &Req::new(s.port).origin("https://evil.example"));
        assert_eq!(head.status, 403);
    }
    let ws = Ws::connect(s.port);
    assert_eq!(ws.head.status, 101);
    wait_status(&s.mgr, "connections==1", |st| st.connections == 1);
}

// ================================================================ C. フレーミング・制限

#[test]
fn hello_is_first_message() {
    let s = srv(None);
    let ws = Ws::connect(s.port);
    assert_eq!(ws.hello["op"], 0);
    assert_eq!(ws.hello["d"]["rpcVersion"], 1);
    assert!(ws.hello["d"]["obsWebSocketVersion"].is_string());
    assert!(ws.hello["d"].get("authentication").is_none());
}

#[test]
fn unmasked_client_frame_closes_1002() {
    let s = srv(None);
    let mut ws = Ws::connect(s.port);
    let frame = build_frame(0x81, br#"{"op":1,"d":{"rpcVersion":1}}"#, false);
    ws.write(&frame);
    ws.expect_close(1002);
}

#[test]
fn reserved_bits_or_unknown_opcode_close_1002() {
    let s = srv(None);
    for first in [0xC1u8, 0x83] {
        let mut ws = Ws::connect(s.port);
        ws.send_frame(first, b"x");
        ws.expect_close(1002);
    }
}

#[test]
fn binary_frame_closes_4002() {
    let s = srv(None);
    let mut ws = Ws::connect_identified(s.port, None);
    ws.send_frame(0x82, br#"{"op":6,"d":{"requestType":"GetVersion","requestId":"b"}}"#);
    ws.expect_close(4002);
}

#[test]
fn invalid_utf8_text_closes_1007() {
    let s = srv(None);
    let mut ws = Ws::connect_identified(s.port, None);
    ws.send_frame(0x81, &[0xFF, 0xFE]);
    ws.expect_close(1007);
}

#[test]
fn ping_is_answered_with_same_payload() {
    let s = srv(None);
    let mut ws = Ws::connect(s.port);
    ws.send_frame(0x89, b"flat");
    let (opcode, payload) = ws.read_frame().unwrap();
    assert_eq!(opcode, 0xA);
    assert_eq!(payload, b"flat");

    ws.identify(None);
    ws.send_frame(0x89, b"flat");
    let (opcode, payload) = ws.read_frame().unwrap();
    assert_eq!(opcode, 0xA);
    assert_eq!(payload, b"flat");

    let response = ws.call0("GetVersion");
    assert_eq!(code(&response), 100);
}

#[test]
fn oversized_control_frame_closes_1002() {
    let s = srv(None);
    let mut ws = Ws::connect(s.port);
    ws.send_frame(0x89, &[b'p'; 126]);
    ws.expect_close(1002);
}

#[test]
fn fragmented_text_is_reassembled() {
    let s = srv(None);
    let mut ws = Ws::connect(s.port);
    let message = br#"{"op":1,"d":{"rpcVersion":1}}"#;
    ws.send_frame(0x01, &message[..10]);
    ws.send_frame(0x00, &message[10..20]);
    ws.send_frame(0x80, &message[20..]);
    let reply = ws.recv_json();
    assert_eq!(reply["op"], 2, "{reply}");
}

#[test]
fn message_at_limit_is_processed() {
    let s = srv(None);
    let mut ws = Ws::connect_identified(s.port, None);
    let message = |id: &str| {
        json!({"op": 6, "d": {"requestType": "GetVersion", "requestId": id}}).to_string()
    };
    let padding = MAX_MESSAGE_BYTES - message("").len();
    let id = "x".repeat(padding);
    let text = message(&id);
    assert_eq!(text.len(), MAX_MESSAGE_BYTES);
    ws.send_text(&text);
    let reply = ws.recv_json();
    assert_eq!(reply["op"], 7);
    assert_eq!(code(&reply["d"]), 100);
    assert_eq!(reply["d"]["requestId"], id.as_str());
}

#[test]
fn message_over_limit_closes_1009_before_payload() {
    let s = srv(None);
    for declared in [MAX_MESSAGE_BYTES as u64 + 1, 1u64 << 40] {
        let mut ws = Ws::connect(s.port);
        ws.write(&declared_length_header(declared));
        ws.expect_close(1009);
    }
}

#[test]
fn fragments_exceeding_limit_close_1009() {
    let s = srv(None);
    let mut ws = Ws::connect_identified(s.port, None);
    let chunk = vec![b'a'; 30_000];
    let frames = [
        build_frame(0x01, &chunk, true),
        build_frame(0x00, &chunk, true),
        build_frame(0x80, &chunk, true),
    ];
    for frame in &frames {
        ws.write_lossy(frame);
    }
    ws.expect_close(1009);
}

#[test]
fn client_close_is_echoed() {
    let s = srv(None);
    let mut ws = Ws::connect(s.port);
    ws.send_frame(0x88, &1000u16.to_be_bytes());
    ws.expect_close(1000);
    assert!(ws.read_frame().is_err(), "close 後は EOF になるはず");
}

#[test]
fn ninth_connection_gets_503_and_slot_is_reusable() {
    assert_eq!(MAX_CONNECTIONS, 8);
    let s = srv(None);
    let mut clients: Vec<Ws> = (0..MAX_CONNECTIONS).map(|_| Ws::connect(s.port)).collect();
    wait_status(&s.mgr, "connections==8", |st| st.connections == MAX_CONNECTIONS);

    let mut ninth = tcp(s.port);
    let bytes = read_to_eof(&mut ninth);
    assert!(
        String::from_utf8_lossy(&bytes).starts_with("HTTP/1.1 503"),
        "9 本目は 503 のはず: {}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(s.mgr.status().connections, MAX_CONNECTIONS);

    drop(clients.pop());
    let again = Ws::connect_retry(s.port, Duration::from_secs(2));
    assert_eq!(again.head.status, 101);
}

#[test]
fn silent_connections_hold_slots_until_timeout() {
    let s = srv_cfg(None, |c| c.handshake_timeout = Duration::from_millis(300));
    let silent: Vec<TcpStream> = (0..MAX_CONNECTIONS).map(|_| tcp(s.port)).collect();
    let mut ninth = tcp(s.port);
    let bytes = read_to_eof(&mut ninth);
    assert!(
        String::from_utf8_lossy(&bytes).starts_with("HTTP/1.1 503"),
        "握手中の接続もスロットを占有する: {}",
        String::from_utf8_lossy(&bytes)
    );
    sleep(Duration::from_secs(1));
    let ws = Ws::connect(s.port);
    assert_eq!(ws.head.status, 101);
    drop(silent);
}

#[test]
fn identify_timeout_closes_4007() {
    let s = srv_cfg(None, |c| c.identify_timeout = Duration::from_millis(300));
    let mut ws = Ws::connect(s.port);
    let (actual, _) = ws.read_close(Duration::from_millis(1500));
    assert_eq!(actual, 4007);
}

// ================================================================ D. Identify・認証

#[test]
fn identify_without_password_succeeds() {
    let s = srv(None);
    let mut ws = Ws::connect(s.port);
    ws.send_json(&json!({"op": 1, "d": {"rpcVersion": 1}}));
    let reply = ws.recv_json();
    assert_eq!(reply, json!({"op": 2, "d": {"negotiatedRpcVersion": 1}}));
    wait_status(&s.mgr, "identified==1", |st| st.identified == 1);
}

#[test]
fn hello_advertises_fresh_challenge_per_connection() {
    let s = srv(Some("pw-for-challenge"));
    let first = Ws::connect(s.port);
    let second = Ws::connect(s.port);
    let (salt_a, challenge_a) = hello_auth(&first.hello);
    let (salt_b, challenge_b) = hello_auth(&second.hello);
    assert_eq!(salt_a, salt_b, "salt は起動ごとに固定");
    assert_ne!(challenge_a, challenge_b, "challenge は接続ごとに新規");
    for value in [&salt_a, &challenge_a, &challenge_b] {
        assert!(B64.decode(value).unwrap().len() >= 32, "32 バイト以上の乱数のはず");
    }

    s.mgr.stop();
    let restarted = s
        .mgr
        .start(Arc::clone(&s.engine), ObsWsConfig::ephemeral(Some("pw-for-challenge".into())))
        .unwrap();
    let third = Ws::connect(restarted.port.unwrap());
    let (salt_c, _) = hello_auth(&third.hello);
    assert_ne!(salt_a, salt_c, "再起動後は salt が変わる");
}

#[test]
fn auth_response_matches_known_vectors() {
    let salt2 = "c2FsdC1mb3ItdGVzdGluZy1vbmx5LTAwMDAwMDAwMDA=";
    let challenge2 = "Y2hhbGxlbmdlLWZvci10ZXN0aW5nLW9ubHktMDAwMDA=";
    assert_eq!(
        auth_response(
            "supersecretpassword",
            "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=",
            "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS6PZ5Xo=",
        ),
        "Jsn0HpfGhcvowyivenFLbWAPnoY4wDrU9t56epw+C0Y="
    );
    assert_eq!(
        auth_response("flat-stream", salt2, challenge2),
        "JjblUt7TptqRTQ81nO/0zCeF0Accwtd26qyOI79Laxo="
    );
    assert_eq!(
        auth_response("パスワード🔑", salt2, challenge2),
        "CtQmPBz0cY9tW/cjgGkPRSY1lbR2Fsc1l69IUmt0eYo="
    );
}

#[test]
fn identify_with_correct_auth_succeeds() {
    let s = srv(Some("supersecretpassword"));
    let mut ws = Ws::connect(s.port);
    ws.identify(Some("supersecretpassword"));
    wait_status(&s.mgr, "identified==1", |st| st.identified == 1);
}

#[test]
fn identify_with_unicode_password_succeeds() {
    let s = srv(Some("パスワード🔑"));
    let mut ws = Ws::connect(s.port);
    ws.identify(Some("パスワード🔑"));
}

#[test]
fn identify_with_wrong_auth_closes_4009_after_delay() {
    let s = srv(Some("the-right-password"));
    let mut ws = Ws::connect(s.port);
    let message = ws.identify_message(Some("another-password"));
    let started = Instant::now();
    ws.send_json(&message);
    let texts = ws.expect_close(4009);
    assert!(
        started.elapsed() >= Duration::from_millis(200),
        "認証失敗は auth_failure_delay (200ms) 待ってから閉じる: {:?}",
        started.elapsed()
    );
    assert!(texts.is_empty(), "op 2 などを送ってはいけない");
    wait_status(&s.mgr, "identified==0", |st| st.identified == 0);
}

#[test]
fn identify_missing_or_non_string_auth_closes_4009() {
    let s = srv(Some("needs-auth"));
    for d in [json!({"rpcVersion": 1}), json!({"rpcVersion": 1, "authentication": 123})] {
        let mut ws = Ws::connect(s.port);
        ws.send_json(&json!({"op": 1, "d": d}));
        ws.expect_close(4009);
    }
}

#[test]
fn auth_near_miss_strings_fail() {
    let password = "near-miss-password";
    let s = srv(Some(password));
    for case in 0..4 {
        let mut ws = Ws::connect(s.port);
        let (salt, challenge) = hello_auth(&ws.hello);
        let correct = auth_response(password, &salt, &challenge);
        let wrong = match case {
            0 => {
                let mut changed = correct.clone();
                let last = changed.pop().unwrap();
                changed.push(if last == 'A' { 'B' } else { 'A' });
                changed
            }
            1 => {
                let mut shorter = correct.clone();
                shorter.pop();
                shorter
            }
            2 => format!("{correct} "),
            _ => String::new(),
        };
        ws.send_json(&json!({"op": 1, "d": {"rpcVersion": 1, "authentication": wrong}}));
        ws.expect_close(4009);
    }
}

#[test]
fn auth_response_is_not_replayable_across_connections() {
    let password = "replay-password";
    let s = srv(Some(password));
    let a = Ws::connect(s.port);
    let (salt_a, challenge_a) = hello_auth(&a.hello);
    let response_for_a = auth_response(password, &salt_a, &challenge_a);
    let mut b = Ws::connect(s.port);
    b.send_json(&json!({"op": 1, "d": {"rpcVersion": 1, "authentication": response_for_a}}));
    b.expect_close(4009);
}

#[test]
fn auth_field_is_ignored_when_not_required() {
    let s = srv(None);
    let mut ws = Ws::connect(s.port);
    ws.send_json(&json!({"op": 1, "d": {"rpcVersion": 1, "authentication": "x"}}));
    let reply = ws.recv_json();
    assert_eq!(reply["op"], 2, "{reply}");
}

#[test]
fn request_before_identify_closes_4007_and_has_no_effect() {
    for password in [None, Some("secret-before-identify")] {
        let s = srv(password);
        let mut ws = Ws::connect(s.port);
        ws.send_json(&json!({"op": 6, "d": {
            "requestType": "SetStudioModeEnabled",
            "requestId": "early",
            "requestData": {"studioModeEnabled": true}
        }}));
        let texts = ws.expect_close(4007);
        assert!(texts.is_empty(), "op 7 が届いてはいけない");
        assert!(!s.engine.get_studio_mode().enabled, "識別前にエンジンへ到達した");
    }
}

#[test]
fn non_identify_ops_before_identify_close_4007() {
    let s = srv(None);
    for message in [r#"{"op":3,"d":{}}"#, r#"{"op":8,"d":{}}"#] {
        let mut ws = Ws::connect(s.port);
        ws.send_text(message);
        ws.expect_close(4007);
    }
}

#[test]
fn second_identify_closes_4008() {
    let s = srv(None);
    let mut ws = Ws::connect_identified(s.port, None);
    ws.send_json(&json!({"op": 1, "d": {"rpcVersion": 1}}));
    ws.expect_close(4008);
}

#[test]
fn identify_rpc_version_validation() {
    let s = srv(None);
    for (d, expected) in [
        (json!({}), 4003),
        (json!({"rpcVersion": "1"}), 4004),
        (json!({"rpcVersion": 2}), 4010),
    ] {
        let mut ws = Ws::connect(s.port);
        ws.send_json(&json!({"op": 1, "d": d}));
        ws.expect_close(expected);
    }
}

#[test]
fn reidentify_returns_identified() {
    let s = srv(None);
    let mut ws = Ws::connect_identified(s.port, None);
    ws.send_json(&json!({"op": 3, "d": {}}));
    let reply = ws.recv_json();
    assert_eq!(reply["op"], 2, "{reply}");
}

#[test]
fn malformed_messages_close_with_decode_codes() {
    let s = srv(None);
    let cases: [(&str, u16); 9] = [
        ("not json", 4002),
        ("[1,2]", 4002),
        (r#"{"d":{}}"#, 4006),
        (r#"{"op":"6","d":{}}"#, 4006),
        (r#"{"op":6}"#, 4003),
        (r#"{"op":6,"d":5}"#, 4004),
        (r#"{"op":99,"d":{}}"#, 4006),
        (r#"{"op":8,"d":{}}"#, 4006),
        (r#"{"op":0,"d":{}}"#, 4006),
    ];
    for (message, expected) in cases {
        let mut ws = Ws::connect_identified(s.port, None);
        ws.send_text(message);
        let (actual, _) = ws.read_close(Duration::from_secs(2));
        assert_eq!(actual, expected, "メッセージ {message}");
    }
}

#[test]
fn request_missing_type_or_id_closes_connection() {
    let s = srv(None);
    let cases: [(&str, u16); 4] = [
        (r#"{"op":6,"d":{"requestId":"a"}}"#, 4003),
        (r#"{"op":6,"d":{"requestType":5,"requestId":"a"}}"#, 4004),
        (r#"{"op":6,"d":{"requestType":"GetVersion"}}"#, 4003),
        (r#"{"op":6,"d":{"requestType":"GetVersion","requestId":7}}"#, 4004),
    ];
    for (message, expected) in cases {
        let mut ws = Ws::connect_identified(s.port, None);
        ws.send_text(message);
        let (actual, _) = ws.read_close(Duration::from_secs(2));
        assert_eq!(actual, expected, "メッセージ {message}");
    }
}

// ================================================================ E. Request

const ALL_REQUESTS: [&str; 26] = [
    "GetVersion",
    "GetSceneList",
    "SetCurrentProgramScene",
    "GetRecordStatus",
    "StartRecord",
    "StopRecord",
    "ToggleRecord",
    "GetStreamStatus",
    "StartStream",
    "StopStream",
    "GetStudioModeEnabled",
    "SetStudioModeEnabled",
    "TriggerStudioModeTransition",
    "GetInputMute",
    "SetInputMute",
    "ToggleInputMute",
    "GetCurrentPreviewScene",
    "SetCurrentPreviewScene",
    "GetInputList",
    "GetInputVolume",
    "SetInputVolume",
    "GetSceneItemList",
    "GetSceneItemEnabled",
    "SetSceneItemEnabled",
    "GetInputSettings",
    "SetInputSettings",
];

fn identified() -> (Srv, Ws) {
    let s = srv(None);
    let ws = Ws::connect_identified(s.port, None);
    (s, ws)
}

#[test]
fn get_version_lists_exactly_supported_requests() {
    let (_s, mut ws) = identified();
    let response = ws.request("GetVersion", "ver-1", None);
    assert!(result_of(&response));
    assert_eq!(code(&response), 100);
    let body = data(&response);
    assert_eq!(body["rpcVersion"], 1);
    assert!(body["obsVersion"].is_string());
    assert!(body["platform"].is_string());
    assert!(body["supportedImageFormats"].is_array());
    let advertised: BTreeSet<String> = body["availableRequests"]
        .as_array()
        .expect("availableRequests")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let expected: BTreeSet<String> = ALL_REQUESTS.iter().map(|s| s.to_string()).collect();
    assert_eq!(advertised, expected);
}

#[test]
fn advertised_requests_are_all_dispatched() {
    let (_s, mut ws) = identified();
    let response = ws.call0("GetVersion");
    let names: Vec<String> = data(&response)["availableRequests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    for name in names {
        if ["StartRecord", "ToggleRecord", "StartStream"].contains(&name.as_str()) {
            continue;
        }
        let reply = ws.call0(&name);
        assert_ne!(code(&reply), 204, "{name} が未実装扱いになっている");
    }
}

#[test]
fn unknown_request_type_returns_204_and_keeps_connection() {
    let (_s, mut ws) = identified();
    for name in ["GetFooBar", "", "getversion", "ToggleStream"] {
        let reply = ws.call0(name);
        assert!(!result_of(&reply), "{name:?}");
        assert_eq!(code(&reply), 204, "{name:?}");
        assert!(reply["requestStatus"]["comment"].is_string(), "{name:?}");
    }
    assert_eq!(code(&ws.call0("GetVersion")), 100);
}

#[test]
fn get_scene_list_maps_slides() {
    let (_s, mut ws) = identified();
    let list = scene_list(&mut ws);
    let scenes = list["scenes"].as_array().expect("scenes");
    let expected = [(0, "Outro", "s3"), (1, "Main", "s2"), (2, "Intro", "s1")];
    assert_eq!(scenes.len(), expected.len());
    for (scene, (index, name, uuid)) in scenes.iter().zip(expected) {
        assert_eq!(scene["sceneIndex"], index);
        assert_eq!(scene["sceneName"], name);
        assert_eq!(scene["sceneUuid"], uuid);
    }
    assert_eq!(list["currentProgramSceneName"], "Intro");
    assert_eq!(list["currentProgramSceneUuid"], "s1");
    for key in ["currentPreviewSceneName", "currentPreviewSceneUuid"] {
        assert!(list.get(key).is_some_and(Value::is_null), "{key} は null");
    }
}

#[test]
fn get_scene_list_with_no_slides_returns_nulls() {
    let (s, mut ws) = identified();
    s.engine.replace_slides(Vec::new(), "").unwrap();
    let list = scene_list(&mut ws);
    assert_eq!(list["scenes"], json!([]));
    for key in [
        "currentProgramSceneName",
        "currentProgramSceneUuid",
        "currentPreviewSceneName",
        "currentPreviewSceneUuid",
    ] {
        assert!(list.get(key).is_some_and(Value::is_null), "{key} は null");
    }
}

#[test]
fn set_current_program_scene_by_name_and_uuid() {
    let (s, mut ws) = identified();
    let cases = [
        (json!({"sceneName": "Main"}), "s2"),
        (json!({"sceneUuid": "s3"}), "s3"),
        (json!({"sceneName": "Intro", "sceneUuid": "s2"}), "s2"),
    ];
    for (request, selected) in cases {
        let reply = ws.call("SetCurrentProgramScene", request.clone());
        assert_eq!(code(&reply), 100, "{request}");
        assert_eq!(s.engine.selected_slide_id().as_deref(), Some(selected), "{request}");
    }
}

#[test]
fn set_current_program_scene_validation_errors() {
    let (s, mut ws) = identified();
    let cases: [(Option<Value>, i64); 6] = [
        (None, 301),
        (Some(json!({})), 300),
        (Some(json!({"sceneName": 5})), 401),
        (Some(json!({"sceneName": ""})), 403),
        (Some(json!({"sceneName": "No Such Scene"})), 600),
        (Some(json!({"sceneUuid": "no-such-uuid"})), 600),
    ];
    for (request, expected) in cases {
        let reply = ws.request("SetCurrentProgramScene", "v", request.clone());
        assert_eq!(code(&reply), expected, "{request:?}");
        assert!(!result_of(&reply));
        assert_eq!(s.engine.selected_slide_id().as_deref(), Some("s1"), "{request:?}");
    }
}

#[test]
fn set_current_program_scene_duplicate_names_selects_first() {
    let (s, mut ws) = identified();
    s.engine
        .replace_slides(vec![Slide::new("a", "Dup"), Slide::new("b", "Dup")], "b")
        .unwrap();
    let reply = ws.call("SetCurrentProgramScene", json!({"sceneName": "Dup"}));
    assert_eq!(code(&reply), 100);
    assert_eq!(s.engine.selected_slide_id().as_deref(), Some("a"));
}

#[test]
fn set_current_program_scene_in_studio_mode_takes_program() {
    let (s, mut ws) = identified();
    assert_eq!(s.engine.set_studio_mode(true).program_slide_id, "s1");
    let reply = ws.call("SetCurrentProgramScene", json!({"sceneName": "Main"}));
    assert_eq!(code(&reply), 100);
    assert_eq!(s.engine.get_studio_mode().program_slide_id, "s2");
    let list = scene_list(&mut ws);
    assert_eq!(list["currentProgramSceneUuid"], "s2");
    assert_eq!(list["currentPreviewSceneUuid"], "s2");
}

#[test]
fn studio_mode_get_set_roundtrip() {
    let (s, mut ws) = identified();
    let get = ws.call0("GetStudioModeEnabled");
    assert_eq!(code(&get), 100);
    assert_eq!(data(&get)["studioModeEnabled"], false);

    let set = ws.call("SetStudioModeEnabled", json!({"studioModeEnabled": true}));
    assert_eq!(code(&set), 100);
    assert!(data(&set).is_null(), "responseData なし: {set}");

    let get = ws.call0("GetStudioModeEnabled");
    assert_eq!(data(&get)["studioModeEnabled"], true);

    let again = ws.call("SetStudioModeEnabled", json!({"studioModeEnabled": true}));
    assert_eq!(code(&again), 100);

    let list = scene_list(&mut ws);
    assert!(!list["currentPreviewSceneUuid"].is_null());
    assert!(s.engine.get_studio_mode().enabled);
}

#[test]
fn set_studio_mode_enabled_validation() {
    let (s, mut ws) = identified();
    let cases: [(Option<Value>, i64); 3] = [
        (None, 301),
        (Some(json!({})), 300),
        (Some(json!({"studioModeEnabled": "yes"})), 401),
    ];
    for (request, expected) in cases {
        let reply = ws.request("SetStudioModeEnabled", "v", request.clone());
        assert_eq!(code(&reply), expected, "{request:?}");
        assert!(!s.engine.get_studio_mode().enabled, "{request:?}");
    }
}

#[test]
fn trigger_transition_requires_studio_mode() {
    let (_s, mut ws) = identified();
    let reply = ws.call0("TriggerStudioModeTransition");
    assert!(!result_of(&reply));
    assert_eq!(code(&reply), 506);
}

#[test]
fn trigger_transition_takes_preview_to_program() {
    let (s, mut ws) = identified();
    s.engine.set_studio_mode(true);
    s.engine.select_slide("s2").unwrap();
    let before = scene_list(&mut ws);
    assert_eq!(before["currentProgramSceneUuid"], "s1");
    assert_eq!(before["currentPreviewSceneUuid"], "s2");

    let reply = ws.call0("TriggerStudioModeTransition");
    assert_eq!(code(&reply), 100);
    let after = scene_list(&mut ws);
    assert_eq!(after["currentProgramSceneUuid"], "s2");
}

fn first_input(engine: &StudioEngine) -> flat_core::AudioSourceConfig {
    engine.get_audio_state()[0].clone()
}

fn without_muted(source: &flat_core::AudioSourceConfig) -> Value {
    let mut value = serde_json::to_value(source).unwrap();
    value.as_object_mut().unwrap().remove("muted");
    value
}

#[test]
fn get_input_mute_by_name_and_uuid() {
    let (s, mut ws) = identified();
    let input = first_input(&s.engine);
    for request in [json!({"inputName": input.name}), json!({"inputUuid": input.id})] {
        let reply = ws.call("GetInputMute", request.clone());
        assert_eq!(code(&reply), 100, "{request}");
        assert_eq!(data(&reply)["inputMuted"], input.muted, "{request}");
    }
}

#[test]
fn set_input_mute_changes_only_muted_flag() {
    let (s, mut ws) = identified();
    let before = first_input(&s.engine);
    for muted in [true, true, false] {
        let reply = ws.call("SetInputMute", json!({"inputName": before.name, "inputMuted": muted}));
        assert_eq!(code(&reply), 100);
        let now = first_input(&s.engine);
        assert_eq!(now.muted, muted);
        assert_eq!(without_muted(&now), without_muted(&before), "muted 以外は不変");
    }
}

#[test]
fn toggle_input_mute_flips_and_reports_new_state() {
    let (s, mut ws) = identified();
    let input = first_input(&s.engine);
    let initial = input.muted;
    let first = ws.call("ToggleInputMute", json!({"inputName": input.name}));
    assert_eq!(code(&first), 100);
    assert_eq!(data(&first)["inputMuted"], !initial);
    assert_eq!(first_input(&s.engine).muted, !initial);
    let second = ws.call("ToggleInputMute", json!({"inputName": input.name}));
    assert_eq!(data(&second)["inputMuted"], initial);
    assert_eq!(first_input(&s.engine).muted, initial);
}

#[test]
fn input_mute_validation_errors() {
    let (s, mut ws) = identified();
    let input = first_input(&s.engine);
    let cases: [(&str, Option<Value>, i64); 5] = [
        ("GetInputMute", None, 301),
        ("GetInputMute", Some(json!({})), 300),
        ("GetInputMute", Some(json!({"inputName": "No Such Input"})), 600),
        ("SetInputMute", Some(json!({"inputName": input.name})), 300),
        (
            "SetInputMute",
            Some(json!({"inputName": input.name, "inputMuted": "true"})),
            401,
        ),
    ];
    for (kind, request, expected) in cases {
        let reply = ws.request(kind, "v", request.clone());
        assert_eq!(code(&reply), expected, "{kind} {request:?}");
        assert_eq!(first_input(&s.engine).muted, input.muted, "{kind} {request:?}");
    }
}

#[test]
fn get_record_status_idle() {
    let (_s, mut ws) = identified();
    let reply = ws.call0("GetRecordStatus");
    assert_eq!(code(&reply), 100);
    let body = data(&reply);
    assert_eq!(body["outputActive"], false);
    assert_eq!(body["outputPaused"], false);
    assert_eq!(body["outputTimecode"], IDLE_TIMECODE);
    assert_eq!(body["outputDuration"], 0);
    assert_eq!(body["outputBytes"], 0);
}

#[test]
fn stop_record_when_idle_returns_501() {
    let (_s, mut ws) = identified();
    assert_eq!(code(&ws.call0("StopRecord")), 501);
}

#[test]
fn get_stream_status_idle() {
    let (_s, mut ws) = identified();
    let reply = ws.call0("GetStreamStatus");
    assert_eq!(code(&reply), 100);
    let body = data(&reply);
    assert_eq!(body["outputActive"], false);
    assert_eq!(body["outputReconnecting"], false);
    assert_eq!(body["outputTimecode"], IDLE_TIMECODE);
    for key in [
        "outputDuration",
        "outputCongestion",
        "outputBytes",
        "outputSkippedFrames",
        "outputTotalFrames",
    ] {
        assert_eq!(body[key].as_f64(), Some(0.0), "{key}");
    }
}

#[test]
fn stop_stream_when_idle_returns_501() {
    let (_s, mut ws) = identified();
    assert_eq!(code(&ws.call0("StopStream")), 501);
}

#[test]
fn start_stream_without_url_returns_702_and_stays_inactive() {
    let (_s, mut ws) = identified();
    let reply = ws.call0("StartStream");
    assert!(!result_of(&reply));
    assert_eq!(code(&reply), 702);
    assert!(
        reply["requestStatus"]["comment"].as_str().is_some_and(|c| !c.is_empty()),
        "702 には comment にエラー文が入る"
    );
    let status = ws.call0("GetStreamStatus");
    assert_eq!(data(&status)["outputActive"], false);
}

#[cfg(unix)]
fn record_srv(dir: &std::path::Path) -> (Srv, Ws, std::path::PathBuf) {
    let engine = scene_engine();
    let path = dir.join("obs-ws.mp4");
    engine
        .update_output_config(OutputConfig {
            width: 160,
            height: 90,
            fps: 10,
            record_path: path.to_str().unwrap().to_string(),
            ..OutputConfig::default()
        })
        .unwrap();
    let s = start_for(engine, ObsWsConfig::ephemeral(None));
    let ws = Ws::connect_identified(s.port, None);
    (s, ws, path)
}

#[cfg(unix)]
#[test]
fn record_start_status_stop_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let (_s, mut ws, path) = record_srv(dir.path());

    let start = ws.call0("StartRecord");
    assert_eq!(code(&start), 100, "{start}");
    let status = ws.call0("GetRecordStatus");
    assert_eq!(data(&status)["outputActive"], true);
    let timecode = data(&status)["outputTimecode"].as_str().expect("outputTimecode");
    assert!(is_timecode(timecode), "タイムコード形式が不正: {timecode}");

    assert_eq!(code(&ws.call0("StartRecord")), 500);
    sleep(Duration::from_millis(300));

    let stop = ws.call0("StopRecord");
    assert_eq!(code(&stop), 100, "{stop}");
    assert!(data(&stop)["outputPath"].as_str().is_some_and(|p| !p.is_empty()));
    let status = ws.call0("GetRecordStatus");
    assert_eq!(data(&status)["outputActive"], false);
    assert_eq!(code(&ws.call0("StopRecord")), 501);
    assert!(std::fs::metadata(&path).unwrap().len() > 0, "録画ファイルが空");
}

#[cfg(unix)]
#[test]
fn toggle_record_flips_state() {
    let dir = tempfile::tempdir().unwrap();
    let (s, mut ws, _path) = record_srv(dir.path());
    let on = ws.call0("ToggleRecord");
    assert_eq!(code(&on), 100, "{on}");
    assert_eq!(data(&on)["outputActive"], true);
    assert!(s.engine.get_output_stats().recording.live);
    let off = ws.call0("ToggleRecord");
    assert_eq!(code(&off), 100, "{off}");
    assert_eq!(data(&off)["outputActive"], false);
    assert!(!s.engine.get_output_stats().recording.live);
}

#[cfg(unix)]
#[test]
fn record_status_reports_pause() {
    let dir = tempfile::tempdir().unwrap();
    let (s, mut ws, _path) = record_srv(dir.path());
    assert_eq!(code(&ws.call0("StartRecord")), 100);
    s.engine.pause_recording().unwrap();
    let status = ws.call0("GetRecordStatus");
    assert_eq!(data(&status)["outputActive"], true);
    assert_eq!(data(&status)["outputPaused"], true);
    assert_eq!(code(&ws.call0("StopRecord")), 100);
}

#[cfg(unix)]
#[test]
fn server_stop_keeps_recording_running() {
    let dir = tempfile::tempdir().unwrap();
    let (s, mut ws, _path) = record_srv(dir.path());
    assert_eq!(code(&ws.call0("StartRecord")), 100);
    s.mgr.stop();
    assert!(s.engine.get_output_stats().recording.live, "WS 停止で録画を止めてはいけない");
    s.engine.stop_recording().unwrap();
}

// ================================================================ F. 並行性・状態

#[test]
fn requests_from_two_clients_are_serialized() {
    let s = srv(None);
    let input = first_input(&s.engine);
    let initial = input.muted;
    let handles: Vec<_> = ["A", "B"]
        .into_iter()
        .map(|tag| {
            let port = s.port;
            let name = input.name.clone();
            std::thread::spawn(move || {
                let mut ws = Ws::connect_identified(port, None);
                (0..25)
                    .map(|i| {
                        let id = format!("{tag}-{i}");
                        // request() が requestId の一致を検証する
                        let reply = ws.request("ToggleInputMute", &id, Some(json!({"inputName": name})));
                        code(&reply)
                    })
                    .collect::<Vec<i64>>()
            })
        })
        .collect();
    let codes: Vec<i64> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
    assert_eq!(codes.len(), 50);
    assert!(codes.iter().all(|c| *c == 100), "{codes:?}");
    assert_eq!(first_input(&s.engine).muted, initial, "50 回のトグルで元に戻る");
}

#[test]
fn responses_preserve_request_order_per_connection() {
    let (_s, mut ws) = identified();
    let mut batch = Vec::new();
    for i in 0..20 {
        let message = json!({"op": 6, "d": {"requestType": "GetVersion", "requestId": i.to_string()}});
        batch.extend(build_frame(0x81, message.to_string().as_bytes(), true));
    }
    ws.write(&batch);
    for i in 0..20 {
        let reply = ws.recv_json();
        assert_eq!(reply["op"], 7);
        assert_eq!(reply["d"]["requestId"], i.to_string().as_str(), "応答順が入れ替わった");
        assert_eq!(code(&reply["d"]), 100);
    }
}

#[test]
fn revision_increments_only_on_successful_mutations() {
    let (s, mut ws) = identified();
    let input = first_input(&s.engine);
    let base = s.mgr.status().revision;

    ws.call0("GetVersion");
    ws.call0("GetSceneList");
    let failed = ws.call("SetCurrentProgramScene", json!({"sceneName": "No Such Scene"}));
    assert_eq!(code(&failed), 600);
    assert_eq!(s.mgr.status().revision, base, "読み取りと失敗では revision が動かない");

    let set = ws.call("SetStudioModeEnabled", json!({"studioModeEnabled": true}));
    assert_eq!(code(&set), 100);
    let after_set = wait_status(&s.mgr, "revision が増える", |st| st.revision > base).revision;

    let toggle = ws.call("ToggleInputMute", json!({"inputName": input.name}));
    assert_eq!(code(&toggle), 100);
    wait_status(&s.mgr, "revision がさらに増える", |st| st.revision > after_set);
}

#[test]
fn closing_one_client_does_not_affect_another() {
    let s = srv(None);
    let a = Ws::connect_identified(s.port, None);
    let mut b = Ws::connect_identified(s.port, None);
    drop(a);
    let reply = b.call0("GetVersion");
    assert_eq!(code(&reply), 100);
}
