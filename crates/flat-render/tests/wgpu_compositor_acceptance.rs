//! v0.4.0 B1 acceptance tests (locked from the S6 SPEC, G1..G30).
//!
//! `SoftwareRenderer` is the oracle. Tests that need a GPU adapter start with
//! `let Some(gpu) = gpu() else { return; };` and are skipped (with a `SKIP:` line) when no
//! adapter exists, unless `FLAT_RENDER_REQUIRE_GPU=1` is set.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use flat_core::{
    CropRect, Layer, LayerFilter, LayerFilterKind, LayerKind, Project, Slide, SmartZoomConfig,
    Transform, PRIVACY_GROUP,
};
use flat_render::{
    plan_frame, uniform_layouts, validate_shaders, validate_wgsl, BackendPreference,
    CanvasRenderer, CompositorRenderer, CpuReason, DualFrames, Frame, FramePath, GpuAdapterInfo,
    GpuDeviceType, GpuLimits, RenderError, RenderStyle, Renderer, RendererBackendKind,
    SoftwareRenderer, WgpuInitError, WgpuRenderer, SHADER_SOURCES,
};

// ---------------------------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------------------------

const MASK: [u8; 4] = [0x26, 0x2d, 0x3a, 255];
const RED: [u8; 4] = [255, 0, 0, 255];
const TOL_FLAT: i32 = 2;
const TOL_SOFT: i32 = 6;
const L8192: GpuLimits = GpuLimits {
    max_texture_dimension: 8192,
};

fn sw() -> SoftwareRenderer {
    SoftwareRenderer::new()
}

fn info8192() -> GpuAdapterInfo {
    GpuAdapterInfo {
        name: "stub".to_string(),
        backend: "stub".to_string(),
        device_type: GpuDeviceType::Other,
        max_texture_dimension: 8192,
    }
}

fn no_frames() -> HashMap<String, Frame> {
    HashMap::new()
}

fn max_diff(a: &Frame, b: &Frame) -> i32 {
    assert_eq!((a.width, a.height), (b.width, b.height), "frame sizes differ");
    a.data
        .iter()
        .zip(&b.data)
        .map(|(x, y)| (i32::from(*x) - i32::from(*y)).abs())
        .max()
        .unwrap_or(0)
}

/// Fraction of pixels where any channel differs by more than `tol`.
fn outliers(a: &Frame, b: &Frame, tol: i32) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height), "frame sizes differ");
    let total = a.data.len() / 4;
    if total == 0 {
        return 0.0;
    }
    let bad = a
        .data
        .chunks_exact(4)
        .zip(b.data.chunks_exact(4))
        .filter(|(p, q)| {
            p.iter()
                .zip(q.iter())
                .any(|(x, y)| (i32::from(*x) - i32::from(*y)).abs() > tol)
        })
        .count();
    bad as f64 / total as f64
}

fn close_flat(a: &Frame, b: &Frame) -> bool {
    outliers(a, b, TOL_FLAT) <= 0.002
}

fn close_soft(a: &Frame, b: &Frame) -> bool {
    outliers(a, b, TOL_SOFT) <= 0.01
}

fn expect_flat(label: &str, got: &Frame, oracle: &Frame) {
    assert!(
        close_flat(got, oracle),
        "{label}: differs from software ({:.4} outliers over {TOL_FLAT}, max diff {})",
        outliers(got, oracle, TOL_FLAT),
        max_diff(got, oracle)
    );
}

fn expect_soft(label: &str, got: &Frame, oracle: &Frame) {
    assert!(
        close_soft(got, oracle),
        "{label}: differs from software ({:.4} outliers over {TOL_SOFT}, max diff {})",
        outliers(got, oracle, TOL_SOFT),
        max_diff(got, oracle)
    );
}

/// Byte-for-byte equality without dumping megabytes of pixels on failure.
fn assert_bytes_eq(label: &str, got: &Frame, oracle: &Frame) {
    let same_size = (got.width, got.height) == (oracle.width, oracle.height);
    assert!(
        same_size,
        "{label}: size {}x{} != {}x{}",
        got.width, got.height, oracle.width, oracle.height
    );
    assert!(
        got.data == oracle.data,
        "{label}: bytes differ from software (max diff {})",
        max_diff(got, oracle)
    );
}

fn assert_px(frame: &Frame, x: i32, y: i32, expected: [u8; 4], tol: i32) {
    let got = frame
        .pixel(x, y)
        .unwrap_or_else(|| panic!("pixel ({x},{y}) outside {}x{}", frame.width, frame.height));
    for (channel, (g, e)) in got.iter().zip(expected).enumerate() {
        assert!(
            (i32::from(*g) - i32::from(e)).abs() <= tol,
            "pixel ({x},{y}) channel {channel}: got {got:?}, expected {expected:?} (tol {tol})"
        );
    }
}

fn is_all(frame: &Frame, color: [u8; 4]) -> bool {
    frame.is_valid() && frame.data.chunks_exact(4).all(|p| p == color)
}

fn px_frame(frame: &Frame, x: i32, y: i32) -> Frame {
    let px = frame
        .pixel(x, y)
        .unwrap_or_else(|| panic!("pixel ({x},{y}) outside {}x{}", frame.width, frame.height));
    Frame::from_rgba(1, 1, px.to_vec()).expect("1x1 frame")
}

