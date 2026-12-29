//! Local, single-request HTTP server for the Companion Deck.
use crate::{
    engine::{epoch_ms, lock, missing, StudioEngine, StudioResult},
    obs_ws::sha256,
    signaling::{matches_token, token},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use flat_core::{HighlightMarker, RecordFormat};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const DEFAULT_PORT: u16 = 4466;
const STOPPED: &str = "Companion Deck is not running";
const START_FAILED: &str = "Cannot start companion server";
const NO_LAN: &str = "LAN address unavailable";
const WRITE_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompanionConfig {
    pub port: u16,
    pub allow_lan: bool,
    pub allow_output_control: bool,
    pub io_timeout: Duration,
    pub auth_failure_delay: Duration,
}
impl CompanionConfig {
    pub fn new(port: u16, allow_lan: bool, allow_output_control: bool) -> StudioResult<Self> {
        if (1..1024).contains(&port) {
            return Err("Invalid companion port".into());
        }
        Ok(Self {
            port,
            allow_lan,
            allow_output_control,
            io_timeout: Duration::from_secs(5),
            auth_failure_delay: Duration::from_millis(200),
        })
    }
    pub fn ephemeral() -> Self {
        Self::new(0, false, false).unwrap()
    }
}

#[derive(Default, Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompanionStatus {
    pub running: bool,
    pub port: Option<u16>,
    pub address: Option<String>,
    pub allow_lan: bool,
    pub allow_output_control: bool,
    pub client_active: bool,
    pub revision: u64,
    pub last_recording_path: Option<String>,
    pub last_error: Option<String>,
}
#[derive(Clone, Serialize)]
pub struct CompanionAccess {
    pub url: String,
}
impl std::fmt::Debug for CompanionAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompanionAccess")
            .field("url", &"***")
            .finish()
    }
}

#[derive(Default)]
struct History {
    revision: AtomicU64,
    sequence: AtomicU64,
    recording: Mutex<Option<String>>,
}
struct Auth {
    secret: Option<String>,
    active: Option<Instant>,
}
struct Session {
    config: CompanionConfig,
    address: Option<String>,
    auth: Mutex<Auth>,
    stopping: AtomicBool,
    history: Arc<History>,
    error: Mutex<Option<String>>,
    slides: Mutex<()>,
    output: Mutex<()>,
    engine: Arc<StudioEngine>,
}
struct Server {
    session: Arc<Session>,
    handle: JoinHandle<()>,
}
#[derive(Default)]
pub struct CompanionManager {
    lifecycle: Mutex<()>,
    server: Mutex<Option<Server>>,
    history: Arc<History>,
}

fn lan_address(ip: Ipv4Addr) -> Option<Ipv4Addr> {
    (ip.is_private() || ip.is_link_local()).then_some(ip)
}
fn detect_lan() -> Option<Ipv4Addr> {
    let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    udp.connect("192.0.2.1:9").ok()?;
    match udp.local_addr().ok()? {
        SocketAddr::V4(addr) => lan_address(*addr.ip()),
        _ => None,
    }
}
fn allowed_peer(ip: Ipv4Addr, lan: bool) -> bool {
    ip.is_loopback() || (lan && lan_address(ip).is_some())
}
fn allowed_host(host: &str, local: SocketAddr, lan: bool) -> bool {
    let port = local.port();
    host == format!("localhost:{port}")
        || host == format!("127.0.0.1:{port}")
        || (lan && host == local.to_string())
}

