//! Local OBS WebSocket v5 JSON control endpoint.
mod events;
mod pro;
use crate::engine::{err, lock, StudioEngine, StudioResult};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
pub(crate) use events::Hub;
use events::Outbox;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

pub const MAX_CONNECTIONS: usize = 8;
pub const MAX_MESSAGE_BYTES: usize = 65_536;
const VERSION: &str = "5.5.0";
const POLL: Duration = Duration::from_millis(100);

pub struct ObsWsConfig {
    pub port: u16,
    pub password: Option<String>,
    pub handshake_timeout: Duration,
    pub identify_timeout: Duration,
    pub auth_failure_delay: Duration,
}

impl ObsWsConfig {
    pub fn new(port: u16, password: Option<String>) -> StudioResult<Self> {
        if port < 1024 {
            return Err("Port must be in 1024..=65535".into());
        }
        let config = Self {
            port,
            ..Self::ephemeral(password)
        };
        config.validate()?;
        Ok(config)
    }

    pub fn ephemeral(password: Option<String>) -> Self {
        Self {
            port: 0,
            password: password.filter(|s| !s.is_empty()),
            handshake_timeout: Duration::from_secs(5),
            identify_timeout: Duration::from_secs(10),
            auth_failure_delay: Duration::from_millis(200),
        }
    }

    fn validate(&self) -> StudioResult<()> {
        if (1..1024).contains(&self.port) {
            return Err("Invalid port".into());
        }
        if self.password.as_ref().is_some_and(|p| p.len() > 256) {
            return Err("Maximum password length is 256 bytes".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsWsStatus {
    pub running: bool,
    pub port: Option<u16>,
    pub address: Option<String>,
    pub auth_required: bool,
    pub connections: usize,
    pub identified: usize,
    pub revision: u64,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct ObsWsManager {
    server: Mutex<Option<Server>>,
}

struct Server {
    shared: Arc<Shared>,
    accept: JoinHandle<()>,
}

struct Shared {
    status: Mutex<ObsWsStatus>,
    stopping: AtomicBool,
    hub: Arc<Hub>,
    dispatch: Mutex<Arc<StudioEngine>>,
    config: ObsWsConfig,
    salt: String,
    secret: Option<String>,
}

impl ObsWsManager {
    pub fn start(
        &self,
        engine: Arc<StudioEngine>,
        mut config: ObsWsConfig,
    ) -> StudioResult<ObsWsStatus> {
        let mut slot = lock(&self.server);
        if slot.is_some() {
            return Err("OBS WebSocket server is already running".into());
        }
        config.validate()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).map_err(err)?;
        listener.set_nonblocking(true).map_err(err)?;
        let addr = listener.local_addr().map_err(err)?;
        let salt = nonce();
        let secret = config
            .password
            .take()
            .filter(|s| !s.is_empty())
            .map(|p| digest(&p, &salt));
        let status = ObsWsStatus {
            running: true,
            port: Some(addr.port()),
            address: Some(addr.to_string()),
            auth_required: secret.is_some(),
            ..Default::default()
        };
        let hub = lock(&engine.scene).obs.hub.clone();
        let shared = Arc::new(Shared {
            status: Mutex::new(status.clone()),
            stopping: AtomicBool::new(false),
            hub,
            dispatch: Mutex::new(engine),
            config,
            salt,
            secret,
        });
        let state = shared.clone();
        let accept = thread::Builder::new()
            .spawn(move || accept_loop(listener, state))
            .map_err(err)?;
        *slot = Some(Server { shared, accept });
        Ok(status)
    }

    pub fn status(&self) -> ObsWsStatus {
        lock(&self.server)
            .as_ref()
            .map(|s| lock(&s.shared.status).clone())
            .unwrap_or_default()
    }

    pub fn stop(&self) -> ObsWsStatus {
        let server = lock(&self.server).take();
        if let Some(server) = server {
            server.shared.stopping.store(true, Ordering::Release);
            server.accept.thread().unpark();
            let _ = server.accept.join();
        }
        ObsWsStatus::default()
    }
}

impl Drop for ObsWsManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: TcpListener, state: Arc<Shared>) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !state.stopping.load(Ordering::Acquire) {
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) => {
                if e.kind() != ErrorKind::WouldBlock {
                    lock(&state.status).last_error = Some(err(e));
                }
                thread::park_timeout(Duration::from_millis(10));
                continue;
            }
        };
        // Accepted sockets can inherit nonblocking mode, bypassing worker timeouts.
        if stream.set_nonblocking(false).is_err()
            || stream.set_write_timeout(Some(POLL)).is_err()
            || stream.set_read_timeout(Some(POLL)).is_err()
        {
            continue;
        }
        let _ = stream.set_nodelay(true);
        let mut i = 0;
        while i < workers.len() {
            if workers[i].is_finished() {
                let _ = workers.swap_remove(i).join();
            } else {
                i += 1;
            }
        }
        if workers.len() >= MAX_CONNECTIONS {
            reject(&mut stream, 503);
            continue;
        }
        lock(&state.status).connections += 1;
        let mut client = Client {
            stream,
            state: state.clone(),
            outbox: Arc::default(),
            identified: false,
            deadline: Instant::now().checked_add(state.config.handshake_timeout),
        };
        match thread::Builder::new().spawn(move || client.run()) {
            Ok(worker) => workers.push(worker),
            Err(e) => lock(&state.status).last_error = Some(err(e)),
        }
    }
    drop(listener);
    for worker in workers {
        let _ = worker.join();
    }
}