/// `None` unless a usable adapter exists. Init failures other than "no adapter" always panic.
fn gpu() -> Option<WgpuRenderer> {
    match WgpuRenderer::try_new() {
        Ok(renderer) => Some(renderer),
        Err(err @ (WgpuInitError::NoAdapter | WgpuInitError::Limits(_))) => {
            let required = std::env::var("FLAT_RENDER_REQUIRE_GPU").is_ok_and(|v| v == "1");
            if required {
                panic!("FLAT_RENDER_REQUIRE_GPU=1 but no usable GPU: {err}");
            }
            eprintln!("SKIP: {err}");
            None
        }
        Err(err) => panic!("WgpuRenderer::try_new failed unexpectedly: {err}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Fixtures (built from the public flat-core API only)
// ---------------------------------------------------------------------------------------------

fn rect(x: f32, y: f32, w: f32, h: f32) -> Transform {
    Transform::new(x, y, w, h)
}

fn rect_z(x: f32, y: f32, w: f32, h: f32, z_index: i32) -> Transform {
    Transform {
        z_index,
        ..Transform::new(x, y, w, h)
    }
}

fn card(id: &str, color: &str, transform: Transform) -> Layer {
    let kind = LayerKind::ColorCard {
        color: color.to_string(),
    };
    Layer::new(id, id, kind).with_transform(transform)
}

fn privacy(mut layer: Layer) -> Layer {
    layer.group_id = Some(PRIVACY_GROUP.to_string());
    layer
}

fn with_filters(mut layer: Layer, kinds: Vec<LayerFilterKind>) -> Layer {
    layer.filters = kinds
        .into_iter()
        .enumerate()
        .map(|(i, kind)| LayerFilter {
            id: format!("f{i}"),
            enabled: true,
            kind,
        })
        .collect();
    layer
}

fn chroma_green() -> LayerFilterKind {
    LayerFilterKind::ChromaKey {
        key_color: "#00b140".to_string(),
        similarity: 0.1,
        smoothness: 0.1,
        spill: 0.2,
    }
}

fn correction(brightness: f32, contrast: f32, saturation: f32, gamma: f32) -> LayerFilterKind {
    LayerFilterKind::ColorCorrection {
        brightness,
        contrast,
        saturation,
        gamma,
    }
}

fn luma_key() -> LayerFilterKind {
    LayerFilterKind::LumaKey {
        luma_min: 0.2,
        luma_max: 1.0,
        luma_min_smooth: 0.0,
        luma_max_smooth: 0.0,
    }
}

fn slide(background: &str, layers: Vec<Layer>) -> Slide {
    let mut slide = Slide::new("s", "S");
    slide.background = background.to_string();
    slide.layers = layers;
    slide
}

fn project_for(slide: Slide, width: u32, height: u32) -> Project {
    let mut project = Project::new("p");
    project.canvas_width = width;
    project.canvas_height = height;
    project.dual_canvas.landscape.width = width;
    project.dual_canvas.landscape.height = height;
    project.dual_canvas.portrait.width = height;
    project.dual_canvas.portrait.height = width;
    project.slides.push(slide);
    project
}

/// 192x108, one rounded red card. Always eligible for the GPU path.
fn small_scene() -> Slide {
    let red = Transform {
        corner_radius: 20.0,
        ..rect_z(10.0, 10.0, 80.0, 60.0, 1)
    };
    slide("#000000", vec![card("card", "#ff0000", red)])
}

/// GPU-eligible scene using rounded corners, blur and the two supported filters.
fn gpu_scene() -> Slide {
    let rounded = Transform {
        corner_radius: 20.0,
        ..rect_z(10.0, 10.0, 80.0, 60.0, 1)
    };
    let blurred = Transform {
        blur_radius: 8.0,
        ..rect_z(100.0, 20.0, 60.0, 60.0, 2)
    };
    let keyed = with_filters(
        card("keyed", "#00b140", rect_z(20.0, 70.0, 50.0, 30.0, 3)),
        vec![chroma_green(), correction(0.0, 0.0, -1.0, 1.0)],
    );
    slide(
        "#101014",
        vec![
            card("round", "#ff0000", rounded),
            card("blur", "#ffffff", blurred),
            keyed,
        ],
    )
}

/// `gpu_scene` plus a privacy mask and a text layer (text is rasterised on the CPU).
fn rich_scene() -> Slide {
    let mut scene = gpu_scene();
    scene.layers.push(privacy(card(
        "mask",
        "#262d3a",
        rect_z(150.0, 60.0, 30.0, 40.0, 4),
    )));
    let text = LayerKind::Text {
        text: "HELLO".to_string(),
        font_family: None,
        font_size: 20.0,
        color: "#ffffff".to_string(),
    };
    scene
        .layers
        .push(Layer::new("text", "Text", text).with_transform(rect_z(4.0, 4.0, 100.0, 30.0, 5)));
    scene
}

fn layered_scene() -> Slide {
    slide(
        "#000000",
        vec![
            card("red", "#ff0000", rect_z(10.0, 10.0, 50.0, 50.0, 0)),
            card("green", "#00ff00", rect_z(30.0, 30.0, 50.0, 50.0, 1)),
            card("blue", "#0000ff", rect_z(50.0, 50.0, 40.0, 40.0, 2)),
        ],
    )
}

fn opacity_scene() -> Slide {
    let half = Transform {
        opacity: 0.5,
        ..rect(0.0, 0.0, 100.0, 100.0)
    };
    slide("#000000", vec![card("white", "#ffffff", half)])
}

/// Four colour quadrants covering a `w` x `h` canvas.
fn quadrant_cards(w: f32, h: f32) -> Vec<Layer> {
    let (hw, hh) = (w / 2.0, h / 2.0);
    vec![
        card("tl", "#ff0000", rect(0.0, 0.0, hw, hh)),
        card("tr", "#00ff00", rect(hw, 0.0, hw, hh)),
        card("bl", "#0000ff", rect(0.0, hh, hw, hh)),
        card("br", "#ffff00", rect(hw, hh, hw, hh)),
    ]
}

fn privacy_mask_slide(transform: Transform) -> Slide {
    let mask = privacy(card("mask", "#262d3a", transform));
    slide("#ffffff", vec![mask])
}

// Huge off-screen privacy-mask scenes (H1..H3). They must never reach the GPU.

enum HugeShape {
    Slide {
        width: u32,
        height: u32,
    },
    Canvas {
        source: (u32, u32),
        target: (u32, u32),
        cover: bool,
    },
}

struct Huge {
    slide: Slide,
    shape: HugeShape,
}

impl Huge {
    fn args(&self) -> ((u32, u32), (u32, u32), bool) {
        match self.shape {
            HugeShape::Slide { width, height } => ((width, height), (width, height), false),
            HugeShape::Canvas {
                source,
                target,
                cover,
            } => (source, target, cover),
        }
    }

    fn plan(&self, limits: &GpuLimits) -> FramePath {
        let (source, target, cover) = self.args();
        plan_frame(&self.slide, source, target, cover, &no_frames(), limits).expect("plan")
    }

    fn render<R: CanvasRenderer + ?Sized>(&self, renderer: &R) -> Frame {
        match self.shape {
            HugeShape::Slide { width, height } => renderer
                .render_slide(&self.slide, width, height)
                .expect("render_slide"),
            HugeShape::Canvas {
                source,
                target,
                cover,
            } => renderer
                .render_canvas(&self.slide, source, target, cover, &no_frames())
                .expect("render_canvas"),
        }
    }
}

fn h1_with_blur(blur_radius: f32) -> Huge {
    let transform = Transform {
        blur_radius,
        ..rect(-20_000.0, 0.0, 22_000.0, 108.0)
    };
    Huge {
        slide: privacy_mask_slide(transform),
        shape: HugeShape::Slide {
            width: 192,
            height: 108,
        },
    }
}

#[allow(non_snake_case)]
fn H1() -> Huge {
    h1_with_blur(0.0)
}

#[allow(non_snake_case)]
fn H2() -> Huge {
    Huge {
        slide: privacy_mask_slide(rect(-600_000.0, 0.0, 600_001.0, 1.0)),
        shape: HugeShape::Canvas {
            source: (1, 1),
            target: (1920, 1080),
            cover: true,
        },
    }
}

#[allow(non_snake_case)]
fn H3() -> Huge {
    let transform = Transform {
        crop: CropRect {
            left: 0.8,
            ..Default::default()
        },
        ..rect(-600_000.0, 0.0, 700_000.0, 1.0)
    };
    Huge {
        slide: privacy_mask_slide(transform),
        shape: HugeShape::Canvas {
            source: (1, 1),
            target: (1920, 1080),
            cover: true,
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Injected GPU backends
// ---------------------------------------------------------------------------------------------

fn counter() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

fn count(calls: &Arc<AtomicUsize>) -> usize {
    calls.load(Ordering::SeqCst)
}

trait Produce {
    fn produce(&self, width: u32, height: u32) -> Result<Frame, RenderError>;
}

macro_rules! gpu_stub {
    ($($ty:ty),+ $(,)?) => {$(
        impl Renderer for $ty {
            fn render_slide(
                &self,
                _slide: &Slide,
                width: u32,
                height: u32,
            ) -> Result<Frame, RenderError> {
                self.produce(width, height)
            }

            fn render_project(
                &self,
                project: &Project,
                _slide_index: usize,
            ) -> Result<Frame, RenderError> {
                self.produce(project.canvas_width.max(1), project.canvas_height.max(1))
            }

            fn render_dual(
                &self,
                project: &Project,
                _slide_index: usize,
            ) -> Result<DualFrames, RenderError> {
                let landscape = &project.dual_canvas.landscape;
                let portrait = &project.dual_canvas.portrait;
                Ok(DualFrames {
                    landscape: self.produce(landscape.width, landscape.height)?,
                    portrait: self.produce(portrait.width, portrait.height)?,
                })
            }
        }

        impl CanvasRenderer for $ty {
            fn render_canvas(
                &self,
                _slide: &Slide,
                _source_size: (u32, u32),
                target_size: (u32, u32),
                _cover: bool,
                _video_frames: &HashMap<String, Frame>,
            ) -> Result<Frame, RenderError> {
                self.produce(target_size.0, target_size.1)
            }
        }
    )+};
}

/// Always fails with `RenderError::Gpu("injected")`.
struct FailingGpu {
    calls: Arc<AtomicUsize>,
}

/// Returns a full-target red frame, whatever the scene is.
struct LeakyGpu {
    calls: Arc<AtomicUsize>,
}

/// Panics on every call.
struct PanickingGpu {
    calls: Arc<AtomicUsize>,
}

/// Returns a 1x1 frame regardless of the requested size.
struct WrongSizeGpu {
    calls: Arc<AtomicUsize>,
}

/// Follows a script: `true` succeeds with a full-target red frame, `false` fails.
struct ScriptedGpu {
    calls: Arc<AtomicUsize>,
    script: Mutex<VecDeque<bool>>,
}

impl ScriptedGpu {
    fn new(calls: Arc<AtomicUsize>, script: &[bool]) -> Self {
        Self {
            calls,
            script: Mutex::new(script.iter().copied().collect()),
        }
    }
}

impl Produce for FailingGpu {
    fn produce(&self, _width: u32, _height: u32) -> Result<Frame, RenderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(RenderError::Gpu("injected".into()))
    }
}

impl Produce for LeakyGpu {
    fn produce(&self, width: u32, height: u32) -> Result<Frame, RenderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Frame::filled(width, height, RED))
    }
}

impl Produce for PanickingGpu {
    fn produce(&self, _width: u32, _height: u32) -> Result<Frame, RenderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        panic!("injected panic");
    }
}

impl Produce for WrongSizeGpu {
    fn produce(&self, _width: u32, _height: u32) -> Result<Frame, RenderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Frame::filled(1, 1, RED))
    }
}

