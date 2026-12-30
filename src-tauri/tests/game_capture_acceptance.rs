//! R3 S7 Phase 5A-1 desktop acceptance through the Rust fixture driver and IPC boundary.

use flat_capture::{NativeCaptureBackend, NativeCapturePolicy, NativeCaptureTarget};
use flat_core::{Layer, LayerKind, Project, Slide, Transform, PRIVACY_GROUP};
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
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const SPEC: &str = "wgc:window:0x1a";
const OTHER_SPEC: &str = "wgc:window:0x1b";
const UNAVAILABLE: &str = "GAME_CAPTURE_UNAVAILABLE";
const INVALID: &str = "GAME_CAPTURE_INVALID_REQUEST";
const BUSY: &str = "GAME_CAPTURE_BUSY";
const PRIVATE_TITLE: &str = "S7-private-window-title";
const PRIVATE_PATH: &str = r"C:\Users\R3S7PrivateAccount\AppData\PrivateGame.exe";
const PRIVATE_COMMAND: &str =
    r"/home/r3s7private/helper --session-dir /tmp/r3s7private --private-arg";
const HOOK_PIXEL: [u8; 4] = [231, 21, 173, 255];
const WGC_PIXEL: [u8; 4] = [32, 91, 220, 255];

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

fn capability(available: bool) -> GameCaptureCapability {
    GameCaptureCapability {
        available,
        wgc_available: available,
        hook_available: available,
        default_mode: GameCaptureMode::Auto,
        reason: (!available).then_some(Reason::UnsupportedPlatform),
    }
}

struct Feed(Receiver<GameCaptureFixtureEvent>);

impl GameCaptureFeed for Feed {
    fn poll(&mut self) -> GameCaptureFixtureEvent {
        self.0
            .try_recv()
            .unwrap_or(GameCaptureFixtureEvent::Pending)
    }
}

#[derive(Default)]
struct Leg {
    opens: AtomicUsize,
    feeds: Mutex<Vec<(String, Sender<GameCaptureFixtureEvent>)>>,
}

impl Leg {
    fn open(&self, target: &NativeCaptureTarget) -> Box<dyn GameCaptureFeed> {
        let (tx, rx) = mpsc::channel();
        self.feeds.lock().unwrap().push((target.to_spec(), tx));
        self.opens.fetch_add(1, SeqCst);
        Box::new(Feed(rx))
    }

    fn sender(&self, index: usize, spec: &str) -> Sender<GameCaptureFixtureEvent> {
        wait_for("fixture feed opens", || self.opens.load(SeqCst) > index);
        let feeds = self.feeds.lock().unwrap();
        assert_eq!(feeds[index].0, spec);
        feeds[index].1.clone()
    }
}

struct Driver {
    capability: GameCaptureCapability,
    evidence: GameCaptureEvidence,
    hook: Leg,
    wgc: Leg,
    gone: AtomicBool,
    mismatch_once: AtomicBool,
}

impl GameCaptureDriver for Driver {
    fn capability(&self) -> GameCaptureCapability {
        self.capability.clone()
    }

    fn evidence(&self, _: &NativeCaptureTarget) -> GameCaptureEvidence {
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
        !self.gone.load(SeqCst) && !self.mismatch_once.swap(false, SeqCst)
    }

    fn open_hook(&self, target: &NativeCaptureTarget) -> Result<Box<dyn GameCaptureFeed>, ()> {
        Ok(self.hook.open(target))
    }

    fn open_wgc(&self, target: &NativeCaptureTarget) -> Result<Box<dyn GameCaptureFeed>, ()> {
        Ok(self.wgc.open(target))
    }
}

