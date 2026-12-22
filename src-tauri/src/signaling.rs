use crate::{
    engine::{lock, StudioResult},
    obs_ws::{constant_time_eq, sha256},
    updater::valid_url,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fmt,
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const MAX_ROOMS: usize = 4;
pub const MAX_SDP_BYTES: usize = 65_536;
pub const MAX_BODY_BYTES: usize = 131_072;
pub const MAX_HEADER_BYTES: usize = 8192;
pub const MAX_CONNECTIONS: usize = 16;
pub const ROOM_TTL: Duration = Duration::from_secs(600);
pub const ROOM_TOKEN_LEN: usize = 43;
pub const TOKEN_HEADER: &str = "X-Room-Token";
const MISSING: &str = "Signal room not found";
const RELAY_FAILURE: &str = "Signaling relay request failed";

#[derive(Clone, Copy)]
pub struct SignalingConfig {
    pub port: u16,
    pub allow_lan: bool,
    pub room_ttl: Duration,
    pub io_timeout: Duration,
    pub auth_failure_delay: Duration,
}

impl SignalingConfig {
    pub fn new(port: u16, allow_lan: bool) -> StudioResult<Self> {
        if (1..1024).contains(&port) {
            return Err("Invalid signaling port".into());
        }
        Ok(Self {
            port,
            allow_lan,
            ..Self::ephemeral()
        })
    }

    pub fn ephemeral() -> Self {
        Self {
            port: 0,
            allow_lan: false,
            room_ttl: ROOM_TTL,
            io_timeout: Duration::from_secs(5),
            auth_failure_delay: Duration::from_millis(200),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalingStatus {
    pub running: bool,
    pub port: Option<u16>,
    pub address: Option<String>,
    pub allow_lan: bool,
    pub rooms: usize,
    pub connections: usize,
    pub last_error: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalRoom {
    pub room_id: String,
    pub room_token: String,
    pub transport: SignalTransport,
    pub signal_url: String,
    pub expires_at_ms: u64,
}

impl fmt::Debug for SignalRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignalRoom")
            .field("room_id", &self.room_id)
            .field("room_token", &"[redacted]")
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalTransport {
    Local,
    Relay,
}

pub(crate) fn validate_room_id(id: &str) -> StudioResult<()> {
    if (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Ok(())
    } else {
        Err("Invalid room id".into())
    }
}

pub fn validate_sdp(sdp: &str) -> StudioResult<()> {
    if sdp.starts_with("v=0") && sdp.len() <= MAX_SDP_BYTES && !sdp.contains('\0') {
        Ok(())
    } else {
        Err("Invalid SDP".into())
    }
}

pub fn validate_relay_url(url: &str) -> StudioResult<String> {
    if url.len() <= 2048 && !url.contains('?') && valid_url(url, true) {
        Ok(url.trim_end_matches('/').into())
    } else {
        Err("Invalid signaling relay URL".into())
    }
}

pub(crate) fn token() -> StudioResult<String> {
    let mut bytes = [0u8; 32];
    const FAILED: &str = "Room token generation failed";
    #[cfg(unix)]
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| FAILED)?;
    #[cfg(windows)]
    {
        #[link(name = "bcryptprimitives", kind = "raw-dylib")]
        unsafe extern "system" {
            fn ProcessPrng(data: *mut u8, len: usize) -> u32;
        }
        // SAFETY: the buffer is writable for its full length during the synchronous call.
        if unsafe { ProcessPrng(bytes.as_mut_ptr(), bytes.len()) } == 0 {
            return Err(FAILED.into());
        }
    }
    #[cfg(not(any(unix, windows)))]
    return Err(FAILED.into());
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub const MAX_ICE_SERVERS: usize = 4;
pub const MAX_ICE_URLS_PER_SERVER: usize = 4;
pub const MAX_ICE_URLS: usize = 8;
pub const MAX_ICE_URL_BYTES: usize = 256;
pub const MAX_ICE_USERNAME_BYTES: usize = 256;
pub const MAX_ICE_CREDENTIAL_BYTES: usize = 512;
const INVALID_ICE: &str = "Invalid ICE server configuration";

#[derive(Clone, PartialEq, Eq)]
pub struct IceServer {
    urls: Vec<String>,
    username: Option<String>,
    credential: Option<String>,
}

impl fmt::Debug for IceServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IceServer")
            .field("url_count", &self.urls.len())
            .finish()
    }
}

fn valid_ice_url(url: &str) -> bool {
    if url.len() > MAX_ICE_URL_BYTES || !url.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    let turn = matches!(scheme, "turn" | "turns");
    if !turn && !matches!(scheme, "stun" | "stuns") {
        return false;
    }
    let authority = match rest.split_once('?') {
        None => rest,
        Some((a, "transport=udp" | "transport=tcp")) if turn => a,
        _ => return false,
    };
    let suffix = if let Some(ip) = authority.strip_prefix('[') {
        let Some((ip, suffix)) = ip.split_once(']') else {
            return false;
        };
        if ip.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        suffix
    } else {
        let (host, suffix) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
        if !crate::updater::valid_host(host) {
            return false;
        }
        suffix
    };
    suffix.is_empty()
        || suffix.strip_prefix(':').is_some_and(|p| {
            !p.starts_with('0') && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()
        })
}

fn check_ice_limits(servers: &[IceServer]) -> StudioResult<()> {
    if servers.len() > MAX_ICE_SERVERS
        || servers.iter().map(|s| s.urls.len()).sum::<usize>() > MAX_ICE_URLS
    {
        return Err(INVALID_ICE.into());
    }
    Ok(())
}

pub fn parse_ice_servers(value: &Value) -> StudioResult<Vec<IceServer>> {
    let entries = value
        .as_array()
        .filter(|a| a.len() <= MAX_ICE_SERVERS)
        .ok_or(INVALID_ICE)?;
    let mut servers = Vec::new();
    for entry in entries {
        let urls = entry["urls"]
            .as_array()
            .filter(|a| (1..=MAX_ICE_URLS_PER_SERVER).contains(&a.len()))
            .ok_or(INVALID_ICE)?;
        let urls = urls
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|u| valid_ice_url(u))
                    .map(str::to_owned)
                    .ok_or(INVALID_ICE)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let turn = urls.iter().any(|u| u.starts_with("turn"));
        let fields = entry.as_object().ok_or(INVALID_ICE)?;
        if fields.keys().any(|key| {
            key != "urls" && !(turn && matches!(key.as_str(), "username" | "credential"))
        }) {
            return Err(INVALID_ICE.into());
        }
        let auth = |key: &str, limit| -> StudioResult<Option<String>> {
            if !turn {
                return Ok(None);
            }
            let text = entry[key]
                .as_str()
                .filter(|s| (1..=limit).contains(&s.len()) && !s.contains(char::is_control))
                .ok_or(INVALID_ICE)?;
            Ok(Some(text.into()))
        };
        servers.push(IceServer {
            urls,
            username: auth("username", MAX_ICE_USERNAME_BYTES)?,
            credential: auth("credential", MAX_ICE_CREDENTIAL_BYTES)?,
        });
    }
    check_ice_limits(&servers)?;
    Ok(servers)
}

pub(crate) fn attach_ice(body: &mut Value, servers: &[IceServer]) {
    if !servers.is_empty() {
        body["iceServers"] = Value::Array(
            servers
                .iter()
                .map(|s| {
                    let mut entry = json!({"urls":s.urls});
                    if let Some(user) = &s.username {
                        entry["username"] = json!(user);
                        entry["credential"] = json!(s.credential);
                    }
                    entry
                })
                .collect(),
        );
    }
}

struct Room {
    ice: Vec<IceServer>,
    info: SignalRoom,
    created: Instant,
    ttl: Duration,
    revision: u64,
    offer: Option<String>,
    answer: Option<String>,
}

impl Room {
    fn publish(&mut self, sdp: &str) {
        self.revision += 1;
        self.offer = Some(sdp.into());
        self.answer = None;
    }
}

type Rooms = Arc<Mutex<HashMap<String, Room>>>;
fn live(rooms: &Rooms) -> MutexGuard<'_, HashMap<String, Room>> {
    let mut guard = lock(rooms);
    guard.retain(|_, room| room.created.elapsed() < room.ttl);
    guard
}

#[derive(Default)]
struct Runtime {
    stop: AtomicBool,
    connections: AtomicUsize,
}

struct Server {
    config: SignalingConfig,
    address: String,
    runtime: Arc<Runtime>,
    handle: JoinHandle<()>,
}

#[derive(Default)]
pub struct SignalingManager {
    server: Mutex<Option<Server>>,
    rooms: Rooms,
}

impl SignalingManager {
    pub fn start(&self, mut config: SignalingConfig) -> StudioResult<SignalingStatus> {
        SignalingConfig::new(config.port, config.allow_lan)?;
        if lock(&self.server).is_some() {
            return Err("Signaling server already running".into());
        }
        let host = if config.allow_lan {
            "0.0.0.0"
        } else {
            "127.0.0.1"
        };
        let failed = "Cannot start signaling server";
        let listener = TcpListener::bind((host, config.port)).map_err(|_| failed)?;
        listener.set_nonblocking(true).map_err(|_| failed)?;
        let addr = listener.local_addr().map_err(|_| failed)?;
        config.port = addr.port();
        let runtime = Arc::new(Runtime::default());
        let state = runtime.clone();
        let rooms = self.rooms.clone();
        let mut server = lock(&self.server);
        if server.is_some() {
            return Err("Signaling server already running".into());
        }
        let handle = thread::Builder::new()
            .spawn(move || serve(listener, config, state, rooms))
            .map_err(|_| failed)?;
        *server = Some(Server {
            config,
            address: addr.to_string(),
            runtime,
            handle,
        });
        drop(server);
        Ok(self.status())
    }

    pub fn status(&self) -> SignalingStatus {
        let server = lock(&self.server);
        let mut status = SignalingStatus {
            rooms: live(&self.rooms).len(),
            ..Default::default()
        };
        if let Some(s) = server.as_ref() {
            status.running = true;
            status.port = Some(s.config.port);
            status.address = Some(s.address.clone());
            status.allow_lan = s.config.allow_lan;
            status.connections = s.runtime.connections.load(Ordering::Acquire);
        }
        status
    }

    pub fn stop(&self) -> SignalingStatus {
        let server = {
            let mut guard = lock(&self.server);
            lock(&self.rooms).clear();
            guard.take()
        };
        if let Some(s) = server {
            s.runtime.stop.store(true, Ordering::Release);
            s.handle.thread().unpark();
            let _ = s.handle.join();
        }
        SignalingStatus::default()
    }

    pub fn create_room(&self, id: &str, relay: Option<&str>) -> StudioResult<SignalRoom> {
        validate_room_id(id)?;
        let relay = relay.map(validate_relay_url).transpose()?;
        let room_token = token()?;
        let server = lock(&self.server);
        let (transport, signal_url, ttl) = match server.as_ref() {
            Some(s) => (
                SignalTransport::Local,
                relay.unwrap_or_else(|| format!("http://127.0.0.1:{}", s.config.port)),
                s.config.room_ttl,
            ),
            None => (
                SignalTransport::Relay,
                relay.ok_or("Signaling server is not running")?,
                ROOM_TTL,
            ),
        };
        let mut rooms = live(&self.rooms);
        if rooms.len() >= MAX_ROOMS && !rooms.contains_key(id) {
            return Err("Signal room limit reached".into());
        }
        let expires_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_add(ttl)
            .as_millis() as u64;
        let info = SignalRoom {
            room_id: id.into(),
            room_token,
            transport,
            signal_url,
            expires_at_ms,
        };
        rooms.insert(
            id.into(),
            Room {
                info: info.clone(),
                created: Instant::now(),
                ttl,
                revision: 0,
                ice: Vec::new(),
                offer: None,
                answer: None,
            },
        );
        Ok(info)
    }

    pub fn set_room_ice(
        &self,
        id: &str,
        servers: Vec<IceServer>,
        allow_relay: bool,
    ) -> StudioResult<()> {
        validate_room_id(id)?;
        check_ice_limits(&servers)?;
        let mut rooms = live(&self.rooms);
        let room = rooms.get_mut(id).ok_or(MISSING)?;
        if room.revision != 0 {
            return Err("Signal offer already published".into());
        }
        if room.info.transport == SignalTransport::Relay && !allow_relay && !servers.is_empty() {
            return Err("ICE relay consent required".into());
        }
        room.ice = servers;
        Ok(())
    }

    pub fn close_room(&self, id: &str) -> bool {
        live(&self.rooms).remove(id).is_some()
    }

    pub fn publish_offer(&self, id: &str, sdp: &str) -> StudioResult<()> {
        validate_room_id(id)?;
        let mut rooms = live(&self.rooms);
        let room = rooms.get_mut(id).ok_or(MISSING)?;
        validate_sdp(sdp)?;
        if room.info.transport == SignalTransport::Local {
            room.publish(sdp);
            drop(rooms);
            if let Some(server) = lock(&self.server).as_ref() {
                server.handle.thread().unpark();
            }
            return Ok(());
        }
        let info = room.info.clone();
        room.revision += 1;
        let ice = std::mem::take(&mut room.ice);
        drop(rooms);
        relay_request(&info, Some((sdp, &ice)))?;
        Ok(())
    }

    pub fn poll_answer(&self, id: &str) -> StudioResult<Option<String>> {
        validate_room_id(id)?;
        let rooms = live(&self.rooms);
        let room = rooms.get(id).ok_or(MISSING)?;
        if room.info.transport == SignalTransport::Local {
            return Ok(room.answer.clone());
        }
        let info = room.info.clone();
        drop(rooms);
        let result = relay_request(&info, None)?;
        let rooms = live(&self.rooms);
        if !rooms
            .get(id)
            .is_some_and(|r| matches_token(&r.info.room_token, &info.room_token))
        {
            return Err(MISSING.into());
        }
        Ok(result)
    }
}

impl Drop for SignalingManager {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn matches_token(expected: &str, provided: &str) -> bool {
    constant_time_eq(&sha256(expected.as_bytes()), &sha256(provided.as_bytes()))
}

fn relay_request(
    info: &SignalRoom,
    offer: Option<(&str, &[IceServer])>,
) -> StudioResult<Option<String>> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .build();
    let (method, kind) = if offer.is_some() {
        ("POST", "offer")
    } else {
        ("GET", "answer")
    };
    let url = format!("{}/signal/{}/{kind}", info.signal_url, info.room_id);
    let req = agent
        .request(method, &url)
        .set(TOKEN_HEADER, &info.room_token)
        .set("Content-Type", "application/json");
    let result = if let Some((sdp, ice)) = offer {
        let mut body = json!({"sdp":sdp});
        attach_ice(&mut body, ice);
        req.send_json(body)
    } else {
        req.call()
    };
    let response = match result {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(_) => return Err(RELAY_FAILURE.into()),
    };
    match response.status() {
        204 => return Ok(None),
        200 => {}
        code => return Err(format!("Signaling relay HTTP {code}")),
    }
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_BODY_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|_| RELAY_FAILURE)?;
    if body.len() > MAX_BODY_BYTES {
        return Err(RELAY_FAILURE.into());
    }
    if offer.is_some() {
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(&body).map_err(|_| RELAY_FAILURE)?;
    let answer = value["sdp"].as_str().ok_or(RELAY_FAILURE)?;
    validate_sdp(answer).map_err(|_| RELAY_FAILURE)?;
    Ok(Some(answer.into()))
}

fn serve(listener: TcpListener, config: SignalingConfig, state: Arc<Runtime>, rooms: Rooms) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    let mut purge = Instant::now();
    let mut last_request = Instant::now();
    while !state.stop.load(Ordering::Acquire) {
        if purge.elapsed() >= config.room_ttl.min(Duration::from_millis(250)) {
            drop(live(&rooms));
            purge = Instant::now();
        }
        let mut index = 0;
        while index < workers.len() {
            if workers[index].is_finished() {
                let _ = workers.swap_remove(index).join();
            } else {
                index += 1;
            }
        }
        let Ok((mut socket, _)) = listener.accept() else {
            // Keep idle wakeups low, but accept bursts without delaying token exchanges.
            let delay = if last_request.elapsed() < Duration::from_millis(100) {
                1
            } else {
                5
            };
            thread::park_timeout(Duration::from_millis(delay));
            continue;
        };
        last_request = Instant::now();
        let _ = socket.set_nonblocking(false);
        let _ = socket.set_write_timeout(Some(Duration::from_millis(250)));
        if state.connections.load(Ordering::Acquire) >= MAX_CONNECTIONS {
            respond(&mut socket, Err(429));
            continue;
        }
        let rooms = rooms.clone();
        let runtime = state.clone();
        state.connections.fetch_add(1, Ordering::AcqRel);
        let spawn = thread::Builder::new().spawn(move || {
            let result = request(&mut socket, &rooms, &runtime, config.io_timeout);
            if matches!(result, Err(401)) {
                let start = Instant::now();
                while !runtime.stop.load(Ordering::Acquire)
                    && start.elapsed() < config.auth_failure_delay
                {
                    thread::park_timeout(config.auth_failure_delay.saturating_sub(start.elapsed()));
                }
            }
            if !runtime.stop.load(Ordering::Acquire) {
                respond(&mut socket, result);
            }
            runtime.connections.fetch_sub(1, Ordering::Release);
        });
        match spawn {
            Ok(worker) => workers.push(worker),
            Err(_) => {
                state.connections.fetch_sub(1, Ordering::Release);
            }
        }
    }
    drop(listener);
    for worker in &workers {
        worker.thread().unpark();
    }
    for worker in workers {
        let _ = worker.join();
    }
}