impl CompanionManager {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn start(
        &self,
        engine: Arc<StudioEngine>,
        config: CompanionConfig,
    ) -> StudioResult<CompanionStatus> {
        self.start_with(engine, config, detect_lan)
    }
    fn start_with(
        &self,
        engine: Arc<StudioEngine>,
        mut config: CompanionConfig,
        lan: fn() -> Option<Ipv4Addr>,
    ) -> StudioResult<CompanionStatus> {
        let _guard = lock(&self.lifecycle);
        let mut slot = lock(&self.server);
        if slot.is_some() {
            return Err("Companion Deck is already running".into());
        }
        CompanionConfig::new(config.port, config.allow_lan, config.allow_output_control)?;
        let secret = token().map_err(|_| START_FAILED)?;
        let ip = if config.allow_lan {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        let listener = TcpListener::bind((ip, config.port)).map_err(|_| START_FAILED)?;
        listener.set_nonblocking(true).map_err(|_| START_FAILED)?;
        config.port = listener.local_addr().map_err(|_| START_FAILED)?.port();
        let address = if config.allow_lan { lan() } else { Some(ip) }
            .map(|ip| format!("{ip}:{}", config.port));
        let session = Arc::new(Session {
            config,
            address,
            auth: Mutex::new(Auth {
                secret: Some(secret),
                active: None,
            }),
            stopping: AtomicBool::new(false),
            history: self.history.clone(),
            error: Mutex::default(),
            slides: Mutex::default(),
            output: Mutex::default(),
            engine,
        });
        let worker = session.clone();
        let handle = thread::Builder::new()
            .spawn(move || accept(listener, worker))
            .map_err(|_| START_FAILED)?;
        *slot = Some(Server { session, handle });
        drop(slot);
        Ok(self.status())
    }
    pub fn status(&self) -> CompanionStatus {
        let server = lock(&self.server);
        let mut status = CompanionStatus {
            revision: self.history.revision.load(Ordering::Acquire),
            last_recording_path: lock(&self.history.recording).clone(),
            ..Default::default()
        };
        if let Some(server) = server.as_ref() {
            let s = &server.session;
            status.running = true;
            status.port = Some(s.config.port);
            status.address = s.address.clone();
            status.allow_lan = s.config.allow_lan;
            status.allow_output_control = s.config.allow_output_control;
            status.client_active = lock(&s.auth)
                .active
                .is_some_and(|t| t.elapsed() <= Duration::from_secs(5));
            status.last_error = lock(&s.error).clone();
        }
        status
    }
    pub fn access(&self) -> StudioResult<CompanionAccess> {
        let server = lock(&self.server);
        let s = &server.as_ref().ok_or(STOPPED)?.session;
        let address = s.address.as_ref().ok_or(NO_LAN)?;
        let auth = lock(&s.auth);
        let secret = auth.secret.as_ref().ok_or("Token unavailable")?;
        Ok(CompanionAccess {
            url: format!("http://{address}/#token={secret}"),
        })
    }
    pub fn rotate_token(&self) -> StudioResult<CompanionStatus> {
        self.rotate_with(token)
    }
    fn rotate_with(&self, generate: fn() -> StudioResult<String>) -> StudioResult<CompanionStatus> {
        let _guard = lock(&self.lifecycle);
        {
            let server = lock(&self.server);
            let mut auth = lock(&server.as_ref().ok_or(STOPPED)?.session.auth);
            auth.active = None;
            auth.secret = None;
            auth.secret = Some(generate().map_err(|_| "Token generation failed")?);
        }
        Ok(self.status())
    }
    pub fn stop(&self) -> CompanionStatus {
        let _guard = lock(&self.lifecycle);
        let server = lock(&self.server).take();
        if let Some(server) = server {
            server.session.stopping.store(true, Ordering::Release);
            lock(&server.session.auth).secret = None;
            server.handle.thread().unpark();
            let _ = server.handle.join();
        }
        self.status()
    }
}
impl Drop for CompanionManager {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
struct Connections(Mutex<HashMap<Ipv4Addr, usize>>);
struct Slot {
    connections: Arc<Connections>,
    ip: Ipv4Addr,
}
impl Connections {
    fn acquire(self: &Arc<Self>, ip: Ipv4Addr) -> Option<Slot> {
        let mut counts = lock(&self.0);
        if counts.values().sum::<usize>() >= 16 || counts.get(&ip).copied().unwrap_or(0) >= 8 {
            return None;
        }
        *counts.entry(ip).or_default() += 1;
        Some(Slot {
            connections: self.clone(),
            ip,
        })
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = lock(&self.connections.0);
        if let Some(n) = counts.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}
fn accept(listener: TcpListener, session: Arc<Session>) {
    let connections = Arc::new(Connections::default());
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !session.stopped() {
        workers.retain(|w| !w.is_finished());
        let (mut socket, peer) = match listener.accept() {
            Ok(pair) => pair,
            Err(_) => {
                thread::park_timeout(Duration::from_millis(5));
                continue;
            }
        };
        let SocketAddr::V4(peer) = peer else { continue };
        if !allowed_peer(*peer.ip(), session.config.allow_lan)
            || socket.set_nonblocking(false).is_err()
        {
            continue;
        }
        let Some(slot) = connections.acquire(*peer.ip()) else {
            respond(&mut socket, Err((429, "too_many_requests")));
            continue;
        };
        let s = session.clone();
        let started = Instant::now();
        if let Ok(handle) = thread::Builder::new().spawn(move || {
            let _slot = slot;
            let result = handle_request(&mut socket, &s, started);
            if matches!(result, Err(UNAUTHORIZED)) {
                let wait = Instant::now();
                while !s.stopped() && wait.elapsed() < s.config.auth_failure_delay {
                    thread::sleep(
                        s.config
                            .auth_failure_delay
                            .saturating_sub(wait.elapsed())
                            .min(Duration::from_millis(20)),
                    );
                }
            }
            if !s.stopped() {
                respond(&mut socket, result);
            }
        }) {
            workers.push(handle);
        }
    }
    for worker in workers {
        let _ = worker.join();
    }
}

type Failure = (u16, &'static str);
type Http<T> = Result<T, Failure>;
const BAD: Failure = (400, "bad_request");
const UNAUTHORIZED: Failure = (401, "unauthorized");
const FORBIDDEN: Failure = (403, "forbidden");
const TIMEOUT: Failure = (408, "timeout");
const MISSING: Failure = (404, "not_found");
const FAILED: Failure = (500, "action_failed");

enum Reply {
    Page,
    Json(String),
}

fn page() -> &'static (String, String) {
    static PAGE: OnceLock<(String, String)> = OnceLock::new();
    PAGE.get_or_init(|| {
        // CSP hashes are over the HTML parser's normalized line endings.
        let css = include_str!("companion/deck.css").replace("\r\n", "\n");
        let js = include_str!("companion/deck.js").replace("\r\n", "\n");
        let html = include_str!("companion/deck.html")
            .replace("/*STYLE*/", &css)
            .replace("/*SCRIPT*/", &js);
        let csp = format!(
            "X-Frame-Options: DENY\r\n\
             Content-Security-Policy: default-src 'none'; script-src 'sha256-{}'; \
             style-src 'sha256-{}'; connect-src 'self'; img-src data:; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n",
            STANDARD.encode(sha256(js.as_bytes())),
            STANDARD.encode(sha256(css.as_bytes()))
        );
        (html, csp)
    })
}

fn respond(socket: &mut TcpStream, result: Http<Reply>) {
    let json = "application/json; charset=utf-8";
    let owned;
    let (code, kind, extra, body) = match result {
        Ok(Reply::Page) => {
            let (html, csp) = page();
            (200, "text/html; charset=utf-8", csp.as_str(), html.as_str())
        }
        Ok(Reply::Json(data)) => {
            owned = data;
            (200, json, "", owned.as_str())
        }
        Err((status, error)) => {
            let extra = match (status, error) {
                (429, _) => "Retry-After: 1\r\n",
                (405, "GET") => "Allow: GET\r\n",
                (405, _) => "Allow: POST\r\n",
                _ => "",
            };
            let error = if status == 405 {
                "method_not_allowed"
            } else {
                error
            };
            owned = json!({"error":error}).to_string();
            (status, json, extra, owned.as_str())
        }
    };
    let reason = if code == 200 { "OK" } else { "Error" };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\n{extra}\r\n",
        body.len()
    );
    let started = Instant::now();
    for mut part in [head.as_bytes(), body.as_bytes()] {
        while !part.is_empty() {
            let left = WRITE_TIMEOUT.saturating_sub(started.elapsed());
            if left.is_zero() || socket.set_write_timeout(Some(left)).is_err() {
                return;
            }
            match socket.write(part) {
                Ok(0) | Err(_) => return,
                Ok(n) => part = &part[n..],
            }
        }
    }
    let _ = socket.shutdown(Shutdown::Write);
    // Bound the drain of an unfinished upload, including for a trickling peer.
    if code >= 400 {
        let start = Instant::now();
        let mut buf = [0; 4096];
        let mut rest = &mut buf[..];
        while !rest.is_empty() {
            let time = WRITE_TIMEOUT.saturating_sub(start.elapsed());
            if time.is_zero() || socket.set_read_timeout(Some(time)).is_err() {
                break;
            }
            match socket.read(rest) {
                Ok(0) | Err(_) => break,
                Ok(n) => rest = &mut rest[n..],
            }
        }
    }
}

type Headers<'a> = HashMap<String, &'a str>;
fn valid_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}
fn parse(head: &[u8]) -> Http<(&str, &str, Headers<'_>)> {
    let mut lines = std::str::from_utf8(head).map_err(|_| BAD)?.split("\r\n");
    let mut parts = lines.next().ok_or(BAD)?.split(' ');
    let method = parts.next().ok_or(BAD)?;
    let path = parts.next().ok_or(BAD)?;
    if !valid_token(method)
        || !path.starts_with('/')
        || !path.bytes().all(|b| b.is_ascii_graphic() && b != b'#')
        || parts.next() != Some("HTTP/1.1")
        || parts.next().is_some()
    {
        return Err(BAD);
    }
    let mut headers = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(BAD)?;
        let key = name.to_ascii_lowercase();
        if !valid_token(name)
            || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
            || key == "transfer-encoding"
        {
            return Err(BAD);
        }
        if matches!(
            key.as_str(),
            "host"
                | "origin"
                | "authorization"
                | "x-deck-token"
                | "content-length"
                | "content-type"
        ) && headers.contains_key(&key)
        {
            return Err(BAD);
        }
        headers.insert(key, value.trim_matches([' ', '\t']));
    }
    Ok((method, path, headers))
}