fn rig(available: bool, evidence: GameCaptureEvidence) -> (StudioEngine, Arc<Driver>) {
    let driver = Arc::new(Driver {
        capability: capability(available),
        evidence,
        hook: Leg::default(),
        wgc: Leg::default(),
        gone: AtomicBool::new(false),
        mismatch_once: AtomicBool::new(false),
    });
    let engine = StudioEngine::with_game_capture_driver(driver.clone());
    engine.select_renderer_backend(flat_render::BackendPreference::ForceSoftware);
    let mut project = Project::new("S7");
    project.canvas_width = 64;
    project.canvas_height = 36;
    project.output.width = 64;
    project.output.height = 36;
    project.slides = vec![Slide::new("first", "First"), Slide::new("second", "Second")];
    engine
        .import_project_json(&project.to_json().unwrap())
        .unwrap();
    assert_eq!(engine.selected_slide_id().as_deref(), Some("first"));
    (engine, driver)
}

fn window(id: &str, spec: &str) -> Layer {
    Layer::new(
        id,
        PRIVATE_TITLE,
        LayerKind::Window {
            source_id: spec.into(),
            title: PRIVATE_TITLE.into(),
        },
    )
    .with_transform(Transform {
        width: 64.0,
        height: 36.0,
        z_index: 20,
        ..Transform::default()
    })
}

fn request(slide: &str, id: &str, spec: &str) -> GameCaptureStartRequest {
    GameCaptureStartRequest {
        slide_id: slide.into(),
        layer: window(id, spec),
        mode: GameCaptureMode::Auto,
    }
}

fn status(generation: u32, state: State, reason: Option<Reason>) -> GameCaptureStatus {
    GameCaptureStatus {
        generation,
        mode: GameCaptureMode::Auto,
        state,
        reason,
    }
}

