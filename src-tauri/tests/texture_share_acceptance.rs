//! F2 (S7) 受け入れテスト: テクスチャ共有のエンジン結線(AC-70〜AC-80)。
//!
//! SPEC が名前を固定していない注入口は、このテストが
//! `StudioEngine::start_texture_share_with(Arc<dyn TextureShareBackend>, Option<String>)` と定める。

use flat_capture::texture_share::*;
use flat_capture::{
    ColorBarsSource, HybridCaptureSource, HybridState, NativeCaptureConfig, NativeCaptureTarget,
    NativePixelFormat, VideoSource,
};
use flat_core::{Layer, LayerKind, Project, Slide, Transform, PRIVACY_GROUP};
use flat_studio::engine::StudioEngine;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        Arc, Barrier,
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(10);
const RUNNING: &str = "Texture share is already running";

/// ハブを包み、open 回数の記録と publish 失敗の注入を行う
#[derive(Clone)]
struct Probe {
    hub: MemoryTextureHub,
    opens: Arc<AtomicUsize>,
    broken: Arc<AtomicBool>,
}

struct ProbePublisher(Box<dyn TexturePublisher>, Arc<AtomicBool>);

impl TexturePublisher for ProbePublisher {
    fn publish(&mut self, rgba: &[u8], width: u32, height: u32) -> Result<(), TextureShareError> {
        if self.1.load(SeqCst) {
            return Err(TextureShareError::Backend("injected".into()));
        }
        self.0.publish(rgba, width, height)
    }
}

impl TextureShareBackend for Probe {
    fn kind(&self) -> TextureShareKind {
        self.hub.kind()
    }
    fn probe(&self) -> TextureShareProbe {
        self.hub.probe()
    }
    fn senders(&self) -> Result<Vec<TextureSenderInfo>, TextureShareError> {
        self.hub.senders()
    }
    fn open_receiver(&self, sender: &str) -> Result<Box<dyn TextureReceiver>, TextureShareError> {
        self.hub.open_receiver(sender)
    }
    fn open_publisher(
        &self,
        name: &str,
        width: u32,
        height: u32,
    ) -> Result<Box<dyn TexturePublisher>, TextureShareError> {
        self.opens.fetch_add(1, SeqCst);
        let inner = self.hub.open_publisher(name, width, height)?;
        Ok(Box::new(ProbePublisher(inner, self.broken.clone())))
    }
}

impl Probe {
    fn new() -> Self {
        Self { hub: MemoryTextureHub::new(), opens: Arc::default(), broken: Arc::default() }
    }
    fn start(&self, engine: &StudioEngine, name: Option<&str>) -> Result<(), String> {
        engine
            .start_texture_share_with(Arc::new(self.clone()), name.map(String::from))
            .map_err(|e| e.to_string())
    }
}