impl Session {
    fn stopped(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }
    fn authenticate(&self, h: &Headers) -> Http<()> {
        let mut auth = lock(&self.auth);
        let expected = auth.secret.as_deref().ok_or(UNAUTHORIZED)?;
        let deck = h.get("x-deck-token");
        let bearer = h.get("authorization");
        if (deck.is_none() && bearer.is_none())
            || deck.is_some_and(|v| !matches_token(expected, v))
            || bearer.is_some_and(|v| {
                !v.split_once(' ').is_some_and(|(k, v)| {
                    k.eq_ignore_ascii_case("bearer") && matches_token(expected, v)
                })
            })
        {
            return Err(UNAUTHORIZED);
        }
        auth.active = Some(Instant::now());
        Ok(())
    }
    fn read(&self, socket: &mut TcpStream, started: Instant, buf: &mut [u8]) -> Http<usize> {
        loop {
            let left = self.config.io_timeout.saturating_sub(started.elapsed());
            if left.is_zero() || self.stopped() {
                return Err(TIMEOUT);
            }
            socket
                .set_read_timeout(Some(left.min(Duration::from_millis(50))))
                .map_err(|_| BAD)?;
            match socket.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Err(_) | Ok(0) => return Err(BAD),
                Ok(_) if started.elapsed() > self.config.io_timeout => return Err(TIMEOUT),
                Ok(n) => return Ok(n),
            }
        }
    }
    fn state(&self) -> Reply {
        let revision = self.history.revision.load(Ordering::Acquire);
        let mut state = json!(self.engine.companion_state());
        state["revision"] = json!(revision);
        state["permissions"] = json!({"outputControl":self.config.allow_output_control});
        Reply::Json(state.to_string())
    }
}