fn wait_for(label: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "{label}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn expect_state(engine: &StudioEngine, generation: u32, state: State, reason: Option<Reason>) {
    let expected = status(generation, state, reason);
    let deadline = Instant::now() + WAIT;
    loop {
        let actual = engine.get_game_capture_status();
        if actual == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected:?}, got {actual:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn start(engine: &StudioEngine, request: &GameCaptureStartRequest, generation: u32) {
    assert_eq!(
        engine.start_game_capture(request.clone()).unwrap(),
        status(generation, State::Starting, None),
    );
}

fn push(feed: &Sender<GameCaptureFixtureEvent>, pixel: [u8; 4]) {
    let mut frame = Frame::new(64, 36);
    for rgba in frame.data.chunks_exact_mut(4) {
        rgba.copy_from_slice(&pixel);
    }
    feed.send(GameCaptureFixtureEvent::Frame(frame)).unwrap();
}

fn sample(engine: &StudioEngine) -> [[u8; 4]; 2] {
    let packet = engine.render_monitor_raw(false, false).unwrap();
    assert_eq!(&packet[..4], b"FSPR");
    let offset = usize::from(u16::from_le_bytes(packet[6..8].try_into().unwrap()));
    let width = u32::from_le_bytes(packet[8..12].try_into().unwrap()) as usize;
    let height = u32::from_le_bytes(packet[12..16].try_into().unwrap()) as usize;
    assert_eq!((width, height), (64, 36));
    let get = |x: usize, y: usize| {
        let index = offset + (y * width + x) * 4;
        packet[index..index + 4].try_into().unwrap()
    };
    [get(6, 6), get(32, 18)]
}

#[test]
fn capability_payload_and_unsupported_start_are_deterministic() {
    let native = StudioEngine::new();
    let cap = native.get_game_capture_capability();
    let aggregate = native.get_system_capabilities();
    let wgc = &aggregate.native_capture;
    assert_eq!(aggregate.game_capture_available, cap.available);
    assert_eq!(
        serde_json::to_value(&aggregate).unwrap()["gameCaptureAvailable"],
        cap.available
    );
    assert_eq!(
        cap.available,
        cfg!(windows)
            && NativeCapturePolicy::from_env() != NativeCapturePolicy::Off
            && wgc.available
            && wgc.window
            && wgc.backend == Some(NativeCaptureBackend::WindowsGraphicsCapture),
    );
    assert_eq!(
        serde_json::to_value(&cap).unwrap(),
        json!({
            "available":cap.available,"wgcAvailable":cap.available,"hookAvailable":false,
            "defaultMode":"auto",
            "reason":if cap.available { Value::Null } else if cfg!(windows) { json!("wgc_unavailable") } else { json!("unsupported_platform") },
        }),
    );
    if !cfg!(windows) {
        assert!(!cap.available);
    }
    let (engine, driver) = rig(false, eligible());
    let idle = json!({"generation":0,"mode":"auto","state":"idle","reason":null});
    let disabled = json!({
        "available":false,"wgcAvailable":false,"hookAvailable":false,
        "defaultMode":"auto","reason":"unsupported_platform",
    });
    assert_eq!(
        serde_json::to_value(engine.get_game_capture_capability()).unwrap(),
        disabled
    );
    assert_eq!(
        serde_json::to_value(engine.get_game_capture_status()).unwrap(),
        idle
    );
    assert_eq!(
        serde_json::to_value(engine.stop_game_capture().unwrap()).unwrap(),
        idle
    );
    assert_eq!(
        serde_json::from_value::<GameCaptureStatus>(idle.clone()).unwrap(),
        status(0, State::Idle, None),
    );
    assert_eq!(
        serde_json::from_value::<GameCaptureCapability>(disabled.clone()).unwrap(),
        capability(false),
    );
    for field in ["generation", "mode", "state", "reason"] {
        let mut missing = idle.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<GameCaptureStatus>(missing).is_err(),
            "{field}"
        );
    }
    for field in [
        "available",
        "wgcAvailable",
        "hookAvailable",
        "defaultMode",
        "reason",
    ] {
        let mut missing = disabled.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<GameCaptureCapability>(missing).is_err(),
            "{field}"
        );
    }
    for invalid_status in [
        json!({"generation":0,"mode":"auto","state":"Idle","reason":null}),
        json!({"generation":0,"mode":"auto","state":"idle","reason":"UnsupportedPlatform"}),
        json!({"generation":0,"mode":"auto","state":"idle","reason":null,"sourceId":SPEC}),
    ] {
        assert!(serde_json::from_value::<GameCaptureStatus>(invalid_status).is_err());
    }
    for (state, wire) in [
        (State::Idle, "idle"),
        (State::Starting, "starting"),
        (State::HookActive, "hook_active"),
        (State::WgcStarting, "wgc_starting"),
        (State::WgcFallback, "wgc_fallback"),
        (State::Unavailable, "unavailable"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), wire);
        assert_eq!(serde_json::from_value::<State>(json!(wire)).unwrap(), state);
    }
    for (reason, wire) in [
        (Reason::UnsupportedPlatform, "unsupported_platform"),
        (Reason::WgcUnavailable, "wgc_unavailable"),
        (Reason::AntiCheatGuard, "anti_cheat_guard"),
        (Reason::UnsignedHook, "unsigned_hook"),
        (Reason::HookTimeout, "hook_timeout"),
        (Reason::HookUnavailable, "hook_unavailable"),
        (Reason::ProcessExited, "process_exited"),
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<Reason>(json!(wire)).unwrap(),
            reason
        );
    }
    let before = engine.export_project_json().unwrap();
    let req = request("first", "candidate", SPEC);
    assert_eq!(engine.start_game_capture(req).unwrap_err(), UNAVAILABLE);
    assert_eq!(engine.export_project_json().unwrap(), before);
    assert_eq!(
        engine.get_game_capture_status(),
        status(0, State::Idle, None)
    );
    assert_eq!(driver.hook.opens.load(SeqCst), 0);
    assert_eq!(driver.wgc.opens.load(SeqCst), 0);
}