type Reply = Result<Option<Value>, u16>;
fn respond(socket: &mut impl Write, result: Reply) {
    let (status, body) = match result {
        Ok(Some(body)) => (200, body.to_string()),
        Ok(None) => (204, String::new()),
        Err(status) => {
            let code = match status {
                401 => "unauthorized",
                404 => "not_found",
                405 => "method_not_allowed",
                408 => "timeout",
                409 => "conflict",
                411 => "length_required",
                413 => "payload_too_large",
                429 => "too_many_requests",
                431 => "header_too_large",
                _ => "bad_request",
            };
            (status, json!({"error":code}).to_string())
        }
    };
    let extra = match status {
        204 => concat!(
            "Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n",
            "Access-Control-Allow-Headers: Content-Type, X-Room-Token\r\n",
            "Access-Control-Allow-Private-Network: true\r\n",
            "Access-Control-Max-Age: 600\r\n",
        ),
        405 => "Allow: GET, POST, OPTIONS\r\n",
        429 => "Retry-After: 1\r\n",
        _ => "",
    };
    let content = if status == 204 {
        String::new()
    } else {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
    };
    let response = format!(
        "HTTP/1.1 {status} \r\nConnection: close\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nAccess-Control-Allow-Origin: *\r\n\
         {extra}{content}\r\n{body}"
    );
    let _ = socket.write_all(response.as_bytes());
}