fn handle_request(socket: &mut TcpStream, s: &Session, started: Instant) -> Http<Reply> {
    let mut buf = [0; 8192];
    let mut used: usize = 0;
    let end = loop {
        let from = used.saturating_sub(3);
        used += s.read(socket, started, &mut buf[used..])?;
        if let Some(i) = buf[from..used].windows(4).position(|w| w == b"\r\n\r\n") {
            break from + i;
        }
        if used == buf.len() {
            return Err((431, "header_too_large"));
        }
    };
    let (method, path, h) = parse(&buf[..end])?;
    let host = h.get("host").ok_or(BAD)?;
    if !allowed_host(
        host,
        socket.local_addr().map_err(|_| BAD)?,
        s.config.allow_lan,
    ) || h
        .get("origin")
        .is_some_and(|o| *o != format!("http://{host}"))
    {
        return Err(FORBIDDEN);
    }
    if path.starts_with("/api/") {
        s.authenticate(&h)?;
    }
    match path {
        "/" | "/api/state" if method != "GET" => return Err((405, "GET")),
        "/" => return Ok(Reply::Page),
        "/api/state" => return Ok(s.state()),
        "/api/action" if method != "POST" => return Err((405, "POST")),
        "/api/action" => (),
        _ => return Err(MISSING),
    }
    let mut kind = h
        .get("content-type")
        .copied()
        .unwrap_or_default()
        .split(';')
        .map(str::trim);
    if !kind
        .next()
        .unwrap_or_default()
        .eq_ignore_ascii_case("application/json")
        || kind
            .next()
            .is_some_and(|v| !v.eq_ignore_ascii_case("charset=utf-8"))
        || kind.next().is_some()
    {
        return Err((415, "unsupported_media_type"));
    }
    let length = h.get("content-length").ok_or((411, "length_required"))?;
    if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BAD);
    }
    let length = length.parse::<usize>().unwrap_or(usize::MAX);
    if length > 4096 {
        return Err((413, "payload_too_large"));
    }
    let mut body = buf[end + 4..used].to_vec();
    let mut received = body.len();
    body.resize(length, 0);
    while received < length {
        received += s.read(socket, started, &mut body[received..])?;
    }
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| BAD)?;
    if !value.is_object() {
        return Err(BAD);
    }
    let action: Action = serde_json::from_value(value).map_err(|_| BAD)?;
    let revision = s.execute(action, &h, s.engine.as_ref())?;
    Ok(Reply::Json(
        json!({"ok":true,"revision":revision}).to_string(),
    ))
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Action {
    SelectSlide {
        slide_id: String,
    },
    SetAudioMuted {
        source_id: String,
        muted: bool,
    },
    PlaySound {
        pad_id: String,
    },
    AddMarker {
        #[serde(default)]
        label: String,
    },
    PinComment {
        comment_id: String,
        pinned: bool,
    },
    StartRecording {
        #[serde(default)]
        confirm: bool,
    },
    StopRecording {
        #[serde(default)]
        confirm: bool,
    },
    StartStreaming {
        #[serde(default)]
        confirm: bool,
    },
    StopStreaming {
        #[serde(default)]
        confirm: bool,
    },
}