impl Produce for ScriptedGpu {
    fn produce(&self, width: u32, height: u32) -> Result<Frame, RenderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let succeed = self
            .script
            .lock()
            .expect("script lock")
            .pop_front()
            .expect("script exhausted");
        if succeed {
            Ok(Frame::filled(width, height, RED))
        } else {
            Err(RenderError::Gpu("scripted".into()))
        }
    }
}

gpu_stub!(FailingGpu, LeakyGpu, PanickingGpu, WrongSizeGpu, ScriptedGpu);

fn compositor_with<G: CanvasRenderer + 'static>(stub: G) -> CompositorRenderer {
    CompositorRenderer::with_gpu_backend(Box::new(stub), info8192(), RenderStyle::default())
}

/// `render_canvas` on the 192x108 scene space.
fn small_canvas<R: CanvasRenderer + ?Sized>(
    renderer: &R,
    scene: &Slide,
) -> Result<Frame, RenderError> {
    renderer.render_canvas(scene, (192, 108), (192, 108), false, &no_frames())
}

// ---------------------------------------------------------------------------------------------
// GPU-path helpers
// ---------------------------------------------------------------------------------------------

fn assert_gpu_plan(
    gpu: &WgpuRenderer,
    scene: &Slide,
    source: (u32, u32),
    target: (u32, u32),
    cover: bool,
) {
    let plan = plan_frame(scene, source, target, cover, &no_frames(), &gpu.limits());
    assert!(
        matches!(plan, Ok(FramePath::Gpu)),
        "scene must plan onto the GPU path, got {plan:?}"
    );
}

/// Renders on the GPU path, asserting the plan and that exactly one GPU frame completed.
fn gpu_render(
    gpu: &WgpuRenderer,
    scene: &Slide,
    source: (u32, u32),
    target: (u32, u32),
    cover: bool,
) -> Frame {
    assert_gpu_plan(gpu, scene, source, target, cover);
    let before = gpu.gpu_frame_count();
    let out = gpu
        .render_canvas(scene, source, target, cover, &no_frames())
        .expect("gpu render_canvas");
    assert_eq!(
        gpu.gpu_frame_count(),
        before + 1,
        "the GPU path must complete exactly one frame"
    );
    out
}

fn gpu_render_same(gpu: &WgpuRenderer, scene: &Slide, size: (u32, u32)) -> Frame {
    gpu_render(gpu, scene, size, size, false)
}

fn sw_render(scene: &Slide, source: (u32, u32), target: (u32, u32), cover: bool) -> Frame {
    sw().render_canvas(scene, source, target, cover, &no_frames())
        .expect("software render_canvas")
}

fn sw_render_same(scene: &Slide, size: (u32, u32)) -> Frame {
    sw_render(scene, size, size, false)
}

fn gpu_project(gpu: &WgpuRenderer, project: &Project) -> Frame {
    let size = (project.canvas_width, project.canvas_height);
    assert_gpu_plan(gpu, &project.slides[0], size, size, false);
    let before = gpu.gpu_frame_count();
    let out = gpu.render_project(project, 0).expect("gpu render_project");
    assert_eq!(
        gpu.gpu_frame_count(),
        before + 1,
        "render_project must complete exactly one GPU frame"
    );
    out
}