// Bound the whole request, including clients trickling in one byte at a time.
struct TimedReader<'a> {
    socket: &'a mut TcpStream,
    state: &'a Runtime,
    start: Instant,
    timeout: Duration,
}

impl Read for TimedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let remaining = self.timeout.saturating_sub(self.start.elapsed());
            if self.state.stop.load(Ordering::Acquire) || remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.socket
                .set_read_timeout(Some(remaining.min(Duration::from_millis(100))))?;
            match self.socket.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue
                }
                result => return result,
            }
        }
    }
}

fn request(socket: &mut TcpStream, rooms: &Rooms, state: &Runtime, timeout: Duration) -> Reply {
    let reader = io::BufReader::new(TimedReader {
        socket,
        state,
        start: Instant::now(),
        timeout,
    });
    handle_request(reader, rooms)
}

fn handle_request(mut reader: impl Read, rooms: &Rooms) -> Reply {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        reader.read_exact(&mut byte).map_err(|_| 408u16)?;
        head.push(byte[0]);
        if head.len() > MAX_HEADER_BYTES {
            return Err(431);
        }
    }
    let mut lines = std::str::from_utf8(&head)
        .map_err(|_| 400u16)?
        .split("\r\n");
    let mut parts = lines.next().ok_or(400u16)?.split(' ');
    let (Some(method), Some(path), Some("HTTP/1.1"), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(400);
    };
    if method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_alphabetic())
        || !path.starts_with('/')
        || !path.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(400);
    }
    if method == "OPTIONS" {
        return Ok(None);
    }
    let (id, kind) = path
        .strip_prefix("/signal/")
        .and_then(|s| s.split_once('/'))
        .ok_or(404u16)?;
    if validate_room_id(id).is_err() || !matches!(kind, "offer" | "answer") {
        return Err(404);
    }
    if !matches!(method, "GET" | "POST") {
        return Err(405);
    }
    let expected = live(rooms)
        .get(id)
        .filter(|r| r.info.transport == SignalTransport::Local)
        .ok_or(404u16)?
        .info
        .room_token
        .clone();
    let mut authenticated = false;
    let mut length = None;
    let mut transfer = false;
    for line in lines.take_while(|s| !s.is_empty()) {
        let (key, value) = line.split_once(':').ok_or(400u16)?;
        let value = value.trim();
        if key.eq_ignore_ascii_case(TOKEN_HEADER) {
            if !matches_token(&expected, value) {
                return Err(401);
            }
            authenticated = true;
        } else if key.eq_ignore_ascii_case("Content-Length") {
            if length.replace(value).is_some() {
                return Err(400);
            }
        } else if key.eq_ignore_ascii_case("Transfer-Encoding") {
            transfer = true;
        }
    }
    if method == "POST" && length.is_none() {
        return Err(411);
    }
    if transfer {
        return Err(400);
    }
    let len = length.unwrap_or("0").parse::<usize>().map_err(|_| 400u16)?;
    if len > MAX_BODY_BYTES {
        return Err(413);
    }
    let payload = if method == "POST" {
        let mut body = vec![0; len];
        reader.read_exact(&mut body).map_err(|_| 408u16)?;
        let value: Value = serde_json::from_slice(&body).map_err(|_| 400u16)?;
        let sdp = value["sdp"].as_str().ok_or(400u16)?;
        if let Some(token) = value.get("token") {
            authenticated = matches_token(&expected, token.as_str().unwrap_or_default());
        }
        if !authenticated {
            return Err(401);
        }
        if sdp.len() > MAX_SDP_BYTES {
            return Err(413);
        }
        validate_sdp(sdp).map_err(|_| 400u16)?;
        let ice = if kind == "offer" {
            value
                .get("iceServers")
                .map(parse_ice_servers)
                .transpose()
                .map_err(|_| 400u16)?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Some((sdp.to_owned(), ice))
    } else {
        if !authenticated {
            return Err(401);
        }
        None
    };
    // A room may expire or be replaced while receiving the request.
    let mut guard = live(rooms);
    let room = guard.get_mut(id).ok_or(404u16)?;
    if !matches_token(&room.info.room_token, &expected) {
        return Err(401);
    }
    if let Some((sdp, ice)) = payload {
        if kind == "offer" {
            room.ice = ice;
            room.publish(&sdp);
        } else if room.offer.is_none() || room.answer.is_some() {
            return Err(409);
        } else {
            room.ice.clear();
            room.answer = Some(sdp);
        }
        Ok(Some(json!({"ok":true,"revision":room.revision})))
    } else {
        let data = if kind == "offer" {
            &room.offer
        } else {
            &room.answer
        };
        Ok(data.as_ref().map(|sdp| {
            let mut body = json!({"sdp":sdp,"revision":room.revision});
            if kind == "offer" {
                attach_ice(&mut body, &room.ice);
            }
            body
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_local_room_is_purged_without_access() {
        let m = SignalingManager::default();
        let mut config = SignalingConfig::ephemeral();
        config.room_ttl = Duration::from_millis(20);
        m.start(config).unwrap();
        m.create_room("demo", None).unwrap();
        let start = Instant::now();
        while !lock(&m.rooms).is_empty() {
            assert!(start.elapsed() < config.room_ttl + Duration::from_secs(1));
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn stop_during_purge_completes() {
        for _ in 0..50 {
            let m = SignalingManager::default();
            let mut config = SignalingConfig::ephemeral();
            config.room_ttl = Duration::ZERO;
            m.start(config).unwrap();
            m.create_room("demo", None).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            thread::spawn(move || {
                m.stop();
                tx.send(()).unwrap();
            });
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    }

    #[test]
    fn relay_publish_takes_ice_from_room() {
        let m = SignalingManager::default();
        m.create_room("demo", Some("http://127.0.0.1:1")).unwrap();
        m.set_room_ice(
            "demo",
            parse_ice_servers(&json!([{"urls":["stun:example.com"]}])).unwrap(),
            true,
        )
        .unwrap();
        assert!(m.publish_offer("demo", "v=0").is_err());
        assert!(lock(&m.rooms)["demo"].ice.is_empty());
    }

    #[test]
    fn local_exchange_rejects_replay_and_expires_without_network() {
        let manager = SignalingManager::default();
        let info = manager
            .create_room("sample", Some("https://relay.example"))
            .unwrap();
        let rooms = &manager.rooms;
        lock(rooms).get_mut("sample").unwrap().info.transport = SignalTransport::Local;
        let send = |method: &str, kind: &str, token: &str, body: &str| {
            let wire = format!(
                "{method} /signal/sample/{kind} HTTP/1.1\r\nX-Room-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            handle_request(wire.as_bytes(), rooms)
        };
        let post_answer = || send("POST", "answer", &info.room_token, r#"{"sdp":"v=0"}"#);
        assert!(matches!(post_answer(), Err(409)));
        assert!(matches!(send("POST", "offer", "invalid", "{"), Err(401)));
        assert!(matches!(
            send("GET", "offer", &info.room_token, ""),
            Ok(None)
        ));
        manager.publish_offer("sample", "v=0").unwrap();
        assert!(matches!(post_answer(), Ok(Some(_))));
        assert!(matches!(post_answer(), Err(409)));
        assert!(manager.poll_answer("sample").unwrap().is_some());
        manager.publish_offer("sample", "v=0").unwrap();
        assert!(manager.poll_answer("sample").unwrap().is_none());
        let offer = send("GET", "offer", &info.room_token, "").unwrap().unwrap();
        assert_eq!(offer["revision"], 2);
        lock(rooms).get_mut("sample").unwrap().ttl = Duration::ZERO;
        assert!(matches!(post_answer(), Err(404)));
        assert_eq!(manager.status().rooms, 0);
    }

    #[test]
    fn preflight_and_header_limit_precede_room_lookup() {
        let rooms = Rooms::default();
        let request = b"OPTIONS /signal/unknown/offer HTTP/1.1\r\n\r\n";
        let reply = handle_request(&request[..], &rooms);
        let mut wire = Vec::new();
        respond(&mut wire, reply);
        let text = String::from_utf8(wire).unwrap();
        assert!(text.starts_with("HTTP/1.1 204 "));
        assert!(text.contains("Access-Control-Allow-Private-Network: true\r\n"));
        assert!(text.ends_with("\r\n\r\n"));
        assert!(matches!(
            handle_request(&[b'x'; MAX_HEADER_BYTES + 1][..], &rooms),
            Err(431)
        ));
    }
}