struct OutputState {
    recording: bool,
    streaming: bool,
    startable: bool,
    path: String,
    format: RecordFormat,
    split: bool,
}
trait DeckOutput {
    fn state(&self) -> OutputState;
    fn record(&self, path: PathBuf) -> StudioResult<PathBuf>;
    fn stop_record(&self) -> StudioResult<()>;
    fn stream(&self) -> StudioResult<()>;
    fn stop_stream(&self) -> StudioResult<()>;
}
impl DeckOutput for StudioEngine {
    fn state(&self) -> OutputState {
        let stats = self.get_output_stats();
        let scene = lock(&self.scene);
        let config = &scene.project.output;
        OutputState {
            recording: stats.recording.live,
            streaming: stats.streaming.live,
            startable: crate::engine::stream_configured(config.rtmp_url.as_deref()),
            path: config.record_path.clone(),
            format: config.record_format,
            split: config.split_minutes > 0 || config.split_size_mb > 0,
        }
    }
    fn record(&self, path: PathBuf) -> StudioResult<PathBuf> {
        self.start_recording(Some(path.clone())).map(|stats| {
            stats
                .recording_files
                .first()
                .map_or(path, |file| PathBuf::from(&file.path))
        })
    }
    fn stop_record(&self) -> StudioResult<()> {
        self.stop_recording().map(drop)
    }
    fn stream(&self) -> StudioResult<()> {
        self.start_streaming(None).map(drop)
    }
    fn stop_stream(&self) -> StudioResult<()> {
        self.stop_streaming().map(drop)
    }
}

#[cfg(test)]
fn reserve_recording_path(
    configured: &str,
    format: RecordFormat,
    stamp_ms: u64,
) -> StudioResult<PathBuf> {
    recording_path(configured, format, stamp_ms, false)
}

fn recording_path(
    configured: &str,
    format: RecordFormat,
    stamp_ms: u64,
    split: bool,
) -> StudioResult<PathBuf> {
    const ERROR: &str = "Cannot reserve recording";
    let configured = std::path::absolute(configured).map_err(|_| ERROR)?;
    let parent = configured.parent().ok_or(ERROR)?;
    let ext = format.extension();
    let stem = match configured
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or(ERROR)?
    {
        "recording" => "flat-stream",
        other => other,
    };
    for i in 0..=999 {
        let suffix = if i == 0 {
            String::new()
        } else {
            format!("-{i}")
        };
        let path = parent.join(format!("{stem}-{stamp_ms}{suffix}.{ext}"));
        if split {
            return Ok(path);
        }
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => break,
        }
    }
    Err(ERROR.into())
}