#[test]
fn guard_has_priority_over_unsigned_and_never_opens_hook() {
    use flat_core::game_capture::is_game_capture_protected_process;

    for name in [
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
    ] {
        assert!(is_game_capture_protected_process(name));
        assert!(is_game_capture_protected_process(&format!(
            r"X:\Games\{}.Exe",
            name.to_ascii_uppercase()
        )));
        assert!(!is_game_capture_protected_process(&format!(
            "custom-{name}.exe"
        )));
    }
    for (selected, running) in [
        (Some(r"C:\Games\EaSyAnTiChEaT_EOS.ExE"), None),
        (None, Some("/games/BeSeRvIcE_x64.eXe")),
        (Some("/games/BaTtLeYe.EXE"), None),
        (None, Some(r"C:\Games\VaNgUaRd.ExE")),
        (Some("/games/VaLoRaNt-Win64-Shipping.exe"), None),
        (
            None,
            Some(r"C:\Games\FoRtNiTeClIeNt-Win64-Shipping_EAC_EOS.EXE"),
        ),
        (Some("/games/R5aPeX_Dx12.ExE"), None),
        (None, Some(r"C:\Games\ApEx.eXe")),
    ] {
        let evidence = GameCaptureEvidence {
            target_executable: selected.map(str::to_owned),
            running_executables: running.into_iter().map(str::to_owned).collect(),
            inventory_complete: false,
            helper_ev: false,
            hook_ev: false,
            ..eligible()
        };
        let (engine, driver) = rig(true, evidence);
        start(&engine, &request("first", "protected-target", SPEC), 1);
        expect_state(&engine, 1, State::WgcStarting, Some(Reason::AntiCheatGuard));
        let feed = driver.wgc.sender(0, SPEC);
        push(&feed, WGC_PIXEL);
        expect_state(&engine, 1, State::WgcFallback, Some(Reason::AntiCheatGuard));
        assert_eq!(driver.hook.opens.load(SeqCst), 0);
        assert_eq!(driver.wgc.opens.load(SeqCst), 1);
    }
    let evidence = GameCaptureEvidence {
        target_executable: Some(r"C:\Games\not-EasyAntiCheat.exe".into()),
        running_executables: vec![
            "apex-helper.exe".into(),
            "fortnite.exe.exe".into(),
            "/vgc/tools/observer.exe".into(),
        ],
        ..eligible()
    };
    let (engine, driver) = rig(true, evidence);
    start(&engine, &request("first", "similar-name", SPEC), 1);
    push(&driver.hook.sender(0, SPEC), HOOK_PIXEL);
    expect_state(&engine, 1, State::HookActive, None);
    assert_eq!(driver.wgc.opens.load(SeqCst), 0);
}

#[test]
fn either_unsigned_artifact_forces_wgc() {
    for (evidence, reason) in [
        (
            GameCaptureEvidence {
                helper_ev: false,
                ..eligible()
            },
            Reason::UnsignedHook,
        ),
        (
            GameCaptureEvidence {
                hook_ev: false,
                ..eligible()
            },
            Reason::UnsignedHook,
        ),
        (
            GameCaptureEvidence {
                target_executable: None,
                ..eligible()
            },
            Reason::HookUnavailable,
        ),
        (
            GameCaptureEvidence {
                inventory_complete: false,
                ..eligible()
            },
            Reason::HookUnavailable,
        ),
        (
            GameCaptureEvidence {
                hook_provider: false,
                ..eligible()
            },
            Reason::HookUnavailable,
        ),
    ] {
        let (engine, driver) = rig(true, evidence);
        start(&engine, &request("first", "fallback", SPEC), 1);
        expect_state(&engine, 1, State::WgcStarting, Some(reason));
        push(&driver.wgc.sender(0, SPEC), WGC_PIXEL);
        expect_state(&engine, 1, State::WgcFallback, Some(reason));
        assert_eq!(driver.hook.opens.load(SeqCst), 0);
        assert_eq!(driver.wgc.opens.load(SeqCst), 1);
    }
}