struct Client {
    stream: TcpStream,
    state: Arc<Shared>,
    outbox: Arc<Outbox>,
    identified: bool,
    deadline: Option<Instant>,
}

impl Drop for Client {
    fn drop(&mut self) {
        let mut status = lock(&self.state.status);
        status.connections -= 1;
        status.identified -= usize::from(self.identified);
    }
}

fn valid_host(value: &str) -> bool {
    let host = if let Some((host, port)) = value.split_once(':') {
        if port.len() > 5
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return false;
        }
        host
    } else {
        value
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
}

fn valid_origin(value: &str) -> bool {
    value.eq_ignore_ascii_case("tauri://localhost")
        || value
            .split_once("://")
            .is_some_and(|(scheme, host)| scheme.eq_ignore_ascii_case("http") && valid_host(host))
}

fn reject(stream: &mut TcpStream, code: u16) {
    let reason = match code {
        403 => "Forbidden",
        426 => "Upgrade Required",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Bad Request",
    };
    let extra = if code == 426 {
        "Sec-WebSocket-Version: 13\r\n"
    } else {
        ""
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {code} {reason}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
}

fn upgrade(head: &[u8]) -> Result<String, u16> {
    let mut lines = std::str::from_utf8(head).map_err(|_| 400u16)?.split("\r\n");
    let mut request = lines.next().unwrap_or_default().split(' ');
    if request.next() != Some("GET")
        || !request
            .next()
            .is_some_and(|path| !path.is_empty() && path.bytes().all(|b| b.is_ascii_graphic()))
        || request.next() != Some("HTTP/1.1")
        || request.next().is_some()
    {
        return Err(400);
    }
    let mut headers: HashMap<String, Vec<&str>> = HashMap::new();
    for line in lines.take_while(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
        {
            return Err(400);
        }
        headers
            .entry(name.to_ascii_lowercase())
            .or_default()
            .push(value.trim_matches([' ', '\t']));
    }
    let values = |key: &str| headers.get(key).map(Vec::as_slice).unwrap_or_default();
    match values("host") {
        [] => return Err(400),
        [host] if valid_host(host) => (),
        _ => return Err(403),
    }
    match values("origin") {
        [] => (),
        [origin] if valid_origin(origin) => (),
        _ => return Err(403),
    }
    let tokens = |key: &str| {
        values(key)
            .iter()
            .flat_map(|s| s.split(','))
            .map(|s| s.trim_ascii())
    };
    if !tokens("upgrade").any(|s| s.eq_ignore_ascii_case("websocket"))
        || !tokens("connection").any(|s| s.eq_ignore_ascii_case("upgrade"))
        || values("sec-websocket-version") != ["13"]
    {
        return Err(426);
    }
    let [key] = values("sec-websocket-key") else {
        return Err(400);
    };
    if !B64.decode(key).is_ok_and(|bytes| bytes.len() == 16) {
        return Err(400);
    }
    let accept = B64.encode(sha1(
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ));
    let protocol = if tokens("sec-websocket-protocol").any(|s| s == "obswebsocket.json") {
        "Sec-WebSocket-Protocol: obswebsocket.json\r\n"
    } else {
        ""
    };
    Ok(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{protocol}\r\n"))
}

// A short socket timeout lets each worker close its own connection on stop.
// Absolute deadlines also apply to partial frames and interleaved pings.
type Wire<T> = Result<T, u16>;

fn parse_message(text: &str) -> Wire<Value> {
    // Value rejects numbers outside f64. Only on failure, use RawValue to
    // distinguish a valid but unrepresentable number from malformed JSON.
    fn object(text: &str, depth: u8) -> Wire<Value> {
        let fields: HashMap<String, &serde_json::value::RawValue> =
            serde_json::from_str(text).map_err(|_| 4002u16)?;
        let mut result = serde_json::Map::new();
        for (key, raw) in fields {
            let token = raw.get();
            let value = match serde_json::from_str(token) {
                Ok(value) => value,
                Err(_) => match (depth, key.as_str()) {
                    (0, "d") | (1, "requestData") => object(token, depth + 1)?,
                    // A non-null, non-numeric value preserves field presence
                    // and lets normal request validation apply its precedence.
                    (1, "eventSubscriptions")
                    | (2, "sceneItemId" | "inputVolumeMul" | "inputVolumeDb")
                        if matches!(token.as_bytes()[0], b'-' | b'0'..=b'9') =>
                    {
                        Value::Bool(false)
                    }
                    _ => return Err(4002),
                },
            };
            result.insert(key, value);
        }
        Ok(Value::Object(result))
    }
    serde_json::from_str(text).or_else(|_| object(text, 0))
}

impl Client {
    fn check(&self) -> Wire<()> {
        if self.state.stopping.load(Ordering::Acquire) || self.outbox.closed() {
            return Err(1001);
        }
        if self.deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(4007);
        }
        Ok(())
    }

    fn read_into(&mut self, mut buf: &mut [u8]) -> Wire<()> {
        while !buf.is_empty() {
            self.check()?;
            match self.stream.read(buf) {
                Ok(0) => return Err(1001),
                Ok(n) => buf = &mut buf[n..],
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Err(_) => return Err(1001),
            }
        }
        self.check()
    }

    fn read<const N: usize>(&mut self) -> Wire<[u8; N]> {
        let mut bytes = [0; N];
        self.read_into(&mut bytes)?;
        Ok(bytes)
    }

    fn run(&mut self) {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() == 8192 {
                reject(&mut self.stream, 431);
                return;
            }
            let Ok([byte]) = self.read() else { return };
            head.push(byte);
        }
        match upgrade(&head) {
            Err(code) => {
                reject(&mut self.stream, code);
                return;
            }
            Ok(reply) => {
                if self.stream.write_all(reply.as_bytes()).is_err() {
                    return;
                }
            }
        }
        let Ok(stream) = self.stream.try_clone() else {
            return;
        };
        let outbox = self.outbox.clone();
        let state = self.state.clone();
        let Ok(writer) = thread::Builder::new().spawn(move || outbox.write_loop(stream, &state))
        else {
            return;
        };
        let result = self.session();
        self.state.hub.remove(&self.outbox);
        if let Err(code) = result {
            self.outbox.close(&code.to_be_bytes());
        }
        let _ = writer.join();
        if result.is_err() {
            let deadline = Instant::now() + Duration::from_millis(50);
            let mut buf = [0; 4096];
            let mut drained = 0;
            while drained < buf.len() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || self.stream.set_read_timeout(Some(remaining)).is_err() {
                    break;
                }
                match self.stream.read(&mut buf[drained..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => drained += n,
                }
            }
        }
    }

    fn message(&mut self) -> Wire<Option<Value>> {
        let mut text = Vec::new();
        let mut fragmented = false;
        loop {
            let [first, second] = self.read()?;
            let fin = first & 128 != 0;
            let op = first & 15;
            let size = second & 127;
            if first & 112 != 0
                || second & 128 == 0
                || !matches!(op,0..=2|8..=10)
                || (op >= 8 && (!fin || size > 125))
                || (op < 8 && (op == 0) != fragmented)
            {
                return Err(1002);
            }
            let len = match size {
                126 => u16::from_be_bytes(self.read()?) as u64,
                127 => u64::from_be_bytes(self.read()?),
                n => n as u64,
            };
            if op < 8 && len > (MAX_MESSAGE_BYTES - text.len()) as u64 {
                return Err(1009);
            }
            if (size == 126 && len < 126) || (size == 127 && len < 65536) {
                return Err(1002);
            }
            if op == 2 {
                return Err(4002);
            }
            let mask: [u8; 4] = self.read()?;
            let mut control = [0u8; 125];
            let payload = if op >= 8 {
                &mut control[..len as usize]
            } else {
                let start = text.len();
                text.resize(start + len as usize, 0);
                &mut text[start..]
            };
            self.read_into(payload)?;
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4]
            }
            match op {
                8 => {
                    if len == 1 {
                        return Err(1002);
                    }
                    if len >= 2 {
                        let code = u16::from_be_bytes([payload[0], payload[1]]);
                        if !matches!(code,1000..=1003|1007..=1014|3000..=4999) {
                            return Err(1002);
                        }
                        std::str::from_utf8(&payload[2..]).map_err(|_| 1007u16)?;
                    }
                    self.outbox.close(payload);
                    return Ok(None);
                }
                9 => self.outbox.control(10, payload)?,
                10 => (),
                _ if !fin => fragmented = true,
                _ => {
                    let s = std::str::from_utf8(&text).map_err(|_| 1007u16)?;
                    let value = parse_message(s)?;
                    if !value.is_object() {
                        return Err(4002);
                    }
                    return Ok(Some(value));
                }
            }
        }
    }

    fn session(&mut self) -> Wire<()> {
        let mut hello = json!({"obsWebSocketVersion":VERSION,"rpcVersion":1});
        let challenge = nonce();
        if self.state.secret.is_some() {
            hello["authentication"] = json!({"salt":self.state.salt,"challenge":challenge});
        }
        self.outbox
            .control(1, json!({"op":0,"d":hello}).to_string().as_bytes())?;
        self.deadline = Instant::now().checked_add(self.state.config.identify_timeout);
        while let Some(msg) = self.message()? {
            self.check()?;
            let op = msg["op"].as_i64().ok_or(4006u16)?;
            if !self.identified && op != 1 {
                return Err(4007);
            }
            let d = msg.get("d").ok_or(4003u16)?;
            if !d.is_object() {
                return Err(4004);
            }
            match op {
                1 if self.identified => return Err(4008),
                1 | 3 => {
                    if op == 1 {
                        let rpc = d
                            .get("rpcVersion")
                            .ok_or(4003u16)?
                            .as_f64()
                            .ok_or(4004u16)?;
                        if rpc != 1.0 {
                            return Err(4010);
                        }
                        if let Some(secret) = &self.state.secret {
                            let expected = digest(secret, &challenge);
                            let actual = d["authentication"].as_str().unwrap_or_default();
                            if !constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
                                let delay = self.state.config.auth_failure_delay;
                                let start = Instant::now();
                                while start.elapsed() < delay {
                                    if self.state.stopping.load(Ordering::Acquire) {
                                        return Err(1001);
                                    }
                                    thread::sleep(POLL.min(delay.saturating_sub(start.elapsed())));
                                }
                                return Err(4009);
                            }
                        }
                    }
                    let mask = match d.get("eventSubscriptions") {
                        None => 0x7ff,
                        Some(v) => v
                            .as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or(4004u16)?,
                    };
                    if op == 1 {
                        self.identified = true;
                        self.deadline = None;
                        lock(&self.state.status).identified += 1;
                    }
                    self.state.hub.subscribe(&self.outbox, mask)?;
                }
                6 => {
                    let reply = self.request(d)?;
                    self.outbox.response(reply)?;
                }
                _ => return Err(4006),
            }
        }
        Ok(())
    }

    fn request(&self, d: &Value) -> Wire<Value> {
        let field = |name: &str| d.get(name).ok_or(4003u16)?.as_str().ok_or(4004u16);
        let kind = field("requestType")?;
        let id = field("requestId")?;
        let mut reply = json!({"requestType":kind,"requestId":id});
        // Only dispatch holds the engine. Never hold status during an engine call.
        let engine = lock(&self.state.dispatch);
        self.check()?;
        // A delayed macro must not block requests from other clients.
        let result = if kind == "CallVendorRequest" {
            let studio = Arc::clone(&engine);
            drop(engine);
            dispatch(&studio, kind, &d["requestData"])
        } else {
            dispatch(&engine, kind, &d["requestData"])
        };
        match result {
            Ok(data) => {
                if !kind.starts_with("Get") {
                    lock(&self.state.status).revision += 1;
                }
                reply["requestStatus"] = json!({"result":true,"code":100});
                if !data.is_null() {
                    reply["responseData"] = data;
                }
            }
            Err(Failure(code, comment)) => {
                reply["requestStatus"] = json!({"result":false,"code":code,"comment":comment.chars().take(256).collect::<String>()});
            }
        }
        Ok(json!({"op":7,"d":reply}))
    }
}