fn status(engine: &StudioEngine) -> Value {
    serde_json::to_value(engine.get_output_stats()).unwrap()
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn import(engine: &StudioEngine, layers: impl FnOnce(u32, u32) -> Vec<Layer>) {
    let current = engine.get_project();
    let (width, height) = (current.output.width, current.output.height);
    let mut slide = Slide::new("s", "Slide");
    slide.background = "#000000".into();
    slide.layers = layers(width, height);
    let mut project = Project::new("p");
    project.output = current.output;
    project.slides = vec![slide];
    engine.import_project_json(&project.to_json().unwrap()).unwrap();
}

fn placed(id: &str, kind: LayerKind, x: f32, y: f32, width: f32, height: f32, z: i32) -> Layer {
    Layer::new(id, id, kind).with_transform(Transform {
        x,
        y,
        width,
        height,
        z_index: z,
        ..Transform::default()
    })
}

fn color(value: &str) -> LayerKind {
    LayerKind::ColorCard { color: value.into() }
}

/// 受信フレームを RGBA の (幅, 高さ, 画素) にする
fn next_frame(receiver: &mut Box<dyn TextureReceiver>) -> (u32, u32, Vec<u8>) {
    let mut out = None;
    wait_until("published frame", || {
        receiver
            .receive(Duration::from_millis(100), &mut |view| {
                let bgr = matches!(view.format, NativePixelFormat::Bgra8 | NativePixelFormat::Bgrx8);
                let mut pixels = Vec::with_capacity((view.width * view.height * 4) as usize);
                for y in 0..view.height as usize {
                    let row = &view.data[y * view.stride..][..view.width as usize * 4];
                    for p in row.chunks(4) {
                        if bgr {
                            pixels.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
                        } else {
                            pixels.extend_from_slice(p);
                        }
                    }
                }
                out = Some((view.width, view.height, pixels));
            })
            .unwrap()
    });
    out.expect("frame delivered")
}

#[test]
fn start_is_idempotent_for_same_name_and_exclusive_for_different_name() {
    let engine = StudioEngine::new();
    let backend = Probe::new();
    backend.start(&engine, None).unwrap();
    backend.start(&engine, None).unwrap();
    backend.start(&engine, Some("Flat Stream")).unwrap();
    assert_eq!(backend.hub.publisher_count(), 1);
    assert_eq!(backend.opens.load(SeqCst), 1);
    assert_eq!(backend.start(&engine, Some("Other")).unwrap_err(), RUNNING);
    assert_eq!(backend.hub.publisher_count(), 1);
}

#[test]
fn stop_is_idempotent_and_status_reflects_state() {
    let engine = StudioEngine::new();
    let backend = Probe::new();
    assert_eq!(status(&engine)["textureShareLive"], false);
    assert_eq!(status(&engine)["textureShareName"], Value::Null);
    engine.stop_texture_share().unwrap();

    backend.start(&engine, Some("My Feed")).unwrap();
    assert_eq!(status(&engine)["textureShareLive"], true);
    assert_eq!(status(&engine)["textureShareName"], "My Feed");

    engine.stop_texture_share().unwrap();
    engine.stop_texture_share().unwrap();
    assert_eq!(status(&engine)["textureShareLive"], false);
    assert_eq!(status(&engine)["textureShareName"], Value::Null);
    assert_eq!(backend.hub.publisher_count(), 0);
}

#[test]
fn concurrent_starts_open_exactly_one_publisher() {
    let engine = Arc::new(StudioEngine::new());
    let backend = Probe::new();
    let barrier = Arc::new(Barrier::new(16));
    let workers: Vec<_> = (0..16)
        .map(|_| {
            let (engine, backend, barrier) = (engine.clone(), backend.clone(), barrier.clone());
            thread::spawn(move || {
                barrier.wait();
                backend.start(&engine, None)
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap().unwrap();
    }
    assert_eq!(backend.opens.load(SeqCst), 1);
    assert_eq!(backend.hub.publisher_count(), 1);
}

#[test]
fn texture_share_marks_studio_on_air_and_drop_releases_sender() {
    let engine = StudioEngine::new();
    let backend = Probe::new();
    assert!(!engine.on_air_snapshot().virtual_camera);
    backend.start(&engine, None).unwrap();
    assert!(engine.on_air_snapshot().virtual_camera);
    assert!(engine.is_on_air());
    drop(engine);
    assert_eq!(backend.hub.publisher_count(), 0);
}

#[test]
fn published_frame_is_the_privacy_masked_program_frame() {
    let engine = StudioEngine::new();
    import(&engine, |w, h| {
        let (w, h) = (w as f32, h as f32);
        let mut mask = placed("mask", color("#008000"), w * 0.25, h * 0.25, w * 0.5, h * 0.5, 10);
        mask.group_id = Some(PRIVACY_GROUP.into());
        vec![placed("secret", color("#ff00ff"), 0.0, 0.0, w, h, 0), mask]
    });
    let backend = Probe::new();
    backend.start(&engine, None).unwrap();
    let mut receiver = backend.hub.open_receiver("Flat Stream").unwrap();
    let (w, h, pixels) = next_frame(&mut receiver);
    let at = |x: u32, y: u32| -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    let secret = |p: [u8; 3]| p[0] > 180 && p[1] < 80 && p[2] > 180;
    assert!(secret(at(w / 20, h / 20)), "マスク外は番組の内容");
    for y in (h * 30 / 100..h * 70 / 100).step_by(7) {
        for x in (w * 30 / 100..w * 70 / 100).step_by(7) {
            assert!(!secret(at(x, y)), "secret color leaked at {x},{y}");
        }
    }
}

#[test]
fn texture_share_failure_is_isolated_and_leaves_studio_idle() {
    let engine = StudioEngine::new();
    let backend = Probe::new();
    backend.hub.fail_next_open(TextureShareError::Backend("boom".into()));
    assert!(backend.start(&engine, None).is_err());
    assert!(!engine.is_on_air());
    assert_eq!(status(&engine)["textureShareLive"], false);
    assert_eq!(backend.hub.publisher_count(), 0);

    engine.start_replay_buffer().unwrap();
    backend.start(&engine, None).unwrap();
    backend.broken.store(true, SeqCst);
    wait_until("texture share stops after write failure", || {
        status(&engine)["textureShareLive"] == false
    });
    assert_eq!(backend.hub.publisher_count(), 0);
    assert_eq!(status(&engine)["replayBufferActive"], true);
    assert_eq!(status(&engine)["virtualCameraLive"], false);
    engine.stop_replay_buffer().unwrap();
}

#[test]
fn invalid_name_is_rejected_before_backend_is_touched() {
    let engine = StudioEngine::new();
    let backend = Probe::new();
    let long = "a".repeat(65);
    for name in ["", "   ", " padded ", "../cam", "a;b", &long] {
        assert!(backend.start(&engine, Some(name)).is_err(), "{name:?}");
        assert!(engine.start_texture_share(Some(name.into())).is_err(), "{name:?}");
    }
    assert_eq!(backend.opens.load(SeqCst), 0);
    assert!(!engine.is_on_air());
}

#[test]
fn capabilities_serialize_camel_case_and_report_linux_unsupported() {
    let none = serde_json::to_value(texture_share_capability_with(None)).unwrap();
    let mut keys: Vec<_> = none.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["backend", "defaultName", "inputAvailable", "outputAvailable", "setupHint"]
    );
    let ready =
        serde_json::to_value(texture_share_capability_with(Some(&MemoryTextureHub::new()))).unwrap();
    assert!(ready["backend"] == "spout" || ready["backend"] == "syphon");

    if cfg!(target_os = "linux") {
        assert!(platform_texture_share_backend().is_none());
        assert_eq!(none["backend"], Value::Null);
        assert_eq!(none["inputAvailable"], false);
        assert_eq!(none["outputAvailable"], false);
    }

    let engine = StudioEngine::new();
    let system = serde_json::to_value(engine.get_system_capabilities()).unwrap();
    assert_eq!(
        system["backgroundRemoval"],
        json!({"backend": "builtin-heuristic", "model": false})
    );
}

#[test]
fn texture_spec_layers_fall_back_without_desktop_capture() {
    // 非対応 OS 向けの契約
    if !cfg!(target_os = "linux") {
        return;
    }
    assert!(NativeCaptureTarget::parse("spout:Foo").is_ok());
    let engine = StudioEngine::new();
    import(&engine, |_, _| {
        vec![placed(
            "screen",
            LayerKind::Screen { source_id: "spout:Foo".into() },
            0.0,
            0.0,
            320.0,
            180.0,
            0,
        )]
    });
    wait_until("screen layer falls back", || {
        engine.render_preview_frame(false).unwrap();
        status(&engine)["capture"]["screen"]
            .as_object()
            .is_some_and(|modes| modes.values().any(|mode| mode == "fallback"))
    });

    import(&engine, |_, _| {
        vec![
            placed(
                "window",
                LayerKind::Window { source_id: "spout:Foo".into(), title: "w".into() },
                0.0,
                0.0,
                320.0,
                180.0,
                0,
            ),
            placed(
                "camera",
                LayerKind::Camera { device_id: "spout:Foo".into() },
                320.0,
                0.0,
                320.0,
                180.0,
                0,
            ),
        ]
    });
    for _ in 0..10 {
        engine.render_preview_frame(false).unwrap();
        thread::sleep(Duration::from_millis(20));
    }
    let capture = status(&engine)["capture"].clone();
    for kind in ["window", "camera"] {
        assert!(
            capture[kind]
                .as_object()
                .is_some_and(|modes| modes.values().all(|mode| mode != "live")),
            "{kind}: {capture}"
        );
    }
}

#[test]
fn own_sender_is_excluded_from_video_targets() {
    let engine = StudioEngine::new();
    let backend = Probe::new();
    backend.start(&engine, Some("Own Feed")).unwrap();
    assert!(engine
        .list_video_targets()
        .iter()
        .all(|t| t.source_spec != "spout:Own Feed" && t.source_spec != "syphon:Own Feed"));
    backend.hub.add_sender("Other", 8, 8);
    let listed = texture_share_targets(&backend, Some("Own Feed"));
    assert_eq!(listed.len(), 1);
    assert!(listed[0].source_spec.ends_with(":Other"));
}

#[test]
fn loopback_publish_then_receive_round_trips() {
    let engine = StudioEngine::new();
    import(&engine, |w, h| {
        vec![placed("card", color("#2060a0"), 0.0, 0.0, w as f32, h as f32, 0)]
    });
    let backend = Probe::new();
    backend.start(&engine, None).unwrap();

    let adapter = TextureShareNativeBackend::new(Arc::new(backend.clone()), WAIT);
    let target = NativeCaptureTarget::parse("spout:Flat Stream").unwrap();
    let mut config = NativeCaptureConfig::new(target, 64, 36, 30);
    config.start_timeout = Duration::from_secs(5);
    let mut source = HybridCaptureSource::new(
        Box::new(adapter),
        config,
        Some(Box::new(|| {
            Ok(Box::new(ColorBarsSource::new(64, 36)) as Box<dyn VideoSource + Send>)
        })),
    )
    .unwrap();
    wait_until("loopback frame", || {
        source.capture_frame().is_ok_and(|frame| {
            (frame.width, frame.height) == (64, 36)
                && frame.pixel(32, 18).is_some_and(|p| {
                    p[0].abs_diff(0x20) <= 2 && p[1].abs_diff(0x60) <= 2 && p[2].abs_diff(0xa0) <= 2
                })
        })
    });
    assert_eq!(source.state(), HybridState::Native);
}