#[test]
fn hook_timeout_crash_and_target_exit_demote_once() {
    enum Loss {
        FirstFrameTimeout,
        Silence,
        Crash,
        HelperExit,
        TargetExit,
    }
    for (loss, switch, positive_loss, wgc_exits, final_reason) in [
        (
            Loss::FirstFrameTimeout,
            Reason::HookTimeout,
            false,
            false,
            Reason::WgcUnavailable,
        ),
        (
            Loss::Silence,
            Reason::HookTimeout,
            false,
            false,
            Reason::WgcUnavailable,
        ),
        (
            Loss::Crash,
            Reason::HookUnavailable,
            false,
            false,
            Reason::WgcUnavailable,
        ),
        (
            Loss::HelperExit,
            Reason::HookUnavailable,
            true,
            false,
            Reason::ProcessExited,
        ),
        (
            Loss::Crash,
            Reason::HookUnavailable,
            false,
            true,
            Reason::ProcessExited,
        ),
        (
            Loss::TargetExit,
            Reason::ProcessExited,
            false,
            false,
            Reason::ProcessExited,
        ),
    ] {
        let (engine, driver) = rig(true, eligible());
        let starting_at = Instant::now();
        start(&engine, &request("first", "eligible", SPEC), 1);
        let hook = driver.hook.sender(0, SPEC);
        let frame_sent_at = Instant::now();
        if !matches!(loss, Loss::FirstFrameTimeout) {
            push(&hook, HOOK_PIXEL);
            expect_state(&engine, 1, State::HookActive, None);
            assert_eq!(sample(&engine)[0], HOOK_PIXEL);
        }
        match loss {
            Loss::Crash => hook.send(GameCaptureFixtureEvent::Failed).unwrap(),
            Loss::HelperExit => hook.send(GameCaptureFixtureEvent::Exited).unwrap(),
            Loss::TargetExit => driver.mismatch_once.store(true, SeqCst),
            Loss::FirstFrameTimeout | Loss::Silence => {}
        }
        expect_state(&engine, 1, State::WgcStarting, Some(switch));
        match loss {
            Loss::FirstFrameTimeout => assert!(starting_at.elapsed() >= Duration::from_millis(800)),
            Loss::Silence => assert!(frame_sent_at.elapsed() >= Duration::from_millis(750)),
            Loss::Crash | Loss::HelperExit | Loss::TargetExit => {}
        }
        let fallback = driver.wgc.sender(0, SPEC);
        assert_ne!(sample(&engine)[0], HOOK_PIXEL);
        push(&fallback, WGC_PIXEL);
        expect_state(&engine, 1, State::WgcFallback, Some(switch));
        assert_eq!(sample(&engine)[0], WGC_PIXEL);
        if positive_loss {
            driver.gone.store(true, SeqCst);
        }
        // A target loss can close the fallback before its queued failure is observed.
        let failure = if wgc_exits {
            GameCaptureFixtureEvent::Exited
        } else {
            GameCaptureFixtureEvent::Failed
        };
        let delivered = fallback.send(failure);
        if !positive_loss {
            delivered.unwrap();
        }
        expect_state(&engine, 1, State::Unavailable, Some(final_reason));
        assert_ne!(sample(&engine)[0], WGC_PIXEL);
        assert_eq!(driver.hook.opens.load(SeqCst), 1);
        assert_eq!(driver.wgc.opens.load(SeqCst), 1);
    }

    for frame_arrives in [false, true] {
        let evidence = GameCaptureEvidence {
            helper_ev: false,
            ..eligible()
        };
        let (engine, driver) = rig(true, evidence);
        let starting_at = Instant::now();
        start(&engine, &request("first", "fallback-stall", SPEC), 1);
        expect_state(&engine, 1, State::WgcStarting, Some(Reason::UnsignedHook));
        let fallback = driver.wgc.sender(0, SPEC);
        if frame_arrives {
            push(&fallback, WGC_PIXEL);
            expect_state(&engine, 1, State::WgcFallback, Some(Reason::UnsignedHook));
            thread::sleep(Duration::from_millis(3200));
            assert_eq!(
                engine.get_game_capture_status(),
                status(1, State::WgcFallback, Some(Reason::UnsignedHook)),
                "a static WGC window should stay in fallback"
            );
            assert_eq!(sample(&engine)[0], WGC_PIXEL);
            fallback.send(GameCaptureFixtureEvent::Failed).unwrap();
        }
        expect_state(&engine, 1, State::Unavailable, Some(Reason::WgcUnavailable));
        if !frame_arrives {
            assert!(starting_at.elapsed() >= Duration::from_secs(2));
        }
        assert_ne!(sample(&engine)[0], WGC_PIXEL);
        assert_eq!(driver.hook.opens.load(SeqCst), 0);
        assert_eq!(driver.wgc.opens.load(SeqCst), 1);
    }
}