fn mapped_center(
    source: (u32, u32),
    target: (u32, u32),
    cover: bool,
    p: (f64, f64),
) -> (i32, i32) {
    let (src_w, src_h) = (f64::from(source.0), f64::from(source.1));
    let (dst_w, dst_h) = (f64::from(target.0), f64::from(target.1));
    let scale = if cover {
        (dst_w / src_w).max(dst_h / src_h)
    } else {
        (dst_w / src_w).min(dst_h / src_h)
    };
    let x = (dst_w - src_w * scale) / 2.0 + p.0 * scale;
    let y = (dst_h - src_h * scale) / 2.0 + p.1 * scale;
    (
        (x.round() as i32).clamp(0, target.0 as i32 - 1),
        (y.round() as i32).clamp(0, target.1 as i32 - 1),
    )
}

// =============================================================================================
// A. Always run (no GPU required)
// =============================================================================================

#[test]
fn shaders_validate_headless_with_naga() {
    let reports = validate_shaders().expect("embedded WGSL must validate");
    let names: Vec<&str> = reports.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["layer", "blur", "present"]);
    for report in &reports {
        for entry in ["fs_main", "vs_main"] {
            assert!(
                report.entry_points.iter().any(|e| e == entry),
                "{} is missing entry point {entry}: {:?}",
                report.name,
                report.entry_points
            );
        }
    }
}

#[test]
fn shader_sources_are_embedded_wgsl_files() {
    assert_eq!(SHADER_SOURCES.len(), 3);
    for (src, name) in SHADER_SOURCES.iter().zip(["layer", "blur", "present"]) {
        assert_eq!(src.name, name);
        assert_eq!(src.file, format!("{name}.wgsl"));
        assert!(!src.source.trim().is_empty(), "{name} source is empty");
        assert!(src.source.contains("fn vs_main"), "{name} lacks fn vs_main");
        assert!(src.source.contains("fn fs_main"), "{name} lacks fn fs_main");
    }
}

#[test]
fn uniform_layouts_match_rust_structs() {
    let reports = validate_shaders().expect("embedded WGSL must validate");
    let layouts = uniform_layouts();
    let mut names = BTreeSet::new();
    for report in &reports {
        for uniform in &report.uniforms {
            names.insert(uniform.name.as_str());
            let expected = layouts
                .iter()
                .find(|l| l.name == uniform.name)
                .unwrap_or_else(|| panic!("no Rust mirror for {}", uniform.name));
            assert_eq!(uniform, expected, "layout mismatch for {}", uniform.name);
            assert!(uniform.size > 0, "{} has zero size", uniform.name);
            assert_eq!((uniform.size & 15), 0, "{} size not 16-aligned", uniform.name);
            assert!(!uniform.fields.is_empty(), "{} has no fields", uniform.name);
            assert!(
                uniform.fields.windows(2).all(|w| w[0].offset < w[1].offset),
                "{} offsets are not strictly increasing",
                uniform.name
            );
        }
    }
    assert_eq!(
        names,
        BTreeSet::from(["BlurUniforms", "LayerUniforms", "PresentUniforms"])
    );
}

#[test]
fn invalid_wgsl_is_rejected_by_validator() {
    let syntax = validate_wgsl("bad", "fn main( {").expect_err("syntax error must be rejected");
    assert_eq!(syntax.shader, "bad");

    let type_error = "fn f() -> f32 { return vec2<f32>(0.0); }";
    assert!(validate_wgsl("typed", type_error).is_err());

    let minimal = "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }";
    let report = validate_wgsl("minimal", minimal).expect("minimal shader is valid");
    assert_eq!(report.entry_points, ["fs_main"]);
}

#[test]
fn renderer_types_are_send_and_sync() {
    fn ok<T: Send + Sync>() {}
    ok::<WgpuRenderer>();
    ok::<CompositorRenderer>();
    ok::<SoftwareRenderer>();
}

#[test]
fn backend_preference_parses_env_values() {
    use BackendPreference::{Auto, ForceSoftware, PreferWgpu};
    assert_eq!(BackendPreference::from_env_value(None), Auto);
    assert_eq!(BackendPreference::from_env_value(Some("auto")), Auto);
    assert_eq!(BackendPreference::from_env_value(Some(" Software ")), ForceSoftware);
    assert_eq!(BackendPreference::from_env_value(Some("WGPU")), PreferWgpu);
    assert_eq!(BackendPreference::from_env_value(Some("bogus")), Auto);
    assert_eq!(BackendPreference::from_env_value(Some("")), Auto);
    assert_eq!(BackendPreference::ENV_VAR, "FLAT_STREAM_RENDERER");
    assert_eq!(RendererBackendKind::Wgpu.as_str(), "wgpu");
    assert_eq!(RendererBackendKind::Software.as_str(), "software");
}

#[test]
fn plan_rejects_unsupported_canvas_before_allocation() {
    let empty = slide("#000000", Vec::new());
    for target in [
        (7681, 100),
        (100, 7681),
        (4321, 4321),
        (16_384, 16_384),
        (0, 10),
        (10, 0),
    ] {
        let plan = plan_frame(&empty, target, target, false, &no_frames(), &L8192);
        assert!(
            matches!(
                plan,
                Err(RenderError::InvalidDimensions { width, height })
                    if (width, height) == target
            ),
            "{target:?} must be rejected with its own size, got {plan:?}"
        );
    }
    for target in [(1, 7680), (7680, 1), (7680, 4320)] {
        let plan = plan_frame(&empty, target, target, false, &no_frames(), &L8192);
        assert!(
            matches!(plan, Ok(FramePath::Gpu)),
            "{target:?} must plan onto the GPU, got {plan:?}"
        );
    }
}

#[test]
fn plan_delegates_huge_privacy_masks_to_software() {
    let unbounded = GpuLimits {
        max_texture_dimension: u32::MAX,
    };
    assert_eq!(unbounded.effective_max_dim(), 8192);
    for limits in [L8192, unbounded] {
        for (name, scene) in [("H1", H1()), ("H2", H2()), ("H3", H3())] {
            assert_eq!(
                scene.plan(&limits),
                FramePath::Software(CpuReason::LayerExceedsGpuLimit),
                "{name} with {limits:?}"
            );
        }
    }
}

