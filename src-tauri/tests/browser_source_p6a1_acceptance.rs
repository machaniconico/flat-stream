#![forbid(unsafe_code)]

use flat_core::{BrowserAudioRouting, Layer, LayerKind, Project, Slide, Transform};
use flat_studio::engine::{
    browser_source::{
        parse_browser_command, BrowserDiagnosticCounts, BrowserRegistrationKind,
        BrowserSourceReason as Reason, BrowserSourceState as State, BrowserSourceStatus,
        BrowserSourceTestControl, BrowserTestEvent,
    },
    StudioEngine,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, OnceLock,
    },
    thread,
    time::Duration,
};

const A: &str = "scene-a";
const B: &str = "scene-b";
const C: &str = "scene-c";
const LAYER: &str = "p6a1-private-binding-id";
const HTTPS: &str = "https://p6a1-private-host.example/p6a1-private-path?p6a1-private-key=p6a1-private-value#p6a1-private-fragment";
const HTTP: &str = "http://p6a1-private-user:p6a1-private-password@example.org/";
const LOCALHOST: &str = "http://localhost:8080/overlay?q=one#start";
const CSS: &str = "body { --private: 'p6a1-private-css'; }";
const HTML: &str = "<p>p6a1-private-html</p>";
const CHILD_TEXT: &str = "p6a1-private-child-response";
const SIDE: u32 = 64;
const PERIOD_NS: u64 = 33_333_334;
const MAX_TICKET: u64 = 9_007_199_254_740_991;
const MAX_HTML: usize = 1_048_576;
const WAIT: Duration = Duration::from_secs(10);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = env::temp_dir().canonicalize().unwrap();
        loop {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("p6a1-private-root-{}-{serial}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => panic!("could not create temporary root: {err}"),
            }
        }
    }

    fn empty(&self) {
        assert_eq!(
            fs::read_dir(&self.0).unwrap().count(),
            0,
            "session files survived reap"
        );
    }

    fn sessions(&self) -> BTreeSet<PathBuf> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn host() -> &'static Path {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        if let Some(path) = env::var_os("FLAT_STREAM_S7_BROWSER_HOST") {
            let path = PathBuf::from(path);
            assert!(path.is_absolute() && path.is_file());
            return path;
        }
        let cargo = env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into());
        let mut build = Command::new(cargo);
        build
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
            .args([
                "build",
                "--offline",
                "--locked",
                "-p",
                "flat-capture",
                "--bin",
                "flat_browser_host",
                "--message-format=json-render-diagnostics",
            ]);
        if !cfg!(debug_assertions) {
            build.arg("--release");
        }
        let output = build
            .stderr(Stdio::inherit())
            .output()
            .expect("build synthetic host");
        assert!(output.status.success(), "synthetic host build failed");
        let output = String::from_utf8(output.stdout).unwrap();
        let path = output
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|artifact| {
                if artifact["reason"] == "compiler-artifact"
                    && artifact["target"]["name"] == "flat_browser_host"
                {
                    artifact["executable"].as_str().map(PathBuf::from)
                } else {
                    None
                }
            })
            .expect("compiler-artifact.executable for flat_browser_host");
        assert!(path.is_absolute() && path.is_file());
        path
    })
}

struct Rig {
    engine: StudioEngine,
    ctl: BrowserSourceTestControl,
    root: TempRoot,
}

impl Rig {
    fn new() -> Self {
        Self::with_host(host())
    }

    fn with_host(executable: &Path) -> Self {
        let root = TempRoot::new();
        let (engine, ctl) =
            StudioEngine::with_browser_host_for_test(executable.to_owned(), root.0.clone())
                .unwrap();
        Self { engine, ctl, root }
    }

    fn import(&self, slides: Vec<Slide>) {
        self.engine
            .import_project_json(&project(slides).to_json().unwrap())
            .unwrap();
        self.ctl.drain();
    }

    fn status(&self, slide: &str, state: &str, reason: Option<&str>) {
        assert_eq!(
            serde_json::to_value(self.engine.get_browser_source_status(slide, LAYER).unwrap())
                .unwrap(),
            json!({ "state": state, "reason": reason }),
            "status for {slide}"
        );
    }

    fn step(&self, slide: &str, now_ns: u64, seq: u64) {
        assert_eq!(self.ctl.step(slide, LAYER, now_ns).unwrap(), seq);
        self.ctl.drain();
    }

    fn replace(&self, selected: &str, slides: Vec<Slide>) {
        self.engine.replace_slides(slides, selected).unwrap();
        self.ctl.drain();
    }

    fn select(&self, id: &str) {
        self.engine.select_slide(id).unwrap();
        self.ctl.drain();
    }
}

fn browser(url: &str) -> Layer {
    Layer::new(
        LAYER,
        "p6a1-private-layer-name",
        LayerKind::Browser {
            url: url.into(),
            width: SIDE,
            height: SIDE,
            css: CSS.into(),
            fps: 30,
            shutdown_when_hidden: false,
            refresh_on_activate: false,
            audio_routing: BrowserAudioRouting::Disabled,
            local_html: false,
        },
    )
    .with_transform(Transform {
        width: SIDE as f32,
        height: SIDE as f32,
        ..Transform::default()
    })
}

fn local_html() -> Layer {
    let mut layer = browser(HTTP);
    if let LayerKind::Browser { local_html, .. } = &mut layer.kind {
        *local_html = true;
    }
    layer
}

fn slide(id: &str, layer: Layer) -> Slide {
    let mut s = Slide::new(id, id);
    s.layers.push(layer);
    s
}

fn plain(id: &str) -> Slide {
    Slide::new(id, id)
}

