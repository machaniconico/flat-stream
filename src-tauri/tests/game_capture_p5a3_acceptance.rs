#![forbid(unsafe_code)]

use flat_capture::NativeCaptureTarget;
use flat_core::{
    game_capture::{
        GameCaptureDetailsV2, GameCaptureV2FrameInfo, GameColorSpace, GameGraphicsApi as Api,
        VendorApproval, VulkanLayerStatus as LayerStatus,
    },
    Layer, LayerKind, Project, Slide, Transform,
};
use flat_render::Frame;
use flat_studio::{
    engine::StudioEngine,
    game_capture::{
        GameCaptureDriver, GameCaptureEvidence, GameCaptureFeed, GameCaptureFixtureEvent,
    },
    GameCaptureCapability, GameCaptureMode, GameCaptureReason as Reason, GameCaptureStartRequest,
    GameCaptureState as State, GameCaptureStatus,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const SOURCE: &str = "wgc:window:0x1a";
const WIDTH: u32 = 60;
const HEIGHT: u32 = 36;
const HOOK: [u8; 4] = [231, 21, 173, 255];
const WGC: [u8; 4] = [32, 91, 220, 255];
const LATE: [u8; 4] = [18, 210, 45, 255];
const TITLE: &str = "S7 Private Window";

// S6 A-1 verbatim transcription.
const LEGACY: &[&str] = &[
    "easyanticheat",
    "easyanticheat_eos",
    "easyanticheat_launcher",
    "beservice",
    "beservice_x64",
    "battleye",
    "belservice",
    "vgc",
    "vgk",
    "vanguard",
    "riotvanguard",
    "valorant",
    "valorant-win64-shipping",
    "fortnite",
    "fortnitelauncher",
    "fortniteclient-win64-shipping",
    "fortniteclient-win64-shipping_eac",
    "fortniteclient-win64-shipping_eac_eos",
    "fortniteclient-win64-shipping_be",
    "apex",
    "r5apex",
    "r5apex_dx12",
];

fn eligible() -> GameCaptureEvidence {
    GameCaptureEvidence {
        target_executable: Some("ordinary-game.exe".into()),
        running_executables: vec!["ordinary-service.exe".into()],
        inventory_complete: true,
        helper_ev: true,
        hook_ev: true,
        hook_provider: true,
    }
}

enum Input {
    Frame(Frame, Option<GameCaptureV2FrameInfo>),
    Fail,
    Fence(Sender<()>),
}

struct Feed {
    inputs: Receiver<Input>,
    info: Option<GameCaptureV2FrameInfo>,
}

impl GameCaptureFeed for Feed {
    fn poll(&mut self) -> GameCaptureFixtureEvent {
        self.info = None;
        match self.inputs.try_recv() {
            Ok(Input::Frame(frame, info)) => {
                self.info = info;
                GameCaptureFixtureEvent::Frame(frame)
            }
            Ok(Input::Fail) => GameCaptureFixtureEvent::Failed,
            Ok(Input::Fence(visited)) => {
                let _ = visited.send(());
                GameCaptureFixtureEvent::Pending
            }
            Err(_) => GameCaptureFixtureEvent::Pending,
        }
    }

    fn poll_v2_frame_info(&mut self) -> Option<GameCaptureV2FrameInfo> {
        self.info.take()
    }
}

struct Leg {
    count: AtomicUsize,
    opened: Sender<(String, Sender<Input>)>,
    observed: Mutex<Receiver<(String, Sender<Input>)>>,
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
        let (tx, inputs) = mpsc::channel();
        self.count.fetch_add(1, SeqCst);
        self.opened.send((target.to_spec(), tx)).unwrap();
        Box::new(Feed { inputs, info: None })
    }

    fn sender(&self) -> Sender<Input> {
        let (source, tx) = self
            .observed
            .lock()
            .unwrap()
            .recv_timeout(WAIT)
            .expect("capture open");
        assert_eq!(source, SOURCE);
        tx
    }
}