#[test]
fn plan_bounds_textures_by_device_limits() {
    let full = |w: f32, h: f32, blur_radius: f32| {
        let transform = Transform {
            blur_radius,
            ..Transform::full_canvas(w, h)
        };
        slide("#000000", vec![card("full", "#ff0000", transform)])
    };
    let planned = |scene: &Slide, size: (u32, u32), limits: GpuLimits| {
        plan_frame(scene, size, size, false, &no_frames(), &limits).expect("plan")
    };

    let uhd = full(3840.0, 2160.0, 0.0);
    let limits = |max_texture_dimension| GpuLimits { max_texture_dimension };
    assert_eq!(
        planned(&uhd, (3840, 2160), limits(2048)),
        FramePath::Software(CpuReason::CanvasExceedsGpuLimit)
    );
    assert_eq!(planned(&uhd, (3840, 2160), limits(4096)), FramePath::Gpu);

    let full_8k = full(7680.0, 4320.0, 0.0);
    assert_eq!(planned(&full_8k, (7680, 4320), L8192), FramePath::Gpu);
    let blurred_8k = full(7680.0, 4320.0, 8.0);
    assert_eq!(
        planned(&blurred_8k, (7680, 4320), L8192),
        FramePath::Software(CpuReason::LayerExceedsGpuLimit)
    );

    let screen = Layer::new(
        "scr",
        "scr",
        LayerKind::Screen {
            source_id: "scr".to_string(),
        },
    )
    .with_transform(Transform::full_canvas(1920.0, 1080.0));
    let scene = slide("#000000", vec![screen]);
    let plan_with = |frame: Frame| {
        let frames = HashMap::from([("scr".to_string(), frame)]);
        plan_frame(&scene, (1920, 1080), (1920, 1080), false, &frames, &limits(4096))
            .expect("plan")
    };
    assert_eq!(
        plan_with(Frame::filled(5000, 10, [0, 0, 0, 255])),
        FramePath::Software(CpuReason::SourceFrameUnsupported)
    );
    assert_eq!(plan_with(Frame::filled(1280, 720, [0, 0, 0, 255])), FramePath::Gpu);
}

#[test]
fn plan_delegates_unsupported_filters_and_degenerate_geometry() {
    let size = (192, 108);
    let base = || card("c", "#ff0000", Transform::full_canvas(192.0, 108.0));
    let plan_of = |layer: Layer, source: (u32, u32)| {
        let scene = slide("#000000", vec![layer]);
        plan_frame(&scene, source, size, false, &no_frames(), &L8192).expect("plan")
    };

    assert_eq!(
        plan_of(with_filters(base(), vec![luma_key()]), size),
        FramePath::Software(CpuReason::UnsupportedFilter)
    );
    assert_eq!(
        plan_of(
            with_filters(base(), vec![chroma_green(), correction(0.1, 0.0, 0.0, 1.0)]),
            size
        ),
        FramePath::Gpu
    );
    let nine = (0..9).map(|_| correction(0.1, 0.0, 0.0, 1.0)).collect();
    assert_eq!(
        plan_of(with_filters(base(), nine), size),
        FramePath::Software(CpuReason::UnsupportedFilter)
    );
    assert_eq!(
        plan_of(privacy(with_filters(base(), vec![luma_key()])), size),
        FramePath::Gpu
    );
    assert_eq!(
        plan_of(base(), (0, 0)),
        FramePath::Software(CpuReason::NonFiniteGeometry)
    );
}

#[test]
fn software_backend_is_byte_identical_to_software_renderer() {
    let c = CompositorRenderer::software();
    assert_eq!(c.backend_kind(), RendererBackendKind::Software);
    let info = c.info();
    assert_eq!(info.kind, RendererBackendKind::Software);
    assert!(info.adapter.is_none());
    assert_eq!(info.fallback_reason.as_deref(), Some("forced"));
    assert_eq!(info.gpu_error_count, 0);

    let scene = rich_scene();
    let project = project_for(scene.clone(), 192, 108);
    let oracle = sw();

    assert_bytes_eq(
        "render_slide",
        &c.render_slide(&scene, 192, 108).unwrap(),
        &oracle.render_slide(&scene, 192, 108).unwrap(),
    );
    assert_bytes_eq(
        "render_project",
        &c.render_project(&project, 0).unwrap(),
        &oracle.render_project(&project, 0).unwrap(),
    );
    let dual = c.render_dual(&project, 0).unwrap();
    let expected = oracle.render_dual(&project, 0).unwrap();
    assert_bytes_eq("dual landscape", &dual.landscape, &expected.landscape);
    assert_bytes_eq("dual portrait", &dual.portrait, &expected.portrait);
    for cover in [true, false] {
        let got = c
            .render_canvas(&scene, (192, 108), (108, 192), cover, &no_frames())
            .unwrap();
        let want = oracle
            .render_canvas(&scene, (192, 108), (108, 192), cover, &no_frames())
            .unwrap();
        assert_bytes_eq(&format!("render_canvas cover={cover}"), &got, &want);
    }
}

#[test]
fn auto_backend_never_fails_and_reports_consistently() {
    let scene = small_scene();
    for preference in [
        BackendPreference::Auto,
        BackendPreference::PreferWgpu,
        BackendPreference::ForceSoftware,
    ] {
        let c = CompositorRenderer::new(preference);
        let info = c.info();
        let is_wgpu = info.kind == RendererBackendKind::Wgpu;
        assert_eq!(is_wgpu, info.adapter.is_some(), "{preference:?}: adapter");
        assert_eq!(is_wgpu, info.fallback_reason.is_none(), "{preference:?}: reason");
        assert_eq!(c.backend_kind(), info.kind, "{preference:?}: backend_kind");
        if preference == BackendPreference::ForceSoftware {
            assert_eq!(info.kind, RendererBackendKind::Software);
        }
        let frame = c.render_slide(&scene, 192, 108).expect("render_slide");
        assert_eq!((frame.width, frame.height), (192, 108), "{preference:?}");
        assert!(matches!(
            c.render_slide(&scene, 0, 10),
            Err(RenderError::InvalidDimensions { .. })
        ));
    }
}

#[test]
fn runtime_gpu_error_falls_back_to_software_for_same_frame() {
    let calls = counter();
    let c = compositor_with(FailingGpu {
        calls: calls.clone(),
    });
    let scene = small_scene();
    let out = small_canvas(&c, &scene).expect("fallback must succeed");
    assert_bytes_eq("fallback", &out, &small_canvas(&sw(), &scene).unwrap());
    assert_eq!(count(&calls), 1);
    let info = c.info();
    assert_eq!(info.kind, RendererBackendKind::Wgpu);
    assert_eq!(info.gpu_error_count, 1);
    let last = info.last_gpu_error.expect("last_gpu_error is recorded");
    assert!(last.contains("injected"), "last_gpu_error was {last:?}");
}