#[derive(Debug)]
struct Failure(u16, String);
impl From<String> for Failure {
    fn from(message: String) -> Self {
        if message.is_empty() {
            702u16.into()
        } else {
            Self(702, message)
        }
    }
}
impl From<u16> for Failure {
    fn from(code: u16) -> Self {
        Self(
            code,
            match code {
                204 => "Unknown request type",
                300 => "Missing field",
                301 => "Expected requestData object",
                400 => "Invalid field value",
                401 => "Invalid field type",
                403 => "Empty field",
                500 => "Output already active",
                501 => "Output inactive",
                506 => "Studio mode disabled",
                600 => "Resource not found",
                602 => "Input does not support text settings",
                702 => "Engine processing failed",
                _ => "Request failed",
            }
            .into(),
        )
    }
}

fn required<'a>(data: &'a Value, key: &str) -> Result<&'a Value, Failure> {
    if !data.is_object() {
        return Err(301u16.into());
    }
    data.get(key)
        .filter(|v| !v.is_null())
        .ok_or_else(|| 300u16.into())
}

fn boolean(data: &Value, key: &str) -> Result<bool, Failure> {
    required(data, key)?.as_bool().ok_or_else(|| 401u16.into())
}

fn target<'a>(
    data: &'a Value,
    uuid: &str,
    name: &str,
) -> Result<impl Fn(&str, &str) -> bool + 'a, Failure> {
    let by_id = data.get(uuid).is_some();
    let value = required(data, if by_id { uuid } else { name })?
        .as_str()
        .ok_or(401u16)?;
    if value.is_empty() {
        return Err(403u16.into());
    }
    Ok(move |id: &str, label: &str| if by_id { id == value } else { label == value })
}

