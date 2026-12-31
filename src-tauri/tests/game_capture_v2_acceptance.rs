#![forbid(unsafe_code)]

//! Phase 5A-2 acceptance through the public StudioEngine and capture fixture boundaries.

use flat_capture::{
    texture_share::{GameCaptureReceiver, GameCaptureSessionDir, TextureReceiver},
    NativeCaptureTarget, NativePixelFormat,
};
use flat_core::{
    game_capture::{
        GameCaptureDetailsV2, GameCaptureV2FrameInfo, GameColorSpace as Color,
        GameGraphicsApi as Api, VulkanLayerStatus as LayerStatus,
    },
    Layer, LayerKind, Project, Slide, Transform,
};
use flat_render::Frame;
use flat_studio::{
    engine::StudioEngine,
    game_capture::{
        probe_vulkan_layer_status, GameCaptureDriver, GameCaptureEvidence, GameCaptureFeed,
        GameCaptureFixtureEvent, VulkanLayerProbe, VulkanLayerProbeFile,
    },
    GameCaptureCapability, GameCaptureMode, GameCaptureReason as Reason, GameCaptureStartRequest,
    GameCaptureState as State, GameCaptureStatus,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const SRC_A: &str = "wgc:window:0x1a";
const SRC_B: &str = "wgc:window:0x1b";
const TITLE: &str = "S7-V2-Private-Window";
const PRIVATE_PATH: &str = r"C:\Users\S7V2PrivateAccount\private-game.exe";
const PRIVATE_CLI: &str = "flat_game_capture_helper --session-dir s7-v2-private-session";
const PRIVATE_HANDLE: &str = "0xf123456789abcdef";
const PRIVATE_PID: &str = "90172463";
const WIDTH: u32 = 60;
const HEIGHT: u32 = 36;
const WGC: [u8; 4] = [32, 91, 220, 255];
const HOOK: [u8; 4] = [231, 21, 173, 255];
const NEXT_HOOK: [u8; 4] = [71, 174, 93, 255];
const GRAY: [u8; 6] = [0, 148, 225, 240, 250, 253];

fn capability(available: bool) -> GameCaptureCapability {
    GameCaptureCapability {
        available,
        wgc_available: available,
        hook_available: available,
        default_mode: GameCaptureMode::Auto,
        reason: (!available).then_some(Reason::UnsupportedPlatform),
    }
}

fn eligible() -> GameCaptureEvidence {
    GameCaptureEvidence {
        target_executable: Some("owned-game.exe".into()),
        running_executables: vec!["ordinary-service.exe".into()],
        inventory_complete: true,
        helper_ev: true,
        hook_ev: true,
        hook_provider: true,
    }
}

struct FixtureFrame {
    event: GameCaptureFixtureEvent,
    info: Option<GameCaptureV2FrameInfo>,
}

enum Input {
    Event(FixtureFrame),
    Held(FixtureFrame, Receiver<()>, Sender<()>),
}

struct Feed {
    input: Receiver<Input>,
    info: Option<GameCaptureV2FrameInfo>,
    held: Option<(FixtureFrame, Receiver<()>)>,
}

impl GameCaptureFeed for Feed {
    fn poll(&mut self) -> GameCaptureFixtureEvent {
        self.info = None;
        let frame = if let Some((frame, release)) = self.held.take() {
            match release.try_recv() {
                Ok(()) => frame,
                Err(mpsc::TryRecvError::Empty) => {
                    self.held = Some((frame, release));
                    return GameCaptureFixtureEvent::Pending;
                }
                Err(mpsc::TryRecvError::Disconnected) => return GameCaptureFixtureEvent::Failed,
            }
        } else {
            match self.input.try_recv() {
                Ok(Input::Event(frame)) => frame,
                Ok(Input::Held(frame, release, entered)) => {
                    self.held = Some((frame, release));
                    entered.send(()).unwrap();
                    return GameCaptureFixtureEvent::Pending;
                }
                Err(_) => return GameCaptureFixtureEvent::Pending,
            }
        };
        self.info = frame.info;
        frame.event
    }

    fn poll_v2_frame_info(&mut self) -> Option<GameCaptureV2FrameInfo> {
        self.info.take()
    }
}

struct Opened {
    spec: String,
    tx: Sender<Input>,
}

struct Leg {
    count: AtomicUsize,
    opened: Sender<Opened>,
    observed: Mutex<Receiver<Opened>>,
}

impl Leg {
    fn new() -> Self {
        let (opened, observed) = mpsc::channel();
        Self {
            count: AtomicUsize::new(0),
            opened,
            observed: Mutex::new(observed),
        }
    }

    fn open(&self, target: &NativeCaptureTarget) -> Box<dyn GameCaptureFeed> {
        let (tx, input) = mpsc::channel();
        self.count.fetch_add(1, SeqCst);
        self.opened
            .send(Opened {
                spec: target.to_spec(),
                tx,
            })
            .unwrap();
        Box::new(Feed {
            input,
            info: None,
            held: None,
        })
    }

    fn sender(&self, source: &str) -> Sender<Input> {
        let opening = self
            .observed
            .lock()
            .unwrap()
            .recv_timeout(WAIT)
            .expect("capture leg opened");
        assert_eq!(opening.spec, source);
        opening.tx
    }
}

struct Driver {
    capability: GameCaptureCapability,
    evidence: GameCaptureEvidence,
    api_a: Api,
    api_b: Api,
    manifest: LayerStatus,
    probe: Option<Arc<RegistryFixture>>,
    hook: Leg,
    wgc: Leg,
    evidence_calls: AtomicUsize,
    gone: AtomicBool,
}

impl Driver {
    fn new(
        available: bool,
        api: Api,
        manifest: LayerStatus,
        evidence: GameCaptureEvidence,
    ) -> Self {
        Self {
            capability: capability(available),
            evidence,
            api_a: api,
            api_b: Api::Dx12,
            manifest,
            probe: None,
            hook: Leg::new(),
            wgc: Leg::new(),
            evidence_calls: AtomicUsize::new(0),
            gone: AtomicBool::new(false),
        }
    }

    fn opens(&self) -> (usize, usize) {
        (self.hook.count.load(SeqCst), self.wgc.count.load(SeqCst))
    }
}

impl GameCaptureDriver for Driver {
    fn capability(&self) -> GameCaptureCapability {
        self.capability.clone()
    }

    fn evidence(&self, _: &NativeCaptureTarget) -> GameCaptureEvidence {
        self.evidence_calls.fetch_add(1, SeqCst);
        GameCaptureEvidence {
            target_executable: self.evidence.target_executable.clone(),
            running_executables: self.evidence.running_executables.clone(),
            inventory_complete: self.evidence.inventory_complete,
            helper_ev: self.evidence.helper_ev,
            hook_ev: self.evidence.hook_ev,
            hook_provider: self.evidence.hook_provider,
        }
    }

    fn target_matches(&self, _: &NativeCaptureTarget) -> bool {
        !self.gone.load(SeqCst)
    }

    fn open_hook(&self, target: &NativeCaptureTarget) -> Result<Box<dyn GameCaptureFeed>, ()> {
        Ok(self.hook.open(target))
    }

    fn open_wgc(&self, target: &NativeCaptureTarget) -> Result<Box<dyn GameCaptureFeed>, ()> {
        Ok(self.wgc.open(target))
    }

    fn target_graphics_api(&self, target: &NativeCaptureTarget) -> Option<Api> {
        Some(if target.to_spec() == SRC_A {
            self.api_a
        } else {
            self.api_b
        })
    }

    fn vulkan_layer_status(&self) -> LayerStatus {
        if let Some(probe) = &self.probe {
            probe_vulkan_layer_status(probe.as_ref(), &probe.root, 64)
        } else {
            self.manifest.clone()
        }
    }
}

fn rig(driver: Driver) -> (StudioEngine, Arc<Driver>) {
    let driver = Arc::new(driver);
    let engine = StudioEngine::with_game_capture_driver(driver.clone());
    engine.select_renderer_backend(flat_render::BackendPreference::ForceSoftware);
    let mut project = Project::new("S7 Phase 5A-2");
    project.canvas_width = WIDTH;
    project.canvas_height = HEIGHT;
    project.output.width = WIDTH;
    project.output.height = HEIGHT;
    project.slides = vec![Slide::new("first", "First")];
    engine
        .import_project_json(&project.to_json().unwrap())
        .unwrap();
    assert_eq!(engine.selected_slide_id().as_deref(), Some("first"));
    (engine, driver)
}

fn request(id: &str, source: &str) -> GameCaptureStartRequest {
    GameCaptureStartRequest {
        slide_id: "first".into(),
        layer: Layer::new(
            id,
            TITLE,
            LayerKind::Window {
                source_id: source.into(),
                title: TITLE.into(),
            },
        )
        .with_transform(Transform {
            width: WIDTH as f32,
            height: HEIGHT as f32,
            ..Transform::default()
        }),
        mode: GameCaptureMode::Auto,
    }
}

fn status(generation: u32, state: State, reason: Option<Reason>) -> GameCaptureStatus {
    GameCaptureStatus {
        generation,
        state,
        reason,
        mode: GameCaptureMode::Auto,
    }
}

fn wait_for(label: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "{label}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn expect_state(engine: &StudioEngine, generation: u32, state: State, reason: Option<Reason>) {
    let expected = status(generation, state, reason);
    wait_for(&format!("status must become {expected:?}"), || {
        engine.get_game_capture_status() == expected
    });
}

fn start(engine: &StudioEngine, id: &str, source: &str, generation: u32) {
    assert_eq!(
        engine.start_game_capture(request(id, source)).unwrap(),
        status(generation, State::Starting, None)
    );
}

fn pixels(color: [u8; 4]) -> Frame {
    let mut frame = Frame::new(WIDTH, HEIGHT);
    for pixel in frame.data.chunks_exact_mut(4) {
        pixel.copy_from_slice(&color);
    }
    frame
}

fn event(tx: &Sender<Input>, event: GameCaptureFixtureEvent, info: Option<GameCaptureV2FrameInfo>) {
    tx.send(Input::Event(FixtureFrame { event, info })).unwrap();
}

fn frame_info(frame_seq: u64, graphics_api: Api, color_space: Color) -> GameCaptureV2FrameInfo {
    GameCaptureV2FrameInfo {
        frame_seq,
        graphics_api,
        color_space,
        sdr_white_nits: (color_space != Color::SdrSrgb).then_some(203.),
    }
}

fn hdr(tx: &Sender<Input>, api: Api) {
    event(
        tx,
        GameCaptureFixtureEvent::Frame(pixels(HOOK)),
        Some(frame_info(1, api, Color::Hdr10Pq)),
    );
}

fn render_row(engine: &StudioEngine) -> Vec<[u8; 4]> {
    let packet = engine.render_monitor_raw(false, false).unwrap();
    assert_eq!(&packet[..4], b"FSPR");
    let offset = usize::from(u16::from_le_bytes(packet[6..8].try_into().unwrap()));
    let width = u32::from_le_bytes(packet[8..12].try_into().unwrap());
    let height = u32::from_le_bytes(packet[12..16].try_into().unwrap());
    assert_eq!((width, height), (WIDTH, HEIGHT));
    let start = offset + (WIDTH * (HEIGHT / 2) * 4) as usize;
    packet[start..start + (WIDTH * 4) as usize]
        .chunks_exact(4)
        .map(|bytes| bytes.try_into().unwrap())
        .collect()
}

fn details(engine: &StudioEngine) -> Value {
    let actual: GameCaptureDetailsV2 = engine.get_game_capture_details_v2();
    serde_json::to_value(actual).unwrap()
}

fn expected_frame(api: &str, color: &str) -> Value {
    let sdr = color == "sdr_srgb";
    json!({
        "graphicsApi":api,"colorSpace":color,
        "toneMap":if sdr { "none" } else { "hdr_to_sdr" },
        "sdrWhiteNits":if sdr { Value::Null } else { json!(203.0) },
    })
}

fn expected_status(generation: u32, state: &str, reason: Option<&str>) -> Value {
    json!({"generation":generation,"mode":"auto","state":state,"reason":reason})
}

fn expected_details(apis: Value, vulkan: &str, status: Value, frame: Value) -> Value {
    json!({"schemaVersion":2,"supportedGraphicsApis":apis,"vulkanLayer":vulkan,"status":status,"frame":frame})
}

fn supported_apis() -> Value {
    json!(["dx11", "dx12", "vulkan"])
}

fn check_frame(engine: &StudioEngine, generation: u32, api: &str, color: &str) {
    let snapshot = details(engine);
    assert_eq!(
        snapshot["status"],
        expected_status(generation, "hook_active", None)
    );
    assert_eq!(snapshot["frame"], expected_frame(api, color));
}

fn assert_public_status(engine: &StudioEngine, generation: u32, state: &str, reason: Option<&str>) {
    let expected = expected_status(generation, state, reason);
    assert_eq!(
        serde_json::to_value(engine.get_game_capture_status()).unwrap(),
        expected
    );
    let payload = details(engine);
    assert_eq!(payload["status"], expected);
    assert_eq!(payload["frame"], Value::Null);
}

#[test]
fn details_v2_json_is_strict_and_legacy_json_is_byte_shape_compatible() {
    let (engine, driver) = rig(Driver::new(true, Api::Dx12, LayerStatus::Ready, eligible()));
    let old_cap = json!({"available":true,"wgcAvailable":true,"hookAvailable":true,"defaultMode":"auto","reason":null});
    let old_idle = expected_status(0, "idle", None);
    assert_eq!(
        serde_json::to_value(engine.get_game_capture_capability()).unwrap(),
        old_cap
    );
    assert_eq!(
        serde_json::to_value(engine.get_game_capture_status()).unwrap(),
        old_idle
    );
    let idle = expected_details(supported_apis(), "ready", old_idle.clone(), Value::Null);
    assert_eq!(details(&engine), idle);
    let start_req = request("shape", SRC_A);
    let old_start = json!({"slideId":"first","layer":start_req.layer,"mode":"auto"});
    assert_eq!(serde_json::to_value(&start_req).unwrap(), old_start);

    for (key, injection) in [
        ("supportedGraphicsApis", supported_apis()),
        ("graphicsApi", json!("dx12")),
    ] {
        let mut cap = old_cap.clone();
        cap[key] = injection.clone();
        assert!(serde_json::from_value::<GameCaptureCapability>(cap).is_err());
        let mut status = old_idle.clone();
        status[key] = injection.clone();
        assert!(serde_json::from_value::<GameCaptureStatus>(status).is_err());
        let mut start = old_start.clone();
        start[key] = injection;
        assert!(serde_json::from_value::<GameCaptureStartRequest>(start).is_err());
    }
    let mut cap = old_cap;
    cap.as_object_mut().unwrap().remove("reason");
    assert!(serde_json::from_value::<GameCaptureCapability>(cap).is_err());
    let mut legacy = old_idle;
    legacy.as_object_mut().unwrap().remove("reason");
    assert!(serde_json::from_value::<GameCaptureStatus>(legacy).is_err());

    start(&engine, "shape", SRC_A, 1);
    hdr(&driver.hook.sender(SRC_A), Api::Dx12);
    expect_state(&engine, 1, State::HookActive, None);
    let active = expected_details(
        supported_apis(),
        "ready",
        expected_status(1, "hook_active", None),
        expected_frame("dx12", "hdr10_pq"),
    );
    assert_eq!(details(&engine), active);
    let mut sdr = active.clone();
    sdr["frame"] = expected_frame("dx12", "sdr_srgb");
    let unsupported = expected_details(
        json!([]),
        "unsupported",
        expected_status(0, "idle", None),
        Value::Null,
    );
    let (unavailable, _) = rig(Driver::new(
        false,
        Api::Dx12,
        LayerStatus::Unsupported,
        eligible(),
    ));
    assert_eq!(details(&unavailable), unsupported);
    for valid in [idle.clone(), active.clone(), sdr.clone(), unsupported] {
        assert_eq!(
            serde_json::to_value(
                serde_json::from_value::<GameCaptureDetailsV2>(valid.clone()).unwrap()
            )
            .unwrap(),
            valid
        );
    }
    for pointer in ["", "/frame", "/status"] {
        let mut bad = active.clone();
        bad.pointer_mut(pointer).unwrap()["unknown"] = json!(PRIVATE_PATH);
        assert!(
            serde_json::from_value::<GameCaptureDetailsV2>(bad).is_err(),
            "{pointer}"
        );
    }
    for (base, pointer, key) in [
        (&idle, "", "frame"),
        (&active, "/status", "reason"),
        (&sdr, "/frame", "sdrWhiteNits"),
    ] {
        let mut bad = base.clone();
        bad.pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(
            serde_json::from_value::<GameCaptureDetailsV2>(bad).is_err(),
            "missing {key}"
        );
    }
    for (pointer, value) in [
        ("/schemaVersion", json!(1)),
        ("/schemaVersion", json!("2")),
        ("/supportedGraphicsApis", json!(["dx12", "dx11", "vulkan"])),
        ("/supportedGraphicsApis", json!(["dx11", "dx12", "dx12"])),
        ("/supportedGraphicsApis", json!(["dx11", "dx12"])),
        ("/supportedGraphicsApis", json!(["dx11", "dx12", "unknown"])),
        ("/vulkanLayer", json!("unknown")),
        ("/frame/graphicsApi", json!("metal")),
        ("/frame/colorSpace", json!("pq")),
        ("/frame/toneMap", json!("none")),
        ("/frame/sdrWhiteNits", Value::Null),
        ("/frame/sdrWhiteNits", json!(1000.01)),
        ("/status/state", json!("unknown")),
        ("/status/reason", json!("unknown")),
    ] {
        let mut bad = active.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            serde_json::from_value::<GameCaptureDetailsV2>(bad).is_err(),
            "{pointer}"
        );
    }
    sdr["frame"]["sdrWhiteNits"] = json!(203.0);
    assert!(serde_json::from_value::<GameCaptureDetailsV2>(sdr).is_err());
}