#[test]
fn managed_window_frames_render_and_stop_is_generation_safe() {
    let (engine, driver) = rig(true, eligible());
    let mut mask = Layer::new(
        "mask",
        "Mask",
        LayerKind::ColorCard {
            color: "#008000".into(),
        },
    )
    .with_transform(Transform {
        x: 16.0,
        y: 9.0,
        width: 32.0,
        height: 18.0,
        z_index: 0,
        ..Transform::default()
    });
    mask.group_id = Some(PRIVACY_GROUP.into());
    engine.add_layer("first", mask).unwrap();

    let initial = request("first", "initial", SPEC);
    start(&engine, &initial, 1);
    let old_feed = driver.hook.sender(0, SPEC);
    assert_ne!(sample(&engine)[0], HOOK_PIXEL);
    assert_eq!(
        engine.stop_game_capture().unwrap(),
        status(1, State::Idle, None)
    );
    assert!(engine.get_project().slides[0]
        .layers
        .iter()
        .any(|layer| layer.id == "initial"));
    assert_eq!(engine.start_game_capture(initial).unwrap_err(), INVALID);

    let active = request("first", "active", OTHER_SPEC);
    start(&engine, &active, 2);
    let hook = driver.hook.sender(1, OTHER_SPEC);
    let mut late = Frame::new(64, 36);
    for rgba in late.data.chunks_exact_mut(4) {
        rgba.copy_from_slice(&HOOK_PIXEL);
    }
    let _ = old_feed.send(GameCaptureFixtureEvent::Frame(late));
    assert_eq!(
        engine.get_game_capture_status(),
        status(2, State::Starting, None)
    );
    assert_ne!(sample(&engine)[0], HOOK_PIXEL);
    push(&hook, HOOK_PIXEL);
    expect_state(&engine, 2, State::HookActive, None);
    assert_eq!(sample(&engine), [HOOK_PIXEL, [0, 128, 0, 255]]);
    assert_eq!(
        engine.start_game_capture(active.clone()).unwrap(),
        status(2, State::HookActive, None)
    );
    assert_eq!(engine.get_project().slides[0].layers.len(), 3);

    for distinct in [
        request("first", "different", OTHER_SPEC),
        request("second", "active", OTHER_SPEC),
        request("first", "active", SPEC),
    ] {
        assert_eq!(engine.start_game_capture(distinct).unwrap_err(), BUSY);
    }
    let current = engine.select_slide("second").unwrap();
    assert_eq!(current.id, "second");
    assert_eq!(
        engine.get_game_capture_status(),
        status(2, State::HookActive, None)
    );
    engine.select_slide("first").unwrap();

    hook.send(GameCaptureFixtureEvent::Failed).unwrap();
    expect_state(
        &engine,
        2,
        State::WgcStarting,
        Some(Reason::HookUnavailable),
    );
    assert_eq!(
        engine
            .start_game_capture(request("second", "active", OTHER_SPEC))
            .unwrap_err(),
        BUSY
    );
    assert_eq!(
        engine
            .start_game_capture(request("first", "active", SPEC))
            .unwrap_err(),
        BUSY
    );
    let fallback = driver.wgc.sender(0, OTHER_SPEC);
    push(&fallback, WGC_PIXEL);
    expect_state(
        &engine,
        2,
        State::WgcFallback,
        Some(Reason::HookUnavailable),
    );
    assert_eq!(
        engine.start_game_capture(active.clone()).unwrap(),
        status(2, State::WgcFallback, Some(Reason::HookUnavailable))
    );
    assert_eq!(sample(&engine), [WGC_PIXEL, [0, 128, 0, 255]]);
    fallback.send(GameCaptureFixtureEvent::Failed).unwrap();
    expect_state(&engine, 2, State::Unavailable, Some(Reason::WgcUnavailable));

    assert_eq!(
        engine
            .start_game_capture(request("first", "active", SPEC))
            .unwrap_err(),
        INVALID
    );
    start(&engine, &active, 3);
    assert_eq!(engine.get_project().slides[0].layers.len(), 3);
    driver
        .hook
        .sender(2, OTHER_SPEC)
        .send(GameCaptureFixtureEvent::Failed)
        .unwrap();
    expect_state(
        &engine,
        3,
        State::WgcStarting,
        Some(Reason::HookUnavailable),
    );
    driver
        .wgc
        .sender(1, OTHER_SPEC)
        .send(GameCaptureFixtureEvent::Failed)
        .unwrap();
    expect_state(&engine, 3, State::Unavailable, Some(Reason::WgcUnavailable));
    start(&engine, &request("second", "active", SPEC), 4);
    assert_eq!(engine.get_project().slides[1].layers.len(), 1);
}