const REQUESTS: [&str; 26] = [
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

fn output_status(engine: &StudioEngine, record: bool) -> Value {
    let status = engine.get_output_stats();
    let mut stats = if record {
        status.recording
    } else {
        status.streaming
    };
    if !stats.live {
        stats = Default::default()
    }
    let ms = stats.elapsed_ms;
    let timecode = format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000
    );
    let mut data = json!({"outputActive":stats.live,"outputTimecode":timecode,"outputDuration":ms,"outputBytes":stats.bytes_written});
    if record {
        data["outputPaused"] = json!(stats.live && status.recording_paused);
    } else {
        data["outputReconnecting"] = json!(false);
        data["outputCongestion"] = json!(0.0);
        data["outputSkippedFrames"] = json!(stats.dropped_frames);
        data["outputTotalFrames"] = json!(stats.video_frames);
    }
    data
}

fn string_field<'a>(data: &'a Value, key: &str) -> Result<&'a str, Failure> {
    let value = required(data, key)?.as_str().ok_or(401u16)?;
    if value.trim().is_empty() {
        return Err(403u16.into());
    }
    Ok(value)
}

fn vendor_request(engine: &StudioEngine, data: &Value) -> Result<Value, Failure> {
    let vendor = string_field(data, "vendorName")?;
    if vendor != "flat-stream" {
        return Err(600u16.into());
    }
    let kind = string_field(data, "requestType")?;
    let request = &data["requestData"];
    let response = match kind {
        "PlaySoundPad" => {
            let id = string_field(request, "padId")?;
            engine.play_sound_pad(id.into()).map_err(|e| vendor_error(e, "sound pad", id))?;
            json!({})
        }
        "RunMacro" => {
            let id = string_field(request, "macroId")?;
            let count = engine.run_studio_macro(id.into()).map_err(|e| vendor_error(e, "macro", id))?;
            json!({"steps": count})
        }
        _ => return Err(600u16.into()),
    };
    Ok(json!({"vendorName":vendor,"requestType":kind,"responseData":response}))
}