#[test]
fn details_v2_command_is_registered_and_read_only() {
    let lib = include_str!("../src/lib.rs");
    let handlers = lib
        .split_once("generate_handler![")
        .unwrap()
        .1
        .split_once(']')
        .unwrap()
        .0;
    let source = include_str!("../src/commands.rs");
    for (name, result) in [
        ("get_game_capture_details_v2", "GameCaptureDetailsV2"),
        ("get_game_capture_capability", "GameCaptureCapability"),
        ("get_game_capture_status", "GameCaptureStatus"),
        ("start_game_capture", "GameCaptureStatus"),
        ("stop_game_capture", "GameCaptureStatus"),
    ] {
        let entry = format!("commands::{name}");
        assert_eq!(
            handlers
                .split(',')
                .filter(|handler| handler.trim() == entry)
                .count(),
            1
        );
        let signature = source
            .split_once(&format!("pub async fn {name}("))
            .unwrap()
            .1;
        let (args, result_and_body) = signature.split_once(')').unwrap();
        let args: Vec<_> = args
            .split(',')
            .map(str::trim)
            .filter(|arg| !arg.is_empty())
            .collect();
        assert_eq!(args.len(), if name == "start_game_capture" { 2 } else { 1 });
        assert_eq!(args[0].split_once(':').unwrap().1.trim(), "Studio<'_>");
        if name == "start_game_capture" {
            let (param, ty) = args[1].split_once(':').unwrap();
            assert_eq!(param.trim(), "request");
            assert!(matches!(ty.trim(), "Value" | "serde_json::Value"));
        }
        assert!(result_and_body
            .trim_start()
            .starts_with(&format!("-> StudioResult<{result}>")));
    }
    let (engine, driver) = rig(Driver::new(
        true,
        Api::Vulkan,
        LayerStatus::Ready,
        eligible(),
    ));
    let original_project = engine.export_project_json().unwrap();
    let original_status = engine.get_game_capture_status();
    for _ in 0..2 {
        assert_eq!(
            details(&engine),
            expected_details(
                supported_apis(),
                "ready",
                expected_status(0, "idle", None),
                Value::Null
            )
        );
    }
    assert_eq!(engine.get_game_capture_status(), original_status);
    assert_eq!(engine.export_project_json().unwrap(), original_project);
    assert_eq!(driver.opens(), (0, 0));
    assert_eq!(driver.evidence_calls.load(SeqCst), 0);
}