struct Driver {
    evidence: Mutex<GameCaptureEvidence>,
    evidence_reads: AtomicUsize,
    approval: Option<VendorApproval>,
    api: Api,
    layer: LayerStatus,
    pin_changed: AtomicBool,
    change_pin_on_evidence: bool,
    hook: Leg,
    wgc: Leg,
}

impl Driver {
    fn new(evidence: GameCaptureEvidence, approval: Option<VendorApproval>) -> Self {
        Self {
            evidence: Mutex::new(evidence),
            evidence_reads: AtomicUsize::new(0),
            approval,
            api: Api::Dx12,
            layer: LayerStatus::Ready,
            pin_changed: AtomicBool::new(false),
            change_pin_on_evidence: false,
            hook: Leg::new(),
            wgc: Leg::new(),
        }
    }

    fn opens(&self, hook: usize, wgc: usize) {
        assert_eq!(
            (self.hook.count.load(SeqCst), self.wgc.count.load(SeqCst)),
            (hook, wgc)
        );
    }
}

impl GameCaptureDriver for Driver {
    fn capability(&self) -> GameCaptureCapability {
        GameCaptureCapability {
            available: true,
            wgc_available: true,
            hook_available: true,
            default_mode: GameCaptureMode::Auto,
            reason: None,
        }
    }

    fn evidence(&self, _: &NativeCaptureTarget) -> GameCaptureEvidence {
        self.evidence_reads.fetch_add(1, SeqCst);
        if self.change_pin_on_evidence {
            self.pin_changed.store(true, SeqCst);
        }
        let evidence = self.evidence.lock().unwrap();
        GameCaptureEvidence {
            target_executable: evidence.target_executable.clone(),
            running_executables: evidence.running_executables.clone(),
            inventory_complete: evidence.inventory_complete,
            helper_ev: evidence.helper_ev,
            hook_ev: evidence.hook_ev,
            hook_provider: evidence.hook_provider,
        }
    }

    fn vendor_approval(&self, _: &NativeCaptureTarget) -> Option<VendorApproval> {
        self.approval.clone()
    }

    fn target_matches(&self, _: &NativeCaptureTarget) -> bool {
        !self.pin_changed.load(SeqCst)
    }

    fn target_graphics_api(&self, _: &NativeCaptureTarget) -> Option<Api> {
        Some(self.api)
    }

    fn vulkan_layer_status(&self) -> LayerStatus {
        self.layer.clone()
    }

    fn open_hook(&self, target: &NativeCaptureTarget) -> Result<Box<dyn GameCaptureFeed>, ()> {
        Ok(self.hook.open(target))
    }

    fn open_wgc(&self, target: &NativeCaptureTarget) -> Result<Box<dyn GameCaptureFeed>, ()> {
        Ok(self.wgc.open(target))
    }
}