fn assert_ipc_registration() {
    // The Tauri command module is private. Check registration and the public command signatures
    // through the same source-level contract used by the repository's IPC harness.
    let lib = include_str!("../src/lib.rs");
    let handlers = lib
        .split("generate_handler![")
        .nth(1)
        .unwrap()
        .split(']')
        .next()
        .unwrap();
    let source = include_str!("../src/commands.rs");
    for (name, result) in [
        ("get_game_capture_capability", "GameCaptureCapability"),
        ("get_game_capture_status", "GameCaptureStatus"),
        ("start_game_capture", "GameCaptureStatus"),
        ("stop_game_capture", "GameCaptureStatus"),
    ] {
        let command = format!("commands::{name}");
        assert!(handlers
            .split(',')
            .any(|entry| entry.trim() == command));
        let (_, signature) = source.split_once(&format!("pub async fn {name}(")).unwrap();
        let (args, body) = signature.split_once(')').unwrap();
        let args: Vec<_> = args
            .split(',')
            .map(str::trim)
            .filter(|arg| !arg.is_empty())
            .collect();
        assert_eq!(args[0].split_once(':').unwrap().1.trim(), "Studio<'_>");
        if name == "start_game_capture" {
            assert_eq!(args.len(), 2);
            let (parameter, ty) = args[1].split_once(':').unwrap();
            assert_eq!(parameter.trim(), "request");
            assert!(matches!(ty.trim(), "serde_json::Value" | "Value"));
        } else {
            assert_eq!(args.len(), 1);
        }
        assert!(body
            .trim_start()
            .starts_with(&format!("-> StudioResult<{result}>")));
    }
}