// The SPEC requires a read-only injected probe for discovery. These fixture
// inputs use Windows paths on every host. The production classifier receives
// records and file observations, never an already-classified fixture state.
#[derive(Clone)]
struct ProbeFile {
    bytes: Vec<u8>,
    canonical_path: String,
    regular: bool,
    reparse: bool,
    machine_bits: Option<u16>,
    identity_matches: bool,
}

struct RegistryFixture {
    root: String,
    loader: bool,
    records: BTreeMap<u16, Vec<(String, u32)>>,
    files: BTreeMap<String, ProbeFile>,
    disable: bool,
    reads: Mutex<Vec<String>>,
}

impl VulkanLayerProbe for RegistryFixture {
    fn loader_supported(&self) -> bool {
        self.reads.lock().unwrap().push("loader".into());
        self.loader
    }

    fn registrations(&self, target_bits: u16) -> Result<Vec<(String, u32)>, ()> {
        self.reads
            .lock()
            .unwrap()
            .push(format!("registry:{target_bits}"));
        Ok(self.records.get(&target_bits).cloned().unwrap_or_default())
    }

    fn inspect_file(&self, path: &str) -> Result<VulkanLayerProbeFile, ()> {
        self.reads.lock().unwrap().push(format!("file:{path}"));
        let file = self.files.get(path).ok_or(())?;
        Ok(VulkanLayerProbeFile {
            bytes: file.bytes.clone(),
            canonical_path: file.canonical_path.clone(),
            regular: file.regular,
            reparse: file.reparse,
            machine_bits: file.machine_bits,
            identity_matches: file.identity_matches,
        })
    }