fn vendor_error(error: String, kind: &str, id: &str) -> Failure {
    if error == crate::engine::missing(kind, id) { 600u16.into() } else { error.into() }
}

fn dispatch(engine: &StudioEngine, kind: &str, data: &Value) -> Result<Value, Failure> {
    match kind {
        "CallVendorRequest" => return vendor_request(engine, data),
        "GetVersion" => {
            return Ok(
                json!({"obsVersion":"30.0.0","flatStreamVersion":env!("CARGO_PKG_VERSION"),
            "obsWebSocketVersion":VERSION,"rpcVersion":1,"availableRequests":REQUESTS,"supportedImageFormats":[],
            "platform":std::env::consts::OS,"platformDescription":"flat-stream"}),
            )
        }
        "GetSceneList"
        | "SetCurrentProgramScene"
        | "GetCurrentPreviewScene"
        | "SetCurrentPreviewScene"
        | "TriggerStudioModeTransition" => return pro::scenes(engine, kind, data),
        "GetInputList" | "GetInputMute" | "SetInputMute" | "ToggleInputMute" | "GetInputVolume"
        | "SetInputVolume" | "GetInputSettings" | "SetInputSettings" => {
            return pro::inputs(engine, kind, data)
        }
        "GetSceneItemList" | "GetSceneItemEnabled" | "SetSceneItemEnabled" => {
            return pro::items(engine, kind, data)
        }
        "GetStudioModeEnabled" => {
            return Ok(json!({"studioModeEnabled":engine.get_studio_mode().enabled}))
        }
        "SetStudioModeEnabled" => {
            engine.set_studio_mode(boolean(data, "studioModeEnabled")?);
        }
        "GetRecordStatus" | "GetStreamStatus" => {
            return Ok(output_status(engine, kind == "GetRecordStatus"))
        }
        "StartRecord" | "StopRecord" | "ToggleRecord" => {
            let live = engine.get_output_stats().recording.live;
            if live {
                if kind == "StartRecord" {
                    return Err(500u16.into());
                }
                let path = engine.get_project().output.record_path;
                let stats = engine.stop_recording()?;
                if kind == "StopRecord" {
                    if let Some(file) = stats.recording_files.first() {
                        return Ok(json!({"outputPath":file.path}));
                    }
                    let path = std::path::absolute(&path).unwrap_or_else(|_| path.into());
                    return Ok(json!({"outputPath":path.to_string_lossy()}));
                }
            } else {
                if kind == "StopRecord" {
                    return Err(501u16.into());
                }
                engine.start_recording(None)?;
            }
            if kind == "ToggleRecord" {
                return Ok(json!({"outputActive":!live}));
            }
        }
        "StartStream" | "StopStream" => {
            let live = engine.get_output_stats().streaming.live;
            if kind == "StartStream" {
                if live {
                    return Err(500u16.into());
                }
                engine.start_streaming(None)?;
            } else {
                if !live {
                    return Err(501u16.into());
                }
                engine.stop_streaming()?;
            }
        }
        _ => return Err(204u16.into()),
    }
    Ok(Value::Null)
}

