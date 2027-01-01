use crate::{
    renderer::{capture, draw_order, geometry},
    *,
};
use flat_core::{LayerFilterKind, Project, Slide};
use std::{
    collections::HashMap,
    fmt,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::Mutex,
};

pub const GPU_MAX_TEXTURE_DIM: u32 = 8192;
pub const GPU_MIN_TEXTURE_DIM: u32 = 2048;
pub const GPU_MAX_LAYER_PIXELS: u64 = 7680 * 4320; // 33_177_600
pub const GPU_COORD_GUARD: f64 = 1_048_576.0; // 2^20
pub const MAX_GPU_FILTERS: usize = 8;
pub const GPU_ERROR_DEMOTE_THRESHOLD: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuLimits {
    pub max_texture_dimension: u32,
}
impl GpuLimits {
    pub fn effective_max_dim(&self) -> u32 {
        self.max_texture_dimension.min(GPU_MAX_TEXTURE_DIM)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CpuReason {
    CanvasExceedsGpuLimit,
    LayerExceedsGpuLimit,
    SourceFrameUnsupported,
    UnsupportedFilter,
    NonFiniteGeometry,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FramePath {
    Gpu,
    Software(CpuReason),
}

/// Sample dynamic layers once, including across both canvases and GPU fallback.
#[derive(Clone, Copy)]
pub struct WidgetSnapshot<'a> {
    pub subtitle_style: flat_core::SubtitleStyle,
    pub now_ms: u64,
    pub comment: Option<&'a flat_core::CommentItem>,
}

impl<'a> WidgetSnapshot<'a> {
    pub fn new(comment: Option<&'a flat_core::CommentItem>) -> Self {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        Self { now_ms, comment, subtitle_style: Default::default() }
    }

    pub fn with_subtitle_style(mut self, style: flat_core::SubtitleStyle) -> Self {
        self.subtitle_style = style;
        self
    }
}

pub trait CanvasRenderer: Renderer + Send + Sync {
    fn render_canvas(
        &self,
        slide: &Slide,
        source_size: (u32, u32),
        target_size: (u32, u32),
        cover: bool,
        video_frames: &HashMap<String, Frame>,
    ) -> Result<Frame, RenderError>;

    fn render_with_widgets(
        &self, slide: &Slide, source: Size, target: Size, cover: bool,
        frames: &HashMap<String, Frame>, _widgets: WidgetSnapshot<'_>,
    ) -> Result<Frame, RenderError> {
        self.render_canvas(slide, source, target, cover, frames)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RendererBackendKind {
    Wgpu,
    Software,
}
impl RendererBackendKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Wgpu => "wgpu",
            Self::Software => "software",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendPreference {
    Auto,
    PreferWgpu,
    ForceSoftware,
}
impl BackendPreference {
    pub const ENV_VAR: &'static str = "FLAT_STREAM_RENDERER";
    pub fn from_env_value(value: Option<&str>) -> Self {
        match value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "software" => Self::ForceSoftware,
            "wgpu" | "gpu" => Self::PreferWgpu,
            _ => Self::Auto,
        }
    }
    pub fn from_env() -> Self {
        Self::from_env_value(std::env::var(Self::ENV_VAR).ok().as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererInfo {
    pub preference: BackendPreference,
    pub kind: RendererBackendKind,
    pub adapter: Option<GpuAdapterInfo>,
    pub fallback_reason: Option<String>,
    pub gpu_error_count: u64, // 累積
    pub last_gpu_error: Option<String>,
}

pub fn plan_frame(
    slide: &Slide,
    source_size: (u32, u32),
    target_size: (u32, u32),
    cover: bool,
    video_frames: &HashMap<String, Frame>,
    limits: &GpuLimits,
) -> Result<FramePath, RenderError> {
    use CpuReason::*;
    use FramePath::Software;
    let (width, height) = target_size;
    if !canvas_size_supported(width, height) {
        return Err(RenderError::InvalidDimensions { width, height });
    }
    if source_size.0 == 0 || source_size.1 == 0 {
        return Ok(Software(NonFiniteGeometry));
    }
    let limit = limits.effective_max_dim();
    if width.max(height) > limit {
        return Ok(Software(CanvasExceedsGpuLimit));
    }
    let map = SoftwareRenderer::mapping(source_size.0, source_size.1, width, height, cover);
    for layer in draw_order(slide) {
        let Some(g) = geometry(layer, map) else {
            continue;
        };
        if g.edges.iter().any(|v| !v.is_finite()) {
            return Ok(Software(NonFiniteGeometry));
        }
        let [x0, y0, x1, y1] = g.edges;
        let w = (x1 - x0).ceil() + f64::from(4 * g.blur);
        let h = (y1 - y0).ceil() + f64::from(4 * g.blur);
        if g.edges.iter().any(|v| v.abs() > GPU_COORD_GUARD)
            || w.max(h) > limit as f64
            || w * h > GPU_MAX_LAYER_PIXELS as f64
        {
            return Ok(Software(LayerExceedsGpuLimit));
        }
        if !layer.is_privacy_mask()
            && (layer.filters.len() > MAX_GPU_FILTERS
                || layer.filters.iter().any(|f| {
                    !matches!(
                        f.kind,
                        LayerFilterKind::ChromaKey { .. } | LayerFilterKind::ColorCorrection { .. }
                    )
                }))
        {
            return Ok(Software(UnsupportedFilter));
        }
        if capture(layer, video_frames)
            .is_some_and(|f| f.width.max(f.height) > limit || !f.is_valid())
        {
            return Ok(Software(SourceFrameUnsupported));
        }
    }
    Ok(FramePath::Gpu)
}

type Size = (u32, u32);
pub(crate) fn project_slide(p: &Project, index: usize) -> Result<&Slide, RenderError> {
    p.slides.get(index).ok_or(RenderError::SlideOutOfRange {
        index,
        len: p.slides.len(),
    })
}
pub(crate) fn project_size(p: &Project) -> Size {
    (p.canvas_width.max(1), p.canvas_height.max(1))
}
pub(crate) fn dual_sizes(p: &Project) -> [Size; 2] {
    [&p.dual_canvas.landscape, &p.dual_canvas.portrait].map(|s| (s.width, s.height))
}
pub(crate) fn plan_dual(
    p: &Project,
    slide: &Slide,
    limits: &GpuLimits,
) -> Result<bool, RenderError> {
    let mut gpu = true;
    for target in dual_sizes(p) {
        gpu &= plan_frame(
            slide,
            project_size(p),
            target,
            p.dual_canvas.auto_reframe,
            &HashMap::new(),
            limits,
        )? == FramePath::Gpu;
    }
    Ok(gpu)
}
pub(crate) fn panic_message(e: Box<dyn std::any::Any + Send>) -> String {
    let message = e
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| e.downcast_ref::<&str>().copied())
        .unwrap_or("unknown");
    format!("panic: {message}")
}

struct State {
    gpu: Option<Box<dyn CanvasRenderer>>,
    info: RendererInfo,
    streak: u32,
}
pub struct CompositorRenderer {
    software: SoftwareRenderer,
    state: Mutex<State>,
}
impl fmt::Debug for CompositorRenderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompositorRenderer")
            .field("info", &self.info())
            .finish_non_exhaustive()
    }
}
impl CompositorRenderer {
    pub fn new(preference: BackendPreference) -> Self {
        Self::with_style(preference, RenderStyle::default())
    }
    pub fn software() -> Self {
        Self::new(BackendPreference::ForceSoftware)
    }
    pub fn with_style(preference: BackendPreference, style: RenderStyle) -> Self {
        let reason = if preference == BackendPreference::ForceSoftware {
            "forced".into()
        } else {
            match WgpuRenderer::try_with_style(style.clone()) {
                Ok(gpu) => {
                    let adapter = gpu.adapter_info().clone();
                    if preference == BackendPreference::Auto
                        && adapter.device_type == GpuDeviceType::Cpu
                    {
                        format!("software adapter: {}", adapter.name)
                    } else {
                        return Self::build(style, preference, Ok((Box::new(gpu), adapter)));
                    }
                }
                Err(e) => e.to_string(),
            }
        };
        Self::build(style, preference, Err(reason))
    }
    pub fn with_gpu_backend(
        gpu: Box<dyn CanvasRenderer>,
        adapter: GpuAdapterInfo,
        style: RenderStyle,
    ) -> Self {
        Self::build(style, BackendPreference::PreferWgpu, Ok((gpu, adapter)))
    }
    fn build(
        style: RenderStyle,
        preference: BackendPreference,
        backend: Result<(Box<dyn CanvasRenderer>, GpuAdapterInfo), String>,
    ) -> Self {
        let (kind, gpu, adapter, fallback_reason) = match backend {
            Ok((gpu, info)) => (RendererBackendKind::Wgpu, Some(gpu), Some(info), None),
            Err(reason) => (RendererBackendKind::Software, None, None, Some(reason)),
        };
        let info = RendererInfo {
            preference,
            kind,
            adapter,
            fallback_reason,
            gpu_error_count: 0,
            last_gpu_error: None,
        };
        Self {
            software: SoftwareRenderer::with_style(style),
            state: Mutex::new(State {
                gpu,
                info,
                streak: 0,
            }),
        }
    }
    pub fn style(&self) -> &RenderStyle {
        &self.software.style
    }
    pub fn info(&self) -> RendererInfo {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .info
            .clone()
    }
    pub fn backend_kind(&self) -> RendererBackendKind {
        self.info().kind
    }

    // Serialize GPU calls with their outcome so no dispatch can race permanent demotion.
    fn dispatch<T>(
        &self,
        plan: impl FnOnce(&GpuLimits) -> Result<bool, RenderError>,
        render: impl Fn(&dyn CanvasRenderer) -> Result<T, RenderError>,
        valid: impl FnOnce(&T) -> bool,
    ) -> Result<T, RenderError> {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(gpu), Some(adapter)) = (&state.gpu, &state.info.adapter) {
                if plan(&GpuLimits {
                    max_texture_dimension: adapter.max_texture_dimension,
                })? {
                    let (message, panic) =
                        match catch_unwind(AssertUnwindSafe(|| render(gpu.as_ref()))) {
                            Ok(Ok(out)) if valid(&out) => {
                                state.streak = 0;
                                return Ok(out);
                            }
                            Ok(Ok(_)) => ("invalid GPU frame".into(), false),
                            Ok(Err(RenderError::Gpu(m))) => (m, false),
                            Ok(Err(e)) => return Err(e),
                            Err(e) => (panic_message(e), true),
                        };
                    state.streak += 1;
                    state.info.gpu_error_count += 1;
                    if panic || state.streak >= GPU_ERROR_DEMOTE_THRESHOLD {
                        state.info.kind = RendererBackendKind::Software;
                        state.info.adapter = None;
                        state.info.fallback_reason = Some(format!("gpu errors: {message}"));
                        state.gpu = None;
                    }
                    state.info.last_gpu_error = Some(message);
                }
            }
        }
        render(&self.software)
    }
    pub fn render_canvas(
        &self,
        slide: &Slide,
        source: Size,
        target: Size,
        cover: bool,
        frames: &HashMap<String, Frame>,
    ) -> Result<Frame, RenderError> {
        self.render_with_widgets(slide, source, target, cover, frames, WidgetSnapshot::new(None))
    }

    pub fn render_with_widgets(
        &self,
        slide: &Slide,
        source: Size,
        target: Size,
        cover: bool,
        frames: &HashMap<String, Frame>,
        widgets: WidgetSnapshot<'_>,
    ) -> Result<Frame, RenderError> {
        self.dispatch(
            |l| Ok(plan_frame(slide, source, target, cover, frames, l)? == FramePath::Gpu),
            |r| r.render_with_widgets(slide, source, target, cover, frames, widgets),
            |f| valid_frame(f, target),
        )
    }
}
fn valid_frame(frame: &Frame, size: Size) -> bool {
    (frame.width, frame.height) == size && frame.is_valid()
}
impl Renderer for CompositorRenderer {
    fn render_slide(&self, slide: &Slide, width: u32, height: u32) -> Result<Frame, RenderError> {
        let size = (width, height);
        self.dispatch(
            |l| Ok(plan_frame(slide, size, size, false, &HashMap::new(), l)? == FramePath::Gpu),
            |r| r.render_slide(slide, width, height),
            |f| valid_frame(f, size),
        )
    }
    fn render_project(&self, p: &Project, index: usize) -> Result<Frame, RenderError> {
        let slide = project_slide(p, index)?;
        let size = project_size(p);
        self.dispatch(
            |l| Ok(plan_frame(slide, size, size, false, &HashMap::new(), l)? == FramePath::Gpu),
            |r| r.render_project(p, index),
            |f| valid_frame(f, size),
        )
    }
    fn render_dual(&self, p: &Project, index: usize) -> Result<DualFrames, RenderError> {
        let slide = project_slide(p, index)?;
        let [a, b] = dual_sizes(p);
        self.dispatch(
            |l| plan_dual(p, slide, l),
            |r| r.render_dual(p, index),
            |out| valid_frame(&out.landscape, a) && valid_frame(&out.portrait, b),
        )
    }
}

macro_rules! canvas_renderer {
    ($renderer:ty) => {
        impl CanvasRenderer for $renderer {
            fn render_canvas(
                &self,
                slide: &Slide,
                source: Size,
                target: Size,
                cover: bool,
                frames: &HashMap<String, Frame>,
            ) -> Result<Frame, RenderError> {
                <$renderer>::render_with_widgets(self, slide, source, target, cover, frames, WidgetSnapshot::new(None))
            }
            fn render_with_widgets(
                &self, slide: &Slide, source: Size, target: Size, cover: bool,
                frames: &HashMap<String, Frame>, widgets: WidgetSnapshot<'_>,
            ) -> Result<Frame, RenderError> {
                <$renderer>::render_with_widgets(self, slide, source, target, cover, frames, widgets)
            }
        }
    };
}
canvas_renderer!(SoftwareRenderer);
canvas_renderer!(WgpuRenderer);
canvas_renderer!(CompositorRenderer);