    fn disable_present(&self) -> bool {
        self.reads.lock().unwrap().push("disable-check".into());
        self.disable
    }
}

fn registry(case: &str) -> RegistryFixture {
    let root = r"C:\Users\S7V2PrivateAccount\FlatStream".to_owned();
    let manifest = format!(r"{root}\flat_stream.json");
    let dll = format!(r"{root}\VkLayerFlatStreamCapture.dll");
    let data = json!({
        "file_format_version":"1.1.0",
        "layer":{
            "name":"VK_LAYER_FLAT_STREAM_capture","type":"GLOBAL","library_path":&dll,
            "api_version":"1.3.0","implementation_version":"1","description":"Flat Stream game capture",
            "functions":{"vkNegotiateLoaderLayerInterfaceVersion":"FlatStreamNegotiateLoaderLayerInterfaceVersion"},
            "enable_environment":{"FLAT_STREAM_VK_CAPTURE_ENABLE":"1"},
            "disable_environment":{"FLAT_STREAM_VK_CAPTURE_DISABLE":"1"}
        }
    });
    let mut manifest_file = ProbeFile {
        bytes: serde_json::to_vec(&data).unwrap(),
        canonical_path: manifest.clone(),
        regular: true,
        reparse: false,
        machine_bits: None,
        identity_matches: true,
    };
    let mut dll_file = ProbeFile {
        bytes: vec![],
        canonical_path: dll.clone(),
        regular: true,
        reparse: false,
        machine_bits: Some(64),
        identity_matches: true,
    };
    let records = match case {
        "missing" => BTreeMap::new(),
        "other-view" => BTreeMap::from([(32, vec![(manifest.clone(), 0)])]),
        "disabled-dword" => BTreeMap::from([(64, vec![(manifest.clone(), 1)])]),
        "conflict" => BTreeMap::from([(64, vec![(manifest.clone(), 0), (manifest.clone(), 1)])]),
        _ => BTreeMap::from([(64, vec![(manifest.clone(), 0)])]),
    };
    match case {
        "bad-json" => {
            manifest_file.bytes =
                format!("invalid JSON: {PRIVATE_PATH} {PRIVATE_PID} {PRIVATE_HANDLE}").into_bytes()
        }
        "reparse-manifest" => manifest_file.reparse = true,
        "reparse-dll" => dll_file.reparse = true,
        "bad-dll" => dll_file.regular = false,
        "other-bitness" => dll_file.machine_bits = Some(32),
        "other-identity" => dll_file.identity_matches = false,
        "escaped-root" => dll_file.canonical_path = PRIVATE_PATH.into(),
        _ => {}
    }
    let mut files = BTreeMap::from([(manifest, manifest_file), (dll.clone(), dll_file)]);
    if case == "missing-dll" {
        files.remove(&dll);
    }
    RegistryFixture {
        root,
        loader: case != "unsupported",
        records,
        files,
        disable: case == "disabled-env",
        reads: Mutex::new(Vec::new()),
    }
}