#[test]
fn game_capture_ipc_and_bundle_keep_private_data_out() {
    assert_ipc_registration();
    let evidence = GameCaptureEvidence {
        target_executable: Some(PRIVATE_PATH.into()),
        running_executables: vec![PRIVATE_COMMAND.into()],
        ..eligible()
    };
    let (engine, driver) = rig(true, evidence);
    let req = request("first", "legacy-window", SPEC);
    let mut wire = json!({"slideId":"first","layer":req.layer});
    let decoded: GameCaptureStartRequest = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(decoded, req);
    for mode in [
        json!("Auto"),
        json!("hook"),
        Value::Null,
        json!(PRIVATE_COMMAND),
    ] {
        wire["mode"] = mode;
        assert!(serde_json::from_value::<GameCaptureStartRequest>(wire.clone()).is_err());
    }
    wire["mode"] = json!("auto");
    assert_eq!(serde_json::to_value(&req).unwrap(), wire);
    wire["unexpected"] = json!(PRIVATE_PATH);
    assert!(serde_json::from_value::<GameCaptureStartRequest>(wire).is_err());
    for bad in [
        request("first", "bad", "wgc:window:0x01"),
        request("first", "bad", "wgc:window:0x1A"),
        request("first", "bad", "wgc:display:primary"),
        request("first", "bad", PRIVATE_COMMAND),
        request(PRIVATE_PATH, "missing-slide", SPEC),
        GameCaptureStartRequest {
            layer: Layer::new(
                "bad",
                "Wrong kind",
                LayerKind::Screen {
                    source_id: SPEC.into(),
                },
            ),
            ..req.clone()
        },
    ] {
        assert_eq!(engine.start_game_capture(bad).unwrap_err(), INVALID);
    }
    assert!(engine.get_project().slides[0].layers.is_empty());
    assert_eq!(
        engine.get_game_capture_status(),
        status(0, State::Idle, None)
    );
    assert_eq!(driver.hook.opens.load(SeqCst), 0);
    assert_eq!(driver.wgc.opens.load(SeqCst), 0);

    for (index, edit) in ["epoch", "delete", "source", "replace"]
        .into_iter()
        .enumerate()
    {
        let generation = u32::try_from(index).unwrap() + 1;
        let id = format!("legacy-window-{index}");
        start(&engine, &request("first", &id, SPEC), generation);
        let hook = driver.hook.sender(index, SPEC);
        push(&hook, HOOK_PIXEL);
        expect_state(&engine, generation, State::HookActive, None);
        assert_eq!(sample(&engine)[0], HOOK_PIXEL);

        let bundle = engine.export_diagnostic_bundle().unwrap();
        let status_json = serde_json::to_string(&engine.get_game_capture_status()).unwrap();
        for private in [
            PRIVATE_TITLE,
            SPEC,
            "R3S7PrivateAccount",
            "PrivateGame.exe",
            "r3s7private",
            "--private-arg",
            &id,
        ] {
            assert!(
                !bundle.contains(private),
                "diagnostic bundle leaked {private}"
            );
            assert!(!status_json.contains(private), "status leaked {private}");
        }

        match edit {
            "epoch" => {
                let saved = engine.export_project_json().unwrap();
                let project = Project::from_json(&saved).unwrap();
                assert_eq!(
                    project.slides[0].layers.last().unwrap().kind,
                    window(&id, SPEC).kind
                );
                assert!(saved.contains(PRIVATE_TITLE));
                for transient in [
                    "gameCapture",
                    "game_capture",
                    "hook_active",
                    "--private-arg",
                ] {
                    assert!(!saved.contains(transient));
                }
                let (fresh, fresh_driver) = rig(true, eligible());
                fresh.import_project_json(&saved).unwrap();
                assert_eq!(
                    fresh.get_game_capture_status(),
                    status(0, State::Idle, None)
                );
                assert_eq!(fresh_driver.hook.opens.load(SeqCst), 0);
                assert_eq!(fresh_driver.wgc.opens.load(SeqCst), 0);
                // Reimport the identical tuple and pixels to isolate the epoch change.
                engine.import_project_json(&saved).unwrap();
            }
            "delete" => engine.delete_layer("first", &id).unwrap(),
            "source" => {
                engine
                    .update_layer("first", window(&id, OTHER_SPEC))
                    .unwrap();
            }
            "replace" => {
                let mut replacement = engine.get_project();
                replacement.name = "Replaced project".into();
                engine
                    .import_project_json(&replacement.to_json().unwrap())
                    .unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(
            engine.get_game_capture_status(),
            status(generation, State::Idle, None)
        );
        let mut late = Frame::new(64, 36);
        for pixel in late.data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&HOOK_PIXEL);
        }
        let _ = hook.send(GameCaptureFixtureEvent::Frame(late));
        assert_ne!(sample(&engine)[0], HOOK_PIXEL);
        assert_eq!(
            engine.get_game_capture_status(),
            status(generation, State::Idle, None)
        );
        if edit != "delete" {
            engine.delete_layer("first", &id).unwrap();
        }
    }
    start(&engine, &request("first", "final", SPEC), 5);
    push(&driver.hook.sender(4, SPEC), WGC_PIXEL);
    expect_state(&engine, 5, State::HookActive, None);
    assert_eq!(sample(&engine)[0], WGC_PIXEL);
}