#[test]
fn repeated_gpu_errors_demote_backend_permanently() {
    let scene = small_scene();
    let expected = small_canvas(&sw(), &scene).unwrap();

    let calls = counter();
    let c = compositor_with(FailingGpu {
        calls: calls.clone(),
    });
    for round in 1..=3 {
        let out = small_canvas(&c, &scene).expect("fallback must succeed");
        assert_bytes_eq(&format!("failing round {round}"), &out, &expected);
    }
    let info = c.info();
    assert_eq!(info.kind, RendererBackendKind::Software);
    assert!(info.adapter.is_none());
    let reason = info.fallback_reason.expect("demotion records a reason");
    assert!(reason.contains("injected"), "fallback_reason was {reason:?}");
    assert_eq!(info.gpu_error_count, 3);
    assert_eq!(count(&calls), 3);
    let fourth = small_canvas(&c, &scene).expect("software after demotion");
    assert_bytes_eq("after demotion", &fourth, &expected);
    assert_eq!(count(&calls), 3, "a demoted backend must never be called again");

    // Successes reset the consecutive-error streak, so this never demotes.
    let calls = counter();
    let script = [false, false, true, false, false];
    let c = compositor_with(ScriptedGpu::new(calls.clone(), &script));
    for round in 0..script.len() {
        let out = small_canvas(&c, &scene).expect("render");
        if round == 2 {
            assert!(is_all(&out, RED), "the successful GPU frame must be used");
            assert_eq!((out.width, out.height), (192, 108));
        } else {
            assert_bytes_eq(&format!("scripted round {round}"), &out, &expected);
        }
    }
    let info = c.info();
    assert_eq!(info.kind, RendererBackendKind::Wgpu);
    assert_eq!(info.gpu_error_count, 4);
    assert_eq!(count(&calls), 5);
}

#[test]
fn gpu_panic_is_contained_and_demotes_immediately() {
    let calls = counter();
    let c = compositor_with(PanickingGpu {
        calls: calls.clone(),
    });
    let scene = small_scene();
    let expected = small_canvas(&sw(), &scene).unwrap();
    let out = small_canvas(&c, &scene).expect("panic must be contained");
    assert_bytes_eq("after panic", &out, &expected);
    let info = c.info();
    assert_eq!(info.kind, RendererBackendKind::Software);
    assert_eq!(info.gpu_error_count, 1);
    assert_eq!(count(&calls), 1);
    let again = small_canvas(&c, &scene).expect("software after demotion");
    assert_bytes_eq("second render", &again, &expected);
    assert_eq!(count(&calls), 1, "a demoted backend must never be called again");
}

#[test]
fn invalid_gpu_output_is_discarded() {
    let calls = counter();
    let c = compositor_with(WrongSizeGpu {
        calls: calls.clone(),
    });
    let scene = small_scene();
    let out = c.render_slide(&scene, 192, 108).expect("wrong size must fall back");
    let expected = sw().render_slide(&scene, 192, 108).unwrap();
    assert_bytes_eq("wrong-size fallback", &out, &expected);
    assert_eq!((out.width, out.height), (192, 108));
    assert_eq!(c.info().gpu_error_count, 1);
}

#[test]
fn non_gpu_errors_propagate_and_never_reach_gpu() {
    let calls = counter();
    let c = compositor_with(LeakyGpu {
        calls: calls.clone(),
    });
    let scene = small_scene();
    for target in [(16_384, 16_384), (7681, 100)] {
        let result = c.render_canvas(&scene, target, target, false, &no_frames());
        assert!(
            matches!(result, Err(RenderError::InvalidDimensions { .. })),
            "{target:?} must be rejected"
        );
    }
    assert!(matches!(
        c.render_slide(&scene, 0, 10),
        Err(RenderError::InvalidDimensions { .. })
    ));
    let mut project = Project::new("one");
    project.slides.push(scene);
    assert!(matches!(
        c.render_project(&project, 5),
        Err(RenderError::SlideOutOfRange { index: 5, len: 1 })
    ));
    assert!(matches!(
        c.render_dual(&project, 5),
        Err(RenderError::SlideOutOfRange { index: 5, len: 1 })
    ));
    assert_eq!(count(&calls), 0, "rejected requests must not reach the backend");
    let info = c.info();
    assert_eq!(info.gpu_error_count, 0);
    assert_eq!(info.kind, RendererBackendKind::Wgpu);
}

#[test]
fn leaky_gpu_backend_cannot_bypass_privacy_routing() {
    let calls = counter();
    let c = compositor_with(LeakyGpu {
        calls: calls.clone(),
    });
    for (name, scene) in [("H1", H1()), ("H2", H2()), ("H3", H3())] {
        let out = scene.render(&c);
        assert_bytes_eq(name, &out, &scene.render(&sw()));
        if name != "H3" {
            assert!(is_all(&out, MASK), "{name} must be fully masked");
        }
    }
    assert_eq!(count(&calls), 0, "huge masks must never reach the GPU backend");

    // Control: a GPU-eligible scene does dispatch to the backend.
    let out = small_canvas(&c, &small_scene()).expect("control render");
    assert!(is_all(&out, RED), "control scene must come from the GPU backend");
    assert_eq!(count(&calls), 1);
}

// =============================================================================================
// B. GPU dependent (skipped without an adapter, see `gpu()`)
// =============================================================================================

#[test]
fn gpu_solid_layers_respect_z_order_and_opacity() {
    let Some(gpu) = gpu() else { return; };
    let size = (100, 100);

    let layered = layered_scene();
    let out = gpu_render_same(&gpu, &layered, size);
    assert_px(&out, 55, 55, [0, 0, 255, 255], TOL_FLAT);
    assert_px(&out, 35, 35, [0, 255, 0, 255], TOL_FLAT);
    assert_px(&out, 15, 15, [255, 0, 0, 255], TOL_FLAT);
    assert_px(&out, 5, 95, [0, 0, 0, 255], TOL_FLAT);
    expect_flat("layered", &out, &sw_render_same(&layered, size));

    let translucent = opacity_scene();
    let out = gpu_render_same(&gpu, &translucent, size);
    assert_px(&out, 50, 50, [128, 128, 128, 255], TOL_FLAT);
    expect_flat("opacity", &out, &sw_render_same(&translucent, size));
}

#[test]
fn gpu_rounded_corners_match_software() {
    let Some(gpu) = gpu() else { return; };
    let rounded = Transform {
        corner_radius: 20.0,
        ..rect(10.0, 10.0, 80.0, 60.0)
    };
    let scene = slide("#000000", vec![card("card", "#ff0000", rounded)]);
    let size = (100, 80);
    let out = gpu_render_same(&gpu, &scene, size);
    assert_px(&out, 50, 40, RED, TOL_FLAT);
    assert_px(&out, 10, 10, [0, 0, 0, 255], TOL_FLAT);
    assert_px(&out, 50, 11, RED, TOL_FLAT);
    expect_soft("rounded", &out, &sw_render_same(&scene, size));
}