#[test]
fn details_v2_manifest_reports_all_states_without_loading() {
    for (case, expected) in [
        ("unsupported", "unsupported"),
        ("missing", "missing"),
        ("bad-json", "invalid"),
        ("missing-dll", "invalid"),
        ("bad-dll", "invalid"),
        ("reparse-manifest", "invalid"),
        ("reparse-dll", "invalid"),
        ("other-bitness", "invalid"),
        ("other-identity", "invalid"),
        ("escaped-root", "invalid"),
        ("conflict", "invalid"),
        ("disabled-dword", "disabled"),
        ("ready", "ready"),
        ("disabled-env", "disabled"),
        ("other-view", "missing"),
    ] {
        let probe = Arc::new(registry(case));
        let records = probe.records.clone();
        let files: Vec<_> = probe
            .files
            .iter()
            .map(|(path, file)| (path.clone(), file.bytes.clone()))
            .collect();
        let mut driver = Driver::new(true, Api::Vulkan, LayerStatus::Unsupported, eligible());
        driver.probe = Some(probe.clone());
        let (engine, driver) = rig(driver);
        let snapshot = details(&engine);
        assert_eq!(snapshot["vulkanLayer"], expected, "{case}");
        assert_eq!(driver.opens(), (0, 0));
        assert!(!snapshot.to_string().contains("S7V2PrivateAccount"));
        assert_eq!(probe.records, records);
        assert_eq!(
            probe
                .files
                .iter()
                .map(|(path, file)| (path.clone(), file.bytes.clone()))
                .collect::<Vec<_>>(),
            files
        );
        let reads = probe.reads.lock().unwrap();
        assert!(reads.iter().any(|read| read == "loader"), "{case}");
        assert!(!reads.iter().any(|read| read == "registry:32"), "{case}");
        if case == "unsupported" {
            assert!(reads.iter().all(|read| read == "loader"));
        } else if matches!(case, "missing" | "other-view") {
            assert!(reads.iter().any(|read| read == "registry:64"));
            assert!(!reads.iter().any(|read| read.starts_with("file:")));
        } else if matches!(case, "ready" | "disabled-dword" | "disabled-env") {
            assert!(reads.iter().any(|read| read.ends_with("flat_stream.json")));
            assert!(reads
                .iter()
                .any(|read| read.ends_with("VkLayerFlatStreamCapture.dll")));
        }
    }
}

fn fallback(engine: &StudioEngine, driver: &Driver, reason: Reason, reason_json: &str) {
    expect_state(engine, 1, State::WgcStarting, Some(reason));
    assert_public_status(engine, 1, "wgc_starting", Some(reason_json));
    let wgc = driver.wgc.sender(SRC_A);
    assert_eq!(driver.opens(), (0, 1));
    event(&wgc, GameCaptureFixtureEvent::Frame(pixels(WGC)), None);
    expect_state(engine, 1, State::WgcFallback, Some(reason));
    assert_public_status(engine, 1, "wgc_fallback", Some(reason_json));
    assert_eq!(render_row(engine), vec![WGC; WIDTH as usize]);
    assert_eq!(driver.opens(), (0, 1));
}

#[test]
fn engine_v2_unsigned_and_protected_targets_fall_back_before_native_open() {
    for api in [Api::Dx12, Api::Vulkan] {
        for manifest in [LayerStatus::Ready, LayerStatus::Missing] {
            for (target_guard, running_guard, helper_ev, hook_ev, reason, reason_json) in [
                (
                    true,
                    false,
                    true,
                    true,
                    Reason::AntiCheatGuard,
                    "anti_cheat_guard",
                ),
                (
                    false,
                    true,
                    true,
                    true,
                    Reason::AntiCheatGuard,
                    "anti_cheat_guard",
                ),
                (
                    true,
                    true,
                    false,
                    false,
                    Reason::AntiCheatGuard,
                    "anti_cheat_guard",
                ),
                (
                    false,
                    false,
                    false,
                    true,
                    Reason::UnsignedHook,
                    "unsigned_hook",
                ),
                (
                    false,
                    false,
                    true,
                    false,
                    Reason::UnsignedHook,
                    "unsigned_hook",
                ),
            ] {
                let mut evidence = eligible();
                if target_guard {
                    evidence.target_executable = Some(r"X:\OwnedFixture\EasyAntiCheat.exe".into());
                }
                if running_guard {
                    evidence.running_executables.push("BEService.exe".into());
                }
                evidence.helper_ev = helper_ev;
                evidence.hook_ev = hook_ev;
                let (engine, driver) = rig(Driver::new(true, api, manifest.clone(), evidence));
                start(&engine, "safety", SRC_A, 1);
                fallback(&engine, &driver, reason, reason_json);
                assert!(driver.evidence_calls.load(SeqCst) > 0);
            }
        }
    }
}

#[test]
fn engine_v2_vulkan_manifest_failure_falls_back_without_affecting_dx12() {
    for (manifest, ready) in [
        (LayerStatus::Missing, false),
        (LayerStatus::Invalid, false),
        (LayerStatus::Disabled, false),
        (LayerStatus::Ready, true),
    ] {
        for api in [Api::Dx12, Api::Vulkan] {
            let (engine, driver) = rig(Driver::new(true, api, manifest.clone(), eligible()));
            start(&engine, "manifest-gate", SRC_A, 1);
            if api == Api::Vulkan && !ready {
                fallback(
                    &engine,
                    &driver,
                    Reason::HookUnavailable,
                    "hook_unavailable",
                );
            } else {
                let hook = driver.hook.sender(SRC_A);
                assert!(driver.evidence_calls.load(SeqCst) > 0);
                hdr(&hook, api);
                expect_state(&engine, 1, State::HookActive, None);
                check_frame(
                    &engine,
                    1,
                    if api == Api::Vulkan { "vulkan" } else { "dx12" },
                    "hdr10_pq",
                );
                assert_eq!(driver.opens(), (1, 0));
            }
            assert!(driver.evidence_calls.load(SeqCst) > 0);
        }
    }
}

