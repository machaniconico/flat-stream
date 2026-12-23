//! F2 (S7) 受け入れテスト: `flat_output::texture_share::TextureShareOutput`(AC-60〜AC-66)。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use flat_capture::texture_share::*;
use flat_capture::NativePixelFormat;
use flat_output::texture_share::{TextureShareConfig, TextureShareOutput};
use flat_output::OutputError;
use flat_render::Frame;

/// ハブを包み、open の時点のパブリッシャ数を記録する
#[derive(Clone)]
struct Recording {
    hub: MemoryTextureHub,
    opens: Arc<Mutex<Vec<usize>>>,
}

impl Recording {
    fn new() -> Self {
        Self { hub: MemoryTextureHub::new(), opens: Arc::default() }
    }
    fn opens(&self) -> Vec<usize> {
        self.opens.lock().unwrap().clone()
    }
}

impl TextureShareBackend for Recording {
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
        self.opens.lock().unwrap().push(self.hub.publisher_count());
        self.hub.open_publisher(name, width, height)
    }
}

fn config(name: &str, width: u32, height: u32) -> TextureShareConfig {
    TextureShareConfig { name: name.into(), width, height }
}

fn start(backend: &Recording, name: &str) -> Result<TextureShareOutput, OutputError> {
    TextureShareOutput::start_with(Arc::new(backend.clone()), config(name, 8, 8))
}

/// 行ごとに色が変わる不透明フレーム(上下反転を検出できる)
fn frame(width: u32, height: u32) -> Frame {
    let mut frame = Frame::filled(width, height, [0, 0, 0, 255]);
    for y in 0..height {
        for x in 0..width {
            frame.set_pixel(x, y, [(y * 20) as u8, (x * 20) as u8, 77, 255]);
        }
    }
    frame
}

#[test]
fn output_names_follow_virtual_camera_rules() {
    let long = "a".repeat(65);
    let backend = Recording::new();
    for name in ["", "   ", "../cam", "a\\b", "cam\n", "a\0b", "a;b", " cam", &long] {
        assert!(validate_texture_output_name(name).is_err(), "{name:?}");
        assert!(start(&backend, name).is_err(), "{name:?}");
    }
    assert!(backend.opens().is_empty(), "検証失敗時はバックエンドに触れない");
    assert!(validate_texture_output_name("Flat Stream").is_ok());
    assert!(validate_texture_output_name(&"a".repeat(64)).is_ok());
    let output = start(&backend, "Flat Stream").unwrap();
    assert_eq!(output.name(), "Flat Stream");
}

#[test]
fn published_frames_are_opaque_top_down_rgba() {
    let backend = Recording::new();
    let mut output = start(&backend, "Flat Stream").unwrap();
    let mut receiver = backend.hub.open_receiver("Flat Stream").unwrap();
    let mut source = frame(8, 8);
    output.write_frame(&source).unwrap();

    let mut received = Vec::new();
    for _ in 0..50 {
        let got = receiver
            .receive(Duration::from_millis(100), &mut |view| {
                assert_eq!((view.width, view.height), (8, 8));
                let bgr = matches!(view.format, NativePixelFormat::Bgra8 | NativePixelFormat::Bgrx8);
                for y in 0..8 {
                    for x in 0..8 {
                        let i = y * view.stride + x * 4;
                        let mut p = [view.data[i], view.data[i + 1], view.data[i + 2], view.data[i + 3]];
                        if bgr {
                            p.swap(0, 2);
                        }
                        received.extend_from_slice(&p);
                    }
                }
            })
            .unwrap();
        if got {
            break;
        }
    }
    assert_eq!(received, source.data);
    assert!(received.chunks(4).all(|p| p[3] == 255));
    assert_eq!(output.frames_published(), 1);

    // 半透明の入力も不透明で送る
    source.set_pixel(0, 0, [9, 9, 9, 10]);
    output.write_frame(&source).unwrap();
    let mut alphas = Vec::new();
    assert!(receiver
        .receive(Duration::from_secs(1), &mut |view| {
            alphas = view.data.chunks(4).map(|p| p[3]).collect();
        })
        .unwrap());
    assert!(alphas.iter().all(|&a| a == 255));
}

#[test]
fn resolution_change_reinitializes_with_a_single_publisher() {
    let backend = Recording::new();
    let mut output = start(&backend, "Flat Stream").unwrap();
    output.write_frame(&frame(8, 8)).unwrap();
    output.write_frame(&frame(16, 12)).unwrap();
    assert_eq!(backend.hub.publisher_count(), 1);
    assert_eq!(output.size(), (16, 12));
    assert_eq!(backend.opens(), vec![0, 0], "古いパブリッシャを破棄してから開く");
    assert_eq!(output.frames_published(), 2);
}

#[test]
fn failed_reinit_stops_output_and_reports_error() {
    let backend = Recording::new();
    let mut output = start(&backend, "Flat Stream").unwrap();
    output.write_frame(&frame(8, 8)).unwrap();
    backend.hub.fail_next_open(TextureShareError::Backend("boom".into()));
    assert!(output.write_frame(&frame(16, 16)).is_err());
    assert_eq!(backend.hub.publisher_count(), 0);
    assert!(output.write_frame(&frame(8, 8)).is_err(), "停止状態のまま");
    assert_eq!(backend.hub.publisher_count(), 0);
}

#[test]
fn stop_and_drop_release_the_sender_name() {
    let backend = Recording::new();
    let output = start(&backend, "Flat Stream").unwrap();
    output.stop();
    assert_eq!(backend.hub.publisher_count(), 0);
    let output = start(&backend, "Flat Stream").unwrap();
    drop(output);
    assert_eq!(backend.hub.publisher_count(), 0);
    let _again = start(&backend, "Flat Stream").unwrap();
    assert_eq!(backend.hub.publisher_count(), 1);
}

#[test]
fn name_in_use_and_unavailable_backend_fail_without_leaking() {
    let backend = Recording::new();
    backend.hub.add_sender("Flat Stream", 8, 8);
    assert!(start(&backend, "Flat Stream").is_err());
    assert_eq!(backend.hub.publisher_count(), 0);

    let backend = Recording::new();
    backend.hub.set_available(false);
    assert!(start(&backend, "Flat Stream").is_err());
    assert_eq!(backend.hub.publisher_count(), 0);
    assert!(backend.opens().is_empty(), "probe で失敗する");
}

#[test]
fn empty_or_oversized_frames_are_rejected_without_publishing() {
    let backend = Recording::new();
    let mut output = start(&backend, "Flat Stream").unwrap();
    for (width, height) in [(0, 0), (0, 8), (8, 0), (7681, 4321), (8000, 8000)] {
        let bad = Frame { width, height, data: Vec::new() };
        assert!(output.write_frame(&bad).is_err(), "{width}x{height}");
    }
    assert_eq!(output.frames_published(), 0);
    assert_eq!(output.size(), (8, 8));
    assert_eq!(backend.hub.publisher_count(), 1);
    assert_eq!(backend.opens().len(), 1, "パブリッシャに触れない");
    output.write_frame(&frame(8, 8)).unwrap();
    assert_eq!(output.frames_published(), 1);
}