fn project(slides: Vec<Slide>) -> Project {
    let mut project = Project::new("Phase 6A-1 S7");
    project.canvas_width = SIDE;
    project.canvas_height = SIDE;
    project.output.width = SIDE;
    project.output.height = SIDE;
    project.slides = slides;
    project
}

fn err<T>(result: Result<T, impl std::fmt::Display>, code: &str) -> String {
    let actual = result
        .err()
        .unwrap_or_else(|| panic!("expected {code}"))
        .to_string();
    assert_eq!(actual, code);
    actual
}

fn spawned(events: &[BrowserTestEvent]) -> Vec<(&str, &str, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            BrowserTestEvent::Spawned {
                slide_id,
                layer_id,
                generation,
            } => Some((slide_id.as_str(), layer_id.as_str(), *generation)),
            _ => None,
        })
        .collect()
}

fn generation(events: &[BrowserTestEvent], slide: &str) -> u64 {
    let actual = spawned(events);
    assert_eq!(actual.len(), 1, "expected one child for {slide}");
    assert_eq!((actual[0].0, actual[0].1), (slide, LAYER));
    let gen = actual[0].2;
    assert!((1..=MAX_TICKET).contains(&gen));
    gen
}

fn assert_reaped(events: &[BrowserTestEvent], gen: u64) {
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event, BrowserTestEvent::Reaped { generation } if *generation == gen
            ))
            .count(),
        1,
        "reap count for generation {gen}"
    );
}

fn assert_replaced(events: &[BrowserTestEvent], slide: &str, old: u64) -> u64 {
    let new = generation(events, slide);
    assert_ne!(new, old);
    assert_reaped(events, old);
    let reaped = events
        .iter()
        .position(|event| {
            matches!(
                event, BrowserTestEvent::Reaped { generation } if *generation == old
            )
        })
        .unwrap();
    let launched = events
        .iter()
        .position(|event| {
            matches!(
                event, BrowserTestEvent::Spawned { generation, .. } if *generation == new
            )
        })
        .unwrap();
    assert!(reaped < launched);
    new
}