fn helper_path() -> PathBuf {
    // Overrides still have to pass the real v2 Hello. An invalid override is
    // terminal, so another binary in the workspace cannot mask a stale one.
    if let Some(path) = std::env::var_os("FLAT_GAME_CAPTURE_HELPER") {
        let path = PathBuf::from(path);
        assert!(
            path.is_absolute() && path.is_file(),
            "FLAT_GAME_CAPTURE_HELPER must be an existing absolute executable path"
        );
        return path;
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let output = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "-p",
            "flat-capture",
            "--bin",
            "flat_game_capture_helper",
            "--message-format=json-render-diagnostics",
        ])
        .current_dir(workspace)
        .output()
        .expect("run Cargo to locate the current helper artifact");
    assert!(
        output.status.success(),
        "helper build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut executable = None;
    for line in output.stdout.lines() {
        let message: Value = serde_json::from_str(&line.unwrap()).expect("Cargo JSON message");
        if message["reason"] == "compiler-artifact"
            && message["target"]["name"] == "flat_game_capture_helper"
            && message["target"]["kind"] == json!(["bin"])
        {
            let path = message["executable"]
                .as_str()
                .expect("Cargo helper executable path");
            assert!(
                executable.replace(PathBuf::from(path)).is_none(),
                "ambiguous helper artifact"
            );
        }
    }
    let executable = executable.expect("Cargo did not emit the helper executable");
    assert!(
        executable.is_absolute() && executable.is_file(),
        "Cargo helper executable is missing"
    );
    executable
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let path = parent.join(format!(
                "flat-studio-gc-v2-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, SeqCst)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("test temp directory: {error}"),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Synthetic {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<Value>,
    next_id: u32,
}

impl Synthetic {
    fn spawn(executable: &Path, session: &GameCaptureSessionDir) -> Self {
        let mut child = Command::new(executable)
            .arg("--stdio")
            .arg("--session-dir")
            .arg(session.path())
            .args(["--synthetic", "--wire-v2"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("launch current helper");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, replies) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap();
                if tx
                    .send(serde_json::from_str(&line).expect("helper reply JSON"))
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut helper = Self {
            child,
            stdin,
            replies,
            next_id: 1,
        };
        helper.call(
            "Hello",
            json!({"protocolVersion":2}),
            json!({"protocolVersion":2,"transport":"file_ring_v2","slotCount":3,"synthetic":true}),
        );
        helper.call("AttachTarget", json!({"target":"synthetic"}), json!({}));
        helper
    }

    fn call(&mut self, method: &str, params: Value, result: Value) {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let sent = writeln!(self.stdin, "{request}").and_then(|()| self.stdin.flush());
        assert!(
            sent.is_ok(),
            "helper lacks the current --wire-v2 protocol ({method})"
        );
        let reply = self
            .replies
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| panic!("helper lacks the current --wire-v2 protocol ({method})"));
        assert_eq!(
            reply,
            json!({"jsonrpc":"2.0","id":id,"result":result}),
            "helper protocol mismatch: {method}"
        );
    }

    fn publish(&mut self, api: &str, format: &str, color: &str, sequence: u64) {
        self.call(
            "PublishSyntheticFrameV2",
            json!({
                "width":6,"height":2,"pixelFormat":format,"graphicsApi":api,"colorSpace":color,
            }),
            json!({"frameSeq":sequence}),
        );
    }

    fn finish(&mut self) {
        self.call("Shutdown", json!({}), json!({}));
        wait_for("helper reaped successfully", || {
            self.child.try_wait().unwrap().is_some_and(|status| {
                assert!(status.success());
                true
            })
        });
        assert_eq!(
            self.replies.recv_timeout(WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}

impl Drop for Synthetic {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn send_received(receiver: &mut GameCaptureReceiver, tx: &Sender<Input>) -> Vec<u8> {
    let mut captured = None;
    assert!(receiver
        .receive(WAIT, &mut |view| {
            assert_eq!((view.width, view.height, view.stride), (6, 2, 24));
            assert!(matches!(view.format, NativePixelFormat::Rgba8));
            assert!(captured.replace(view.data.to_vec()).is_none());
        })
        .unwrap());
    let pixels = captured.unwrap();
    // The Studio fixture has a 60x36 Window. Replicate each captured pixel to
    // compare exact render pixels without exercising scaling or interpolation.
    let mut frame = Frame::new(WIDTH, HEIGHT);
    for (index, dest) in frame.data.chunks_exact_mut(4).enumerate() {
        let x = (index % WIDTH as usize) / 10;
        let y = (index / WIDTH as usize) / 18;
        let source = (y * 6 + x) * 4;
        dest.copy_from_slice(&pixels[source..source + 4]);
    }
    let info = receiver
        .last_v2_frame_info()
        .expect("successful v2 frame has metadata");
    event(tx, GameCaptureFixtureEvent::Frame(frame), Some(info));
    pixels
}

fn assert_rendered_capture(engine: &StudioEngine, captured: &[u8]) {
    let expected: Vec<[u8; 4]> = captured[24..]
        .chunks_exact(4)
        .flat_map(|pixel| [<[u8; 4]>::try_from(pixel).unwrap(); 10])
        .collect();
    wait_for("capture enters render mailbox", || {
        render_row(engine) == expected
    });
}

fn assert_gray(captured: &[u8]) {
    for (i, pixel) in captured.chunks_exact(4).enumerate() {
        let gray = GRAY[i % 6];
        assert!(pixel[..3].iter().all(|channel| if gray == 0 {
            *channel == 0
        } else {
            channel.abs_diff(gray) <= 1
        }));
        assert_eq!(pixel[3], 255);
    }
}

#[test]
fn engine_v2_frame_pixels_and_metadata_enter_same_generation_mailbox() {
    let helper = helper_path();
    let root = TempDir::new();
    let (engine, driver) = rig(Driver::new(
        true,
        Api::Vulkan,
        LayerStatus::Ready,
        eligible(),
    ));
    let vulkan_dir = GameCaptureSessionDir::create(&root.0).unwrap();
    let mut vulkan_helper = Synthetic::spawn(&helper, &vulkan_dir);
    let mut vulkan_receiver = GameCaptureReceiver::open_v2(vulkan_dir.path(), 0).unwrap();
    start(&engine, "vulkan", SRC_A, 1);
    let vulkan_feed = driver.hook.sender(SRC_A);
    vulkan_helper.publish("vulkan", "rgb10a2_unorm", "hdr10_pq", 1);
    let vulkan_frame = send_received(&mut vulkan_receiver, &vulkan_feed);
    assert_gray(&vulkan_frame);
    expect_state(&engine, 1, State::HookActive, None);
    check_frame(&engine, 1, "vulkan", "hdr10_pq");
    assert_rendered_capture(&engine, &vulkan_frame);
    vulkan_helper.finish();

    engine.stop_game_capture().unwrap();
    assert_public_status(&engine, 1, "idle", None);
    engine.delete_layer("first", "vulkan").unwrap();

    let dx12_dir = GameCaptureSessionDir::create(&root.0).unwrap();
    let mut dx12_helper = Synthetic::spawn(&helper, &dx12_dir);
    let mut dx12_receiver = GameCaptureReceiver::open_v2(dx12_dir.path(), 0).unwrap();
    start(&engine, "dx12", SRC_B, 2);
    assert_public_status(&engine, 2, "starting", None);
    let dx12_feed = driver.hook.sender(SRC_B);
    dx12_helper.publish("dx12", "rgba16_float", "hdr_scrgb_linear", 1);
    let dx12_frame = send_received(&mut dx12_receiver, &dx12_feed);
    assert_gray(&dx12_frame);
    expect_state(&engine, 2, State::HookActive, None);
    check_frame(&engine, 2, "dx12", "hdr_scrgb_linear");
    assert_rendered_capture(&engine, &dx12_frame);

    dx12_helper.publish("dx12", "bgra8", "sdr_srgb", 2);
    let sdr = send_received(&mut dx12_receiver, &dx12_feed);
    let expected: Vec<u8> = (0..2)
        .flat_map(|y| (0..6).flat_map(move |x| [2 + x, 0x40 + y, 0xc0, 0xff]))
        .collect();
    assert_eq!(sdr, expected);
    wait_for("SDR metadata in same generation", || {
        details(&engine)["frame"] == expected_frame("dx12", "sdr_srgb")
    });
    check_frame(&engine, 2, "dx12", "sdr_srgb");
    assert_rendered_capture(&engine, &sdr);
    check_frame(&engine, 2, "dx12", "sdr_srgb");
    assert_eq!(
        serde_json::to_value(engine.get_game_capture_status()).unwrap(),
        expected_status(2, "hook_active", None)
    );
    assert_eq!(driver.opens(), (2, 0));
    dx12_helper.finish();
}

#[test]
fn engine_v2_clears_hdr_on_hook_loss_and_keeps_one_wgc_leg() {
    for loss in [
        "failed",
        "helper-exit",
        "process-exit",
        "silence",
        "first-hook",
        "first-wgc",
    ] {
        let (engine, driver) = rig(Driver::new(true, Api::Dx12, LayerStatus::Ready, eligible()));
        let launched = Instant::now();
        start(&engine, "loss", SRC_A, 1);
        let hook = driver.hook.sender(SRC_A);
        let published = Instant::now();
        if loss != "first-hook" {
            hdr(&hook, Api::Dx12);
            expect_state(&engine, 1, State::HookActive, None);
            check_frame(&engine, 1, "dx12", "hdr10_pq");
            assert_eq!(render_row(&engine), vec![HOOK; WIDTH as usize]);
        }
        match loss {
            "failed" | "first-wgc" => event(&hook, GameCaptureFixtureEvent::Failed, None),
            "helper-exit" => event(&hook, GameCaptureFixtureEvent::Exited, None),
            "process-exit" => driver.gone.store(true, SeqCst),
            _ => {}
        }
        if loss == "process-exit" {
            expect_state(&engine, 1, State::Unavailable, Some(Reason::ProcessExited));
            assert_public_status(&engine, 1, "unavailable", Some("process_exited"));
            assert_eq!(driver.opens(), (1, 0));
            assert!(!render_row(&engine).contains(&HOOK));
            continue;
        }
        let (reason, reason_json) = if matches!(loss, "silence" | "first-hook") {
            (Reason::HookTimeout, "hook_timeout")
        } else {
            (Reason::HookUnavailable, "hook_unavailable")
        };
        expect_state(&engine, 1, State::WgcStarting, Some(reason));
        assert_public_status(&engine, 1, "wgc_starting", Some(reason_json));
        assert!(!render_row(&engine).contains(&HOOK));
        if loss == "silence" {
            assert!(published.elapsed() >= Duration::from_millis(750));
        }
        if loss == "first-hook" {
            assert!(launched.elapsed() >= Duration::from_millis(800));
        }
        let wgc = driver.wgc.sender(SRC_A);
        let wgc_started = Instant::now();
        assert_eq!(driver.opens(), (1, 1));
        if loss == "first-wgc" {
            expect_state(&engine, 1, State::Unavailable, Some(Reason::WgcUnavailable));
            assert!(wgc_started.elapsed() >= Duration::from_millis(1950));
            assert_public_status(&engine, 1, "unavailable", Some("wgc_unavailable"));
        } else {
            event(&wgc, GameCaptureFixtureEvent::Frame(pixels(WGC)), None);
            expect_state(&engine, 1, State::WgcFallback, Some(reason));
            assert_public_status(&engine, 1, "wgc_fallback", Some(reason_json));
            assert_eq!(render_row(&engine), vec![WGC; WIDTH as usize]);
            let final_reason = if loss == "helper-exit" {
                driver.gone.store(true, SeqCst);
                Reason::ProcessExited
            } else {
                event(&wgc, GameCaptureFixtureEvent::Failed, None);
                Reason::WgcUnavailable
            };
            expect_state(&engine, 1, State::Unavailable, Some(final_reason));
            let text = if final_reason == Reason::ProcessExited {
                "process_exited"
            } else {
                "wgc_unavailable"
            };
            assert_public_status(&engine, 1, "unavailable", Some(text));
        }
        assert_eq!(driver.opens(), (1, 1));
        assert!(!render_row(&engine).contains(&HOOK));
    }
}

#[test]
fn engine_v2_cancels_late_frames_on_stop_and_project_epoch() {
    for action in ["stop", "delete", "replace-source", "reimport-identical"] {
        let (engine, driver) = rig(Driver::new(
            true,
            Api::Vulkan,
            LayerStatus::Ready,
            eligible(),
        ));
        start(&engine, "old", SRC_A, 1);
        let old = driver.hook.sender(SRC_A);
        hdr(&old, Api::Vulkan);
        expect_state(&engine, 1, State::HookActive, None);
        check_frame(&engine, 1, "vulkan", "hdr10_pq");
        let (release, blocked) = mpsc::channel();
        let (ack, waiting) = mpsc::channel();
        old.send(Input::Held(
            FixtureFrame {
                event: GameCaptureFixtureEvent::Frame(pixels(HOOK)),
                info: Some(frame_info(2, Api::Vulkan, Color::Hdr10Pq)),
            },
            blocked,
            ack,
        ))
        .unwrap();
        waiting
            .recv_timeout(WAIT)
            .expect("old worker has accepted the held frame");

        match action {
            "stop" => {
                engine.stop_game_capture().unwrap();
            }
            "delete" => engine.delete_layer("first", "old").unwrap(),
            "replace-source" => engine
                .update_layer("first", request("old", SRC_B).layer)
                .unwrap(),
            "reimport-identical" => {
                let saved = engine.export_project_json().unwrap();
                engine.import_project_json(&saved).unwrap();
            }
            _ => unreachable!(),
        }
        assert_public_status(&engine, 1, "idle", None);
        assert!(!render_row(&engine).contains(&HOOK));
        assert_eq!(driver.opens(), (1, 0));
        if action != "delete" {
            engine.delete_layer("first", "old").unwrap();
        }
        start(&engine, "new", SRC_B, 2);
        assert_public_status(&engine, 2, "starting", None);
        let next = driver.hook.sender(SRC_B);
        let _ = release.send(());
        assert!(!render_row(&engine).contains(&HOOK));
        event(
            &next,
            GameCaptureFixtureEvent::Frame(pixels(NEXT_HOOK)),
            Some(frame_info(1, Api::Dx12, Color::HdrScRgbLinear)),
        );
        expect_state(&engine, 2, State::HookActive, None);
        check_frame(&engine, 2, "dx12", "hdr_scrgb_linear");
        assert_eq!(render_row(&engine), vec![NEXT_HOOK; WIDTH as usize]);
        assert_eq!(driver.opens(), (2, 0));
        let saved = engine.export_project_json().unwrap();
        let (restored, restored_driver) = rig(Driver::new(
            true,
            Api::Vulkan,
            LayerStatus::Ready,
            eligible(),
        ));
        restored.import_project_json(&saved).unwrap();
        assert_public_status(&restored, 0, "idle", None);
        assert_eq!(restored_driver.opens(), (0, 0));
    }
}

#[test]
fn engine_v2_public_payload_and_diagnostics_exclude_private_data() {
    let evidence = GameCaptureEvidence {
        target_executable: Some(PRIVATE_PATH.into()),
        running_executables: vec![
            PRIVATE_CLI.into(),
            PRIVATE_PID.into(),
            PRIVATE_HANDLE.into(),
        ],
        ..eligible()
    };
    let mut driver = Driver::new(true, Api::Dx12, LayerStatus::Invalid, evidence);
    driver.probe = Some(Arc::new(registry("bad-json")));
    let (engine, driver) = rig(driver);
    let initial = details(&engine);
    assert_eq!(initial["vulkanLayer"], "invalid");
    assert_eq!(initial["frame"], Value::Null);
    assert_eq!(
        engine
            .start_game_capture(request("invalid", PRIVATE_CLI))
            .unwrap_err(),
        "GAME_CAPTURE_INVALID_REQUEST"
    );
    start(&engine, "private-window", SRC_A, 1);
    let hook = driver.hook.sender(SRC_A);
    hdr(&hook, Api::Dx12);
    expect_state(&engine, 1, State::HookActive, None);
    let success = details(&engine);
    assert_eq!(
        success,
        expected_details(
            supported_apis(),
            "invalid",
            expected_status(1, "hook_active", None),
            expected_frame("dx12", "hdr10_pq")
        )
    );

    let legacy = serde_json::to_string(&engine.get_game_capture_capability()).unwrap();
    let active_status = serde_json::to_string(&engine.get_game_capture_status()).unwrap();
    let bundle = engine.export_diagnostic_bundle().unwrap();
    event(&hook, GameCaptureFixtureEvent::Failed, None);
    expect_state(
        &engine,
        1,
        State::WgcStarting,
        Some(Reason::HookUnavailable),
    );
    let wgc = driver.wgc.sender(SRC_A);
    event(&wgc, GameCaptureFixtureEvent::Failed, None);
    expect_state(&engine, 1, State::Unavailable, Some(Reason::WgcUnavailable));
    assert_public_status(&engine, 1, "unavailable", Some("wgc_unavailable"));
    let failure = details(&engine);
    let failure_bundle = engine.export_diagnostic_bundle().unwrap();
    for public in [
        legacy,
        active_status,
        initial.to_string(),
        success.to_string(),
        failure.to_string(),
        bundle,
        failure_bundle,
    ] {
        for private in [
            TITLE,
            SRC_A,
            "S7V2PrivateAccount",
            "private-game.exe",
            "s7-v2-private-session",
            PRIVATE_PID,
            PRIVATE_HANDLE,
            "private-window",
        ] {
            assert!(
                !public.contains(private),
                "private fixture value appeared in public output"
            );
        }
    }

    let saved = engine.export_project_json().unwrap();
    let project = Project::from_json(&saved).unwrap();
    assert_eq!(
        project.slides[0].layers.last().unwrap().kind,
        request("private-window", SRC_A).layer.kind
    );
    assert!(saved.contains(TITLE));
    assert!(saved.contains(SRC_A));
    for ephemeral in [
        "schemaVersion",
        "vulkanLayer",
        "supportedGraphicsApis",
        "graphicsApi",
        "colorSpace",
        "sdrWhiteNits",
        "toneMap",
        "hook_active",
        "wgc_unavailable",
        "S7V2PrivateAccount",
        "s7-v2-private-session",
        PRIVATE_PID,
        PRIVATE_HANDLE,
    ] {
        assert!(
            !saved.contains(ephemeral),
            "ephemeral data in project JSON: {ephemeral}"
        );
    }
}