#[test]
fn gpu_chroma_key_and_color_correction_match_software_in_order() {
    let Some(gpu) = gpu() else { return; };
    let size = (64, 64);
    let keyed_scene = |filters: Vec<LayerFilterKind>| {
        let layer = with_filters(
            card("keyed", "#00b140", rect(16.0, 16.0, 32.0, 32.0)),
            filters,
        );
        slide("#ff0000", vec![layer])
    };

    let desaturate = || correction(0.0, 0.0, -1.0, 1.0);
    let key_then_gray = keyed_scene(vec![chroma_green(), desaturate()]);
    let out = gpu_render_same(&gpu, &key_then_gray, size);
    assert_px(&out, 32, 32, RED, TOL_FLAT);
    expect_soft("chroma then correction", &out, &sw_render_same(&key_then_gray, size));

    let gray_then_key = keyed_scene(vec![desaturate(), chroma_green()]);
    let out = gpu_render_same(&gpu, &gray_then_key, size);
    assert_px(&out, 32, 32, [131, 131, 131, 255], 3);
    expect_soft("correction then chroma", &out, &sw_render_same(&gray_then_key, size));

    // (brightness, contrast, saturation, gamma) -> expected colour of #4000ff.
    let cases = [
        ((0.2, 0.0, 0.0, 1.0), [115, 51, 255]),
        ((0.0, -1.0, 0.0, 1.0), [128, 128, 128]),
        ((0.0, 0.0, -1.0, 1.0), [32, 32, 32]),
        ((0.0, 0.0, 0.0, 2.0), [128, 0, 255]),
    ];
    for ((brightness, contrast, saturation, gamma), [r, g, b]) in cases {
        let layer = with_filters(
            card("c", "#4000ff", Transform::full_canvas(64.0, 64.0)),
            vec![correction(brightness, contrast, saturation, gamma)],
        );
        let scene = slide("#000000", vec![layer]);
        let out = gpu_render_same(&gpu, &scene, size);
        let label = format!("correction {brightness}/{contrast}/{saturation}/{gamma}");
        assert_px(&out, 32, 32, [r, g, b, 255], TOL_FLAT);
        expect_soft(&label, &out, &sw_render_same(&scene, size));
    }
}

#[test]
fn gpu_privacy_masks_ignore_filters() {
    let Some(gpu) = gpu() else { return; };
    let size = (64, 64);

    let green = privacy(with_filters(
        card("mask", "#00b140", rect(16.0, 16.0, 32.0, 32.0)),
        vec![chroma_green()],
    ));
    let scene = slide("#ff0000", vec![green]);
    let out = gpu_render_same(&gpu, &scene, size);
    assert_eq!(out.pixel(32, 32), Some([0, 177, 64, 255]), "chroma key must not apply");

    let black = privacy(with_filters(
        card("mask", "#000000", rect(16.0, 16.0, 32.0, 32.0)),
        vec![
            luma_key(),
            LayerFilterKind::ColorKey {
                key_color: [0, 0, 0],
                similarity: 0.5,
                smoothness: 0.1,
            },
        ],
    ));
    let scene = slide("#ff0000", vec![black]);
    let out = gpu_render_same(&gpu, &scene, size);
    assert_eq!(out.pixel(32, 32), Some([0, 0, 0, 255]), "luma/color key must not apply");
}

#[test]
fn gpu_blur_matches_software_gaussian() {
    let Some(gpu) = gpu() else { return; };
    let blurred = Transform {
        blur_radius: 8.0,
        ..rect(20.0, 20.0, 60.0, 60.0)
    };
    let scene = slide("#000000", vec![card("card", "#ff0000", blurred)]);
    let size = (100, 100);
    let out = gpu_render_same(&gpu, &scene, size);
    let outside = out.pixel(17, 50).expect("pixel");
    assert!(outside[0] > 0, "blur must bleed outside the layer: {outside:?}");
    assert_px(&out, 50, 50, RED, TOL_FLAT);
    assert_px(&out, 2, 2, [0, 0, 0, 255], TOL_FLAT);
    expect_soft("blur", &out, &sw_render_same(&scene, size));
}

#[test]
fn gpu_crop_and_cover_reframe_match_software() {
    let Some(gpu) = gpu() else { return; };
    let source = (1920, 1080);
    let mut layers = quadrant_cards(1920.0, 1080.0);
    let cropped = Transform {
        crop: CropRect {
            left: 0.25,
            top: 0.1,
            right: 0.1,
            bottom: 0.2,
        },
        ..rect_z(480.0, 270.0, 960.0, 540.0, 1)
    };
    layers.push(card("cropped", "#ff00ff", cropped));
    let scene = slide("#000000", layers);

    let centers = [(480.0, 270.0), (1440.0, 270.0), (480.0, 810.0), (1440.0, 810.0)];
    for (target, cover) in [
        ((1080, 1920), true),
        ((1080, 1920), false),
        ((1280, 720), false),
    ] {
        let got = gpu_render(&gpu, &scene, source, target, cover);
        let want = sw_render(&scene, source, target, cover);
        expect_flat(&format!("{target:?} cover={cover}"), &got, &want);
        for center in centers {
            let (x, y) = mapped_center(source, target, cover, center);
            let diff = max_diff(&px_frame(&got, x, y), &px_frame(&want, x, y));
            assert!(
                diff <= TOL_FLAT,
                "{target:?} cover={cover}: quadrant centre ({x},{y}) differs by {diff}"
            );
        }
    }
}

#[test]
fn gpu_smart_zoom_matches_apply_smart_zoom() {
    let Some(gpu) = gpu() else { return; };
    let scene = slide("#000000", quadrant_cards(320.0, 180.0));
    let mut project = project_for(scene.clone(), 320, 180);
    let zoom = SmartZoomConfig {
        enabled: true,
        scale: 2.0,
        focus_x: 0.25,
        focus_y: 0.75,
        ..SmartZoomConfig::default()
    };
    project.smart_zoom = zoom;

    let zoomed = gpu_project(&gpu, &project);
    let oracle = sw().render_project(&project, 0).unwrap();
    expect_flat("smart zoom", &zoomed, &oracle);
    assert_px(&zoomed, 160, 90, [0, 0, 255, 255], TOL_FLAT);

    // No-op configurations must equal the un-zoomed render.
    let plain = gpu.render_slide(&scene, 320, 180).expect("plain render");
    for noop in [
        SmartZoomConfig {
            enabled: false,
            ..zoom
        },
        SmartZoomConfig {
            scale: 1.0,
            ..zoom
        },
    ] {
        project.smart_zoom = noop;
        let out = gpu_project(&gpu, &project);
        assert!(max_diff(&out, &plain) <= TOL_FLAT, "{noop:?} must not zoom");
    }

    project.smart_zoom = zoom;
    let before = gpu.gpu_frame_count();
    let dual = gpu.render_dual(&project, 0).expect("gpu render_dual");
    assert!(gpu.gpu_frame_count() > before, "render_dual must use the GPU path");
    let want = sw().render_dual(&project, 0).unwrap();
    assert_eq!((dual.landscape.width, dual.landscape.height), (320, 180));
    assert_eq!((dual.portrait.width, dual.portrait.height), (180, 320));
    assert_eq!(
        (dual.landscape.width, dual.landscape.height),
        (want.landscape.width, want.landscape.height)
    );
    assert_eq!(
        (dual.portrait.width, dual.portrait.height),
        (want.portrait.width, want.portrait.height)
    );
    expect_flat("dual landscape", &dual.landscape, &want.landscape);
    expect_flat("dual portrait", &dual.portrait, &want.portrait);
}