fn rig(driver: Driver) -> (StudioEngine, Arc<Driver>) {
    let driver = Arc::new(driver);
    let engine = StudioEngine::with_game_capture_driver(driver.clone());
    engine.select_renderer_backend(flat_render::BackendPreference::ForceSoftware);
    let mut project = Project::new("S7 Phase 5A-3");
    project.canvas_width = WIDTH;
    project.canvas_height = HEIGHT;
    project.output.width = WIDTH;
    project.output.height = HEIGHT;
    project.slides = vec![Slide::new("first", "First")];
    engine
        .import_project_json(&project.to_json().unwrap())
        .unwrap();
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

fn wait_state(engine: &StudioEngine, generation: u32, state: State, reason: Option<Reason>) {
    let expected = status(generation, state, reason);
    let deadline = Instant::now() + WAIT;
    loop {
        let actual = engine.get_game_capture_status();
        if actual == expected {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected:?}, observed {actual:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn start(engine: &StudioEngine, id: &str, generation: u32) {
    assert_eq!(
        engine.start_game_capture(request(id, SOURCE)).unwrap(),
        status(generation, State::Starting, None)
    );
}

fn details(engine: &StudioEngine) -> Value {
    serde_json::to_value(engine.get_game_capture_details_v2()).unwrap()
}

fn frame(color: [u8; 4], sequence: Option<u64>) -> Input {
    let mut frame = Frame::new(WIDTH, HEIGHT);
    for pixel in frame.data.chunks_exact_mut(4) {
        pixel.copy_from_slice(&color);
    }
    Input::Frame(
        frame,
        sequence.map(|frame_seq| GameCaptureV2FrameInfo {
            frame_seq,
            graphics_api: Api::Dx12,
            color_space: GameColorSpace::SdrSrgb,
            sdr_white_nits: None,
        }),
    )
}

fn sync_feed(tx: &Sender<Input>) {
    let (visited, observed) = mpsc::channel();
    assert!(tx.send(Input::Fence(visited)).is_ok());
    observed
        .recv_timeout(WAIT)
        .expect("worker reached queued feed fence");
}

fn pixel(engine: &StudioEngine) -> [u8; 4] {
    let packet = engine.render_monitor_raw(false, false).unwrap();
    assert_eq!(&packet[..4], b"FSPR");
    let offset = usize::from(u16::from_le_bytes(packet[6..8].try_into().unwrap()));
    let middle = offset + (4 * (WIDTH * (HEIGHT / 2) + WIDTH / 2)) as usize;
    packet[middle..middle + 4].try_into().unwrap()
}

fn fallback(
    engine: &StudioEngine,
    driver: &Driver,
    generation: u32,
    reason: Reason,
) -> Sender<Input> {
    wait_state(engine, generation, State::WgcStarting, Some(reason));
    let tx = driver.wgc.sender();
    assert_eq!(details(engine)["frame"], Value::Null);
    assert!(tx.send(frame(WGC, None)).is_ok());
    wait_state(engine, generation, State::WgcFallback, Some(reason));
    assert_eq!(details(engine)["frame"], Value::Null);
    tx
}

fn assert_gate(driver: Driver, reason: Reason) {
    let (engine, driver) = rig(driver);
    start(&engine, "gate", 1);
    fallback(&engine, &driver, 1, reason);
    driver.opens(0, 1);
    engine.stop_game_capture().unwrap();
}

#[test]
fn p5a3_new_protected_target_or_inventory_beats_unsigned_and_approval() {
    for (target, inventory) in [
        ("cs2.exe", "ordinary-service.exe"),
        ("ordinary-game.exe", "gamemon.des"),
        ("ordinary-game.exe", "gamemon64.des"),
        ("xxd-0.xem", "ordinary-service.exe"),
        ("bad target.exe", "gamemon.des"),
        ("parent\0/vgc.exe", "ordinary-service.exe"),
    ] {
        for (signed, approval, complete) in [
            (false, Some(VendorApproval::PendingVendorApproval), false),
            (true, Some(VendorApproval::Approved), true),
            (true, None, true),
        ] {
            let evidence = GameCaptureEvidence {
                target_executable: Some(target.into()),
                running_executables: vec![inventory.into()],
                helper_ev: signed,
                hook_ev: signed,
                inventory_complete: complete,
                ..eligible()
            };
            assert_gate(Driver::new(evidence, approval), Reason::AntiCheatGuard);
        }
    }
    for alias in LEGACY {
        for in_inventory in [false, true] {
            let mut evidence = eligible();
            let name = format!("C:/Legacy/{}.EXE", alias.to_ascii_uppercase());
            if in_inventory {
                evidence.running_executables.push(name);
            } else {
                evidence.target_executable = Some(name);
            }
            assert_gate(
                Driver::new(evidence, Some(VendorApproval::Approved)),
                Reason::AntiCheatGuard,
            );
        }
    }
}

#[test]
fn p5a3_unsigned_helper_or_hook_keeps_wgc_with_legacy_reason() {
    for (helper_ev, hook_ev) in [(false, true), (true, false), (false, false)] {
        let evidence = GameCaptureEvidence {
            helper_ev,
            hook_ev,
            ..eligible()
        };
        assert_gate(
            Driver::new(evidence, Some(VendorApproval::Approved)),
            Reason::UnsignedHook,
        );
    }
    assert_gate(
        Driver::new(
            GameCaptureEvidence {
                target_executable: Some("bad target.exe".into()),
                helper_ev: false,
                ..eligible()
            },
            None,
        ),
        Reason::UnsignedHook,
    );
    assert_gate(
        Driver::new(
            GameCaptureEvidence {
                hook_ev: false,
                ..eligible()
            },
            None,
        ),
        Reason::UnsignedHook,
    );
}

#[test]
fn p5a3_unapproved_or_unknown_inventory_and_identity_never_open_hook() {
    use VendorApproval::{Approved, PendingVendorApproval, WgcOnly};
    for (label, evidence, approval) in [
        ("pending", eligible(), Some(PendingVendorApproval)),
        (
            "out-of-scope approval represented as pending",
            eligible(),
            Some(PendingVendorApproval),
        ),
        ("wgc-only", eligible(), Some(WgcOnly)),
        (
            "incomplete",
            GameCaptureEvidence {
                inventory_complete: false,
                ..eligible()
            },
            Some(Approved),
        ),
        (
            "incomplete with fixture default",
            GameCaptureEvidence {
                inventory_complete: false,
                ..eligible()
            },
            None,
        ),
        (
            "unknown target",
            GameCaptureEvidence {
                target_executable: None,
                ..eligible()
            },
            Some(Approved),
        ),
        (
            "empty target",
            GameCaptureEvidence {
                target_executable: Some(String::new()),
                ..eligible()
            },
            Some(Approved),
        ),
        (
            "invalid target",
            GameCaptureEvidence {
                target_executable: Some("vgc.exe:stream".into()),
                ..eligible()
            },
            Some(Approved),
        ),
        (
            "invalid inventory",
            GameCaptureEvidence {
                running_executables: vec!["ordinary.exe".into(), "invalid\0.exe".into()],
                ..eligible()
            },
            Some(Approved),
        ),
        (
            "no provider",
            GameCaptureEvidence {
                hook_provider: false,
                ..eligible()
            },
            Some(Approved),
        ),
    ] {
        let (engine, driver) = rig(Driver::new(evidence, approval));
        start(&engine, label, 1);
        fallback(&engine, &driver, 1, Reason::HookUnavailable);
        driver.opens(0, 1);
        engine.stop_game_capture().unwrap();
    }
    let mut changed = Driver::new(eligible(), Some(Approved));
    changed.change_pin_on_evidence = true;
    let (engine, driver) = rig(changed);
    start(&engine, "pin-changed", 1);
    wait_state(&engine, 1, State::Unavailable, Some(Reason::ProcessExited));
    driver.opens(0, 0);

    let (engine, driver) = rig(Driver::new(eligible(), Some(Approved)));
    start(&engine, "approved", 1);
    let hook = driver.hook.sender();
    assert!(hook.send(frame(HOOK, Some(1))).is_ok());
    wait_state(&engine, 1, State::HookActive, None);
    driver.opens(1, 0);
    engine.stop_game_capture().unwrap();

    assert!(
        !StudioEngine::new()
            .get_game_capture_capability()
            .hook_available
    );
    check_production_boundary(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
}

fn check_production_boundary(directory: &Path) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if path.is_dir() {
            if name != "tests" {
                check_production_boundary(&path);
            }
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        // Inline test modules in Rust source are conventionally at the end of the file.
        let production = source.split("#[cfg(test)]").next().unwrap();
        let code = production
            .lines()
            .map(|line| line.split("//").next().unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        for (prefix, _) in code.match_indices("with_game_capture_driver") {
            assert!(
                code[..prefix].trim_end().ends_with("fn"),
                "fixture reachable from {}",
                path.display()
            );
        }
        if name.contains("game_capture")
            || path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|parent| parent == "game_capture")
        {
            let compact: String = code.chars().filter(|ch| !ch.is_whitespace()).collect();
            for (index, _) in compact.match_indices("env::var") {
                let call = &compact[index..];
                assert!(
                    call.starts_with("env::var(\"FLAT_STREAM_VK_CAPTURE_DISABLE\")")
                        || call.starts_with("env::var_os(\"FLAT_STREAM_VK_CAPTURE_DISABLE\")"),
                    "unexpected environment input in {}",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn p5a3_vulkan_readiness_cannot_bypass_policy() {
    for (evidence, reason) in [
        (
            GameCaptureEvidence {
                target_executable: Some("cs2.exe".into()),
                ..eligible()
            },
            Reason::AntiCheatGuard,
        ),
        (
            GameCaptureEvidence {
                helper_ev: false,
                ..eligible()
            },
            Reason::UnsignedHook,
        ),
    ] {
        let mut driver = Driver::new(evidence, Some(VendorApproval::Approved));
        driver.api = Api::Vulkan;
        assert_gate(driver, reason);
    }
    for layer in [
        LayerStatus::Missing,
        LayerStatus::Invalid,
        LayerStatus::Disabled,
        LayerStatus::Unsupported,
    ] {
        let mut driver = Driver::new(eligible(), Some(VendorApproval::Approved));
        driver.api = Api::Vulkan;
        driver.layer = layer.clone();
        assert_gate(driver, Reason::HookUnavailable);
        let mut driver = Driver::new(eligible(), Some(VendorApproval::Approved));
        driver.layer = layer;
        let (engine, driver) = rig(driver);
        start(&engine, "dx12", 1);
        assert!(driver.hook.sender().send(frame(HOOK, Some(1))).is_ok());
        wait_state(&engine, 1, State::HookActive, None);
        driver.opens(1, 0);
        engine.stop_game_capture().unwrap();
    }
}

#[test]
fn p5a3_wgc_demotion_is_one_way_and_generation_safe() {
    let (engine, driver) = rig(Driver::new(eligible(), Some(VendorApproval::Approved)));
    start(&engine, "hook-first", 1);
    let hook = driver.hook.sender();
    assert!(hook.send(frame(HOOK, Some(1))).is_ok());
    wait_state(&engine, 1, State::HookActive, None);
    sync_feed(&hook);
    assert_eq!(pixel(&engine), HOOK);
    assert_eq!(
        details(&engine)["frame"],
        json!({"graphicsApi":"dx12","colorSpace":"sdr_srgb","toneMap":"none","sdrWhiteNits":null})
    );
    assert!(hook.send(Input::Fail).is_ok());
    wait_state(
        &engine,
        1,
        State::WgcStarting,
        Some(Reason::HookUnavailable),
    );
    assert_ne!(pixel(&engine), HOOK);
    let first_wgc = fallback(&engine, &driver, 1, Reason::HookUnavailable);
    sync_feed(&first_wgc);
    assert_eq!(pixel(&engine), WGC);
    assert!(first_wgc.send(Input::Fail).is_ok());
    wait_state(&engine, 1, State::Unavailable, Some(Reason::WgcUnavailable));
    driver.opens(1, 1);
    assert_ne!(pixel(&engine), WGC);
    engine.stop_game_capture().unwrap();

    driver.evidence.lock().unwrap().running_executables = vec!["gamemon.des".into()];
    start(&engine, "protected-then-safe", 2);
    let second_wgc = fallback(&engine, &driver, 2, Reason::AntiCheatGuard);
    let reads = driver.evidence_reads.load(SeqCst);
    driver.evidence.lock().unwrap().running_executables.clear();
    assert!(second_wgc.send(frame(WGC, None)).is_ok());
    sync_feed(&second_wgc);
    wait_state(&engine, 2, State::WgcFallback, Some(Reason::AntiCheatGuard));
    driver.opens(1, 2);
    engine.stop_game_capture().unwrap();
    let _ = second_wgc.send(frame(LATE, None));
    assert_ne!(pixel(&engine), LATE);
    wait_state(&engine, 2, State::Idle, None);

    start(&engine, "fresh-evaluation", 3);
    let third_hook = driver.hook.sender();
    assert!(driver.evidence_reads.load(SeqCst) > reads);
    assert!(third_hook.send(frame(HOOK, Some(1))).is_ok());
    wait_state(&engine, 3, State::HookActive, None);
    let replacement = engine.export_project_json().unwrap();
    engine.import_project_json(&replacement).unwrap();
    let _ = third_hook.send(frame(LATE, Some(2)));
    let _ = first_wgc.send(frame(LATE, None));
    assert_ne!(pixel(&engine), LATE);
    wait_state(&engine, 3, State::Idle, None);
    assert_eq!(details(&engine)["frame"], Value::Null);

    start(&engine, "replacement-generation", 4);
    let fresh_hook = driver.hook.sender();
    assert!(fresh_hook.send(frame(HOOK, Some(1))).is_ok());
    sync_feed(&fresh_hook);
    wait_state(&engine, 4, State::HookActive, None);
    assert_eq!(pixel(&engine), HOOK);
    driver.opens(3, 2);
    engine.stop_game_capture().unwrap();
}

fn reject<T: serde::de::DeserializeOwned>(
    base: &Value,
    pointer: &str,
    key: &str,
    value: Option<Value>,
) {
    let mut bad = base.clone();
    let object = bad.pointer_mut(pointer).unwrap().as_object_mut().unwrap();
    if let Some(value) = value {
        object.insert(key.into(), value);
    } else {
        object.remove(key).unwrap();
    }
    assert!(
        serde_json::from_value::<T>(bad).is_err(),
        "accepted invalid {pointer}/{key}"
    );
}

#[test]
fn p5a3_status_and_diagnostics_exclude_catalog_and_private_evidence() {
    const PATH: &str = r"C:\Users\S7PrivateAccount\S7PrivateProcess.exe";
    const SECRET: &str = "S7-credential-fixture-never-serialize";
    let (engine, driver) = rig(Driver::new(
        GameCaptureEvidence {
            target_executable: Some(PATH.into()),
            running_executables: vec!["gamemon.des".into(), SECRET.into(), "90172463".into()],
            ..eligible()
        },
        Some(VendorApproval::WgcOnly),
    ));
    let error = engine
        .start_game_capture(request("private-layer", SECRET))
        .unwrap_err();
    assert_eq!(error, "GAME_CAPTURE_INVALID_REQUEST");
    start(&engine, "private-layer", 1);
    fallback(&engine, &driver, 1, Reason::AntiCheatGuard);
    let cap = serde_json::to_value(engine.get_game_capture_capability()).unwrap();
    let legacy = serde_json::to_value(engine.get_game_capture_status()).unwrap();
    let v2 = details(&engine);
    let start = serde_json::to_value(request("private-layer", SOURCE)).unwrap();
    assert_eq!(
        cap,
        json!({"available":true,"wgcAvailable":true,"hookAvailable":true,"defaultMode":"auto","reason":null})
    );
    assert_eq!(
        legacy,
        json!({"generation":1,"mode":"auto","state":"wgc_fallback","reason":"anti_cheat_guard"})
    );
    assert_eq!(
        v2,
        json!({"schemaVersion":2,"supportedGraphicsApis":["dx11","dx12","vulkan"],"vulkanLayer":"ready","status":legacy,"frame":null})
    );
    assert_eq!(
        start,
        json!({"slideId":"first","layer":request("private-layer", SOURCE).layer,"mode":"auto"})
    );
    let mut default_mode = start.clone();
    default_mode.as_object_mut().unwrap().remove("mode");
    assert_eq!(
        serde_json::from_value::<GameCaptureStartRequest>(default_mode)
            .unwrap()
            .mode,
        GameCaptureMode::Auto
    );
    for value in [None, Some(json!("unknown_reason"))] {
        reject::<GameCaptureCapability>(&cap, "", "reason", value.clone());
        reject::<GameCaptureStatus>(&legacy, "", "reason", value.clone());
        reject::<GameCaptureDetailsV2>(&v2, "/status", "reason", value);
    }
    for (key, value) in [
        ("vendor", json!("nprotect_gameguard")),
        ("approval", json!("WgcOnly")),
        ("signer", json!(SECRET)),
    ] {
        reject::<GameCaptureCapability>(&cap, "", key, Some(value.clone()));
        reject::<GameCaptureStatus>(&legacy, "", key, Some(value.clone()));
        reject::<GameCaptureStartRequest>(&start, "", key, Some(value.clone()));
        reject::<GameCaptureDetailsV2>(&v2, "", key, Some(value));
    }
    reject::<GameCaptureCapability>(&cap, "", "defaultMode", Some(json!("hook")));
    reject::<GameCaptureStatus>(&legacy, "", "state", Some(json!("unknown")));
    reject::<GameCaptureStatus>(&legacy, "", "mode", Some(json!("hook")));
    reject::<GameCaptureStartRequest>(&start, "", "mode", Some(json!("hook")));
    reject::<GameCaptureDetailsV2>(&v2, "", "vulkanLayer", Some(json!("unknown")));
    reject::<GameCaptureDetailsV2>(&v2, "", "schemaVersion", Some(json!(1)));
    reject::<GameCaptureDetailsV2>(&v2, "", "frame", None);
    let mut active = v2.clone();
    active["status"] = json!({"generation":1,"mode":"auto","state":"hook_active","reason":null});
    active["frame"] =
        json!({"graphicsApi":"dx12","colorSpace":"sdr_srgb","toneMap":"none","sdrWhiteNits":null});
    assert!(serde_json::from_value::<GameCaptureDetailsV2>(active.clone()).is_ok());
    reject::<GameCaptureDetailsV2>(&active, "/frame", "sdrWhiteNits", None);
    reject::<GameCaptureDetailsV2>(&active, "/frame", "graphicsApi", Some(json!("unknown")));
    reject::<GameCaptureDetailsV2>(&active, "/frame", "signer", Some(json!(SECRET)));

    let bundle = engine.export_diagnostic_bundle().unwrap();
    assert!(serde_json::from_str::<Value>(&bundle).unwrap().is_object());
    for public in [
        cap.to_string(),
        legacy.to_string(),
        v2.to_string(),
        bundle,
        error,
    ] {
        let public = public.to_ascii_lowercase();
        for private in [
            "s7privateaccount",
            "s7privateprocess.exe",
            "gamemon.des",
            SECRET,
            "90172463",
            SOURCE,
            TITLE,
            "private-layer",
            "easy_anti_cheat",
            "easy_anti_cheat_eos",
            "battleye",
            "riot_vanguard",
            "ricochet",
            "faceit_ac",
            "nprotect_gameguard",
            "xigncode3",
            "ea_javelin",
            "wgc_only",
            "wgconly",
            "pendingvendorapproval",
            "pending_vendor_approval",
            "approved",
        ] {
            assert!(
                !public.contains(&private.to_ascii_lowercase()),
                "public payload included {private:?}"
            );
        }
    }
    engine.stop_game_capture().unwrap();
}
