//! Independent black-box acceptance for the OBS WebSocket RPC 1 Pro contract.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use flat_core::{
    AudioSourceConfig, AudioSourceKind, Layer, LayerFilter, LayerFilterKind, LayerKind, MacroStep,
    MagicMoveTransition, OutputConfig, Slide, StreamOrientation, StreamPlatform, StudioMacro,
    TransitionKind, VideoEncoderKind,
};
use flat_output::{OutputError, OutputStats};
use flat_render::Frame;
use flat_studio::{
    engine::StudioEngine,
    multistream::{StreamEncoder, StreamSpawner},
    obs_ws::{ObsWsConfig, ObsWsManager, ObsWsStatus},
    StreamTargetRequest,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, ErrorKind, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(120);
const SCENES: u32 = 4;
const INPUTS: u32 = 8;
const OUTPUTS: u32 = 64;
const ITEMS: u32 = 128;
const UI: u32 = 1024;
const STREAM: &str = "rtmp://127.0.0.1/live/acceptance";

fn until<T>(description: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

// The channel bounds the wait even if the operation under test deadlocks.
fn bounded<T: Send + 'static>(description: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    bounded_for(WAIT, description, work)
}

fn bounded_for<T: Send + 'static>(
    timeout: Duration,
    description: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (finished, result) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let _ = finished.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)));
    });
    let outcome = result
        .recv_timeout(timeout)
        .unwrap_or_else(|error| panic!("{description} did not complete: {error}"));
    worker.join().unwrap();
    outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

struct Server {
    manager: Arc<ObsWsManager>,
    engine: Arc<StudioEngine>,
    address: SocketAddr,
}

impl Server {
    fn new() -> Self {
        Self::start(fixture())
    }

    fn start(engine: Arc<StudioEngine>) -> Self {
        let manager = Arc::new(ObsWsManager::default());
        let status = manager
            .start(engine.clone(), ObsWsConfig::ephemeral(None))
            .unwrap();
        assert!(status.running);
        let address = (Ipv4Addr::LOCALHOST, status.port.unwrap()).into();
        Self {
            manager,
            engine,
            address,
        }
    }

    fn counts(&self, connections: usize, identified: usize) -> ObsWsStatus {
        until("connection and identification counts", || {
            let status = self.manager.status();
            (status.connections == connections && status.identified == identified).then_some(status)
        })
    }

    fn client(&self, mask: Option<u32>) -> Ws {
        let mut client = Ws::connect(self.address);
        client.identify(mask);
        client
    }

    fn stop(&self) {
        let manager = self.manager.clone();
        bounded("OBS WebSocket stop", move || {
            manager.stop();
        });
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let manager = self.manager.clone();
        let (finished, result) = mpsc::channel();
        let worker = thread::spawn(move || {
            manager.stop();
            drop(manager);
            let _ = finished.send(());
        });
        if result.recv_timeout(WAIT).is_ok() {
            worker.join().unwrap();
        } else if !thread::panicking() {
            panic!("OBS WebSocket manager did not stop during teardown");
        }
    }
}

fn slide(id: &str, name: &str) -> Slide {
    let mut slide = Slide::new(id, name);
    slide.transition = MagicMoveTransition {
        kind: TransitionKind::Cut,
        duration_ms: 0,
        ..Default::default()
    };
    slide
}

fn card(id: &str, name: &str) -> Layer {
    let mut layer = Layer::new(
        id,
        name,
        LayerKind::ColorCard {
            color: "#206080".into(),
        },
    );
    layer.transform.width = 80.0;
    layer.transform.height = 60.0;
    layer.transform.x = 13.0;
    layer
}

fn title(id: &str, name: &str, text: &str) -> Layer {
    let mut layer = card(id, name);
    layer.kind = LayerKind::Text {
        text: text.into(),
        font_family: Some("Sans".into()),
        font_size: 27.0,
        color: "#ffaaff".into(),
    };
    layer
}

fn audio(id: &str, name: &str, kind: AudioSourceKind) -> AudioSourceConfig {
    AudioSourceConfig {
        kind,
        limiter_enabled: false,
        ..AudioSourceConfig::new(id, name)
    }
}

fn fixture() -> Arc<StudioEngine> {
    let engine = Arc::new(StudioEngine::new());
    for source in engine.get_audio_state() {
        engine.remove_audio_source(&source.id).unwrap();
    }
    engine
        .add_audio_source(audio("audio-a", "Line A", AudioSourceKind::Virtual))
        .unwrap();
    let mut intro = slide("a", "Intro");
    intro.layers.push(card("card", "Card"));
    engine
        .replace_slides(vec![intro, slide("b", "Main"), slide("c", "Outro")], "a")
        .unwrap();
    engine.update_output_config(small_output()).unwrap();
    engine
}

fn small_output() -> OutputConfig {
    OutputConfig {
        width: 160,
        height: 90,
        fps: 10,
        encoder: VideoEncoderKind::X264,
        ..Default::default()
    }
}

#[derive(Debug)]
struct WireFrame {
    opcode: u8,
    payload: Vec<u8>,
}

struct Ws {
    stream: TcpStream,
    buffer: Vec<u8>,
    request_number: u32,
}

impl Ws {
    fn connect(address: SocketAddr) -> Self {
        let stream = TcpStream::connect_timeout(&address, WAIT).unwrap();
        stream.set_nodelay(true).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        let mut ws = Self {
            stream,
            buffer: Vec::new(),
            request_number: 0,
        };
        let upgrade = format!(
            "GET / HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        ws.stream.write_all(upgrade.as_bytes()).unwrap();
        let deadline = Instant::now() + WAIT;
        let head_end = loop {
            if let Some(end) = ws.buffer.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break end + 4;
            }
            assert!(ws.buffer.len() < 8192, "oversize HTTP upgrade response");
            ws.read_more(deadline).unwrap();
        };
        let head = std::str::from_utf8(&ws.buffer[..head_end]).unwrap();
        assert!(head.starts_with("HTTP/1.1 101 "), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="),
            "{head}"
        );
        ws.buffer.drain(..head_end);
        let hello = ws.recv();
        assert_eq!(hello["op"], 0, "first frame: {hello}");
        assert_eq!(hello["d"]["rpcVersion"], 1);
        ws
    }

    fn identify(&mut self, mask: Option<u32>) {
        let mut data = json!({"rpcVersion": 1});
        if let Some(mask) = mask {
            data["eventSubscriptions"] = json!(mask);
        }
        self.send(json!({"op": 1, "d": data}));
        self.ack();
    }

    fn ack(&mut self) {
        assert_eq!(
            self.recv(),
            json!({"op": 2, "d": {"negotiatedRpcVersion": 1}})
        );
    }

    fn send(&mut self, message: Value) {
        self.raw(&message.to_string());
    }

    fn raw(&mut self, message: &str) {
        self.frame(0x81, message.as_bytes());
    }