fn nonce() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut seed = Vec::from(now.to_be_bytes());
    seed.extend(count.to_be_bytes());
    for i in 0..4 {
        seed.extend(RandomState::new().hash_one((i, count, now)).to_be_bytes());
    }
    B64.encode(sha256(&seed))
}

fn digest(left: &str, right: &str) -> String {
    B64.encode(sha256([left, right].concat().as_bytes()))
}

pub fn auth_response(password: &str, salt: &str, challenge: &str) -> String {
    digest(&digest(password, salt), challenge)
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(std::hint::black_box(x ^ y));
    }
    diff == 0
}

// Both FIPS 180-4 digests use 512-bit blocks and a big-endian bit count.
fn padded(input: &[u8]) -> Vec<u8> {
    let mut bytes = input.to_vec();
    bytes.push(128);
    bytes.resize((bytes.len() + 8).next_multiple_of(64) - 8, 0);
    bytes.extend((input.len() as u64 * 8).to_be_bytes());
    bytes
}

fn load_words(block: &[u8], w: &mut [u32]) {
    for (word, chunk) in w.iter_mut().zip(block.chunks_exact(4)) {
        *word = u32::from_be_bytes(chunk.try_into().unwrap());
    }
}

fn sha1(input: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    for block in padded(input).chunks_exact(64) {
        let mut w = [0u32; 80];
        load_words(block, &mut w);
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in w.into_iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            [a, b, c, d, e] = [t, a, b.rotate_left(30), c, d];
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e]) {
            *s = s.wrapping_add(v);
        }
    }
    state
        .map(u32::to_be_bytes)
        .as_flattened()
        .try_into()
        .unwrap()
}