impl Session {
    fn execute(&self, action: Action, headers: &Headers, output: &dyn DeckOutput) -> Http<u64> {
        use Action::*;
        let target = match &action {
            SelectSlide { slide_id } => Some(("slide", slide_id)),
            SetAudioMuted { source_id, .. } => Some(("audio source", source_id)),
            PlaySound { pad_id } => Some(("sound pad", pad_id)),
            PinComment { comment_id, .. } => Some(("comment", comment_id)),
            AddMarker { label } => {
                if label.chars().count() > 80 {
                    return Err(BAD);
                }
                None
            }
            StartRecording { confirm }
            | StopRecording { confirm }
            | StartStreaming { confirm }
            | StopStreaming { confirm } => {
                if !self.config.allow_output_control {
                    return Err((403, "output_control_disabled"));
                }
                if !confirm {
                    return Err((400, "confirmation_required"));
                }
                None
            }
        };
        if target.is_some_and(|(_, id)| id.is_empty() || id.len() > 256) {
            return Err(BAD);
        }
        let slide = matches!(action, SelectSlide { .. });
        let is_output = target.is_none() && !matches!(action, AddMarker { .. });
        let _slide = slide.then(|| lock(&self.slides));
        // Admission happens after waiting for any preceding slide switch.
        self.authenticate(headers)?;
        let _output = if is_output {
            Some(match self.output.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Err((409, "busy")),
            })
        } else {
            None
        };
        let engine = &self.engine;
        let result = match &action {
            SelectSlide { slide_id } => engine.select_slide(slide_id).map(|_| {
                if engine.get_studio_mode().enabled {
                    engine.transition_to_program(None, None);
                }
            }),
            SetAudioMuted { source_id, muted } => engine
                .set_audio_source_muted(source_id, Some(*muted))
                .map(drop),
            PlaySound { pad_id } => engine.play_sound_pad(pad_id.clone()),
            PinComment { comment_id, pinned } => engine.pin_comment_exclusive(comment_id, *pinned),
            AddMarker { label } => {
                let (count, seconds) = {
                    let scene = lock(&engine.scene);
                    (
                        scene.project.highlights.len(),
                        scene.project.output.replay_buffer_seconds,
                    )
                };
                let label = label.trim();
                let seq = self.history.sequence.fetch_add(1, Ordering::Relaxed);
                engine
                    .add_highlight_marker(HighlightMarker {
                        id: format!("deck-{}-{seq}", epoch_ms()),
                        timestamp_ms: 0,
                        duration_ms: u64::from(seconds) * 1000,
                        label: if label.is_empty() {
                            format!("ハイライト {}", count + 1)
                        } else {
                            label.into()
                        },
                    })
                    .map(drop)
            }
            _ => {
                let state = output.state();
                match action {
                    StartRecording { .. } if !state.recording => self.record(output, &state),
                    StopRecording { .. } if state.recording => output.stop_record(),
                    StartStreaming { .. } if !state.streaming => {
                        if !state.startable {
                            return Err((409, "stream_not_configured"));
                        }
                        output.stream()
                    }
                    StopStreaming { .. } if state.streaming => output.stop_stream(),
                    _ => return Err((409, "conflict")),
                }
            }
        };
        if let Err(error) = result {
            if target.is_some_and(|(kind, id)| error == missing(kind, id)) {
                return Err(MISSING);
            }
            if is_output && error == "Output is already running" {
                return Err((409, "conflict"));
            }
            *lock(&self.error) = Some("Companion action failed".into());
            return Err(FAILED);
        }
        *lock(&self.error) = None;
        let revision = &self.history.revision;
        Ok(if matches!(action, PlaySound { .. }) {
            revision.load(Ordering::Acquire)
        } else {
            revision.fetch_add(1, Ordering::AcqRel) + 1
        })
    }
    fn record(&self, output: &dyn DeckOutput, state: &OutputState) -> StudioResult<()> {
        let path = recording_path(&state.path, state.format, epoch_ms(), state.split)?;
        let path = output.record(path.clone()).inspect_err(|_| {
            if !state.split && path.metadata().is_ok_and(|m| m.len() == 0) {
                let _ = fs::remove_file(&path);
            }
        })?;
        *lock(&self.history.recording) = Some(path.to_string_lossy().into_owned());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn setup() -> (CompanionManager, Arc<Session>, String) {
        setup_with_delay(Duration::ZERO)
    }
    fn setup_with_delay(auth_failure_delay: Duration) -> (CompanionManager, Arc<Session>, String) {
        let manager = CompanionManager::new();
        let config = CompanionConfig {
            allow_output_control: true,
            auth_failure_delay,
            ..CompanionConfig::ephemeral()
        };
        manager
            .start(Arc::new(StudioEngine::new()), config)
            .unwrap();
        let session = lock(&manager.server).as_ref().unwrap().session.clone();
        let key = manager
            .access()
            .unwrap()
            .url
            .split_once('=')
            .unwrap()
            .1
            .to_owned();
        (manager, session, key)
    }
    fn headers(key: &str) -> Headers<'_> {
        HashMap::from([("x-deck-token".into(), key)])
    }
    fn connect(session: &Session) -> TcpStream {
        let port = session.config.port;
        let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
    }
    fn get_state(session: &Session, key: &str) -> String {
        let port = session.config.port;
        let mut socket = connect(session);
        write!(
            socket,
            "GET /api/state HTTP/1.1\r\nHost: localhost:{port}\r\nX-Deck-Token: {key}\r\n\r\n"
        )
        .unwrap();
        let mut data = String::new();
        socket.read_to_string(&mut data).unwrap();
        data
    }

    fn action_headers(session: &Session, key: &str, body: &str) -> TcpStream {
        let mut socket = connect(session);
        write!(socket, "POST /api/action HTTP/1.1\r\nHost: localhost:{}\r\nX-Deck-Token: {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", session.config.port, body.len()).unwrap();
        socket
    }

    #[test]
    fn non_object_actions_are_rejected_before_execution() {
        let (manager, s, key) = setup();
        for body in [
            "[]",
            r#"[{"type":"add_marker"}]"#,
            r#"["add_marker"]"#,
            r#"["set_audio_muted","mic",true]"#,
            "null",
            "true",
            "42",
            r#""add_marker""#,
        ] {
            let mut socket = action_headers(&s, &key, body);
            socket.write_all(body.as_bytes()).unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 400 "), "{body}");
            assert!(response.ends_with(r#"{"error":"bad_request"}"#));
        }
        assert_eq!(manager.status().revision, 0);
        assert!(s.engine.get_project().highlights.is_empty());
    }

    #[test]
    fn revoked_token_gets_delayed_unauthorized_even_when_output_is_busy() {
        let delay = Duration::from_millis(50);
        let (manager, s, key) = setup_with_delay(delay);
        let _busy = lock(&s.output);
        let body = r#"{"type":"stop_recording","confirm":true}"#;
        let mut socket = action_headers(&s, &key, body);
        // Wait for header authentication before rotating during the upload.
        let start = Instant::now();
        while !manager.status().client_active {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(1));
        }
        manager.rotate_token().unwrap();
        let sent = Instant::now();
        socket.write_all(body.as_bytes()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 401 "));
        assert!(response.ends_with(r#"{"error":"unauthorized"}"#));
        assert!(sent.elapsed() >= delay);
        assert_eq!(manager.status().revision, 0);
    }

    #[test]
    fn lan_host_uses_connection_local_address() {
        let addr = "192.168.2.1:4466".parse().unwrap();
        assert!(allowed_host("192.168.2.1:4466", addr, true));
        assert!(!allowed_host("192.168.2.1:4466", addr, false));
        assert!(!allowed_host("192.168.2.2:4466", addr, true));
    }
    #[test]
    fn peer_filter_allows_only_private_ranges_in_lan_mode() {
        for ip in [
            "10.0.0.0",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.0.0",
            "192.168.255.255",
            "169.254.0.0",
            "169.254.255.255",
        ] {
            assert!(allowed_peer(ip.parse().unwrap(), true));
            assert!(!allowed_peer(ip.parse().unwrap(), false));
        }
        for ip in [
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.1",
            "192.167.255.255",
            "192.169.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "100.64.0.1",
        ] {
            assert!(!allowed_peer(ip.parse().unwrap(), true));
        }
        assert!(allowed_peer(Ipv4Addr::LOCALHOST, true));
        assert!(allowed_peer(Ipv4Addr::LOCALHOST, false));
    }
    #[test]
    fn rotate_rng_failure_fails_closed() {
        let (manager, s, key) = setup();
        assert!(manager.rotate_with(|| Err("failure".into())).is_err());
        assert!(manager.access().is_err());
        assert!(get_state(&s, &key).starts_with("HTTP/1.1 401 "));
        manager.rotate_token().unwrap();
        assert!(manager.access().is_ok());
    }
    #[test]
    fn lan_address_rejects_unspecified_public_and_loopback() {
        for ip in ["0.0.0.0", "8.8.8.8", "127.0.0.1"] {
            assert_eq!(lan_address(ip.parse().unwrap()), None);
        }
        let m = CompanionManager::new();
        let status = m
            .start_with(
                Arc::new(StudioEngine::new()),
                CompanionConfig::new(0, true, false).unwrap(),
                || None,
            )
            .unwrap();
        assert_eq!(status.address, None);
        assert_eq!(m.access().unwrap_err(), "LAN address unavailable");
    }

    struct Fake {
        dir: PathBuf,
        calls: Mutex<Vec<&'static str>>,
        path: Mutex<Option<PathBuf>>,
        failure: Option<bool>,
        barrier: Option<Barrier>,
    }
    impl Fake {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("flat-deck-{}", token().unwrap()));
            fs::create_dir(&dir).unwrap();
            Self {
                dir,
                calls: Mutex::default(),
                path: Mutex::default(),
                failure: None,
                barrier: None,
            }
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    impl DeckOutput for Fake {
        fn state(&self) -> OutputState {
            let calls = lock(&self.calls);
            OutputState {
                recording: calls.contains(&"record"),
                streaming: calls.contains(&"stream"),
                startable: true,
                path: self
                    .dir
                    .join("recording.mp4")
                    .to_string_lossy()
                    .into_owned(),
                format: RecordFormat::Mp4,
                split: false,
            }
        }
        fn record(&self, path: PathBuf) -> StudioResult<PathBuf> {
            assert!(path.is_absolute() && path.exists());
            *lock(&self.path) = Some(path.clone());
            lock(&self.calls).push("record");
            if let Some(write) = self.failure {
                if write {
                    fs::write(path, "data").unwrap();
                }
                return Err("rtmp://secret /private/path".into());
            }
            Ok(path)
        }
        fn stop_record(&self) -> StudioResult<()> {
            if let Some(b) = &self.barrier {
                b.wait();
                b.wait();
            }
            lock(&self.calls).push("stop_record");
            Ok(())
        }
        fn stream(&self) -> StudioResult<()> {
            lock(&self.calls).push("stream");
            Ok(())
        }
        fn stop_stream(&self) -> StudioResult<()> {
            lock(&self.calls).push("stop_stream");
            Ok(())
        }
    }
    #[test]
    fn output_success_paths_call_port_once() {
        let (manager, s, key) = setup();
        let fake = Fake::new();
        for (i, action) in [
            Action::StartRecording { confirm: true },
            Action::StopRecording { confirm: true },
            Action::StartStreaming { confirm: true },
            Action::StopStreaming { confirm: true },
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(s.execute(action, &headers(&key), &fake), Ok(i as u64 + 1));
        }
        assert_eq!(
            *lock(&fake.calls),
            ["record", "stop_record", "stream", "stop_stream"]
        );
        assert_eq!(
            PathBuf::from(manager.status().last_recording_path.unwrap()),
            *lock(&fake.path).as_ref().unwrap()
        );
    }
    #[test]
    fn concurrent_output_action_returns_busy() {
        let (_manager, s, key) = setup();
        let mut fake = Fake::new();
        fake.barrier = Some(Barrier::new(2));
        lock(&fake.calls).push("record");
        let stop = || {
            s.execute(
                Action::StopRecording { confirm: true },
                &headers(&key),
                &fake,
            )
        };
        thread::scope(|scope| {
            let first = scope.spawn(stop);
            let gate = fake.barrier.as_ref().unwrap();
            gate.wait();
            let busy = stop();
            let response = get_state(&s, &key);
            gate.wait();
            assert_eq!(busy, Err((409, "busy")));
            assert!(response.starts_with("HTTP/1.1 200 "));
            assert_eq!(first.join().unwrap(), Ok(1));
        });
    }
    #[test]
    fn engine_error_is_replaced_with_fixed_code() {
        let (manager, s, key) = setup();
        let mut fake = Fake::new();
        fake.failure = Some(false);
        assert_eq!(
            s.execute(
                Action::StartRecording { confirm: true },
                &headers(&key),
                &fake
            ),
            Err((500, "action_failed"))
        );
        assert_eq!(
            manager.status().last_error.as_deref(),
            Some("Companion action failed")
        );
        assert_eq!(manager.status().revision, 0);
    }
    #[test]
    fn default_recording_path_reserves_in_current_directory() {
        let path = reserve_recording_path("recording.mp4", RecordFormat::Mp4, 1).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(path.parent().unwrap(), std::env::current_dir().unwrap());
    }
    #[test]
    fn recording_path_never_overwrites_existing_file() {
        let fake = Fake::new();
        for (config, stem) in [("recording.mp4", "flat-stream"), ("my.show.mov", "my.show")] {
            let original = fake.dir.join(config);
            fs::write(&original, "original").unwrap();
            let reserve = || {
                reserve_recording_path(original.to_str().unwrap(), RecordFormat::Mkv, 123).unwrap()
            };
            let first = reserve();
            assert_eq!(first, fake.dir.join(format!("{stem}-123.mkv")));
            fs::write(&first, "keep").unwrap();
            assert_eq!(reserve(), fake.dir.join(format!("{stem}-123-1.mkv")));
            assert_eq!(fs::read(first).unwrap(), b"keep");
            assert_eq!(fs::read(original).unwrap(), b"original");
        }
    }
    #[test]
    fn failed_recording_removes_only_empty_reservation() {
        let (manager, s, key) = setup();
        for written in [false, true] {
            let mut fake = Fake::new();
            fake.failure = Some(written);
            assert!(s
                .execute(
                    Action::StartRecording { confirm: true },
                    &headers(&key),
                    &fake
                )
                .is_err());
            assert_eq!(lock(&fake.path).as_ref().unwrap().exists(), written);
            assert!(manager.status().last_recording_path.is_none());
        }
    }
    #[test]
    fn concurrent_slide_actions_do_not_interleave() {
        let (_manager, s, key) = setup();
        s.engine
            .replace_slides(
                vec![
                    flat_core::Slide::new("a", "A"),
                    flat_core::Slide::new("b", "B"),
                ],
                "a",
            )
            .unwrap();
        s.engine.set_studio_mode(true);
        let gate = Barrier::new(2);
        thread::scope(|scope| {
            for id in ["a", "b"] {
                let (s, key, gate) = (&s, &key, &gate);
                scope.spawn(move || {
                    gate.wait();
                    for _ in 0..32 {
                        s.execute(
                            Action::SelectSlide {
                                slide_id: id.into(),
                            },
                            &headers(key),
                            s.engine.as_ref(),
                        )
                        .unwrap();
                        let _guard = lock(&s.slides);
                        let mode = s.engine.get_studio_mode();
                        assert_eq!(mode.selected_slide_id, Some(mode.program_slide_id));
                    }
                });
            }
        });
    }
    #[test]
    fn worker_panic_does_not_leak_connection_slot() {
        let slots = Arc::new(Connections::default());
        let ip = Ipv4Addr::LOCALHOST;
        let slot = slots.acquire(ip).unwrap();
        assert!(thread::spawn(move || {
            let _guard = slot;
            panic!("injected");
        })
        .join()
        .is_err());
        let _full: Vec<_> = (0..8).map(|_| slots.acquire(ip).unwrap()).collect();
        assert!(slots.acquire(ip).is_none());
    }
}