    fn frame(&mut self, first: u8, payload: &[u8]) {
        let mask = [0x12, 0x34, 0x56, 0x78];
        let mut bytes = vec![first];
        match payload.len() {
            0..=125 => bytes.push(0x80 | payload.len() as u8),
            126..=65535 => {
                bytes.push(0x80 | 126);
                bytes.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            }
            len => {
                bytes.push(0x80 | 127);
                bytes.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        bytes.extend_from_slice(&mask);
        bytes.extend(
            payload
                .iter()
                .enumerate()
                .map(|(i, byte)| byte ^ mask[i % 4]),
        );
        self.stream.write_all(&bytes).unwrap();
    }

    fn read_more(&mut self, deadline: Instant) -> io::Result<()> {
        let mut chunk = [0; 8192];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(Some(left))?;
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(size) => {
                    self.buffer.extend_from_slice(&chunk[..size]);
                    return Ok(());
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn read_frame(&mut self, deadline: Instant) -> io::Result<WireFrame> {
        while self.buffer.len() < 2 {
            self.read_more(deadline)?;
        }
        let first = self.buffer[0];
        assert_eq!(
            first & 0xf0,
            0x80,
            "expected a complete unextended server frame"
        );
        assert_eq!(self.buffer[1] & 0x80, 0, "server frames must be unmasked");
        let short = self.buffer[1];
        let header = match short {
            126 => 4,
            127 => 10,
            _ => 2,
        };
        while self.buffer.len() < header {
            self.read_more(deadline)?;
        }
        let size = match header {
            4 => u16::from_be_bytes(self.buffer[2..4].try_into().unwrap()) as u64,
            10 => u64::from_be_bytes(self.buffer[2..10].try_into().unwrap()),
            _ => short.into(),
        };
        assert!(size <= 1_048_576, "unexpected server frame size {size}");
        assert!(first & 8 == 0 || size <= 125, "oversize control frame");
        let end = header + size as usize;
        while self.buffer.len() < end {
            self.read_more(deadline)?;
        }
        let payload = self.buffer[header..end].to_vec();
        self.buffer.drain(..end);
        Ok(WireFrame {
            opcode: first & 0x0f,
            payload,
        })
    }

    fn recv(&mut self) -> Value {
        self.recv_by(Instant::now() + WAIT)
    }

    fn recv_by(&mut self, deadline: Instant) -> Value {
        let frame = self
            .read_frame(deadline)
            .expect("expected a WebSocket text frame");
        assert_eq!(frame.opcode, 1, "{frame:?}");
        serde_json::from_slice(&frame.payload).expect("complete JSON text message")
    }

    fn expect_close(&mut self, code: u16) {
        let frame = self
            .read_frame(Instant::now() + WAIT)
            .expect("expected a Close frame");
        assert_eq!(frame.opcode, 8, "{frame:?}");
        assert!(frame.payload.len() >= 2, "{frame:?}");
        assert_eq!(
            u16::from_be_bytes(frame.payload[..2].try_into().unwrap()),
            code,
            "{frame:?}"
        );
    }

    fn quiet(&mut self) {
        let result = self.read_frame(Instant::now() + QUIET);
        assert!(
            matches!(&result, Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)),
            "expected a healthy connection with no pending message: {result:?}"
        );
        assert!(
            self.buffer.is_empty(),
            "unexpected partial frame during quiet interval"
        );
    }

    fn pong(&mut self, payload: &[u8]) {
        let frame = self.read_frame(Instant::now() + WAIT).unwrap();
        assert_eq!(frame.opcode, 10, "{frame:?}");
        assert_eq!(frame.payload, payload);
    }

    fn send_request(&mut self, name: &str, data: Option<Value>) -> String {
        self.request_number += 1;
        let id = format!("pro-{}", self.request_number);
        let mut envelope = json!({"requestType": name, "requestId": id});
        if let Some(data) = data {
            envelope["requestData"] = data;
        }
        self.send(json!({"op": 6, "d": envelope}));
        id
    }

    fn response(&mut self, name: &str, id: &str, code: u16) -> Value {
        checked_response(self.recv(), name, id, code)
    }

    fn call(&mut self, name: &str, data: Option<Value>, code: u16) -> Value {
        let id = self.send_request(name, data);
        self.response(name, &id, code)
    }

    fn get(&mut self, name: &str, data: Option<Value>) -> Value {
        self.call(name, data, 100)
            .get("responseData")
            .expect("missing responseData")
            .clone()
    }

    fn set(&mut self, name: &str, data: Value) {
        no_response_data(&self.call(name, Some(data), 100));
    }

    fn expect_event(&mut self, expected: Value) {
        assert_eq!(self.recv(), expected);
    }
}

fn checked_response(message: Value, name: &str, id: &str, code: u16) -> Value {
    assert_eq!(message["op"], 7, "{name}: {message}");
    let response = &message["d"];
    assert_eq!(response["requestType"], name, "{message}");
    assert_eq!(response["requestId"], id, "{message}");
    let status = &response["requestStatus"];
    if code == 100 {
        assert_eq!(*status, json!({"result": true, "code": 100}), "{message}");
    } else {
        no_response_data(response);
        let comment = status["comment"].as_str().expect("failure comment");
        assert!((1..=256).contains(&comment.chars().count()), "{message}");
        assert_eq!(
            *status,
            json!({"result": false, "code": code, "comment": comment}),
            "{message}"
        );
    }
    response.clone()
}

fn no_response_data(response: &Value) {
    assert!(response.get("responseData").is_none(), "{response}");
}

fn event(name: &str, intent: u32, data: Value) -> Value {
    json!({"op": 5, "d": {"eventType": name, "eventIntent": intent, "eventData": data}})
}

fn scene_event(preview: bool, id: &str, name: &str) -> Value {
    let kind = if preview {
        "CurrentPreviewSceneChanged"
    } else {
        "CurrentProgramSceneChanged"
    };
    event(kind, SCENES, json!({"sceneName": name, "sceneUuid": id}))
}

fn studio_event(enabled: bool) -> Value {
    event(
        "StudioModeStateChanged",
        UI,
        json!({"studioModeEnabled": enabled}),
    )
}

fn mute_event(muted: bool) -> Value {
    event(
        "InputMuteStateChanged",
        INPUTS,
        json!({
            "inputName": "Line A", "inputUuid": "audio-a", "inputMuted": muted
        }),
    )
}

fn item_event(id: i64, enabled: bool) -> Value {
    event(
        "SceneItemEnableStateChanged",
        ITEMS,
        json!({
            "sceneName": "Intro", "sceneUuid": "a", "sceneItemId": id, "sceneItemEnabled": enabled
        }),
    )
}

fn stream_event(active: bool) -> Value {
    let state = if active { "STARTED" } else { "STOPPED" };
    event(
        "StreamStateChanged",
        OUTPUTS,
        json!({
            "outputActive": active, "outputState": format!("OBS_WEBSOCKET_OUTPUT_{state}")
        }),
    )
}

fn assert_gain(data: &Value, db: f64) {
    let actual_db = data["inputVolumeDb"].as_f64().expect("numeric dB");
    let mul = data["inputVolumeMul"].as_f64().expect("numeric multiplier");
    assert!(
        (actual_db - db).abs() <= 1e-4,
        "dB: expected {db}, got {actual_db}"
    );
    assert!(
        (mul - 10f64.powf(db / 20.0)).abs() <= 1e-7,
        "mul: {mul}, expected gain {db} dB"
    );
    if db == 0.0 {
        assert!(
            actual_db.is_sign_positive(),
            "gain zero must be canonical positive zero"
        );
    }
}

fn volume_event(message: Value, db: f64) {
    let data = &message["d"]["eventData"];
    assert_gain(data, db);
    assert_eq!(
        message,
        event(
            "InputVolumeChanged",
            INPUTS,
            json!({
                "inputName": "Line A", "inputUuid": "audio-a",
                "inputVolumeMul": data["inputVolumeMul"], "inputVolumeDb": data["inputVolumeDb"]
            })
        )
    );
}

fn volume(ws: &mut Ws, input: &str) -> Value {
    let data = ws.get("GetInputVolume", Some(json!({"inputUuid": input})));
    assert_eq!(data.as_object().unwrap().len(), 2, "{data}");
    data
}

fn items(ws: &mut Ws, scene: &str) -> Vec<Value> {
    let data = ws.get("GetSceneItemList", Some(json!({"sceneUuid": scene})));
    assert_eq!(data.as_object().unwrap().len(), 1, "{data}");
    data["sceneItems"].as_array().unwrap().clone()
}

fn item_id(item: &Value) -> i64 {
    let id = item["sceneItemId"].as_i64().unwrap();
    assert!((1..=i32::MAX as i64).contains(&id), "{item}");
    id
}

fn alias(scene: &str, layer: &str) -> String {
    format!(
        "flat-stream:layer:{}:{}",
        URL_SAFE_NO_PAD.encode(scene),
        URL_SAFE_NO_PAD.encode(layer)
    )
}

fn editable_layer(engine: &StudioEngine, scene_id: &str, layer_id: &str) -> Layer {
    engine
        .get_project()
        .slides
        .into_iter()
        .find(|slide| slide.id == scene_id)
        .unwrap()
        .layers
        .into_iter()
        .find(|layer| layer.id == layer_id)
        .unwrap()
}

fn source(engine: &StudioEngine, id: &str) -> AudioSourceConfig {
    engine
        .get_audio_state()
        .into_iter()
        .find(|source| source.id == id)
        .unwrap()
}

struct FakeStream {
    fail: Arc<AtomicBool>,
    wrote: Arc<AtomicBool>,
}

impl StreamEncoder for FakeStream {
    fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
        self.wrote.store(true, Ordering::Release);
        if self.fail.load(Ordering::Acquire) {
            return Err(OutputError::FfmpegFailed {
                status: "1".into(),
                stderr: "acceptance fixture requested a terminal write failure".into(),
            });
        }
        Ok(())
    }

    fn stats(&self) -> OutputStats {
        OutputStats {
            live: true,
            started_at_ms: 1,
            ..OutputStats::default()
        }
    }

    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        Ok(OutputStats::default())
    }
}

fn stream_spawner(fail: Arc<AtomicBool>, wrote: Arc<AtomicBool>) -> Box<StreamSpawner> {
    Box::new(move |_, _| {
        Ok(Box::new(FakeStream {
            fail: fail.clone(),
            wrote: wrote.clone(),
        }))
    })
}

fn healthy_spawner() -> Box<StreamSpawner> {
    stream_spawner(Arc::default(), Arc::default())
}

fn start_fake(engine: &StudioEngine, spawn: &StreamSpawner) {
    engine
        .start_streaming_with(Some(STREAM.into()), spawn)
        .unwrap();
}

fn select(engine: &StudioEngine, id: &str) {
    engine.select_slide(id).unwrap();
}

fn mute(engine: &StudioEngine, muted: bool) {
    assert_eq!(
        engine
            .set_audio_source_muted("audio-a", Some(muted))
            .unwrap(),
        muted
    );
}

fn set_gain(engine: &StudioEngine, db: f32) {
    let mut config = source(engine, "audio-a");
    config.gain_db = db;
    engine.update_audio_source(config).unwrap();
}

fn set_visible(engine: &StudioEngine, visible: bool) {
    let mut layer = editable_layer(engine, "a", "card");
    layer.transform.visible = visible;
    engine.update_layer("a", layer).unwrap();
}

const BAD_MASKS: &[&str] = &[
    "null",
    "true",
    "false",
    "\"4\"",
    "[]",
    "{}",
    "-1",
    "-0",
    "4.0",
    "4e0",
    "4294967296",
    "18446744073709551616",
    "1e400",
];

#[test]
fn pro_identify_default_all_delivers_without_replay() {
    let server = Server::new();
    let mut ws = Ws::connect(server.address);
    select(&server.engine, "b");
    mute(&server.engine, true);
    ws.send(json!({"op": 1, "d": {"rpcVersion": 1}}));
    server.counts(1, 1);
    select(&server.engine, "a");
    ws.ack();
    ws.expect_event(scene_event(false, "a", "Intro"));
    ws.quiet();

    let id = item_id(&items(&mut ws, "a")[0]);
    server.engine.set_studio_mode(true);
    ws.expect_event(studio_event(true));
    ws.expect_event(scene_event(true, "a", "Intro"));
    mute(&server.engine, false);
    ws.expect_event(mute_event(false));
    set_gain(&server.engine, -6.0);
    volume_event(ws.recv(), -6.0);
    set_visible(&server.engine, false);
    ws.expect_event(item_event(id, false));
    start_fake(&server.engine, &*healthy_spawner());
    ws.expect_event(stream_event(true));
    server.engine.stop_streaming().unwrap();
    ws.expect_event(stream_event(false));
    ws.quiet();
}

#[test]
fn pro_subscriptions_filter_union_zero_and_unknown_bits() {
    let server = Server::new();
    let masks = [0, 132, INPUTS, OUTPUTS, UI, 1 | 16, 1 << 31, u32::MAX];
    let mut clients: Vec<_> = masks
        .into_iter()
        .map(|mask| server.client(Some(mask)))
        .collect();
    server.counts(8, 8);
    clients[0].get("GetVersion", None);
    clients[0].frame(0x89, b"zero still has control frames");
    clients[0].pong(b"zero still has control frames");
    let id = item_id(&items(&mut clients[0], "a")[0]);

    select(&server.engine, "b");
    server.engine.set_studio_mode(true);
    select(&server.engine, "c");
    mute(&server.engine, true);
    set_gain(&server.engine, -6.0);
    set_visible(&server.engine, false);
    start_fake(&server.engine, &*healthy_spawner());
    server.engine.stop_streaming().unwrap();

    for (mask, ws) in masks.into_iter().zip(&mut clients) {
        if mask & SCENES != 0 {
            ws.expect_event(scene_event(false, "b", "Main"));
        }
        if mask & UI != 0 {
            ws.expect_event(studio_event(true));
        }
        if mask & SCENES != 0 {
            ws.expect_event(scene_event(true, "b", "Main"));
            ws.expect_event(scene_event(true, "c", "Outro"));
        }
        if mask & INPUTS != 0 {
            ws.expect_event(mute_event(true));
            volume_event(ws.recv(), -6.0);
        }
        if mask & ITEMS != 0 {
            ws.expect_event(item_event(id, false));
        }
        if mask & OUTPUTS != 0 {
            ws.expect_event(stream_event(true));
            ws.expect_event(stream_event(false));
        }
        ws.get("GetVersion", None);
        ws.quiet();
    }
}

#[test]
fn pro_invalid_identify_subscription_closes_4004() {
    let server = Server::new();
    for token in BAD_MASKS {
        let mut ws = Ws::connect(server.address);
        ws.raw(&format!(
            r#"{{"op":1,"d":{{"rpcVersion":1,"eventSubscriptions":{token}}}}}"#
        ));
        ws.expect_close(4004);
        server.counts(0, 0);
    }
    let mut ws = server.client(Some(u32::MAX));
    ws.get("GetVersion", None);
    server.counts(1, 1);
}

#[test]
fn pro_reidentify_switches_masks_at_ack_without_replay() {
    let server = Server::new();
    let mut ws = server.client(Some(INPUTS));
    let mut peer = server.client(Some(INPUTS));
    let initial = server.counts(2, 2);
    select(&server.engine, "b");
    mute(&server.engine, true);
    ws.send(json!({"op": 3, "d": {"eventSubscriptions": SCENES, "rpcVersion": 999, "authentication": "ignored"}}));
    ws.expect_event(mute_event(true));
    ws.ack();
    peer.expect_event(mute_event(true));

    mute(&server.engine, false);
    select(&server.engine, "c");
    ws.expect_event(scene_event(false, "c", "Outro"));
    peer.expect_event(mute_event(false));

    ws.send(json!({"op": 3, "d": {"eventSubscriptions": 0}}));
    ws.ack();
    select(&server.engine, "a");
    mute(&server.engine, true);
    peer.expect_event(mute_event(true));
    ws.get("GetVersion", None);

    ws.send(json!({"op": 3, "d": {}}));
    ws.ack();
    mute(&server.engine, false);
    select(&server.engine, "b");
    ws.expect_event(mute_event(false));
    ws.expect_event(scene_event(false, "b", "Main"));
    peer.expect_event(mute_event(false));
    ws.quiet();
    peer.quiet();
    assert_eq!(server.counts(2, 2).revision, initial.revision);
}

#[test]
fn pro_invalid_reidentify_subscription_closes_only_that_client() {
    let server = Server::new();
    let mut survivor = server.client(Some(INPUTS));
    for token in BAD_MASKS {
        let mut ws = server.client(Some(SCENES));
        ws.raw(&format!(
            r#"{{"op":3,"d":{{"eventSubscriptions":{token}}}}}"#
        ));
        ws.expect_close(4004);
        server.counts(1, 1);
        survivor.get("GetVersion", None);
    }
    let mut ws = Ws::connect(server.address);
    ws.send(json!({"op": 3, "d": {}}));
    ws.expect_close(4007);

    let mut ws = server.client(Some(0));
    ws.send(json!({"op": 1, "d": {"rpcVersion": 1}}));
    ws.expect_close(4008);

    let mut ws = server.client(Some(0));
    ws.send(event("InputMuteStateChanged", INPUTS, json!({})));
    ws.expect_close(4006);
    server.counts(1, 1);
    mute(&server.engine, true);
    survivor.expect_event(mute_event(true));
    survivor.quiet();
}

#[test]
fn pro_version_advertises_ten_extensions_and_rejects_toggle_stream() {
    let server = Server::new();
    let mut ws = server.client(Some(0));
    let legacy = [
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
    ];
    let extensions = [
        ("GetCurrentPreviewScene", 506),
        ("SetCurrentPreviewScene", 506),
        ("GetInputList", 100),
        ("GetInputVolume", 301),
        ("SetInputVolume", 301),
        ("GetSceneItemList", 301),
        ("GetSceneItemEnabled", 301),
        ("SetSceneItemEnabled", 301),
        ("GetInputSettings", 301),
        ("SetInputSettings", 301),
    ];
    let version = ws.get("GetVersion", None);
    let advertised: Vec<_> = version["availableRequests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    assert_eq!(advertised.len(), 26);
    assert_eq!(
        advertised[..16].iter().copied().collect::<BTreeSet<_>>(),
        BTreeSet::from(legacy)
    );
    assert_eq!(advertised[16..], extensions.map(|(name, _)| name));
    assert_eq!(advertised.iter().collect::<BTreeSet<_>>().len(), 26);
    for (name, code) in extensions {
        ws.call(name, None, code);
    }
    ws.call("ToggleStream", None, 204);
    assert_eq!(ws.get("GetVersion", None), version);
}

fn preview_fields(id: &str, name: &str) -> Value {
    json!({"sceneUuid": id, "sceneName": name, "currentPreviewSceneUuid": id, "currentPreviewSceneName": name})
}

#[test]
fn pro_preview_requires_studio_mode_and_maps_rpc1_fields() {
    let server = Server::new();
    let mut ws = server.client(Some(0));
    for name in ["GetCurrentPreviewScene", "SetCurrentPreviewScene"] {
        for data in [None, Some(json!(false)), Some(json!({"sceneUuid": null}))] {
            ws.call(name, data, 506);
        }
    }
    let mode = server.engine.set_studio_mode(true);
    let frozen = mode.program_slide.unwrap();
    ws.call("GetCurrentPreviewScene", Some(json!([])), 301);
    for (selector, id, name) in [
        (json!({"sceneName": "Main", "extra": true}), "b", "Main"),
        (json!({"sceneUuid": "c"}), "c", "Outro"),
    ] {
        ws.set("SetCurrentPreviewScene", selector);
        for data in [None, Some(Value::Null)] {
            assert_eq!(
                ws.get("GetCurrentPreviewScene", data),
                preview_fields(id, name)
            );
        }
        let list = ws.get("GetSceneList", None);
        assert_eq!(list["currentPreviewSceneUuid"], id);
        assert_eq!(list["currentPreviewSceneName"], name);
        assert_eq!(list["currentProgramSceneUuid"], "a");
        assert_eq!(list["currentProgramSceneName"], "Intro");
        assert_eq!(
            list["scenes"],
            json!([
                {"sceneIndex": 0, "sceneName": "Outro", "sceneUuid": "c"},
                {"sceneIndex": 1, "sceneName": "Main", "sceneUuid": "b"},
                {"sceneIndex": 2, "sceneName": "Intro", "sceneUuid": "a"},
            ])
        );
        assert_eq!(
            server.engine.get_studio_mode().program_slide.as_ref(),
            Some(&frozen)
        );
    }
    server.engine.replace_slides(vec![], "").unwrap();
    ws.call("GetCurrentPreviewScene", Some(json!(42)), 301);
    ws.call("GetCurrentPreviewScene", None, 600);
    let list = ws.get("GetSceneList", None);
    assert_eq!(list["scenes"], json!([]));
    assert_eq!(list["currentPreviewSceneUuid"], Value::Null);
    assert_eq!(list["currentPreviewSceneName"], Value::Null);
}

#[test]
fn pro_scene_selectors_prefer_uuid_and_first_duplicate_name() {
    let server = Server::new();
    server.engine.rename_slide("b", "Intro".into()).unwrap();
    server
        .engine
        .add_layer("b", card("b-card", "Second card"))
        .unwrap();
    server.engine.set_studio_mode(true);
    let mut ws = server.client(Some(0));
    for (selector, id, layer) in [
        (json!({"sceneName": "Intro"}), "a", "Card"),
        (
            json!({"sceneUuid": "b", "sceneName": "Intro"}),
            "b",
            "Second card",
        ),
    ] {
        ws.set("SetCurrentPreviewScene", selector.clone());
        assert_eq!(
            ws.get("GetCurrentPreviewScene", None),
            preview_fields(id, "Intro")
        );
        let listed = ws.get("GetSceneItemList", Some(selector));
        assert_eq!(listed["sceneItems"][0]["sourceName"], layer);
    }
    for name in ["SetCurrentPreviewScene", "GetSceneItemList"] {
        for (data, code) in [
            (None, 301),
            (Some(Value::Null), 301),
            (Some(json!([])), 301),
            (Some(json!({})), 300),
            (Some(json!({"sceneName": 7})), 401),
            (Some(json!({"sceneName": ""})), 403),
            (Some(json!({"sceneName": " Intro"})), 600),
            (Some(json!({"sceneUuid": null, "sceneName": "Intro"})), 300),
            (Some(json!({"sceneUuid": 7, "sceneName": "Intro"})), 401),
            (Some(json!({"sceneUuid": "", "sceneName": "Intro"})), 403),
            (
                Some(json!({"sceneUuid": "missing", "sceneName": "Intro"})),
                600,
            ),
        ] {
            ws.call(name, data, code);
        }
    }
}

#[test]
fn pro_scene_events_follow_selection_take_and_studio_mode() {
    let server = Server::new();
    let mut ws = server.client(Some(SCENES | UI));
    let name = "SetCurrentProgramScene";
    let request = ws.send_request(name, Some(json!({"sceneUuid": "b"})));
    ws.expect_event(scene_event(false, "b", "Main"));
    ws.response(name, &request, 100);

    let name = "SetStudioModeEnabled";
    let request = ws.send_request(name, Some(json!({"studioModeEnabled": true})));
    ws.expect_event(studio_event(true));
    ws.expect_event(scene_event(true, "b", "Main"));
    ws.response(name, &request, 100);

    let name = "SetCurrentPreviewScene";
    let request = ws.send_request(name, Some(json!({"sceneUuid": "c"})));
    ws.expect_event(scene_event(true, "c", "Outro"));
    no_response_data(&ws.response(name, &request, 100));

    let name = "TriggerStudioModeTransition";
    let request = ws.send_request(name, None);
    ws.expect_event(scene_event(false, "c", "Outro"));
    ws.response(name, &request, 100);

    let name = "SetCurrentProgramScene";
    let request = ws.send_request(name, Some(json!({"sceneUuid": "a"})));
    ws.expect_event(scene_event(false, "a", "Intro"));
    ws.expect_event(scene_event(true, "a", "Intro"));
    ws.response(name, &request, 100);

    let name = "SetCurrentPreviewScene";
    let request = ws.send_request(name, Some(json!({"sceneUuid": "b"})));
    ws.expect_event(scene_event(true, "b", "Main"));
    ws.response(name, &request, 100);
    let name = "SetStudioModeEnabled";
    let request = ws.send_request(name, Some(json!({"studioModeEnabled": false})));
    ws.expect_event(studio_event(false));
    ws.expect_event(scene_event(false, "b", "Main"));
    ws.response(name, &request, 100);
    ws.quiet();
}

#[test]
fn pro_external_scene_changes_include_replacement_and_completed_swap() {
    let server = Server::new();
    let mut ws = server.client(Some(SCENES | UI));
    server.engine.set_studio_mode(true);
    ws.expect_event(studio_event(true));
    ws.expect_event(scene_event(true, "a", "Intro"));
    select(&server.engine, "b");
    ws.expect_event(scene_event(true, "b", "Main"));

    server.engine.transition_to_program_with_options(
        Some(30),
        None,
        Some(TransitionKind::Fade),
        true,
    );
    ws.expect_event(scene_event(false, "b", "Main"));
    // A getter may complete the swap. On that call the preview event must precede its response.
    let deadline = Instant::now() + WAIT;
    until("preview swap", || {
        let name = "GetCurrentPreviewScene";
        let id = ws.send_request(name, None);
        let mut message = ws.recv_by(deadline);
        let completed = message["op"] == 5;
        if completed {
            assert_eq!(message, scene_event(true, "a", "Intro"));
            message = ws.recv_by(deadline);
        }
        let response = checked_response(message, name, &id, 100);
        if completed {
            assert_eq!(response["responseData"], preview_fields("a", "Intro"));
            Some(())
        } else {
            assert_eq!(response["responseData"], preview_fields("b", "Main"));
            None
        }
    });

    server.engine.rename_slide("a", "Renamed".into()).unwrap();
    assert_eq!(
        ws.get("GetCurrentPreviewScene", None),
        preview_fields("a", "Renamed")
    );
    ws.quiet();
    server
        .engine
        .replace_slides(vec![slide("d", "New"), slide("e", "Next")], "d")
        .unwrap();
    ws.expect_event(scene_event(true, "d", "New"));
    assert_eq!(ws.get("GetSceneList", None)["currentProgramSceneUuid"], "b");
    ws.quiet();

    let project_json = server.engine.export_project_json().unwrap();
    server.engine.import_project_json(&project_json).unwrap();
    ws.expect_event(scene_event(false, "d", "New"));
    assert_eq!(ws.get("GetSceneList", None)["currentProgramSceneUuid"], "d");
    ws.quiet();

    server.engine.delete_slide("d").unwrap();
    let actual = server.engine.get_studio_mode();
    assert_eq!(actual.selected_slide_id.as_deref(), Some("e"));
    if actual.program_slide_id == "e" {
        ws.expect_event(scene_event(false, "e", "Next"));
    }
    ws.expect_event(scene_event(true, "e", "Next"));
    server.engine.delete_slide("e").unwrap();
    ws.call("GetCurrentPreviewScene", None, 600);
    ws.quiet();
}

fn entry(name: &str, id: &str, kind: &str) -> Value {
    json!({"inputName": name, "inputUuid": id, "inputKind": kind, "unversionedInputKind": kind})
}

#[test]
fn pro_input_list_maps_audio_and_text_with_addressable_ids() {
    let engine = fixture();
    engine.remove_audio_source("audio-a").unwrap();
    let raw = "字幕/🦀";
    let base = alias("a", raw);
    let next_collision = format!("{base}~1");
    let audio = [
        (
            "mic",
            "Mic",
            AudioSourceKind::Microphone,
            "flat_stream_microphone",
        ),
        (
            "system",
            "System",
            AudioSourceKind::SystemAudio,
            "flat_stream_system_audio",
        ),
        (
            base.as_str(),
            "App",
            AudioSourceKind::Application,
            "flat_stream_application",
        ),
        (
            next_collision.as_str(),
            "Virtual",
            AudioSourceKind::Virtual,
            "flat_stream_virtual",
        ),
    ];
    for (id, name, kind, _) in audio.iter().copied() {
        engine
            .add_audio_source(self::audio(id, name, kind))
            .unwrap();
    }
    let mut hidden = title(raw, "Hidden", "first text");
    hidden.transform.visible = false;
    engine.add_layer("a", hidden).unwrap();
    engine
        .add_layer("b", title(raw, "Other", "second text"))
        .unwrap();
    let aliases = [format!("{base}~2"), alias("b", raw)];
    let text = [
        entry("Hidden", &aliases[0], "text_gdiplus"),
        entry("Other", &aliases[1], "text_gdiplus"),
    ];
    let expected: Vec<_> = audio
        .iter()
        .map(|(id, name, _, label)| entry(name, id, label))
        .chain(text.iter().cloned())
        .collect();

    let server = Server::start(engine);
    let mut ws = server.client(Some(0));
    for data in [
        None,
        Some(Value::Null),
        Some(json!({"inputKind": null, "ignored": true})),
    ] {
        assert_eq!(ws.get("GetInputList", data), json!({"inputs": expected}));
    }
    assert_eq!(
        ws.get("GetInputList", Some(json!({"inputKind": "text_gdiplus"}))),
        json!({"inputs": text})
    );
    for (index, (_, _, _, label)) in audio.iter().enumerate() {
        assert_eq!(
            ws.get("GetInputList", Some(json!({"inputKind": label}))),
            json!({"inputs": [&expected[index]]})
        );
        assert_gain(&volume(&mut ws, audio[index].0), 0.0);
    }
    for filter in ["", "TEXT_GDIPLUS", "unmatched"] {
        assert_eq!(
            ws.get("GetInputList", Some(json!({"inputKind": filter}))),
            json!({"inputs": []})
        );
    }
    ws.call("GetInputList", Some(json!({"inputKind": 42})), 401);
    ws.call("GetInputList", Some(json!(false)), 301);

    for (index, scene) in ["a", "b"].into_iter().enumerate() {
        let listed = items(&mut ws, scene);
        let item = listed
            .iter()
            .find(|item| item["sourceUuid"] == aliases[index])
            .unwrap();
        assert_eq!(item["sceneItemEnabled"], index != 0);
        let label = if index == 0 {
            "first text"
        } else {
            "second text"
        };
        assert_eq!(
            ws.get(
                "GetInputSettings",
                Some(json!({"inputUuid": item["sourceUuid"]}))
            ),
            json!({"inputKind": "text_gdiplus", "inputSettings": {"text": label}})
        );
    }
    assert_eq!(
        expected
            .iter()
            .map(|entry| entry["inputUuid"].as_str().unwrap())
            .collect::<BTreeSet<_>>()
            .len(),
        expected.len()
    );
    for (id, _, _, _) in audio {
        server.engine.remove_audio_source(id).unwrap();
    }
    server
        .engine
        .replace_slides(vec![slide("empty", "Empty")], "empty")
        .unwrap();
    assert_eq!(ws.get("GetInputList", None), json!({"inputs": []}));
}

#[test]
fn pro_duplicate_input_names_resolve_in_the_supported_domain() {
    let server = Server::new();
    server
        .engine
        .add_audio_source(audio("later", "Line A", AudioSourceKind::Virtual))
        .unwrap();
    server
        .engine
        .add_audio_source(audio("only", "Audio only", AudioSourceKind::Virtual))
        .unwrap();
    server
        .engine
        .add_layer("a", title("first", "Line A", "first"))
        .unwrap();
    server
        .engine
        .add_layer("b", title("later", "Line A", "later"))
        .unwrap();
    let mut ws = server.client(Some(0));

    ws.call(
        "SetInputMute",
        Some(json!({"inputName": "Line A", "inputMuted": true})),
        100,
    );
    assert!(source(&server.engine, "audio-a").muted);
    assert!(!source(&server.engine, "later").muted);
    ws.set(
        "SetInputVolume",
        json!({"inputName": "Line A", "inputVolumeDb": -12}),
    );
    ws.set(
        "SetInputVolume",
        json!({"inputUuid": "later", "inputName": "Audio only", "inputVolumeDb": 6}),
    );
    assert_gain(&volume(&mut ws, "audio-a"), -12.0);
    assert_gain(&volume(&mut ws, "later"), 6.0);
    assert_gain(&volume(&mut ws, "only"), 0.0);

    let first = ws.get("GetInputSettings", Some(json!({"inputName": "Line A"})));
    assert_eq!(first["inputSettings"]["text"], "first");
    let later_text = alias("b", "later");
    let later = ws.get(
        "GetInputSettings",
        Some(json!({"inputUuid": later_text, "inputName": "Audio only"})),
    );
    assert_eq!(later["inputSettings"]["text"], "later");
    for (request, mut data) in [
        ("GetInputMute", json!({})),
        ("SetInputMute", json!({"inputMuted": true})),
        ("ToggleInputMute", json!({})),
        ("GetInputVolume", json!({})),
        ("SetInputVolume", json!({"inputVolumeDb": 0})),
    ] {
        data["inputUuid"] = json!(later_text);
        data["inputName"] = json!("Line A");
        ws.call(request, Some(data), 600);
    }
    for selector in [
        json!({"inputUuid": "only", "inputName": "Line A"}),
        json!({"inputName": "Audio only"}),
    ] {
        ws.call("GetInputSettings", Some(selector), 602);
    }
}

#[test]
fn pro_volume_converts_to_effective_gain_and_preserves_other_fields() {
    let server = Server::new();
    let mut original = source(&server.engine, "audio-a");
    original.muted = true;
    original.invert_polarity = true;
    original.buses.record = false;
    server.engine.update_audio_source(original).unwrap();
    let original = source(&server.engine, "audio-a");
    let mut ws = server.client(Some(INPUTS));
    for (field, value, db) in [
        ("inputVolumeMul", 0.0, -96.0),
        ("inputVolumeMul", 0.5, -6.020599913),
        ("inputVolumeMul", 1.0, 0.0),
        ("inputVolumeMul", 2.0, 6.020599913),
        ("inputVolumeDb", -100.0, -96.0),
        ("inputVolumeDb", -6.0, -6.0),
        ("inputVolumeDb", -0.0, 0.0),
        ("inputVolumeDb", 6.0, 6.0),
    ] {
        let mut data = json!({"inputName": "Line A"});
        data[field] = json!(value);
        let id = ws.send_request("SetInputVolume", Some(data));
        volume_event(ws.recv(), db);
        no_response_data(&ws.response("SetInputVolume", &id, 100));
        assert_gain(&volume(&mut ws, "audio-a"), db);
        let mut stored = source(&server.engine, "audio-a");
        assert!((f64::from(stored.gain_db) - db).abs() <= 1e-4, "{stored:?}");
        stored.gain_db = original.gain_db;
        assert_eq!(stored, original);
    }
    set_gain(&server.engine, 12.0);
    volume_event(ws.recv(), 12.0);
    assert_gain(&volume(&mut ws, "audio-a"), 12.0);

    // Virtual capture supplies the deterministic 220 Hz tone used by the audio acceptance fixture.
    // Measure five 20 ms blocks per gain (22 whole cycles), with neutral channel processing.
    let mut tone = audio("audio-a", "Line A", AudioSourceKind::Virtual);
    tone.gain_db = 0.0;
    server.engine.update_audio_source(tone).unwrap();
    ws.expect_event(mute_event(false));
    volume_event(ws.recv(), 0.0);
    let level = || {
        (0..5)
            .map(|_| {
                let meters = server.engine.poll_audio_meters().unwrap();
                let db = meters.sources["audio-a"].rms_db;
                assert!(
                    db.is_finite() && db > -40.0,
                    "virtual tone must reach the mixer: {db}"
                );
                db
            })
            .sum::<f32>()
            / 5.0
    };
    let unity = level();
    let id = ws.send_request(
        "SetInputVolume",
        Some(json!({"inputUuid": "audio-a", "inputVolumeMul": 0.5})),
    );
    volume_event(ws.recv(), -6.020599913);
    ws.response("SetInputVolume", &id, 100);
    let half = level();
    assert!(
        (half - unity + 6.0206).abs() < 0.25,
        "virtual tone: unity {unity}, half {half}"
    );
    ws.quiet();
}

fn raw_request(ws: &mut Ws, name: &str, fields: &str, code: u16) {
    ws.raw(&format!(
        r#"{{"op":6,"d":{{"requestType":"{name}","requestId":"raw","requestData":{{{fields}}}}}}}"#
    ));
    if code == 4002 {
        ws.expect_close(code);
    } else {
        ws.response(name, "raw", code);
    }
}

#[test]
fn pro_volume_validation_classifies_numeric_and_json_errors() {
    let server = Server::new();
    let mut ws = server.client(Some(INPUTS));
    let name = "SetInputVolume";
    ws.call(name, None, 301);
    ws.call(name, Some(Value::Null), 301);
    ws.call(name, Some(json!({"inputUuid": "audio-a"})), 300);
    ws.call(
        name,
        Some(json!({"inputUuid": null, "inputName": "Line A", "inputVolumeDb": -3})),
        300,
    );
    ws.call(
        name,
        Some(json!({"inputUuid": "absent", "inputVolumeDb": null})),
        400,
    );
    for fields in [
        r#""inputVolumeMul":0,"inputVolumeDb":0"#,
        r#""inputVolumeMul":null,"inputVolumeDb":-3"#,
        r#""inputVolumeMul":-0.000000001"#,
        r#""inputVolumeMul":2.000000001"#,
        r#""inputVolumeDb":-100.000000001"#,
        r#""inputVolumeDb":6.000000001"#,
    ] {
        raw_request(
            &mut ws,
            name,
            &format!(r#""inputUuid":"audio-a",{fields}"#),
            400,
        );
    }
    for field in ["inputVolumeMul", "inputVolumeDb"] {
        for invalid in [
            "null",
            "\"NaN\"",
            "\"Infinity\"",
            "\"-Infinity\"",
            "true",
            "[]",
            "{}",
            "1e400",
            "-1e400",
        ] {
            raw_request(
                &mut ws,
                name,
                &format!(r#""inputUuid":"audio-a","{field}":{invalid}"#),
                400,
            );
        }
    }
    assert_gain(&volume(&mut ws, "audio-a"), 0.0);
    assert_eq!(source(&server.engine, "audio-a").gain_db, 0.0);
    ws.quiet();
    for token in ["NaN", "Infinity", "-Infinity"] {
        let mut bad = server.client(Some(0));
        raw_request(
            &mut bad,
            name,
            &format!(r#""inputUuid":"audio-a","inputVolumeDb":{token}"#),
            4002,
        );
    }
    ws.get("GetVersion", None);
}

#[test]
fn pro_mute_and_volume_events_follow_ws_and_external_commits() {
    let server = Server::new();
    let mut issuer = server.client(Some(INPUTS));
    let mut peer = server.client(Some(INPUTS));
    let mut other = server.client(Some(SCENES));
    for (name, data, muted) in [
        (
            "SetInputMute",
            json!({"inputUuid": "audio-a", "inputMuted": true}),
            true,
        ),
        ("ToggleInputMute", json!({"inputName": "Line A"}), false),
    ] {
        let id = issuer.send_request(name, Some(data));
        issuer.expect_event(mute_event(muted));
        issuer.response(name, &id, 100);
        peer.expect_event(mute_event(muted));
    }
    let id = issuer.send_request(
        "SetInputVolume",
        Some(json!({"inputUuid": "audio-a", "inputVolumeDb": 6})),
    );
    volume_event(issuer.recv(), 6.0);
    issuer.response("SetInputVolume", &id, 100);
    volume_event(peer.recv(), 6.0);

    mute(&server.engine, true);
    issuer.expect_event(mute_event(true));
    peer.expect_event(mute_event(true));
    let mut config = source(&server.engine, "audio-a");
    config.gain_db = -96.0;
    config.muted = false;
    server.engine.update_audio_source(config.clone()).unwrap();
    for client in [&mut issuer, &mut peer] {
        client.expect_event(mute_event(false));
        volume_event(client.recv(), -96.0);
    }
    server.engine.update_audio_source(config).unwrap();
    mute(&server.engine, false);
    issuer.call(
        "SetInputMute",
        Some(json!({"inputUuid": "audio-a", "inputMuted": false})),
        100,
    );
    issuer.set(
        "SetInputVolume",
        json!({"inputUuid": "audio-a", "inputVolumeMul": 0}),
    );
    issuer.set(
        "SetInputVolume",
        json!({"inputUuid": "audio-a", "inputVolumeDb": -100}),
    );
    for client in [&mut issuer, &mut peer, &mut other] {
        client.get("GetVersion", None);
        client.quiet();
    }
}

fn assert_item(value: &Value, scene: &str, layer: &Layer, index: usize) -> i64 {
    let id = item_id(value);
    assert_eq!(
        *value,
        json!({
            "sceneItemId": id,
            "sourceName": layer.name,
            "sourceUuid": alias(scene, &layer.id),
            "sceneItemEnabled": layer.transform.visible,
            "sceneItemIndex": index
        })
    );
    id
}

fn ids_by_alias(listed: &[Value]) -> BTreeMap<String, i64> {
    listed
        .iter()
        .map(|item| {
            (
                item["sourceUuid"].as_str().unwrap().to_owned(),
                item_id(item),
            )
        })
        .collect()
}

#[test]
fn pro_scene_item_ids_and_indexes_survive_edits_and_reconnect() {
    let engine = fixture();
    let mut a = slide("a", "Intro");
    let mut late = card("same", "Duplicate");
    late.transform.z_index = 5;
    let mut first_tie = title("tie1", "Duplicate", "Text");
    first_tie.transform.z_index = -3;
    first_tie.transform.visible = false;
    first_tie.group_id = Some("group-1".into());
    let mut second_tie = card("tie2", "Second tie");
    second_tie.transform.z_index = -3;
    a.layers = vec![late.clone(), first_tie.clone(), second_tie.clone()];
    let mut b = slide("b", "Main");
    let repeated = card("same", "Duplicate");
    b.layers.push(repeated.clone());
    let c = slide("c", "Empty");
    engine
        .replace_slides(vec![a.clone(), b.clone(), c.clone()], "a")
        .unwrap();

    let server = Server::start(engine.clone());
    let mut ws = server.client(Some(0));
    let listed = items(&mut ws, "a");
    assert_eq!(listed.len(), 3);
    for (index, layer) in [&first_tie, &second_tie, &late].into_iter().enumerate() {
        assert_item(&listed[index], "a", layer, index);
    }
    let a_ids = ids_by_alias(&listed);
    let b_list = items(&mut ws, "b");
    assert_eq!(b_list.len(), 1);
    let b_id = assert_item(&b_list[0], "b", &repeated, 0);
    assert_eq!(
        a_ids
            .values()
            .copied()
            .chain([b_id])
            .collect::<BTreeSet<_>>()
            .len(),
        4
    );
    assert!(items(&mut ws, "c").is_empty());

    engine.rename_slide("a", "Renamed scene".into()).unwrap();
    a.name = "Renamed scene".into();
    late.name = "Renamed layer".into();
    engine.update_layer("a", late.clone()).unwrap();
    assert_eq!(ids_by_alias(&items(&mut ws, "a")), a_ids);

    a.layers = vec![second_tie.clone(), late.clone(), first_tie.clone()];
    engine.replace_slides(vec![c, b, a], "a").unwrap();
    let listed = items(&mut ws, "a");
    for (index, layer) in [&second_tie, &first_tie, &late].into_iter().enumerate() {
        assert_item(&listed[index], "a", layer, index);
    }
    assert_eq!(ids_by_alias(&listed), a_ids);
    drop(ws);
    server.counts(0, 0);
    let mut ws = server.client(Some(0));
    assert_eq!(ids_by_alias(&items(&mut ws, "a")), a_ids);
    drop(ws);
    server.stop();
    let restarted = Server::start(engine.clone());
    let mut ws = restarted.client(Some(0));
    assert_eq!(ids_by_alias(&items(&mut ws, "a")), a_ids);
    assert_eq!(item_id(&items(&mut ws, "b")[0]), b_id);

    let retired = a_ids[&alias("a", "same")];
    engine.delete_layer("a", "same").unwrap();
    engine.add_layer("a", late).unwrap();
    let new_ids = ids_by_alias(&items(&mut ws, "a"));
    assert_ne!(new_ids[&alias("a", "same")], retired);
    for layer in ["tie1", "tie2"] {
        let uuid = alias("a", layer);
        assert_eq!(new_ids[&uuid], a_ids[&uuid]);
    }
    ws.call(
        "GetSceneItemEnabled",
        Some(json!({"sceneUuid": "a", "sceneItemId": retired})),
        600,
    );
}

#[test]
fn pro_scene_item_enabled_validates_scope_and_integer_range() {
    let server = Server::new();
    server
        .engine
        .add_layer("b", card("card", "Other card"))
        .unwrap();
    let mut ws = server.client(Some(ITEMS));
    let id = item_id(&items(&mut ws, "a")[0]);
    let other = item_id(&items(&mut ws, "b")[0]);
    assert_ne!(id, other);
    assert_eq!(
        ws.get(
            "GetSceneItemEnabled",
            Some(json!({"sceneName": "Intro", "sceneItemId": id}))
        ),
        json!({"sceneItemEnabled": true})
    );
    let request = ws.send_request(
        "SetSceneItemEnabled",
        Some(json!({
            "sceneUuid": "a", "sceneName": "Main", "sceneItemId": id, "sceneItemEnabled": false
        })),
    );
    ws.expect_event(item_event(id, false));
    no_response_data(&ws.response("SetSceneItemEnabled", &request, 100));

    for (name, suffix) in [
        ("GetSceneItemEnabled", ""),
        ("SetSceneItemEnabled", r#","sceneItemEnabled":true"#),
    ] {
        for (selector, code) in [
            (format!(r#""sceneUuid":"b","sceneItemId":{id}"#), 600),
            (r#""sceneUuid":"a","sceneItemId":0"#.into(), 600),
            (r#""sceneUuid":"a","sceneItemId":2147483647"#.into(), 600),
            (r#""sceneUuid":"a","sceneItemId":null"#.into(), 300),
            (r#""sceneUuid":"a""#.into(), 300),
        ] {
            raw_request(&mut ws, name, &format!("{selector}{suffix}"), code);
        }
        for token in [
            "-1",
            "-0",
            "1.0",
            "1e0",
            "\"1\"",
            "true",
            "[]",
            "{}",
            "2147483648",
            "18446744073709551616",
            "1e400",
        ] {
            raw_request(
                &mut ws,
                name,
                &format!(r#""sceneUuid":"a","sceneItemId":{token}{suffix}"#),
                400,
            );
        }
    }
    for (field, result) in [
        (None, 300),
        (Some(Value::Null), 300),
        (Some(json!("true")), 401),
    ] {
        let mut data = json!({"sceneUuid": "absent", "sceneItemId": id});
        if let Some(field) = field {
            data["sceneItemEnabled"] = field;
        }
        ws.call("SetSceneItemEnabled", Some(data), result);
    }
    assert_eq!(
        ws.get(
            "GetSceneItemEnabled",
            Some(json!({"sceneUuid": "a", "sceneItemId": id}))
        ),
        json!({"sceneItemEnabled": false})
    );
    assert!(
        editable_layer(&server.engine, "b", "card")
            .transform
            .visible
    );
    ws.quiet();
}

#[test]
fn pro_visibility_events_follow_ws_and_native_updates() {
    let server = Server::new();
    server
        .engine
        .add_layer("a", card("survivor", "Survivor"))
        .unwrap();
    server
        .engine
        .add_layer("a", card("removed", "Removed"))
        .unwrap();
    server.engine.set_studio_mode(true);
    let mut ws = server.client(Some(ITEMS));
    let initial = editable_layer(&server.engine, "a", "card");
    let ids = ids_by_alias(&items(&mut ws, "a"));
    let id = ids[&alias("a", "card")];
    let request = ws.send_request(
        "SetSceneItemEnabled",
        Some(json!({
            "sceneUuid": "a", "sceneItemId": id, "sceneItemEnabled": false
        })),
    );
    ws.expect_event(item_event(id, false));
    no_response_data(&ws.response("SetSceneItemEnabled", &request, 100));
    let mut expected = initial.clone();
    expected.transform.visible = false;
    assert_eq!(editable_layer(&server.engine, "a", "card"), expected);
    set_visible(&server.engine, true);
    ws.expect_event(item_event(id, true));
    assert_eq!(editable_layer(&server.engine, "a", "card"), initial);

    server
        .engine
        .upsert_studio_macro(StudioMacro {
            id: "hide".into(),
            name: "Hide card".into(),
            steps: vec![MacroStep::SetLayerVisible {
                layer_id: "card".into(),
                visible: false,
            }],
        })
        .unwrap();
    assert_eq!(server.engine.run_studio_macro("hide".into()).unwrap(), 1);
    ws.expect_event(item_event(id, false));
    assert_eq!(editable_layer(&server.engine, "a", "card"), expected);
    let frozen = server.engine.get_studio_mode().program_slide.unwrap();
    assert_eq!(
        frozen.layers.iter().find(|layer| layer.id == "card"),
        Some(&initial)
    );
    server.engine.transition_to_program_with_options(
        Some(0),
        None,
        Some(TransitionKind::Cut),
        false,
    );
    let taken = server.engine.get_studio_mode().program_slide.unwrap();
    assert_eq!(
        taken.layers.iter().find(|layer| layer.id == "card"),
        Some(&expected)
    );

    let mut slides = server.engine.get_project().slides;
    let a = slides.iter_mut().find(|slide| slide.id == "a").unwrap();
    a.layers.retain(|layer| layer.id != "removed");
    let mut surviving = a
        .layers
        .iter_mut()
        .find(|layer| layer.id == "survivor")
        .unwrap()
        .clone();
    surviving.transform.visible = false;
    *a.layers
        .iter_mut()
        .find(|layer| layer.id == "survivor")
        .unwrap() = surviving.clone();
    let mut added = card("added", "Added");
    added.transform.visible = false;
    a.layers.insert(0, added);
    server.engine.replace_slides(slides, "a").unwrap();
    ws.expect_event(item_event(ids[&alias("a", "survivor")], false));
    assert_eq!(editable_layer(&server.engine, "a", "survivor"), surviving);
    assert_eq!(editable_layer(&server.engine, "a", "card"), expected);
    ws.quiet();
}

#[test]
fn pro_text_settings_roundtrip_and_keep_other_layer_fields() {
    let server = Server::new();
    let mut initial = title("title/字幕", "Caption", "Ready");
    initial.group_id = Some("titles".into());
    initial.transform.visible = false;
    initial.filters.push(LayerFilter {
        id: "luma".into(),
        enabled: true,
        kind: LayerFilterKind::LumaKey {
            luma_min: 0.3,
            luma_max: 0.9,
            luma_min_smooth: 0.1,
            luma_max_smooth: 0.2,
        },
    });
    server.engine.add_layer("a", initial.clone()).unwrap();
    let mut expected = editable_layer(&server.engine, "a", &initial.id);
    let other = editable_layer(&server.engine, "a", "card");
    server.engine.set_studio_mode(true);
    let frozen = server.engine.get_studio_mode().program_slide.unwrap();
    let mut ws = server.client(None);
    assert_eq!(
        ws.get("GetInputSettings", Some(json!({"inputName": "Caption"}))),
        json!({
            "inputKind": "text_gdiplus", "inputSettings": {"text": "Ready"}
        })
    );

    let uuid = alias("a", &initial.id);
    for (value, by_uuid, overlay) in [
        ("日本語 🦀\nsecond\r\nthird", false, Some(true)),
        (" \t\n ", true, Some(false)),
        ("", true, None),
    ] {
        let selector = if by_uuid {
            json!({"inputUuid": uuid, "inputName": "Card"})
        } else {
            json!({"inputName": "Caption"})
        };
        let mut update = selector.clone();
        update["inputSettings"] = json!({"text": value, "fontSize": 900, "extra": {"value": true}});
        if let Some(overlay) = overlay {
            update["overlay"] = json!(overlay);
        }
        ws.set("SetInputSettings", update);
        assert_eq!(
            ws.get("GetInputSettings", Some(selector)),
            json!({
                "inputKind": "text_gdiplus", "inputSettings": {"text": value}
            })
        );
        let LayerKind::Text { text, .. } = &mut expected.kind else {
            unreachable!()
        };
        *text = value.into();
        assert_eq!(editable_layer(&server.engine, "a", &initial.id), expected);
        assert_eq!(editable_layer(&server.engine, "a", "card"), other);
        assert_eq!(
            server.engine.get_studio_mode().program_slide.as_ref(),
            Some(&frozen)
        );
    }

    for (data, code) in [
        (json!({}), 300),
        (
            json!({"inputUuid": null, "inputName": "Caption", "inputSettings": {"text": "x"}}),
            300,
        ),
        (json!({"inputUuid": false}), 401),
        (json!({"inputUuid": ""}), 403),
        (json!({"inputName": "absent"}), 300),
        (json!({"inputName": "absent", "inputSettings": null}), 300),
        (json!({"inputName": "absent", "inputSettings": {}}), 300),
        (
            json!({"inputName": "absent", "inputSettings": {"text": null}}),
            300,
        ),
        (json!({"inputName": "absent", "inputSettings": []}), 401),
        (
            json!({"inputName": "absent", "inputSettings": {"text": 7}}),
            401,
        ),
        (
            json!({"inputName": "absent", "inputSettings": {"text": "x"}, "overlay": null}),
            401,
        ),
        (
            json!({"inputName": "Line A", "inputSettings": {"text": "x"}, "overlay": 0}),
            401,
        ),
    ] {
        ws.call("SetInputSettings", Some(data), code);
    }
    ws.call("SetInputSettings", Some(json!(false)), 301);
    for (selector, code) in [
        (json!({"inputName": "missing"}), 600),
        (json!({"inputName": "Line A"}), 602),
        (json!({"inputUuid": "audio-a"}), 602),
        (json!({"inputName": "Card"}), 602),
        (json!({"inputUuid": alias("a", "card")}), 602),
    ] {
        ws.call("GetInputSettings", Some(selector.clone()), code);
        let mut data = selector;
        data["inputSettings"] = json!({"text": "untouched"});
        ws.call("SetInputSettings", Some(data), code);
    }
    assert_eq!(editable_layer(&server.engine, "a", &initial.id), expected);
    ws.quiet();
    server.engine.transition_to_program_with_options(
        Some(0),
        None,
        Some(TransitionKind::Cut),
        false,
    );
    assert_eq!(
        server
            .engine
            .get_studio_mode()
            .program_slide
            .unwrap()
            .layers
            .into_iter()
            .find(|layer| layer.id == initial.id),
        Some(expected)
    );
}

#[cfg(unix)]
use flat_studio::RecordingProbe;
#[cfg(unix)]
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

#[cfg(unix)]
struct ChildGuard(Child);

#[cfg(unix)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
fn require_ffmpeg() {
    let mut child = ChildGuard(
        Command::new("ffmpeg")
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the media acceptance lane requires FFmpeg"),
    );
    let status = until("ffmpeg -version", || child.0.try_wait().unwrap());
    assert!(status.success(), "ffmpeg -version: {status}");
}

#[cfg(unix)]
fn record_server(path: &Path) -> Server {
    let engine = fixture();
    engine
        .update_output_config(OutputConfig {
            record_path: path.to_str().unwrap().into(),
            ..small_output()
        })
        .unwrap();
    Server::start(engine)
}

#[cfg(unix)]
fn record_event(state: &str, path: Option<&str>) -> Value {
    event(
        "RecordStateChanged",
        OUTPUTS,
        json!({
            "outputActive": state != "STOPPED",
            "outputState": format!("OBS_WEBSOCKET_OUTPUT_{state}"),
            "outputPath": path
        }),
    )
}

#[cfg(unix)]
fn record_frame(engine: &StudioEngine) {
    until("a synthetic recording frame", || {
        let stats = engine.get_output_stats().recording;
        assert!(stats.live, "recording exited before its first frame");
        (stats.video_frames > 0).then_some(())
    });
}

#[cfg(unix)]
#[test]
fn pro_record_events_report_actual_final_path_and_pause_resume() {
    require_ffmpeg();
    let dir = tempfile::tempdir().unwrap();
    let configured = dir.path().join("configured.mp4");
    let override_path = dir.path().join("native-override.mp4");
    let server = record_server(&configured);
    let mut issuer = server.client(Some(OUTPUTS));
    let mut observer = server.client(Some(OUTPUTS));

    let id = issuer.send_request("StartRecord", None);
    issuer.expect_event(record_event("STARTED", None));
    issuer.response("StartRecord", &id, 100);
    observer.expect_event(record_event("STARTED", None));
    record_frame(&server.engine);
    issuer.call("StartRecord", None, 500);

    server.engine.pause_recording().unwrap();
    issuer.expect_event(record_event("PAUSED", None));
    observer.expect_event(record_event("PAUSED", None));
    let _ = server.engine.pause_recording();
    server.engine.resume_recording().unwrap();
    issuer.expect_event(record_event("RESUMED", None));
    observer.expect_event(record_event("RESUMED", None));
    let _ = server.engine.resume_recording();

    let id = issuer.send_request("StopRecord", None);
    let stopped = issuer.recv();
    let response = issuer.response("StopRecord", &id, 100);
    let path = response["responseData"]["outputPath"].as_str().unwrap();
    assert_eq!(
        fs::canonicalize(path).unwrap(),
        fs::canonicalize(configured).unwrap()
    );
    assert_eq!(stopped, record_event("STOPPED", Some(path)));
    observer.expect_event(stopped);
    assert!(fs::metadata(path).unwrap().len() > 0);

    server
        .engine
        .start_recording(Some(override_path.clone()))
        .unwrap();
    observer.expect_event(record_event("STARTED", None));
    issuer.expect_event(record_event("STARTED", None));
    record_frame(&server.engine);
    let engine = server.engine.clone();
    let stats = bounded("native recording finalization", move || {
        engine.stop_recording().unwrap()
    });
    let finalized = &stats.recording_files[0].path;
    assert_eq!(
        fs::canonicalize(finalized).unwrap(),
        fs::canonicalize(override_path).unwrap()
    );
    observer.expect_event(record_event("STOPPED", Some(finalized)));
    issuer.expect_event(record_event("STOPPED", Some(finalized)));
    assert!(fs::metadata(finalized).unwrap().len() > 0);
    issuer.quiet();
    observer.quiet();
}

#[cfg(unix)]
struct Probe(PathBuf);

#[cfg(unix)]
impl RecordingProbe for Probe {
    fn ffmpeg_bin(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

#[cfg(unix)]
fn failing_encoder(dir: &Path) -> Probe {
    let executable = dir.join("ffmpeg-terminal");
    // The gate holds the child alive through install. The bounded wait also lets
    // the fixture unwind if the test fails before releasing the child.
    fs::write(
        &executable,
        r#"#!/bin/sh
for arg do
if [ "$arg" = rawvideo ]; then
    : > "$0.ready"
    tries=0
    until [ -f "$0.fail" ] || [ "$tries" -ge 200 ]; do
        tries=$((tries + 1))
        sleep 0.05
    done
    exit 1
fi
done
exec ffmpeg "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    Probe(executable)
}

#[cfg(unix)]
#[test]
fn pro_record_terminal_failure_emits_stopped_once() {
    require_ffmpeg();
    let dir = tempfile::tempdir().unwrap();
    let server = record_server(&dir.path().join("recording.mp4"));
    let mut ws = server.client(Some(OUTPUTS));
    let probe = failing_encoder(dir.path());
    let ready = probe.0.with_extension("ready");
    let fail = probe.0.with_extension("fail");
    let engine = server.engine.clone();
    bounded("recording probe install", move || {
        engine
            .start_recording_with_probe(None, true, Arc::new(probe))
            .unwrap();
    });
    until("installed FFmpeg child to reach the failure gate", || {
        ready.is_file().then_some(())
    });
    fs::write(fail, []).unwrap();
    let engine = server.engine.clone();
    bounded("recording terminal tick", move || {
        until("failed recording to become inactive", || {
            engine.tick_output_for_test();
            (!engine.get_output_stats().recording.live).then_some(())
        });
    });
    ws.expect_event(record_event("STARTED", None));
    ws.expect_event(record_event("STOPPED", None));
    assert_eq!(ws.get("GetRecordStatus", None)["outputActive"], false);
    ws.quiet();

    let next = dir.path().join("next.mp4");
    server.engine.start_recording(Some(next.clone())).unwrap();
    ws.expect_event(record_event("STARTED", None));
    record_frame(&server.engine);
    let engine = server.engine.clone();
    let stats = bounded("next recording finalization", move || {
        engine.stop_recording().unwrap()
    });
    assert_eq!(
        fs::canonicalize(&stats.recording_files[0].path).unwrap(),
        fs::canonicalize(next).unwrap()
    );
    ws.expect_event(record_event(
        "STOPPED",
        Some(&stats.recording_files[0].path),
    ));
    ws.quiet();
}

#[cfg(unix)]
#[test]
fn pro_ws_start_stream_publishes_started_to_other_clients() {
    require_ffmpeg();
    let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = reservation.local_addr().unwrap();
    let url = format!("rtmp://{address}/live/acceptance");
    let dir = tempfile::tempdir().unwrap();
    let progress = dir.path().join("receiver.progress");
    let errors = dir.path().join("receiver.log");
    drop(reservation);
    let child = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-rtmp_listen",
            "1",
            "-i",
            &url,
        ])
        .args(["-stats_period", "0.1", "-progress"])
        .arg(&progress)
        .args(["-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&errors).unwrap())
        .spawn()
        .unwrap();
    let mut receiver = ChildGuard(child);
    // A readiness connection would consume FFmpeg's one incoming session.
    until("the local RTMP listener to bind", || {
        assert!(
            receiver.0.try_wait().unwrap().is_none(),
            "RTMP receiver exited: {}",
            fs::read_to_string(&errors).unwrap_or_default()
        );
        match TcpListener::bind(address) {
            Err(error) if error.kind() == ErrorKind::AddrInUse => Some(()),
            Ok(_) => None,
            Err(error) => panic!("checking RTMP bind: {error}"),
        }
    });

    let engine = fixture();
    engine
        .update_output_config(OutputConfig {
            rtmp_url: Some(url),
            encoder_preset: "realtime_ultra".into(),
            ..small_output()
        })
        .unwrap();
    let server = Server::start(engine);
    let mut issuer = server.client(Some(0));
    let mut observer = server.client(Some(OUTPUTS));
    issuer.call("StartStream", None, 100);
    assert_eq!(issuer.get("GetStreamStatus", None)["outputActive"], true);
    until("the RTMP receiver to decode a frame", || {
        assert!(
            receiver.0.try_wait().unwrap().is_none(),
            "RTMP receiver exited: {}",
            fs::read_to_string(&errors).unwrap_or_default()
        );
        let report = fs::read_to_string(&progress).unwrap_or_default();
        report
            .lines()
            .any(|line| {
                line.strip_prefix("frame=")
                    .and_then(|n| n.trim().parse::<u64>().ok())
                    .is_some_and(|n| n > 0)
            })
            .then_some(())
    });
    observer.expect_event(stream_event(true));
    issuer.call("StopStream", None, 100);
    observer.expect_event(stream_event(false));
    assert_eq!(issuer.get("GetStreamStatus", None)["outputActive"], false);
    observer.quiet();
}

#[test]
fn pro_stream_events_follow_native_ws_and_aggregate_activity() {
    let server = Server::new();
    let mut ws = server.client(Some(OUTPUTS));
    let spawn = healthy_spawner();

    start_fake(&server.engine, &*spawn);
    ws.expect_event(stream_event(true));
    assert_eq!(ws.get("GetStreamStatus", None)["outputActive"], true);
    let id = ws.send_request("StopStream", None);
    ws.expect_event(stream_event(false));
    ws.response("StopStream", &id, 100);
    assert_eq!(ws.get("GetStreamStatus", None)["outputActive"], false);

    start_fake(&server.engine, &*spawn);
    ws.expect_event(stream_event(true));
    server.engine.stop_streaming().unwrap();
    ws.expect_event(stream_event(false));

    let targets = ["one", "two"]
        .into_iter()
        .map(|id| StreamTargetRequest {
            id: id.into(),
            platform: StreamPlatform::Custom,
            name: id.into(),
            orientation: StreamOrientation::Landscape,
            enabled: true,
            url_base: None,
            stream_key: None,
            url: Some(format!("{STREAM}/{id}")),
            video_bitrate_kbps: None,
        })
        .collect();
    let started = server
        .engine
        .start_multi_stream_with(targets, &*spawn)
        .unwrap();
    assert_eq!(started.len(), 2);
    assert!(started.iter().all(|target| target.live));
    ws.expect_event(stream_event(true));
    assert_eq!(ws.get("GetStreamStatus", None)["outputActive"], true);
    server.engine.stop_stream_target("one").unwrap();
    assert_eq!(ws.get("GetStreamStatus", None)["outputActive"], true);
    ws.quiet();
    server.engine.stop_stream_target("two").unwrap();
    ws.expect_event(stream_event(false));
    assert_eq!(ws.get("GetStreamStatus", None)["outputActive"], false);
    ws.quiet();
}

#[test]
fn pro_stream_output_failures_publish_only_committed_changes() {
    let server = Server::new();
    let mut ws = server.client(Some(OUTPUTS));
    ws.call("StartStream", None, 702);
    ws.call("StopStream", None, 501);
    assert_eq!(ws.get("GetStreamStatus", None)["outputActive"], false);
    ws.quiet();

    let fail = Arc::new(AtomicBool::new(false));
    let wrote = Arc::new(AtomicBool::new(false));
    start_fake(
        &server.engine,
        &*stream_spawner(fail.clone(), wrote.clone()),
    );
    ws.expect_event(stream_event(true));
    until("an installed stream to write a frame", || {
        wrote.load(Ordering::Acquire).then_some(())
    });
    assert_eq!(ws.get("GetStreamStatus", None)["outputActive"], true);
    fail.store(true, Ordering::Release);
    ws.expect_event(stream_event(false));
    assert_eq!(ws.get("GetStreamStatus", None)["outputActive"], false);
    ws.quiet();
}

#[test]
fn pro_events_and_responses_are_fifo_complete_frames() {
    let server = Server::new();
    let subscriptions = INPUTS | SCENES | ITEMS;
    let mut issuer = server.client(Some(subscriptions));
    let mut peer = server.client(Some(subscriptions));
    let item = item_id(&items(&mut issuer, "a")[0]);

    let (release, go) = mpsc::channel();
    let (finished, native_done) = mpsc::channel();
    let engine = server.engine.clone();
    let native = thread::spawn(move || {
        go.recv_timeout(WAIT).unwrap();
        select(&engine, "c");
        finished.send(()).unwrap();
    });

    let requests = [
        (
            "SetInputMute",
            json!({"inputUuid": "audio-a", "inputMuted": true}),
            "InputMuteStateChanged",
        ),
        (
            "SetInputVolume",
            json!({"inputUuid": "audio-a", "inputVolumeDb": -6}),
            "InputVolumeChanged",
        ),
        (
            "SetSceneItemEnabled",
            json!({"sceneUuid": "a", "sceneItemId": item, "sceneItemEnabled": false}),
            "SceneItemEnableStateChanged",
        ),
    ];
    let pending: Vec<_> = requests
        .into_iter()
        .map(|(name, data, event_type)| (name, issuer.send_request(name, Some(data)), event_type))
        .collect();
    let peer_name = "SetCurrentProgramScene";
    let peer_id = peer.send_request(peer_name, Some(json!({"sceneUuid": "b"})));
    let mut peer_events = Vec::new();
    let deadline = Instant::now() + WAIT;
    loop {
        let message = peer.recv_by(deadline);
        if message["op"] == 7 {
            checked_response(message, peer_name, &peer_id, 100);
            assert!(
                peer_events.contains(&scene_event(false, "b", "Main")),
                "peer response preceded its event"
            );
            release.send(()).unwrap();
            break;
        }
        assert_eq!(message["op"], 5, "{message}");
        peer_events.push(message);
        assert!(
            peer_events.len() <= 4,
            "unexpected extra events: {peer_events:?}"
        );
    }
    native_done.recv_timeout(WAIT).unwrap();
    native.join().unwrap();
    let deadline = Instant::now() + WAIT;
    while peer_events.len() < 5 {
        peer_events.push(peer.recv_by(deadline));
    }

    let mut issuer_events = Vec::new();
    let mut responses = 0;
    let deadline = Instant::now() + WAIT;
    for _ in 0..8 {
        let message = issuer.recv_by(deadline);
        if message["op"] == 5 {
            issuer_events.push(message);
        } else {
            let (name, id, expected_event) = &pending[responses];
            checked_response(message, name, id, 100);
            assert!(
                issuer_events
                    .iter()
                    .any(|message| message["d"]["eventType"] == *expected_event),
                "{name} response preceded its event"
            );
            responses += 1;
        }
    }
    assert_eq!(responses, pending.len());
    assert_eq!(issuer_events, peer_events);
    let native_events: Vec<_> = peer_events
        .iter()
        .filter(|msg| msg["d"]["eventIntent"] == SCENES)
        .cloned()
        .collect();
    assert_eq!(
        native_events,
        [
            scene_event(false, "b", "Main"),
            scene_event(false, "c", "Outro")
        ]
    );
    let issuer_only: Vec<_> = peer_events
        .iter()
        .filter(|msg| msg["d"]["eventIntent"] != SCENES)
        .collect();
    assert_eq!(*issuer_only[0], mute_event(true));
    volume_event(issuer_only[1].clone(), -6.0);
    assert_eq!(*issuer_only[2], item_event(item, false));

    mute(&server.engine, false);
    mute(&server.engine, true);
    for client in [&mut issuer, &mut peer] {
        client.expect_event(mute_event(false));
        client.expect_event(mute_event(true));
    }
    let fragment = br#"{"op":6,"d":{"requestType":"GetVersion","#;
    issuer.frame(0x01, fragment);
    issuer.frame(0x89, b"between fragments");
    issuer.pong(b"between fragments");
    mute(&server.engine, false);
    issuer.expect_event(mute_event(false));
    peer.expect_event(mute_event(false));
    issuer.frame(0x80, br#""requestId":"fragmented"}}"#);
    issuer.response("GetVersion", "fragmented", 100);
    issuer.quiet();
    peer.quiet();
}

fn overflow_disconnect(ws: &mut Ws) {
    let deadline = Instant::now() + WAIT;
    loop {
        match ws.read_frame(deadline) {
            Ok(frame) if frame.opcode == 8 => {
                assert!(frame.payload.len() >= 2, "{frame:?}");
                assert_eq!(
                    u16::from_be_bytes(frame.payload[..2].try_into().unwrap()),
                    1013
                );
                return;
            }
            Ok(frame) => {
                assert_eq!(frame.opcode, 1, "{frame:?}");
                let message: Value = serde_json::from_slice(&frame.payload).unwrap();
                assert_eq!(message["op"], 5, "{message}");
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::UnexpectedEof
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                ) =>
            {
                return
            }
            Err(error) => panic!("expected overflow to close the slow subscriber: {error}"),
        }
    }
}

#[test]
fn pro_slow_subscriber_overflow_isolated_and_slot_reclaimed() {
    let server = Server::new();
    let long_a = "\"".repeat(9_000);
    let long_b = "\\".repeat(9_000);
    server
        .engine
        .replace_slides(vec![slide("a", &long_a), slide("b", &long_b)], "a")
        .unwrap();
    let mut stalled = server.client(Some(SCENES));
    let mut fast = server.client(Some(SCENES));
    let mut unmatched = server.client(Some(INPUTS));
    server.counts(3, 3);

    // Escaping makes each event large on the wire while its individual charge is
    // below the per-event limit. Pace commits with the healthy reader to isolate
    // TCP backpressure to the stalled reader across different socket buffer sizes.
    let manager = server.manager.clone();
    let engine = server.engine.clone();
    let (mut fast, mut unmatched) = bounded_for(
        Duration::from_secs(20),
        "native commits and unrelated requests while a writer is stalled",
        move || {
            for index in 0..1800 {
                let (id, name) = if index % 2 == 0 {
                    ("b", &long_b)
                } else {
                    ("a", &long_a)
                };
                let before = Instant::now();
                select(&engine, id);
                assert!(
                    before.elapsed() < WAIT,
                    "native commit waited for a stalled client"
                );
                fast.expect_event(scene_event(false, id, name));
                if index % 8 == 0 {
                    unmatched.get("GetVersion", None);
                }
                if manager.status().identified == 2 {
                    return (fast, unmatched);
                }
            }
            panic!("stalled subscriber survived the bounded burst");
        },
    );
    server.counts(2, 2);
    overflow_disconnect(&mut stalled);
    let mut recovered = server.client(Some(SCENES));
    recovered.get("GetSceneList", None);
    recovered.quiet();

    // Exercise the independently enforced single-event charge with a subscriber
    // that is actively reading on an otherwise empty connection.
    let large_name = "x".repeat(11_000);
    let current = server.engine.selected_slide_id().unwrap();
    let other = if current == "a" { "b" } else { "a" };
    server.engine.rename_slide(other, large_name).unwrap();
    select(&server.engine, other);
    recovered.expect_close(1013);
    fast.expect_close(1013);
    server.counts(1, 1);
    unmatched.get("GetVersion", None);
    mute(&server.engine, true);
    unmatched.expect_event(mute_event(true));
    unmatched.quiet();
    let mut fresh = server.client(Some(SCENES));
    fresh.get("GetVersion", None);
    fresh.quiet();
}

#[test]
fn pro_shutdown_and_disconnect_detach_event_subscribers() {
    let server = Server::new();
    let disconnecting = server.client(Some(INPUTS));
    let mut survivor = server.client(Some(INPUTS));
    let (first, first_commit) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let engine = server.engine.clone();
    let (finished, done) = mpsc::channel();
    let native = thread::spawn(move || {
        mute(&engine, true);
        first.send(()).unwrap();
        release.recv_timeout(WAIT).unwrap();
        mute(&engine, false);
        finished.send(()).unwrap();
    });
    first_commit.recv_timeout(WAIT).unwrap();
    disconnecting.stream.shutdown(Shutdown::Both).unwrap();
    drop(disconnecting);
    resume.send(()).unwrap();
    done.recv_timeout(WAIT).unwrap();
    native.join().unwrap();
    survivor.expect_event(mute_event(true));
    survivor.expect_event(mute_event(false));
    survivor.get("GetVersion", None);
    server.counts(1, 1);

    let silent = TcpStream::connect_timeout(&server.address, WAIT).unwrap();
    server.counts(2, 1);
    server.stop();
    let status = server.manager.status();
    assert!(!status.running && status.port.is_none());
    assert_eq!((status.connections, status.identified), (0, 0));
    match survivor.read_frame(Instant::now() + WAIT) {
        Ok(frame) => {
            assert_eq!(frame.opcode, 8, "{frame:?}");
            assert!(frame.payload.len() >= 2, "{frame:?}");
            assert_eq!(
                u16::from_be_bytes(frame.payload[..2].try_into().unwrap()),
                1001
            );
        }
        Err(error) => assert!(
            matches!(
                error.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
            ),
            "{error}"
        ),
    }
    drop(survivor);
    drop(silent);

    mute(&server.engine, true);
    let mut configuration = ObsWsConfig::ephemeral(None);
    configuration.port = server.address.port();
    let restarted = server
        .manager
        .start(server.engine.clone(), configuration)
        .unwrap();
    assert_eq!(restarted.port, Some(server.address.port()));
    let mut ws = server.client(Some(INPUTS));
    ws.get("GetVersion", None);
    ws.quiet();
    mute(&server.engine, false);
    ws.expect_event(mute_event(false));
    ws.quiet();

    // The legacy suite separately runs this regression. Exercise it here too on
    // the FFmpeg lane, with the same manager that just restarted.
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().unwrap();
        let engine = server.engine.clone();
        let path = dir.path().join("shutdown.mp4");
        engine.start_recording(Some(path)).unwrap();
        server.stop();
        assert!(engine.get_output_stats().recording.live);
        bounded("recording cleanup after endpoint shutdown", move || {
            engine.stop_recording().unwrap()
        });
    }
}

#[test]
fn pro_revision_counts_ws_successes_without_counting_broadcasts() {
    let server = Server::new();
    let mut ws = server.client(Some(INPUTS));
    let mut peer = server.client(Some(INPUTS));
    let revision = server.counts(2, 2).revision;
    let name = "SetInputVolume";
    let data = json!({"inputUuid": "audio-a", "inputVolumeDb": -6});

    let id = ws.send_request(name, Some(data.clone()));
    volume_event(ws.recv(), -6.0);
    no_response_data(&ws.response(name, &id, 100));
    volume_event(peer.recv(), -6.0);
    assert_eq!(server.manager.status().revision, revision + 1);
    ws.set(name, data);
    assert_eq!(server.manager.status().revision, revision + 2);

    ws.call(
        name,
        Some(json!({"inputUuid": "audio-a", "inputVolumeDb": 7})),
        400,
    );
    assert_gain(&volume(&mut ws, "audio-a"), -6.0);
    set_gain(&server.engine, 3.0);
    volume_event(ws.recv(), 3.0);
    volume_event(peer.recv(), 3.0);
    ws.send(json!({"op": 3, "d": {"eventSubscriptions": 0}}));
    ws.ack();
    ws.get("GetVersion", None);
    peer.get("GetVersion", None);
    assert_eq!(server.counts(2, 2).revision, revision + 2);
    ws.quiet();
    peer.quiet();
}