#[test]
fn gpu_small_privacy_mask_is_pixel_exact() {
    let Some(gpu) = gpu() else { return; };
    let secret = card("secret", "#ffffff", Transform::full_canvas(192.0, 108.0));
    let mask = privacy(card("mask", "#262d3a", rect(-10.0, -10.0, 300.0, 200.0)));
    let scene = slide("#000000", vec![secret, mask]);
    let out = gpu_render_same(&gpu, &scene, (192, 108));
    let bad = out.data.chunks_exact(4).filter(|p| *p != MASK).count();
    assert_eq!(bad, 0, "{bad} pixels differ from the mask colour");
}

#[test]
fn gpu_huge_offscreen_privacy_masks_are_byte_identical_to_software() {
    let Some(gpu) = gpu() else { return; };
    let before = gpu.gpu_frame_count();
    for (name, scene) in [("H1", H1()), ("H2", H2()), ("H3", H3())] {
        let out = scene.render(&gpu);
        assert_bytes_eq(name, &out, &scene.render(&sw()));
        if name != "H3" {
            assert!(is_all(&out, MASK), "{name} must be fully masked");
        }
    }

    let blurred = h1_with_blur(8.0);
    let out = blurred.render(&gpu);
    assert_bytes_eq("H1 blurred", &out, &blurred.render(&sw()));
    for y in 16..92 {
        for x in 0..192 {
            assert_eq!(out.pixel(x, y), Some(MASK), "blurred mask at ({x},{y})");
        }
    }
    assert_eq!(gpu.gpu_frame_count(), before, "huge masks must not use the GPU path");
}

#[test]
fn gpu_rejects_unsupported_dimensions_without_allocation() {
    let Some(gpu) = gpu() else { return; };
    let scene = small_scene();
    let before = gpu.gpu_frame_count();

    for target in [(7681, 100), (100, 7681), (4321, 4321), (16_384, 16_384)] {
        let result = gpu.render_canvas(&scene, target, target, false, &no_frames());
        assert!(
            matches!(result, Err(RenderError::InvalidDimensions { .. })),
            "{target:?} must be rejected"
        );
    }
    assert!(matches!(
        gpu.render_slide(&scene, 0, 10),
        Err(RenderError::InvalidDimensions { .. })
    ));

    let mut big = Project::new("big");
    big.canvas_width = 16_384;
    big.canvas_height = 16_384;
    big.dual_canvas.landscape.width = 16_384;
    big.dual_canvas.landscape.height = 16_384;
    big.slides.push(scene.clone());
    assert!(matches!(
        gpu.render_project(&big, 0),
        Err(RenderError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        gpu.render_dual(&big, 0),
        Err(RenderError::InvalidDimensions { .. })
    ));

    let mut one = Project::new("one");
    one.slides.push(scene.clone());
    assert!(matches!(
        gpu.render_project(&one, 5),
        Err(RenderError::SlideOutOfRange { .. })
    ));
    assert_eq!(gpu.gpu_frame_count(), before, "rejected requests must not render");

    for target in [(1, 7680), (7680, 1)] {
        let result = gpu.render_canvas(&scene, target, target, false, &no_frames());
        assert!(result.is_ok(), "{target:?} is within the supported canvas");
    }
}

#[test]
fn gpu_render_is_deterministic_and_handles_odd_sizes() {
    let Some(gpu) = gpu() else { return; };
    let scene = gpu_scene();

    let first = gpu_render_same(&gpu, &scene, (192, 108));
    for run in 2..=3 {
        let again = gpu_render_same(&gpu, &scene, (192, 108));
        assert_bytes_eq(&format!("run {run}"), &again, &first);
    }

    let sizes = [(101, 67), (640, 360), (101, 67)];
    let outputs: Vec<Frame> = sizes
        .iter()
        .map(|&size| gpu_render_same(&gpu, &scene, size))
        .collect();
    for (out, size) in outputs.iter().zip(sizes) {
        assert_eq!((out.width, out.height), size);
        assert_eq!(out.data.len(), size.0 as usize * size.1 as usize * 4);
        expect_soft(&format!("{size:?}"), out, &sw_render_same(&scene, size));
    }
    assert_bytes_eq("no ghosting after resize", &outputs[2], &outputs[0]);
}

#[test]
fn compositor_prefers_wgpu_when_adapter_exists() {
    let Some(gpu) = gpu() else { return; };
    let c = CompositorRenderer::new(BackendPreference::PreferWgpu);
    assert_eq!(c.backend_kind(), RendererBackendKind::Wgpu);
    let adapter = c.info().adapter.expect("a wgpu backend reports its adapter");
    assert!(adapter.max_texture_dimension >= 2048);

    let size = (100, 100);
    let scene = layered_scene();
    let via_compositor = small_canvas_at(&c, &scene, size);
    expect_flat("compositor vs gpu", &via_compositor, &gpu_render_same(&gpu, &scene, size));
    expect_flat("compositor vs software", &via_compositor, &sw_render_same(&scene, size));
    assert_eq!(c.info().gpu_error_count, 0);

    assert_bytes_eq("H1 stays on the CPU", &H1().render(&c), &H1().render(&sw()));
}

fn small_canvas_at<R: CanvasRenderer + ?Sized>(
    renderer: &R,
    scene: &Slide,
    size: (u32, u32),
) -> Frame {
    renderer
        .render_canvas(scene, size, size, false, &no_frames())
        .expect("render_canvas")
}

#[test]
fn gpu_japanese_text_matches_software_with_opacity() {
    let Some(gpu) = gpu() else { return; };
    let kind = LayerKind::Text {
        text: "配信・テスト\nか\u{3099} AV".into(),
        font_family: Some("DejaVu Sans".into()),
        font_size: 24.0,
        color: "#ffffff".into(),
    };
    let layer = Layer::new("text", "Text", kind).with_transform(Transform {
        opacity: 0.5,
        ..rect(0.0, 0.0, 192.0, 80.0)
    });
    let scene = slide("#000000", vec![layer]);
    let size = (192, 80);
    let out = gpu_render_same(&gpu, &scene, size);
    assert!(out.data.chunks_exact(4).any(|p| p[0] > 40));
    assert!(out.data.chunks_exact(4).all(|p| p[0] <= 129));
    expect_flat("Japanese text", &out, &sw_render_same(&scene, size));
}
