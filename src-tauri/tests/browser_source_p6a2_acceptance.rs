use flat_audio::BusOutputs;
use flat_core::{BrowserAudioRouting, Layer, LayerKind, Project, Slide, Transform};
use flat_studio::engine::{
    browser_source::{
        BrowserAudioState, BrowserAudioStatus, BrowserSourceReason as Reason,
        BrowserSourceState as State, BrowserSourceTestControl, BrowserWorkerCounts,
    },
    StudioEngine,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const A: &str = "preview-browser";
const B: &str = "program-browser";
const ID: &str = "shared-browser-id";
const URL: &str = "https://example.com";
const REDACTION_MARKER: &str = "P6a2PrivateCssQ9";
const FRAME_NS: u64 = 1_000_000_000;
const MASK: u8 = 0b10100;

fn executable() -> PathBuf {
    let explicit = std::env::var_os("FLAT_STREAM_S7_BROWSER_HOST").map(PathBuf::from);
    let name = format!("flat_browser_host{}", std::env::consts::EXE_SUFFIX);
    let path = explicit.unwrap_or_else(|| {
        let test = std::env::current_exe().expect("locate integration test");
        test.parent()
            .and_then(Path::parent)
            .expect("Cargo profile directory")
            .join(name)
    });
    assert!(
        path.is_absolute() && path.is_file(),
        "build the synthetic host or set FLAT_STREAM_S7_BROWSER_HOST"
    );
    path
}

struct Studio {
    engine: StudioEngine,
    control: BrowserSourceTestControl,
    root: TempDir,
}

impl Studio {
    fn new(legacy: bool) -> Self {
        let root = tempfile::tempdir().expect("session root");
        let (engine, control) = if legacy {
            StudioEngine::with_browser_host_for_test(executable(), root.path().to_path_buf())
        } else {
            StudioEngine::with_browser_host_p6a2_for_test(executable(), root.path().to_path_buf())
        }
        .expect("synthetic Studio");
        Self {
            engine,
            control,
            root,
        }
    }

    fn drain(&self) {
        self.control.drain();
    }

    fn project(&self, slides: Vec<Slide>) {
        let project = Project { slides, canvas_width: 64, canvas_height: 64, ..Project::default() };
        self.engine.import_project_json(&serde_json::to_string(&project).expect("project fixture")).expect("load project");
        self.drain();
    }

    fn select(&self, slide: &str) {
        self.engine.select_slide(slide).expect("select slide");
        self.drain();
    }

    fn layer(&self, slide: &str, layer: Layer) {
        self.engine
            .update_layer(slide, layer)
            .expect("update browser layer");
    }

    fn tick(&self, slide: &str, now: u64) -> u64 {
        self.control
            .step(slide, ID, now)
            .expect("synthetic video step")
    }

    fn pcm(&self, slide: &str, now: u64) -> u64 {
        self.control
            .audio_step(slide, ID, now)
            .expect("synthetic audio step")
    }

    fn ready(&self, slide: &str) {
        assert_eq!(self.tick(slide, 0), 1);
        self.drain();
        assert!(
            self.engine
                .get_browser_source_status(slide, ID)
                .expect("browser state")
                .state
                == State::Ready
        );
    }

    fn status(&self, slide: &str) -> BrowserAudioStatus {
        self.engine
            .get_browser_audio_status(slide, ID)
            .expect("browser audio status")
    }

    fn mix(&self, frames: usize) -> (BusOutputs, Vec<Vec<f32>>) {
        self.control
            .mix_audio_for_test(frames, MASK)
            .expect("normal Studio mix")
    }

    fn monitor(&self, program: bool) -> Vec<u8> {
        self.engine
            .render_monitor_raw(false, program)
            .expect("render monitor")
    }
}

fn layer(routing: BrowserAudioRouting, css: &str) -> Layer {
    let mut layer = Layer::new(
        ID,
        "Browser",
        LayerKind::Browser {
            url: URL.into(),
            width: 64,
            height: 64,
            fps: 30,
            css: css.into(),
            shutdown_when_hidden: false,
            refresh_on_activate: false,
            local_html: false,
            audio_routing: routing,
        },
    );
    layer.transform = Transform {
        width: 64.0,
        height: 64.0,
        ..Transform::default()
    };
    layer
}

fn slide(id: &str, layers: Vec<Layer>) -> Slide {
    let mut slide = Slide::new(id, id);
    slide.layers = layers;
    slide
}

fn silence(mix: &(BusOutputs, Vec<Vec<f32>>)) {
    let (buses, tracks) = mix;
    for samples in [&buses.monitor, &buses.stream, &buses.record]
        .into_iter()
        .chain(tracks)
    {
        assert!(!samples.is_empty());
        assert!(samples.iter().all(|sample| sample.to_bits() == 0));
    }
}

fn routed(mix: &(BusOutputs, Vec<Vec<f32>>), route: BrowserAudioRouting, expected: [f32; 2]) {
    use BrowserAudioRouting::{Monitor, Record, Stream};
    let (buses, tracks) = mix;
    for (channel, samples) in [
        (Monitor, &buses.monitor),
        (Stream, &buses.stream),
        (Record, &buses.record),
    ] {
        assert!(!samples.is_empty());
        for pair in samples.chunks_exact(2) {
            let wanted = if channel == route { expected } else { [0.0; 2] };
            assert_eq!(
                pair.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                wanted.map(f32::to_bits)
            );
        }
    }
    let nonzero: Vec<_> = tracks
        .iter()
        .filter(|track| track.iter().any(|x| x.to_bits() != 0))
        .collect();
    assert_eq!(nonzero.len(), usize::from(route == Record));
    if let Some(track) = nonzero.first() {
        assert!(track.chunks_exact(2).all(|pair| pair == expected));
    }
}

#[test]
fn css_edit_reopens_once_and_rejects_late_generation_data() {
    let studio = Studio::new(false);
    let original = layer(BrowserAudioRouting::Monitor, "a{opacity:.5}");
    studio.project(vec![slide(A, vec![original.clone()]), slide(B, vec![])]);
    studio.select(A);
    studio.ready(A);
    let before = studio.monitor(true);
    assert_eq!(studio.pcm(A, 0), 1);
    studio
        .control
        .hold_next_pcm(A, ID)
        .expect("hold PCM publication");
    assert_eq!(studio.pcm(A, 10_000_000), 2);
    studio
        .control
        .hold_next_reply(A, ID)
        .expect("hold old video");
    studio.tick(A, FRAME_NS);
    let workers = studio.control.worker_counts();
    studio.layer(A, layer(BrowserAudioRouting::Monitor, "temporary"));
    let last = layer(BrowserAudioRouting::Monitor, "\u{feff} a{opacity:.7}\r\n");
    studio.layer(A, last.clone());
    assert_ne!(studio.monitor(true), before);
    silence(&studio.mix(32));
    studio.control.release_pcm().expect("release stale PCM");
    studio.control.release_reply().expect("release stale video");
    studio.drain();
    assert!(studio.control.worker_counts().joined > workers.joined);
    studio.ready(A);
    let latest = studio.monitor(true);
    assert_ne!(latest, before);
    silence(&studio.mix(32));
    let counts = studio.control.worker_counts();
    studio.layer(A, last);
    studio.drain();
    assert_eq!(studio.control.worker_counts(), counts);
    assert_eq!(studio.monitor(true), latest);

    studio.select(B);
    studio.layer(A, layer(BrowserAudioRouting::Monitor, ""));
    studio.drain();
    assert_eq!(studio.control.worker_counts().started, counts.started);
    studio.select(A);
    studio.ready(A);
    assert_ne!(studio.monitor(true), latest);
}

#[test]
fn invalid_css_blocks_open_and_is_redacted_from_all_surfaces() {
    for (css, reason) in [
        (
            format!("{REDACTION_MARKER}{}", "é".repeat(32_768)),
            Reason::CssInvalid,
        ),
        (format!("{REDACTION_MARKER}\0\r\n\""), Reason::CssInvalid),
    ] {
        let studio = Studio::new(false);
        studio.project(vec![slide(
            A,
            vec![layer(BrowserAudioRouting::Monitor, &css)],
        )]);
        studio.select(A);
        let status = studio
            .engine
            .get_browser_source_status(A, ID)
            .expect("blocked status");
        assert!(status.state == State::Blocked && status.reason == Some(reason));
        assert_eq!(studio.status(A).state, BrowserAudioState::Unavailable);
        assert_eq!(studio.control.worker_counts().started, 0);
        studio.control.advance_ms(10_000);
        studio.drain();
        assert_eq!(studio.control.worker_counts().started, 0);
        let saved = studio.engine.get_project();
        assert_eq!(
            serde_json::to_value(saved).expect("project JSON")["slides"][0]["layers"][0]["kind"]
                ["css"],
            css
        );
        let diagnostic = studio.engine.export_diagnostic_bundle();
        let surfaces = json!([status, studio.status(A), diagnostic]).to_string();
        for secret in [&css, REDACTION_MARKER, &json!(css).to_string()] {
            assert!(!surfaces.contains(secret));
        }
        silence(&studio.mix(32));
    }
}

#[test]
fn browser_audio_routes_from_real_synthetic_child_into_mix_tracks() {
    use BrowserAudioRouting::{Disabled, Monitor, Record, Stream};
    let studio = Studio::new(false);
    studio.project(vec![
        slide(A, vec![layer(Disabled, "")]),
        slide(B, vec![layer(Monitor, "")]),
    ]);
    studio.select(A);
    studio.ready(A);
    assert_eq!(studio.pcm(A, 0), 0);
    silence(&studio.mix(4));
    let worker_counts = studio.control.worker_counts();
    for route in [Monitor, Stream, Record] {
        studio.layer(A, layer(route, ""));
        silence(&studio.mix(4));
        studio.drain();
        assert_eq!(studio.pcm(A, 0), 1);
        routed(&studio.mix(4), route, [0.25, -0.125]);
        assert_eq!(studio.pcm(A, 10_000_000), 2);
        routed(&studio.mix(476), route, [0.25, -0.125]);
        routed(&studio.mix(4), route, [-0.25, 0.125]);
        assert_eq!(studio.status(A).routing, route);
    }
    assert_eq!(studio.control.worker_counts(), worker_counts);
    studio.select(B);
    silence(&studio.mix(4));
    studio.ready(B);
    assert_eq!(studio.pcm(B, 0), 1);
    routed(&studio.mix(4), Monitor, [0.25, -0.125]);
    assert_eq!(studio.status(A).routing, Record);
    assert_eq!(studio.status(B).routing, Monitor);
}

#[test]
fn preview_program_and_outgoing_have_distinct_audio_eligibility() {
    use BrowserAudioRouting::{Monitor, Record, Stream};
    let studio = Studio::new(false);
    studio.project(vec![
        slide(B, vec![layer(Stream, "")]),
        slide(A, vec![layer(Stream, "")]),
    ]);
    studio.select(B);
    studio.ready(B);
    studio.engine.set_studio_mode(true);
    studio.select(A);
    studio.ready(A);
    for route in [Stream, Record] {
        studio.layer(A, layer(route, ""));
        studio.drain();
        assert_eq!(studio.status(A).state, BrowserAudioState::Silent);
        assert_eq!(studio.pcm(A, 0), 0);
        silence(&studio.mix(4));
    }
    studio.layer(A, layer(Monitor, ""));
    studio.drain();
    assert_eq!(studio.pcm(A, 0), 1);
    routed(&studio.mix(480), Monitor, [0.25, -0.125]);
    studio.layer(A, layer(Stream, ""));
    studio.drain();
    assert_eq!(studio.pcm(B, 0), 1);
    studio.engine.transition_to_program(None, None);
    studio.drain();
    routed(&studio.mix(4), Stream, [0.25, -0.125]);
    studio.control.advance_ms(500);
    studio.drain();
    silence(&studio.mix(4));
    assert_eq!(studio.pcm(A, 0), 1);
    routed(&studio.mix(4), Stream, [0.25, -0.125]);
}

#[test]
fn audio_is_bitwise_silent_at_mute_hide_disable_crash_and_timeout() {
    use BrowserAudioRouting::{Disabled, Monitor};
    for action in [
        "mute",
        "hide",
        "inactive",
        "shutdown",
        "disabled",
        "crash",
        "control timeout",
        "starvation",
    ] {
        let studio = Studio::new(false);
        let mut browser = layer(Monitor, "");
        if action == "shutdown" {
            if let LayerKind::Browser {
                shutdown_when_hidden,
                ..
            } = &mut browser.kind
            {
                *shutdown_when_hidden = true;
            }
        }
        studio.project(vec![slide(A, vec![browser]), slide(B, vec![])]);
        studio.select(A);
        studio.ready(A);
        assert_eq!(studio.pcm(A, 0), 1);
        routed(&studio.mix(1), Monitor, [0.25, -0.125]);
        studio
            .control
            .hold_next_pcm(A, ID)
            .expect("hold old epoch PCM");
        assert_eq!(studio.pcm(A, 10_000_000), 2);
        match action {
            "mute" => studio
                .engine
                .set_browser_audio_muted(A, ID, true)
                .expect("mute"),
            "hide" => {
                let mut hidden = layer(Monitor, "");
                hidden.transform.visible = false;
                studio.layer(A, hidden);
            }
            "inactive" | "shutdown" => studio.select(B),
            "disabled" => studio.layer(A, layer(Disabled, "")),
            "crash" => studio.control.crash(A, ID).expect("crash synthetic child"),
            "control timeout" => {
                studio
                    .control
                    .hold_next_reply(A, ID)
                    .expect("hold reply until timeout");
                studio.tick(A, FRAME_NS);
                studio.control.advance_ms(10_000);
            }
            "starvation" => {
                studio.control.advance_ms(99);
                routed(&studio.mix(1), Monitor, [0.25, -0.125]);
                studio.control.advance_ms(1);
                assert_eq!(studio.status(A).state, BrowserAudioState::Starved);
            }
            _ => unreachable!(),
        }
        silence(&studio.mix(4));
        studio.control.release_pcm().expect("deliver stale PCM");
        silence(&studio.mix(4));
        if action == "mute" {
            studio
                .engine
                .set_browser_audio_muted(A, ID, false)
                .expect("unmute");
            silence(&studio.mix(4));
            studio.drain();
            assert_eq!(studio.pcm(A, 0), 1);
            routed(&studio.mix(4), Monitor, [0.25, -0.125]);
        }
    }
}

#[test]
fn transient_rename_keeps_ready_until_a_real_session_fault() {
    let studio = Studio::new(false);
    studio.project(vec![slide(
        A,
        vec![layer(BrowserAudioRouting::Monitor, "")],
    )]);
    studio.select(A);
    studio.ready(A);
    let frame = studio.monitor(false);
    let workers = studio.control.worker_counts();
    studio
        .control
        .skip_next_ring_scan(A, ID)
        .expect("simulate transient scan miss");
    assert_eq!(studio.tick(A, FRAME_NS), 2);
    studio.drain();
    assert_eq!(studio.monitor(false), frame);
    assert_eq!(studio.control.worker_counts(), workers);
    assert!(
        studio
            .engine
            .get_browser_source_status(A, ID)
            .expect("still ready")
            .state
            == State::Ready
    );
    assert_eq!(studio.tick(A, 2 * FRAME_NS), 3);
    studio.drain();
    assert_ne!(studio.monitor(false), frame);
    assert_eq!(studio.pcm(A, 0), 1);

    let session = std::fs::read_dir(studio.root.path())
        .expect("session root")
        .map(|item| item.expect("session entry").path())
        .find(|path| path.is_dir())
        .expect("live session");
    let displaced = studio.root.path().with_extension("displaced-session");
    std::fs::rename(&session, &displaced).expect("move old session");
    let replacement = flat_capture::browser_host::BrowserSessionDir::create(studio.root.path())
        .expect("new private directory");
    std::fs::rename(replacement.path(), &session)
        .expect("replace private directory at the live path");
    let _ = studio.control.step(A, ID, 3 * FRAME_NS);
    studio.drain();
    let status = studio
        .engine
        .get_browser_source_status(A, ID)
        .expect("ring error status");
    assert!(status.state == State::Restarting && status.reason == Some(Reason::RingError));
    silence(&studio.mix(4));
    assert_ne!(studio.monitor(false), frame);
    std::fs::remove_dir_all(displaced).expect("remove displaced test session");
}

#[test]
fn retired_browser_workers_join_under_binding_churn() {
    let studio = Studio::new(false);
    studio.project(vec![slide(
        A,
        vec![layer(BrowserAudioRouting::Monitor, "")],
    )]);
    studio.select(A);
    studio.ready(A);
    studio
        .control
        .hold_next_pcm(A, ID)
        .expect("hold a pending reader result");
    assert_eq!(studio.pcm(A, 0), 1);
    for index in 0..32 {
        let mut browser = layer(BrowserAudioRouting::Monitor, "");
        if index % 2 == 1 {
            browser.id = format!("browser-{index}");
        }
        studio
            .engine
            .delete_layer(
                A,
                if index < 2 || index % 2 == 1 {
                    ID.to_owned()
                } else {
                    format!("browser-{}", index - 1)
                }
                .as_str(),
            )
            .expect("remove old binding");
        studio.engine.add_layer(A, browser).expect("add new binding");
        studio.drain();
        let counts = studio.control.worker_counts();
        assert_eq!(counts.retiring, 0);
        assert_eq!(counts.started - counts.joined, counts.live as u64);
    }
    studio.project(vec![slide(B, vec![])]);
    studio.drain();
    let BrowserWorkerCounts {
        live,
        retiring,
        started,
        joined,
    } = studio.control.worker_counts();
    assert_eq!((live, retiring, joined), (0, 0, started));
    assert!(started > 0);
    assert_eq!(
        std::fs::read_dir(studio.root.path())
            .expect("sessions after replacement")
            .count(),
        0
    );
}

#[test]
fn browser_audio_ipc_keeps_status_strict_and_secret_free() {
    let studio = Studio::new(false);
    studio.project(vec![slide(
        A,
        vec![layer(BrowserAudioRouting::Disabled, REDACTION_MARKER)],
    )]);
    studio.select(A);
    assert_eq!(
        serde_json::to_value(studio.status(A)).expect("audio IPC shape"),
        json!({"routing":"disabled","muted":false,"state":"disabled"})
    );
    studio
        .engine
        .set_browser_audio_muted(A, ID, true)
        .expect("Disabled still accepts mute");
    assert_eq!(
        serde_json::to_value(studio.status(A)).expect("muted disabled shape"),
        json!({"routing":"disabled","muted":true,"state":"disabled"})
    );
    let status = studio
        .engine
        .get_browser_source_status(A, ID)
        .expect("old IPC status");
    let encoded = serde_json::to_value(status).expect("old shape");
    assert_eq!(encoded.as_object().expect("status object").len(), 2);
    assert!(encoded.get("state").is_some() && encoded.get("reason").is_some());
    assert_eq!(
        studio
            .engine
            .get_browser_audio_status(A, "missing")
            .expect_err("missing binding")
            .to_string(),
        "not_found"
    );
    assert_eq!(
        studio
            .engine
            .set_browser_audio_muted(A, "missing", true)
            .expect_err("missing binding")
            .to_string(),
        "not_found"
    );

    for state in [
        BrowserAudioState::Disabled,
        BrowserAudioState::Muted,
        BrowserAudioState::Silent,
        BrowserAudioState::Unavailable,
        BrowserAudioState::Starved,
        BrowserAudioState::Waiting,
        BrowserAudioState::Active,
    ] {
        assert_eq!(
            serde_json::to_value(state).expect("wire state"),
            json!(format!("{state:?}").to_lowercase())
        );
    }
    let payload = json!([
        encoded,
        studio.status(A),
        studio.engine.export_diagnostic_bundle()
    ])
    .to_string();
    for secret in [
        A,
        ID,
        URL,
        REDACTION_MARKER,
        ".fsbr",
        ".fsba",
        "audio_epoch",
        "samples",
    ] {
        assert!(!payload.contains(secret), "leak of {secret}");
    }
}

#[test]
fn legacy_host_entry_keeps_audio_unavailable_and_silent() {
    let studio = Studio::new(true);
    studio.project(vec![slide(
        A,
        vec![layer(BrowserAudioRouting::Monitor, REDACTION_MARKER)],
    )]);
    studio.select(A);
    studio.ready(A);
    let before = studio.monitor(false);
    assert_eq!(
        studio.status(A),
        BrowserAudioStatus {
            routing: BrowserAudioRouting::Monitor,
            muted: false,
            state: BrowserAudioState::Unavailable,
        }
    );
    assert!(studio.control.audio_step(A, ID, 0).is_err());
    silence(&studio.mix(480));
    let counts = studio.control.worker_counts();
    studio.layer(A, layer(BrowserAudioRouting::Monitor, "different CSS"));
    studio.drain();
    assert_eq!(studio.monitor(false), before);
    assert_eq!(studio.control.worker_counts(), counts);
    silence(&studio.mix(480));
}