fn assert_backoff(events: &[BrowserTestEvent], slide: &str, ms: u64) {
    let actual: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            BrowserTestEvent::BackoffScheduled {
                slide_id,
                layer_id,
                delay_ms,
            } => Some((slide_id.as_str(), layer_id.as_str(), *delay_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(actual, [(slide, LAYER, ms)]);
}

fn raw(engine: &StudioEngine, program: bool) -> Vec<u8> {
    let packet = engine.render_monitor_raw(false, program).unwrap();
    assert_eq!(&packet[..4], b"FSPR");
    let header = usize::from(u16::from_le_bytes(packet[6..8].try_into().unwrap()));
    assert_eq!(packet.len() - header, (SIDE * SIDE * 4) as usize);
    packet[header..].to_vec()
}

fn rgba(generation: u64, seq: u64, x: u64, y: u64) -> [u8; 4] {
    [
        ((x + seq) % 256) as u8,
        ((y + generation) % 256) as u8,
        ((x + y + 17) % 256) as u8,
        255,
    ]
}

fn assert_frame(engine: &StudioEngine, program: bool, generation: u64, seq: u64) {
    let pixels = raw(engine, program);
    for (x, y) in [(0, 0), (11, 37), (32, 32), (63, 63)] {
        let offset = (4 * (y * u64::from(SIDE) + x)) as usize;
        assert_eq!(
            &pixels[offset..offset + 4],
            &rgba(generation, seq, x, y),
            "pixel ({x}, {y}), program={program}, generation={generation}, seq={seq}"
        );
    }
}

fn ticket(rig: &Rig, slide: &str, kind: BrowserRegistrationKind) -> u64 {
    let ticket = rig
        .engine
        .begin_browser_source_registration(slide, LAYER, kind)
        .unwrap();
    assert!((1..=MAX_TICKET).contains(&ticket));
    ticket
}

#[test]
fn browser_status_gates_start_until_registered_and_first_frame() {
    let rig = Rig::new();
    for (layer, state, reason, code) in [
        (browser(""), "unconfigured", "empty_url", "unconfigured"),
        (
            browser("http://example.org/"),
            "blocked",
            "url_denied",
            "blocked",
        ),
        (
            browser(LOCALHOST),
            "blocked",
            "localhost_approval_required",
            "blocked",
        ),
        (
            local_html(),
            "unconfigured",
            "local_html_required",
            "unconfigured",
        ),
    ] {
        rig.import(vec![slide(A, layer)]);
        rig.status(A, state, Some(reason));
        err(rig.engine.refresh_browser_source(A, LAYER), code);
        rig.ctl.advance_ms(10_000);
        assert!(rig.ctl.take_events().is_empty());
        rig.root.empty();
    }
    let missing_root = TempRoot::new();
    let missing = Rig::with_host(&missing_root.0.join("missing-host"));
    missing.import(vec![slide(A, browser(HTTPS))]);
    missing.status(A, "unavailable", Some("host_unavailable"));
    err(
        missing.engine.refresh_browser_source(A, LAYER),
        "unavailable",
    );
    missing.ctl.advance_ms(10_000);
    assert!(missing.ctl.take_events().is_empty());
    missing.root.empty();

    rig.import(vec![slide(A, browser(LOCALHOST)), slide(B, local_html())]);
    let local = ticket(&rig, A, BrowserRegistrationKind::Localhost);
    let document = ticket(&rig, B, BrowserRegistrationKind::LocalHtml);
    assert!(rig.ctl.take_events().is_empty());
    rig.engine
        .register_browser_local_html(B, LAYER, document, HTML)
        .unwrap();
    rig.ctl.drain();
    rig.status(B, "stopped", Some("inactive"));
    err(rig.engine.refresh_browser_source(B, LAYER), "inactive");
    assert!(rig.ctl.take_events().is_empty());

    rig.engine
        .approve_browser_localhost(A, LAYER, local)
        .unwrap();
    rig.ctl.drain();
    let localhost_gen = generation(&rig.ctl.take_events(), A);
    rig.status(A, "starting", None);
    let card = raw(&rig.engine, false);
    rig.step(A, 0, 1);
    rig.status(A, "ready", None);
    assert_frame(&rig.engine, false, localhost_gen, 1);

    rig.select(B);
    let html_gen = generation(&rig.ctl.take_events(), B);
    rig.status(B, "starting", None);
    assert_eq!(raw(&rig.engine, false), card);
    rig.step(B, 0, 1);
    rig.status(B, "ready", None);
    assert_frame(&rig.engine, false, html_gen, 1);
    assert!(
        matches!(&Project::from_json(&rig.engine.export_project_json().unwrap()).unwrap().slides[1].layers[0].kind, LayerKind::Browser { url, .. } if url == HTTP)
    );
}

#[test]
fn browser_rgba_reaches_preview_program_and_isolated_binding_keys() {
    let rig = Rig::new();
    rig.import(vec![slide(A, browser(HTTPS)), slide(B, browser(HTTPS))]);
    let ga = generation(&rig.ctl.take_events(), A);
    let card = raw(&rig.engine, false);
    rig.step(A, 0, 1);
    rig.engine.set_studio_mode(true);
    rig.select(B);
    let gb = generation(&rig.ctl.take_events(), B);
    assert_ne!(ga, gb);
    assert_eq!(
        raw(&rig.engine, false),
        card,
        "B must have its own first frame"
    );
    assert_frame(&rig.engine, true, ga, 1);

    rig.step(B, 0, 1);
    rig.step(B, PERIOD_NS, 2);
    assert_frame(&rig.engine, false, gb, 2);
    assert_frame(&rig.engine, true, ga, 1);
    rig.engine.transition_to_program(Some(400), None);
    rig.ctl.advance_ms(200);
    let mixed = raw(&rig.engine, true);
    assert_ne!(mixed, raw(&rig.engine, false));
    rig.step(A, PERIOD_NS, 2);
    assert_ne!(
        raw(&rig.engine, true),
        mixed,
        "outgoing A contributes during TAKE"
    );
    let mixed = raw(&rig.engine, true);
    rig.step(B, 2 * PERIOD_NS, 3);
    assert_ne!(
        raw(&rig.engine, true),
        mixed,
        "incoming B contributes during TAKE"
    );
    rig.ctl.advance_ms(200);
    assert_frame(&rig.engine, false, gb, 3);
    assert_frame(&rig.engine, true, gb, 3);
    assert!(rig.ctl.take_events().is_empty());
}

#[test]
fn browser_refresh_resize_and_project_mutations_discard_old_generations() {
    let rig = Rig::new();
    let original = browser(HTTPS);
    rig.import(vec![slide(A, original.clone())]);
    let mut current = generation(&rig.ctl.take_events(), A);
    let card = raw(&rig.engine, false);
    rig.step(A, 0, 1);
    assert_frame(&rig.engine, false, current, 1);

    let mut larger = original.clone();
    if let LayerKind::Browser { width, .. } = &mut larger.kind {
        *width = 128;
    }
    rig.ctl.hold_next_frame(A, LAYER).unwrap();
    rig.step(A, PERIOD_NS, 2);
    assert_frame(&rig.engine, false, current, 1);
    rig.engine
        .replace_slides(vec![slide(A, larger.clone())], A)
        .unwrap();
    let resized_card = raw(&rig.engine, false);
    assert_ne!(resized_card, card);
    rig.ctl.drain();
    current = assert_replaced(&rig.ctl.take_events(), A, current);
    rig.ctl.release_frame().unwrap();
    rig.ctl.drain();
    rig.status(A, "starting", None);
    assert_eq!(raw(&rig.engine, false), resized_card);
    rig.step(A, 0, 1);
    let ready = raw(&rig.engine, false);
    assert_ne!(ready, resized_card);
    let center = (4 * (32 * SIDE + 32)) as usize;
    assert_eq!(ready[center + 1], rgba(current, 1, 0, 32)[1]);

    rig.ctl.hold_next_reply(A, LAYER).unwrap();
    rig.ctl.advance_ms(1_000);
    rig.ctl.drain();
    rig.engine.refresh_browser_source(A, LAYER).unwrap();
    assert_eq!(raw(&rig.engine, false), resized_card);
    rig.ctl.drain();
    current = assert_replaced(&rig.ctl.take_events(), A, current);
    rig.step(A, 0, 1);
    let new_frame = raw(&rig.engine, false);
    rig.ctl.release_reply().unwrap();
    rig.ctl.drain();
    rig.status(A, "ready", None);
    assert_eq!(raw(&rig.engine, false), new_frame);
    assert_ne!(new_frame, ready);

    rig.ctl.hold_next_frame(A, LAYER).unwrap();
    rig.step(A, PERIOD_NS, 2);
    let saved = rig.engine.export_project_json().unwrap();
    assert!(rig.engine.import_project_json("{").is_err());
    rig.status(A, "ready", None);
    assert_eq!(raw(&rig.engine, false), new_frame);
    rig.engine.import_project_json(&saved).unwrap();
    assert_eq!(raw(&rig.engine, false), resized_card);
    rig.ctl.drain();
    current = assert_replaced(&rig.ctl.take_events(), A, current);
    rig.ctl.release_frame().unwrap();
    rig.ctl.drain();
    rig.status(A, "starting", None);
    assert_eq!(raw(&rig.engine, false), resized_card);
    rig.step(A, 0, 1);
    assert_ne!(raw(&rig.engine, false), new_frame);

    let mut window = larger.clone();
    window.kind = LayerKind::Window {
        source_id: "no-window".into(),
        title: "Window".into(),
    };
    rig.replace(A, vec![slide(A, window)]);
    err(rig.engine.get_browser_source_status(A, LAYER), "not_found");
    let events = rig.ctl.take_events();
    assert_reaped(&events, current);
    assert!(spawned(&events).is_empty());
    rig.replace(A, vec![slide(A, original.clone())]);
    let previous = current;
    current = generation(&rig.ctl.take_events(), A);
    assert_ne!(current, previous);
    assert_eq!(raw(&rig.engine, false), card);
    rig.step(A, 0, 1);
    assert_frame(&rig.engine, false, current, 1);

    rig.replace(A, vec![plain(A)]);
    err(rig.engine.get_browser_source_status(A, LAYER), "not_found");
    assert_reaped(&rig.ctl.take_events(), current);
    rig.replace(A, vec![slide(A, original)]);
    let new = generation(&rig.ctl.take_events(), A);
    assert_ne!(new, current);
    assert_eq!(raw(&rig.engine, false), card);
    rig.step(A, 0, 1);
    assert_frame(&rig.engine, false, new, 1);
}

#[test]
fn browser_visibility_and_take_have_single_activation_edge() {
    let rig = Rig::new();
    let mut layer = browser(HTTPS);
    if let LayerKind::Browser {
        shutdown_when_hidden,
        refresh_on_activate,
        ..
    } = &mut layer.kind
    {
        *shutdown_when_hidden = true;
        *refresh_on_activate = true;
    }
    rig.import(vec![slide(A, layer.clone()), plain(B), plain(C)]);
    let ga = generation(&rig.ctl.take_events(), A);
    let card = raw(&rig.engine, false);
    rig.step(A, 0, 1);
    let mut hidden = layer.clone();
    hidden.transform.visible = false;
    rig.replace(A, vec![slide(A, hidden), plain(B), plain(C)]);
    rig.status(A, "stopped", Some("hidden"));
    let events = rig.ctl.take_events();
    assert_reaped(&events, ga);
    assert!(spawned(&events).is_empty());
    rig.root.empty();
    assert_ne!(
        raw(&rig.engine, false),
        card,
        "invisible layer is not drawn"
    );

    rig.replace(A, vec![slide(A, layer.clone()), plain(B), plain(C)]);
    let ga2 = generation(&rig.ctl.take_events(), A);
    assert_ne!(ga, ga2);
    assert_eq!(raw(&rig.engine, false), card);
    rig.step(A, 0, 1);

    if let LayerKind::Browser {
        shutdown_when_hidden,
        refresh_on_activate,
        ..
    } = &mut layer.kind
    {
        *shutdown_when_hidden = false;
        *refresh_on_activate = false;
    }
    rig.replace(A, vec![slide(A, layer.clone()), plain(B), plain(C)]);
    rig.select(B);
    rig.status(A, "ready", None);
    assert!(rig.ctl.take_events().is_empty());
    rig.select(A);
    assert_frame(&rig.engine, false, ga2, 1);
    assert!(rig.ctl.take_events().is_empty());

    if let LayerKind::Browser {
        refresh_on_activate,
        ..
    } = &mut layer.kind
    {
        *refresh_on_activate = true;
    }
    rig.replace(A, vec![slide(A, layer.clone()), plain(B), plain(C)]);
    rig.select(B);
    assert!(rig.ctl.take_events().is_empty());
    rig.select(A);
    let ga3 = assert_replaced(&rig.ctl.take_events(), A, ga2);
    assert_eq!(raw(&rig.engine, false), card);
    rig.step(A, 0, 1);

    if let LayerKind::Browser {
        shutdown_when_hidden,
        ..
    } = &mut layer.kind
    {
        *shutdown_when_hidden = true;
    }
    rig.import(vec![slide(A, layer), plain(B), plain(C)]);
    let ga4 = assert_replaced(&rig.ctl.take_events(), A, ga3);
    rig.step(A, 0, 1);
    rig.engine.set_studio_mode(true);
    rig.select(B);
    assert_frame(&rig.engine, true, ga4, 1);
    rig.select(A);
    assert_frame(&rig.engine, false, ga4, 1);
    rig.engine.transition_to_program(Some(400), None);
    rig.ctl.advance_ms(400);
    assert!(
        rig.ctl.take_events().is_empty(),
        "Preview/Program union never became inactive"
    );

    rig.select(C);
    rig.engine.transition_to_program(Some(400), None);
    rig.ctl.advance_ms(399);
    rig.status(A, "ready", None);
    assert!(rig.ctl.take_events().is_empty());
    rig.ctl.advance_ms(1);
    assert_reaped(&rig.ctl.take_events(), ga4);
    rig.status(A, "stopped", Some("hidden"));
    rig.root.empty();
}

#[test]
fn browser_crash_restarts_after_backoff_and_uses_only_new_ring() {
    let rig = Rig::new();
    rig.import(vec![slide(A, browser(HTTPS))]);
    let first = generation(&rig.ctl.take_events(), A);
    let card = raw(&rig.engine, false);
    rig.step(A, 0, 1);
    let old_dirs = rig.root.sessions();
    assert_eq!(old_dirs.len(), 1);
    assert_frame(&rig.engine, false, first, 1);

    rig.ctl.crash(A, LAYER).unwrap();
    rig.ctl.drain();
    rig.status(A, "restarting", Some("crashed"));
    assert_eq!(raw(&rig.engine, false), card);
    let events = rig.ctl.take_events();
    assert_reaped(&events, first);
    assert_backoff(&events, A, 250);
    assert!(spawned(&events).is_empty());
    rig.root.empty();

    rig.ctl.advance_ms(249);
    assert!(rig.ctl.take_events().is_empty());
    rig.status(A, "restarting", Some("crashed"));
    rig.ctl.advance_ms(1);
    let second = generation(&rig.ctl.take_events(), A);
    assert_ne!(second, first);
    rig.status(A, "restarting", Some("crashed"));
    assert_eq!(raw(&rig.engine, false), card);
    assert_eq!(rig.root.sessions().len(), 1);
    assert!(old_dirs.is_disjoint(&rig.root.sessions()));
    rig.step(A, 0, 1);
    rig.status(A, "ready", None);
    assert_frame(&rig.engine, false, second, 1);
}

#[test]
fn browser_timeout_and_retry_exhaustion_are_clock_driven() {
    let rig = Rig::new();
    rig.import(vec![slide(A, browser(HTTPS)), slide(B, browser(HTTPS))]);
    let mut ga = generation(&rig.ctl.take_events(), A);
    rig.step(A, 0, 1);
    rig.engine.set_studio_mode(true);
    rig.select(B);
    let gb = generation(&rig.ctl.take_events(), B);
    rig.step(B, 0, 1);

    rig.ctl.hold_next_reply(A, LAYER).unwrap();
    rig.ctl.advance_ms(999);
    assert!(rig.ctl.take_events().is_empty());
    rig.ctl.advance_ms(1);
    rig.ctl.drain();
    rig.ctl.advance_ms(499);
    rig.status(A, "ready", None);
    assert_frame(&rig.engine, true, ga, 1);
    assert!(rig.ctl.take_events().is_empty());
    rig.ctl.advance_ms(1);
    rig.status(A, "restarting", Some("timeout"));
    rig.ctl.release_reply().unwrap();
    rig.ctl.drain();
    rig.status(A, "restarting", Some("timeout"));
    let mut events = rig.ctl.take_events();

    let mut seen = BTreeSet::from([ga, gb]);
    for (index, delay) in [250, 500, 1_000].into_iter().enumerate() {
        assert_reaped(&events, ga);
        assert_backoff(&events, A, delay);
        assert!(spawned(&events).is_empty());
        rig.ctl.advance_ms(delay - 1);
        assert!(rig.ctl.take_events().is_empty());
        rig.ctl.advance_ms(1);
        ga = generation(&rig.ctl.take_events(), A);
        assert!(seen.insert(ga));
        rig.status(
            A,
            "restarting",
            Some(if index == 0 { "timeout" } else { "crashed" }),
        );
        rig.step(A, 0, 1);
        rig.status(A, "ready", None);
        if index == 0 {
            rig.ctl.advance_ms(29_999);
            rig.status(A, "ready", None);
        }
        rig.step(B, (index as u64 + 1) * PERIOD_NS, index as u64 + 2);
        assert_frame(&rig.engine, false, gb, index as u64 + 2);
        rig.ctl.crash(A, LAYER).unwrap();
        rig.ctl.drain();
        events = rig.ctl.take_events();
    }
    rig.status(A, "failed", Some("retry_exhausted"));
    assert_reaped(&events, ga);
    assert!(events
        .iter()
        .all(|event| matches!(event, BrowserTestEvent::Reaped { .. })));
    rig.ctl.advance_ms(1_000);
    assert!(rig.ctl.take_events().is_empty());
    assert_frame(&rig.engine, false, gb, 4);

    rig.engine.refresh_browser_source(A, LAYER).unwrap();
    rig.ctl.drain();
    let refreshed = generation(&rig.ctl.take_events(), A);
    assert!(seen.insert(refreshed));
    rig.status(A, "starting", None);
    rig.step(A, 0, 1);
    rig.ctl.advance_ms(30_000);
    rig.status(A, "ready", None);
    rig.ctl.crash(A, LAYER).unwrap();
    rig.ctl.drain();
    let events = rig.ctl.take_events();
    assert_reaped(&events, refreshed);
    assert_backoff(&events, A, 250);
    rig.status(A, "restarting", Some("crashed"));
    assert_frame(&rig.engine, false, gb, 4);
}

#[test]
fn browser_registration_is_single_use_scoped_and_never_persisted() {
    let rig = Rig::new();
    let localhost = browser(LOCALHOST);
    let html = local_html();
    let slides = || {
        vec![
            slide(A, localhost.clone()),
            slide(B, localhost.clone()),
            slide(C, html.clone()),
        ]
    };
    rig.import(slides());
    let before = rig.engine.export_project_json().unwrap();
    err(
        rig.engine
            .begin_browser_source_registration(A, LAYER, BrowserRegistrationKind::LocalHtml),
        "invalid_mode",
    );
    let first = ticket(&rig, A, BrowserRegistrationKind::Localhost);
    err(
        rig.engine.approve_browser_localhost(B, LAYER, first),
        "stale_registration",
    );
    err(
        rig.engine
            .register_browser_local_html(A, LAYER, first, HTML),
        "stale_registration",
    );
    let valid = ticket(&rig, A, BrowserRegistrationKind::Localhost);
    assert!(valid > first);
    err(
        rig.engine.approve_browser_localhost(A, LAYER, first),
        "stale_registration",
    );
    rig.ctl.advance_ms(119_999);
    rig.engine
        .approve_browser_localhost(A, LAYER, valid)
        .unwrap();
    err(
        rig.engine.approve_browser_localhost(A, LAYER, valid),
        "stale_registration",
    );
    rig.ctl.drain();
    let ga = generation(&rig.ctl.take_events(), A);
    let again = ticket(&rig, A, BrowserRegistrationKind::Localhost);
    rig.engine
        .approve_browser_localhost(A, LAYER, again)
        .unwrap();
    rig.ctl.drain();
    assert!(
        rig.ctl.take_events().is_empty(),
        "same URL approval is idempotent"
    );

    let expired = ticket(&rig, B, BrowserRegistrationKind::Localhost);
    rig.ctl.advance_ms(120_000);
    err(
        rig.engine.approve_browser_localhost(B, LAYER, expired),
        "stale_registration",
    );
    rig.status(B, "blocked", Some("localhost_approval_required"));

    let oversized = "a".repeat(MAX_HTML + 1);
    for bad in ["", "\0", oversized.as_str()] {
        let t = ticket(&rig, C, BrowserRegistrationKind::LocalHtml);
        err(
            rig.engine.register_browser_local_html(C, LAYER, t, bad),
            "invalid_html",
        );
        err(
            rig.engine.register_browser_local_html(C, LAYER, t, HTML),
            "stale_registration",
        );
    }
    let exact = "a".repeat(MAX_HTML);
    let t = ticket(&rig, C, BrowserRegistrationKind::LocalHtml);
    rig.engine
        .register_browser_local_html(C, LAYER, t, &exact)
        .unwrap();
    err(
        rig.engine.register_browser_local_html(C, LAYER, t, HTML),
        "stale_registration",
    );
    rig.ctl.drain();
    rig.status(C, "stopped", Some("inactive"));
    assert!(rig.ctl.take_events().is_empty());
    assert_eq!(rig.engine.export_project_json().unwrap(), before);

    let mut resized = slides();
    if let LayerKind::Browser { width, .. } = &mut resized[0].layers[0].kind {
        *width = 128;
    }
    if let LayerKind::Browser { fps, .. } = &mut resized[2].layers[0].kind {
        *fps = 60;
    }
    rig.replace(A, resized.clone());
    assert_replaced(&rig.ctl.take_events(), A, ga);
    rig.status(A, "starting", None);
    rig.select(C);
    let gc = generation(&rig.ctl.take_events(), C);
    rig.step(C, 0, 1);
    assert_frame(&rig.engine, false, gc, 1);

    let new_html = ticket(&rig, C, BrowserRegistrationKind::LocalHtml);
    rig.engine
        .register_browser_local_html(C, LAYER, new_html, "x")
        .unwrap();
    rig.ctl.drain();
    let gc2 = assert_replaced(&rig.ctl.take_events(), C, gc);
    rig.step(C, 0, 1);
    if let LayerKind::Browser { url, .. } = &mut resized[2].layers[0].kind {
        *url = "https://example.net/changed-saved-url".into();
    }
    rig.replace(C, resized.clone());
    assert_frame(&rig.engine, false, gc2, 1);
    assert!(rig.ctl.take_events().is_empty());

    let stale_url = ticket(&rig, A, BrowserRegistrationKind::Localhost);
    if let LayerKind::Browser { url, .. } = &mut resized[0].layers[0].kind {
        *url = "http://localhost:8080/overlay?q=one#changed".into();
    }
    rig.replace(C, resized.clone());
    err(
        rig.engine.approve_browser_localhost(A, LAYER, stale_url),
        "stale_registration",
    );
    rig.status(A, "blocked", Some("localhost_approval_required"));

    let stale_mode = ticket(&rig, C, BrowserRegistrationKind::LocalHtml);
    resized[2] = slide(C, localhost.clone());
    rig.replace(C, resized.clone());
    err(
        rig.engine
            .register_browser_local_html(C, LAYER, stale_mode, HTML),
        "stale_registration",
    );
    rig.status(C, "blocked", Some("localhost_approval_required"));
    resized[2] = slide(C, html.clone());
    rig.replace(C, resized);
    rig.status(C, "unconfigured", Some("local_html_required"));

    let stale_delete = ticket(&rig, B, BrowserRegistrationKind::Localhost);
    rig.replace(A, vec![slide(A, localhost.clone()), plain(B), plain(C)]);
    rig.replace(A, slides());
    err(
        rig.engine.approve_browser_localhost(B, LAYER, stale_delete),
        "stale_registration",
    );
    let stale_project = ticket(&rig, B, BrowserRegistrationKind::Localhost);
    let snapshot = rig.engine.export_project_json().unwrap();
    rig.engine.import_project_json(&snapshot).unwrap();
    rig.ctl.drain();
    err(
        rig.engine
            .approve_browser_localhost(B, LAYER, stale_project),
        "stale_registration",
    );
    rig.status(A, "blocked", Some("localhost_approval_required"));
    assert_eq!(rig.engine.export_project_json().unwrap(), snapshot);
}

fn no_private_text(surface: &str, markers: &[&str]) {
    let surface = surface.to_ascii_lowercase();
    for marker in markers {
        let escaped = serde_json::to_string(marker).unwrap();
        let percent: String = marker.bytes().map(|b| format!("%{b:02x}")).collect();
        let unicode: String = marker
            .encode_utf16()
            .map(|n| format!("\\u{n:04x}"))
            .collect();
        for forbidden in [
            marker.to_string(),
            escaped[1..escaped.len() - 1].into(),
            percent,
            unicode,
        ] {
            assert!(
                !surface.contains(&forbidden.to_ascii_lowercase()),
                "private marker on public surface"
            );
        }
    }
}

fn diagnostics(rig: &Rig, legacy_keys: &BTreeSet<String>, counts: Option<Value>, secrets: &[&str]) {
    let raw = rig.engine.export_diagnostic_bundle().unwrap();
    no_private_text(&raw, secrets);
    let mut value: Value = serde_json::from_str(&raw).unwrap();
    let object = value.as_object_mut().unwrap();
    assert_eq!(object.remove("browser_sources"), counts);
    assert_eq!(
        object.keys().cloned().collect::<BTreeSet<_>>(),
        *legacy_keys
    );
}

fn response_fixture(root: &Path) -> PathBuf {
    // A real subprocess injects a private string through the normal supervisor pipe.
    // It only speaks hello/open and never creates a frame or opens a document.
    let source = root.join("fixture.rs");
    fs::write(&source, r##"
use std::io::{self, BufRead, Write};
fn main() -> io::Result<()> {
    let mut lines = io::stdin().lock().lines();
    let mut pipe = io::stdout().lock();
    for response in [
        r#"{"jsonrpc":"2.0","id":1,"result":{"version":1,"mode":"synthetic"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32005,"message":"p6a1-private-child-response"}}"#,
    ] {
        if lines.next().transpose()?.is_none() {
            return Ok(());
        }
        writeln!(pipe, "{}", response)?;
        pipe.flush()?;
    }
    for line in lines {
        line?;
    }
    Ok(())
}
"##).unwrap();
    let binary = root.join(format!("response-fixture{}", env::consts::EXE_SUFFIX));
    let status = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(["--edition", "2021"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .status()
        .expect("compile response fixture");
    assert!(status.success());
    binary
}

#[test]
fn browser_status_errors_and_diagnostics_have_only_allowlisted_data() {
    let rig = Rig::new();
    let root_name = rig.root.0.file_name().unwrap().to_str().unwrap();
    let markers = [
        "p6a1-private-host",
        "p6a1-private-path",
        "p6a1-private-key",
        "p6a1-private-value",
        "p6a1-private-fragment",
        "p6a1-private-user",
        "p6a1-private-password",
        "p6a1-private-css",
        "p6a1-private-html",
        "p6a1-private-layer-name",
        LAYER,
        root_name,
        CHILD_TEXT,
    ];
    rig.import(vec![slide(A, browser(""))]);
    let baseline: Value =
        serde_json::from_str(&rig.engine.export_diagnostic_bundle().unwrap()).unwrap();
    let existing = baseline.as_object().unwrap().keys().cloned().collect();
    diagnostics(&rig, &existing, None, &markers);

    rig.import(vec![
        slide(A, browser(HTTPS)),
        slide(B, browser(HTTP)),
        slide(C, local_html()),
    ]);
    rig.status(A, "starting", None);
    rig.status(B, "blocked", Some("url_denied"));
    let error = err(rig.engine.refresh_browser_source(B, LAYER), "blocked");
    no_private_text(&error, &markers);
    err(
        rig.engine
            .begin_browser_source_registration(B, LAYER, BrowserRegistrationKind::Localhost),
        "blocked",
    );
    let html = ticket(&rig, C, BrowserRegistrationKind::LocalHtml);
    rig.engine
        .register_browser_local_html(C, LAYER, html, HTML)
        .unwrap();
    rig.step(A, 0, 1);
    rig.engine.set_studio_mode(true);
    let _ = raw(&rig.engine, false);
    let _ = raw(&rig.engine, true);
    rig.status(A, "ready", None);
    diagnostics(
        &rig,
        &existing,
        Some(json!({"ready":1,"restarting":0,"failed":0,"blocked":1})),
        &markers,
    );

    rig.ctl.hold_next_reply(A, LAYER).unwrap();
    rig.ctl.advance_ms(1_000);
    rig.ctl.drain();
    rig.ctl.advance_ms(500);
    rig.ctl.release_reply().unwrap();
    rig.ctl.drain();
    rig.status(A, "restarting", Some("timeout"));
    diagnostics(
        &rig,
        &existing,
        Some(json!({"ready":0,"restarting":1,"failed":0,"blocked":1})),
        &markers,
    );
    rig.ctl.advance_ms(250);
    rig.step(A, 0, 1);
    rig.ctl.crash(A, LAYER).unwrap();
    rig.ctl.drain();
    rig.status(A, "restarting", Some("crashed"));
    diagnostics(
        &rig,
        &existing,
        Some(json!({"ready":0,"restarting":1,"failed":0,"blocked":1})),
        &markers,
    );

    let fixtures = TempRoot::new();
    let malformed = Rig::with_host(&response_fixture(&fixtures.0));
    malformed.import(vec![slide(A, browser(HTTPS))]);
    malformed.status(A, "restarting", Some("protocol_error"));
    assert_backoff(&malformed.ctl.take_events(), A, 250);
    diagnostics(
        &malformed,
        &existing,
        Some(json!({"ready":0,"restarting":1,"failed":0,"blocked":0})),
        &markers,
    );

    let counts = BrowserDiagnosticCounts::from_statuses(
        (0..65_536)
            .flat_map(|_| {
                [
                    BrowserSourceStatus {
                        state: State::Ready,
                        reason: None,
                    },
                    BrowserSourceStatus {
                        state: State::Restarting,
                        reason: Some(Reason::Crashed),
                    },
                    BrowserSourceStatus {
                        state: State::Failed,
                        reason: Some(Reason::RetryExhausted),
                    },
                    BrowserSourceStatus {
                        state: State::Blocked,
                        reason: Some(Reason::UrlDenied),
                    },
                ]
            })
            .chain([
                BrowserSourceStatus {
                    state: State::Starting,
                    reason: None,
                },
                BrowserSourceStatus {
                    state: State::Stopped,
                    reason: Some(Reason::Inactive),
                },
                BrowserSourceStatus {
                    state: State::Unconfigured,
                    reason: Some(Reason::EmptyUrl),
                },
                BrowserSourceStatus {
                    state: State::Unavailable,
                    reason: Some(Reason::HostUnavailable),
                },
            ]),
    );
    assert_eq!(
        [
            counts.ready,
            counts.restarting,
            counts.failed,
            counts.blocked
        ],
        [65_535; 4]
    );
}

#[test]
fn browser_shutdown_cancels_recovery_and_reaps_every_generation() {
    let rig = Rig::new();
    rig.import(vec![slide(A, browser(HTTPS))]);
    let first = generation(&rig.ctl.take_events(), A);
    rig.step(A, 0, 1);
    rig.ctl.crash(A, LAYER).unwrap();
    rig.ctl.drain();
    let mut all = rig.ctl.take_events();
    assert_backoff(&all, A, 250);

    rig.replace(A, vec![plain(A)]);
    rig.ctl.advance_ms(10_000);
    let after_delete = rig.ctl.take_events();
    assert!(spawned(&after_delete).is_empty());
    all.extend(after_delete);
    rig.root.empty();

    rig.replace(A, vec![slide(A, browser(HTTPS)), slide(B, browser(HTTPS))]);
    let spawned_again = rig.ctl.take_events();
    let second = generation(&spawned_again, A);
    all.extend(spawned_again);
    rig.step(A, 0, 1);
    rig.engine.set_studio_mode(true);
    rig.select(B);
    let b_events = rig.ctl.take_events();
    let third = generation(&b_events, B);
    all.extend(b_events);
    rig.step(B, 0, 1);
    rig.ctl.hold_next_reply(A, LAYER).unwrap();
    rig.ctl.advance_ms(1_000);
    rig.ctl.drain();

    let (tx, rx) = mpsc::channel();
    let Rig { engine, ctl, root } = rig;
    let caller = thread::spawn(move || {
        assert_frame(&engine, true, second, 1);
        assert_frame(&engine, false, third, 1);
        let status = engine.get_browser_source_status(A, LAYER).unwrap();
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            json!({"state":"ready","reason":null})
        );
        err(
            engine.get_browser_source_status(A, "no-such-layer"),
            "not_found",
        );
        tx.send(()).unwrap();
        engine
    });
    rx.recv_timeout(WAIT)
        .expect("render and command finished while the reply was held");
    let engine = caller.join().unwrap();
    ctl.release_reply().unwrap();
    ctl.drain();
    drop(engine);
    ctl.drain();
    ctl.advance_ms(10_000);
    let after_drop = ctl.take_events();
    assert!(spawned(&after_drop).is_empty());
    all.extend(after_drop);
    for gen in [first, second, third] {
        assert_reaped(&all, gen);
    }
    root.empty();
}

#[test]
fn browser_command_args_are_strictly_validated_without_echo() {
    let marker = "p6a1-private-command-arg-\"-\\";
    let ids = json!({"slideId": marker, "layerId": marker});
    let mut begin = ids.clone();
    begin["kind"] = json!("localhost");
    let mut approve = ids.clone();
    approve["ticket"] = json!(1);
    let mut register = approve.clone();
    register["html"] = json!(marker);
    for (command, good) in [
        ("get_browser_source_status", ids.clone()),
        ("refresh_browser_source", ids),
        ("begin_browser_source_registration", begin),
        ("approve_browser_localhost", approve),
        ("register_browser_local_html", register),
    ] {
        assert!(
            parse_browser_command(command, &good).is_ok(),
            "valid {command}"
        );
        let reject = |bad: &Value| {
            let error = err(parse_browser_command(command, bad), "invalid_request");
            no_private_text(&error, &[marker]);
        };
        for bad in [Value::Null, json!([good]), json!(marker), json!(true)] {
            reject(&bad);
        }
        let fields = good.as_object().unwrap();
        for key in fields.keys() {
            let mut absent = good.clone();
            absent.as_object_mut().unwrap().remove(key);
            reject(&absent);
            for wrong in [
                Value::Null,
                json!(false),
                json!([marker]),
                json!({"private":marker}),
            ] {
                let mut args = good.clone();
                args[key] = wrong;
                reject(&args);
            }
            if key != "ticket" {
                let mut wrong = good.clone();
                wrong[key] = json!(1);
                reject(&wrong);
            }
        }
        let mut extra = good.clone();
        extra[marker] = json!(marker);
        reject(&extra);

        if fields.contains_key("ticket") {
            for value in [
                json!(0),
                json!(-1),
                json!(1.0),
                json!(1.5),
                json!(MAX_TICKET + 1),
                json!(marker),
                json!("1"),
            ] {
                let mut args = good.clone();
                args["ticket"] = value;
                reject(&args);
            }
            let mut edge = good.clone();
            edge["ticket"] = json!(MAX_TICKET);
            assert!(parse_browser_command(command, &edge).is_ok());
        }
        if fields.contains_key("kind") {
            let mut args = good.clone();
            args["kind"] = json!("local_html");
            assert!(parse_browser_command(command, &args).is_ok());
            for invalid in [marker, "localHtml", "LOCALHOST", ""] {
                args["kind"] = json!(invalid);
                reject(&args);
            }
        }
    }
    no_private_text(
        &err(
            parse_browser_command(marker, &json!({"slideId":marker,"layerId":marker})),
            "invalid_request",
        ),
        &[marker],
    );
}