pub(crate) fn sha256(input: &[u8]) -> [u8; 32] {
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
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    for block in padded(input).chunks_exact(64) {
        let mut w = [0u32; 64];
        load_words(block, &mut w);
        for i in 16..64 {
            let x = w[i - 15];
            let y = w[i - 2];
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (k, word) in K.into_iter().zip(w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
    state
        .map(u32::to_be_bytes)
        .as_flattened()
        .try_into()
        .unwrap()
}

#[cfg(test)]
mod tests {
    #[test]
    fn call_vendor_request() {
        let engine = StudioEngine::new();
        engine.import_project_json(&json!({
            "soundboard":[{"id":"p","name":"P","kind":{"type":"chime"},"gain_db":0,"routing":{}}],
            "macros":[{"id":"m","name":"M","steps":[{"type":"play_sound","pad_id":"p"}]}]
        }).to_string()).unwrap();
        let call = |vendor: &str, kind: &str, fields: Value| dispatch(&engine, "CallVendorRequest",
            &json!({"vendorName":vendor,"requestType":kind,"requestData":fields}));
        assert!(call("flat-stream","PlaySoundPad",json!({"padId":"p"})).is_ok());
        assert_eq!(call("flat-stream","RunMacro",json!({"macroId":"m"})).unwrap()["responseData"]["steps"], 1);
        assert_eq!(call("other","RunMacro",json!({})).unwrap_err().0, 600);
        assert_eq!(call("flat-stream","Other",json!({})).unwrap_err().0, 600);
        assert_eq!(call("flat-stream","RunMacro",json!({"macroId":"gone"})).unwrap_err().0, 600);
        assert_eq!(call("flat-stream","PlaySoundPad",json!({"padId":1})).unwrap_err().0, 401);
    }

    use super::*;
    const FIPS: &[u8] = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        for byte in bytes {
            write!(s, "{byte:02x}").unwrap();
        }
        s
    }
    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(FIPS)),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            hex(&sha256(&[b'a'; 55])),
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
        );
        assert_eq!(
            hex(&sha256(&[b'a'; 56])),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        );
        assert_eq!(
            hex(&sha256(&[b'a'; 64])),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
    }
    #[test]
    fn sha1_known_vectors() {
        assert_eq!(
            hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(hex(&sha1(FIPS)), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
        assert_eq!(
            hex(&sha1(&[b'a'; 55])),
            "c1c8bbdc22796e28c0e15163d20899b65621d65a"
        );
        assert_eq!(
            hex(&sha1(&[b'a'; 56])),
            "c2db330f6083854c99d4b5bfb6e8f29f201be699"
        );
        assert_eq!(
            hex(&sha1(&[b'a'; 64])),
            "0098ba824b5c16427bd7a1122a5a442a25ec644d"
        );
    }
    #[test]
    fn constant_time_eq_semantics() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abc", b"abc"));
        for other in [b"".as_slice(), b"abc\0", b"ab", b"xbc", b"axc", b"abx"] {
            assert!(!constant_time_eq(b"abc", other));
            assert!(!constant_time_eq(other, b"abc"));
        }
    }

    #[test]
    fn origin_allowlist_table() {
        for origin in [
            "http://localhost",
            "HTTP://LOCALHOST:0",
            "http://127.0.0.1:65535",
            "TAURI://localhost",
        ] {
            assert!(valid_origin(origin), "{origin}");
        }
        for origin in [
            "",
            "null",
            "https://localhost",
            "http://localhost:",
            "http://localhost:+1",
            "http://localhost:000000",
            "http://localhost:65536",
            "http://localhost/",
            "http://localhost?q",
            "http://x@localhost",
            "http://localhost.evil",
            "http://127.0.0.2",
            "tauri://localhost:1",
        ] {
            assert!(!valid_origin(origin), "{origin}");
        }
    }
}
