use flat_core::{BrowserAudioRouting, Layer, LayerKind, Project, Slide, Transform};
use flat_render::{
    blend_browser_transition, browser_premultiplied_to_frame, CanvasRenderer, CompositorRenderer,
    DualFrames, Frame, GpuAdapterInfo, GpuDeviceType, RenderError, RenderStyle, Renderer,
};
use std::collections::HashMap;

const CLEAR: [u8; 4] = [0, 0, 0, 0];
const RED: [u8; 4] = [255, 0, 0, 255];
const HALF_RED: [u8; 4] = [255, 0, 0, 128];
const BLUE: [u8; 4] = [0, 0, 255, 255];

fn straight(pixel: [u8; 4]) -> Frame {
    Frame::from_rgba(1, 1, pixel.to_vec()).expect("straight frame")
}

fn premultiplied(pixel: [u8; 4]) -> Frame {
    let normalize: fn(u32, u32, Vec<u8>) -> Option<Frame> = browser_premultiplied_to_frame;
    normalize(1, 1, pixel.to_vec()).expect("valid premultiplied pixel")
}

#[test]
fn browser_alpha_source_over_matches_reference_pixels() {
    for (source, destination, opacity, expected) in [
        (CLEAR, BLUE, 1.0, BLUE),
        (CLEAR, [12, 23, 34, 0], 1.0, [12, 23, 34, 0]),
        ([128, 0, 0, 128], BLUE, 1.0, [128, 0, 127, 255]),
        ([128, 0, 0, 128], BLUE, 0.5, [64, 0, 191, 255]),
        ([128, 0, 0, 128], [0, 0, 255, 128], 1.0, [170, 0, 85, 192]),
        (RED, BLUE, 1.0, RED),
    ] {
        let mut output = straight(destination);
        output.composite(&premultiplied(source), 0, 0, opacity);
        assert_eq!(
            output.data, expected,
            "source={source:?} destination={destination:?} opacity={opacity}"
        );
    }

    for (w, h, data) in [
        (0, 1, vec![]),
        (1, 0, vec![]),
        (3841, 1, vec![0; 3841 * 4]),
        (1, 3841, vec![0; 3841 * 4]),
        (1, 1, vec![0; 3]),
        (1, 1, vec![0; 5]),
        (1, 1, vec![0, 2, 0, 1]),
        (1, 1, vec![0, 0, 1, 0]),
    ] {
        assert!(browser_premultiplied_to_frame(w, h, data).is_none());
    }
    assert!(browser_premultiplied_to_frame(3840, 1, vec![0; 3840 * 4]).is_some());
    assert_eq!(premultiplied([1, 1, 1, 1]).data, [255, 255, 255, 1]);
    assert_eq!(premultiplied([127, 63, 1, 254]).data, [128, 63, 1, 254]);
}

fn browser_layer() -> Layer {
    let mut layer = Layer::new(
        "browser",
        "Browser",
        LayerKind::Browser {
            url: "https://example.com".into(),
            css: String::new(),
            width: 64,
            height: 64,
            fps: 30,
            shutdown_when_hidden: false,
            refresh_on_activate: false,
            local_html: false,
            audio_routing: BrowserAudioRouting::Disabled,
        },
    );
    layer.transform = Transform {
        width: 64.0,
        height: 64.0,
        ..Transform::default()
    };
    layer
}

struct RecordingGpu(std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>);

impl Renderer for RecordingGpu {
    fn render_slide(&self, _: &Slide, _: u32, _: u32) -> Result<Frame, RenderError> {
        panic!("Browser must use the canvas GPU dispatch")
    }

    fn render_project(&self, _: &Project, _: usize) -> Result<Frame, RenderError> {
        panic!("unexpected GPU project entry")
    }

    fn render_dual(&self, _: &Project, _: usize) -> Result<DualFrames, RenderError> {
        panic!("unexpected GPU dual entry")
    }
}

impl CanvasRenderer for RecordingGpu {
    fn render_canvas(
        &self,
        _: &Slide,
        _: (u32, u32),
        _: (u32, u32),
        _: bool,
        frames: &HashMap<String, Frame>,
    ) -> Result<Frame, RenderError> {
        let actual = frames
            .get("browser")
            .expect("Browser frame at GPU dispatch");
        self.0
            .lock()
            .expect("dispatch log")
            .push(actual.data.clone());
        Frame::from_rgba(1, 1, vec![13, 33, 73, 255])
    }
}

#[test]
fn browser_gpu_eligible_plan_receives_the_same_straight_frame() {
    let mut slide = Slide::new("browser-scene", "Browser scene");
    slide.layers.push(browser_layer());
    let adapter = GpuAdapterInfo {
        name: "acceptance recording backend".into(),
        device_type: GpuDeviceType::Other,
        max_texture_dimension: 4096,
        backend: "recording".into(),
    };
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let compositor = CompositorRenderer::with_gpu_backend(
        Box::new(RecordingGpu(calls.clone())),
        adapter,
        RenderStyle::default(),
    );
    let frames = HashMap::from([("browser".to_owned(), premultiplied([128, 0, 0, 128]))]);
    let frame = compositor
        .render_canvas(&slide, (64, 64), (1, 1), false, &frames)
        .expect("dispatch the eligible browser scene");
    assert_eq!(frame.data, [13, 33, 73, 255]);
    assert_eq!(
        *calls.lock().expect("dispatch log"),
        vec![HALF_RED.to_vec()]
    );
}

#[test]
fn browser_premultiplied_transition_has_no_transparent_color_fringe() {
    let blend: fn(&Frame, &Frame, f32) -> Option<Frame> = blend_browser_transition;
    for (from, to, progress, expected) in [
        (CLEAR, RED, 0.5, HALF_RED),
        (RED, CLEAR, 0.5, HALF_RED),
        (CLEAR, RED, 0.0, CLEAR),
        (CLEAR, RED, 1.0, RED),
        (CLEAR, RED, -0.25, CLEAR),
        (CLEAR, RED, 1.25, RED),
        (CLEAR, CLEAR, 0.5, CLEAR),
        (RED, BLUE, 0.5, [128, 0, 128, 255]),
        (CLEAR, [255, 0, 0, 1], 0.25, CLEAR),
        ([255, 0, 0, 64], [0, 0, 255, 128], 0.5, [85, 0, 170, 96]),
    ] {
        let output = blend(&straight(from), &straight(to), progress).expect("blend valid frames");
        assert_eq!(output.data, expected);
    }
    for progress in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(blend(&straight(CLEAR), &straight(RED), progress).is_none());
    }
    let wrong_size = Frame::from_rgba(2, 1, vec![0; 8]).expect("different dimensions");
    assert!(blend(&wrong_size, &straight(RED), 0.5).is_none());
    let mut invalid = straight(RED);
    invalid.data.pop();
    assert!(blend(&invalid, &straight(RED), 0.5).is_none());
}
