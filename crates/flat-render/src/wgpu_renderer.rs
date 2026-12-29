use crate::{
    compositor::{dual_sizes, panic_message, plan_dual, project_size, project_slide},
    renderer::{capture, draw_order, zoom_region, PreparedLayer},
    *,
};
use flat_core::{LayerFilterKind, Project, Slide, SmartZoomConfig};
use pollster::block_on;
use std::{
    collections::HashMap,
    fmt,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use wgpu::{util::DeviceExt, TextureUsages};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WgpuInitError {
    #[error("shader validation failed: {0}")]
    Shader(String),
    #[error("no compatible GPU adapter")]
    NoAdapter,
    #[error("device request failed: {0}")]
    Device(String),
    #[error("adapter limits too small: {0}")]
    Limits(String),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpuDeviceType {
    Discrete,
    Integrated,
    Virtual,
    Cpu,
    Other,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAdapterInfo {
    pub name: String,
    pub backend: String,
    pub device_type: GpuDeviceType,
    pub max_texture_dimension: u32,
}

type Size = (u32, u32);
mod surface;
pub use surface::*;

#[derive(Clone, Copy)]
pub struct SceneDraw<'a> {
    pub slide: &'a Slide,
    pub source: Size,
    pub target: Size,
    pub cover: bool,
    pub frames: &'a HashMap<String, Frame>,
    pub zoom: Option<&'a SmartZoomConfig>,
    pub widgets: WidgetSnapshot<'a>,
}

// Separate usages also prevent an upload from aliasing a scratch texture
// already written by an earlier pass in this command buffer.
const UPLOAD: TextureUsages = TextureUsages::TEXTURE_BINDING.union(TextureUsages::COPY_DST);
const TARGET: TextureUsages = TextureUsages::TEXTURE_BINDING
    .union(TextureUsages::RENDER_ATTACHMENT)
    .union(TextureUsages::COPY_SRC);
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[derive(Default)]
struct StagingCache {
    allocations: u64,
    // Oldest first. A checked-out buffer is absent until all GPU checks pass.
    buffers: Vec<(Size, wgpu::Buffer)>,
}

impl StagingCache {
    fn bytes(&self) -> u64 {
        self.buffers.iter().map(|(_, buffer)| buffer.size()).sum()
    }

    fn put(&mut self, size: Size, buffer: wgpu::Buffer) {
        if buffer.size() > WgpuRenderer::STAGING_BUFFER_CACHE_MAX_BYTES {
            return;
        }
        self.buffers.push((size, buffer));
        while self.buffers.len() > WgpuRenderer::STAGING_BUFFER_CACHE_CAPACITY
            || self.bytes() > WgpuRenderer::STAGING_BUFFER_CACHE_MAX_BYTES
        {
            self.buffers.remove(0);
        }
    }
}

#[derive(Default)]
struct RenderCache {
    staging: StagingCache,
    // Oldest first. Format is always FORMAT.
    textures: Vec<wgpu::Texture>,
    texture_allocations: u64,
    submits: u64,
    waits: u64,
}

impl RenderCache {
    fn retain_texture(&mut self, texture: wgpu::Texture) {
        const MAX_BYTES: u64 = 96 * 1024 * 1024;
        const MAX_COUNT: usize = 32;
        let bytes = |t: &wgpu::Texture| u64::from(t.width()) * u64::from(t.height()) * 4;
        if bytes(&texture) > MAX_BYTES {
            return;
        }
        self.textures.push(texture);
        while self.textures.len() > MAX_COUNT
            || self.textures.iter().map(bytes).sum::<u64>() > MAX_BYTES
        {
            self.textures.remove(0);
        }
    }

    fn clear(&mut self) {
        self.staging.buffers.clear();
        self.textures.clear();
    }
}

#[derive(Default)]
struct DeviceErrors {
    lost: Option<String>,
    frame: Option<String>,
}

enum Pass<'a> {
    Layer(&'a wgpu::Buffer),
    Blur,
    Present,
}

pub struct WgpuRenderer {
    software: SoftwareRenderer,
    adapter: GpuAdapterInfo,
    device: wgpu::Device,
    queue: wgpu::Queue,
    layer: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    present: wgpu::RenderPipeline,
    frames: AtomicU64,
    identity_axes: wgpu::Buffer,
    // Serialize submissions, cache access and attribution of device callbacks.
    render_lock: Mutex<RenderCache>,
    failure: Arc<Mutex<DeviceErrors>>,
}
impl fmt::Debug for WgpuRenderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WgpuRenderer")
            .field("adapter", &self.adapter)
            .field("frames", &self.gpu_frame_count())
            .finish_non_exhaustive()
    }
}
fn scoped<T>(device: &wgpu::Device, run: impl FnOnce() -> T) -> Result<T, String> {
    let filters = [
        wgpu::ErrorFilter::Internal,
        wgpu::ErrorFilter::OutOfMemory,
        wgpu::ErrorFilter::Validation,
    ];
    for filter in filters {
        device.push_error_scope(filter)
    }
    let result = run();
    let mut failure = None;
    for _ in filters {
        if let Some(e) = block_on(device.pop_error_scope()) {
            failure = Some(e.to_string())
        }
    }
    failure.map_or(Ok(result), Err)
}
fn pipeline(
    device: &wgpu::Device,
    shader: &ShaderSource,
    format: wgpu::TextureFormat,
    fragment: &str,
) -> wgpu::RenderPipeline {
    let label = Some(shader.name);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label,
        source: wgpu::ShaderSource::Wgsl(shader.source.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label,
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some(fragment),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview: None,
        cache: None,
    })
}
impl WgpuRenderer {
    pub fn with_segmenter(
        mut self,
        backend: std::sync::Arc<dyn crate::segment::Segmenter>,
    ) -> Self {
        self.software = self.software.with_segmenter(backend);
        self
    }

    pub fn segment_stats(&self) -> crate::segment::SegmentStats {
        self.software.segment_stats()
    }

    pub const STAGING_BUFFER_CACHE_CAPACITY: usize = 4;
    pub const STAGING_BUFFER_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;

    fn check_device(&self) -> Result<(), RenderError> {
        let mut errors = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        match errors.lost.clone().or_else(|| errors.frame.take()) {
            Some(error) => Err(RenderError::Gpu(error)),
            None => Ok(()),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, RenderCache> {
        let mut cache = self.render_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self
            .failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lost
            .is_some()
        {
            cache.clear();
        }
        cache
    }

    pub fn staging_buffer_allocations(&self) -> u64 {
        self.cache().staging.allocations
    }

    pub fn staging_buffers_cached(&self) -> usize {
        self.cache().staging.buffers.len()
    }

    pub fn staging_buffer_bytes_cached(&self) -> u64 {
        self.cache().staging.bytes()
    }

    pub fn texture_allocations(&self) -> u64 {
        self.cache().texture_allocations
    }

    /// Queue submissions and blocking polls for the last GPU canvas.
    pub fn last_frame_submits_waits(&self) -> (u64, u64) {
        let cache = self.cache();
        (cache.submits, cache.waits)
    }

    pub fn try_new() -> Result<Self, WgpuInitError> {
        Self::try_with_style(RenderStyle::default())
    }
    pub fn try_with_style(style: RenderStyle) -> Result<Self, WgpuInitError> {
        std::panic::catch_unwind(|| Self::init(style))
            .unwrap_or_else(|e| Err(WgpuInitError::Device(panic_message(e))))
    }
    fn init(style: RenderStyle) -> Result<Self, WgpuInitError> {
        validate_shaders().map_err(|e| WgpuInitError::Shader(e.to_string()))?;
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::METAL | wgpu::Backends::DX12,
            ..Default::default()
        });
        let gpu = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .map_err(|_| WgpuInitError::NoAdapter)?;
        Self::from_adapter(style, &gpu)
    }

    fn from_adapter(style: RenderStyle, gpu: &wgpu::Adapter) -> Result<Self, WgpuInitError> {
        let max_texture_dimension = gpu.limits().max_texture_dimension_2d;
        if max_texture_dimension < GPU_MIN_TEXTURE_DIM {
            return Err(WgpuInitError::Limits(max_texture_dimension.to_string()));
        }
        let info = gpu.get_info();
        let adapter = GpuAdapterInfo {
            name: info.name,
            backend: format!("{:?}", info.backend),
            max_texture_dimension,
            device_type: match info.device_type {
                wgpu::DeviceType::Cpu => GpuDeviceType::Cpu,
                wgpu::DeviceType::DiscreteGpu => GpuDeviceType::Discrete,
                wgpu::DeviceType::IntegratedGpu => GpuDeviceType::Integrated,
                wgpu::DeviceType::VirtualGpu => GpuDeviceType::Virtual,
                wgpu::DeviceType::Other => GpuDeviceType::Other,
            },
        };
        let (device, queue) = block_on(gpu.request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(gpu.limits()),
            ..Default::default()
        }))
        .map_err(|e| WgpuInitError::Device(e.to_string()))?;
        let failure = Arc::new(Mutex::new(DeviceErrors::default()));
        let errors = failure.clone();
        device.on_uncaptured_error(Box::new(move |e| {
            errors.lock().unwrap_or_else(|e| e.into_inner()).frame = Some(e.to_string())
        }));
        let lost = failure.clone();
        device.set_device_lost_callback(move |reason, msg| {
            lost.lock().unwrap_or_else(|e| e.into_inner()).lost =
                Some(format!("device lost ({reason:?}): {msg}"))
        });
        let [layer, blur, present] = scoped(&device, || {
            [0, 1, 2].map(|i| pipeline(&device, &SHADER_SOURCES[i], FORMAT, "fs_main"))
        })
        .map_err(WgpuInitError::Device)?;
        let identity_axes = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: &[0; 4],
            usage: wgpu::BufferUsages::STORAGE,
        });
        {
            let errors = failure.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(e) = errors.lost.as_ref().or(errors.frame.as_ref()) {
                return Err(WgpuInitError::Device(e.clone()));
            }
        }
        Ok(Self {
            identity_axes,
            device,
            queue,
            adapter,
            layer,
            blur,
            present,
            failure,
            frames: AtomicU64::new(0),
            render_lock: Mutex::default(),
            software: SoftwareRenderer::with_style(style),
        })
    }
    pub fn style(&self) -> &RenderStyle {
        &self.software.style
    }
    pub fn adapter_info(&self) -> &GpuAdapterInfo {
        &self.adapter
    }
    pub fn limits(&self) -> GpuLimits {
        GpuLimits {
            max_texture_dimension: self.adapter.max_texture_dimension,
        }
    }
    pub fn gpu_frame_count(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
    pub fn render_canvas(
        &self,
        slide: &Slide,
        source: Size,
        target: Size,
        cover: bool,
        frames: &HashMap<String, Frame>,
    ) -> Result<Frame, RenderError> {
        self.render_with_widgets(
            slide,
            source,
            target,
            cover,
            frames,
            WidgetSnapshot::new(None),
        )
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
        if plan_frame(slide, source, target, cover, frames, &self.limits())? != FramePath::Gpu {
            return self
                .software
                .render_with_widgets(slide, source, target, cover, frames, widgets);
        }
        self.render(slide, source, target, cover, frames, (None, widgets))
    }
    fn render(
        &self,
        slide: &Slide,
        source: Size,
        target: Size,
        cover: bool,
        frames: &HashMap<String, Frame>,
        (zoom, widgets): (Option<&SmartZoomConfig>, WidgetSnapshot<'_>),
    ) -> Result<Frame, RenderError> {
        let mut cache = self
            .render_lock
            .lock()
            .map_err(|_| RenderError::Gpu("renderer panicked".into()))?;
        cache.submits = 0;
        cache.waits = 0;
        let result = (|| {
            self.check_device()?;
            let mut encoder = self.encoder();
            let mut uploads = Vec::new();
            let canvas = self.encode_scene_to_texture(
                &mut encoder,
                &mut cache,
                &mut uploads,
                SceneDraw {
                    slide,
                    source,
                    target,
                    cover,
                    frames,
                    zoom,
                    widgets,
                },
            );
            let (frame, buffer) = self.readback(encoder, &canvas, &mut cache)?;
            self.check_device()?;
            cache.staging.put(target, buffer);
            for texture in uploads {
                cache.retain_texture(texture);
            }
            cache.retain_texture(canvas);

            self.frames.fetch_add(1, Ordering::Relaxed);
            Ok(frame)
        })();
        if result.is_err() {
            cache.clear();
        }
        result
    }

    fn encode_scene_to_texture(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        cache: &mut RenderCache,
        uploads: &mut Vec<wgpu::Texture>,
        scene: SceneDraw<'_>,
    ) -> wgpu::Texture {
        let SceneDraw {
            slide,
            source,
            target,
            cover,
            frames,
            zoom,
            widgets,
        } = scene;
        let mut canvas = self.texture(cache, target, TARGET);
        let mut spare = self.texture(cache, target, TARGET);
        let [r, g, b, a] = parse_color(&slide.background).map(|c| f64::from(c) / 255.);

        let view = canvas.create_view(&Default::default());
        encoder.begin_render_pass(&pass_descriptor(&[Some(attachment(
            &view,
            wgpu::Color { r, g, b, a },
        ))]));
        // write_texture transfers precede the entire command buffer. Keep
        // each upload checked out until submit, even for equal sizes.

        // Only captures have stable identity across layers in this render.
        let mut capture_indices = HashMap::new();
        let map = SoftwareRenderer::mapping(source.0, source.1, target.0, target.1, cover);
        for layer in draw_order(slide) {
            let Some(p) = self.software.prepare_layer(target, layer, map) else {
                continue;
            };
            let mut upload = |image: &Frame| {
                let input = self.texture(cache, (image.width, image.height), UPLOAD);
                self.queue.write_texture(
                    input.as_image_copy(),
                    &image.data,
                    wgpu::TexelCopyBufferLayout {
                        bytes_per_row: Some(image.width * 4),
                        ..Default::default()
                    },
                    input.size(),
                );
                let index = uploads.len();
                uploads.push(input);
                index
            };
            let axes;
            let (index, lookup) = if let Some(frame) = capture(layer, frames) {
                axes = self.capture_axes(frame, &p);
                let index = *capture_indices
                    .entry(std::ptr::from_ref(frame))
                    .or_insert_with(|| upload(frame));
                (index, &axes)
            } else {
                let painted = p.paint(layer, map, None, widgets);
                (upload(&painted), &self.identity_axes)
            };
            self.draw(
                encoder,
                cache,
                &mut canvas,
                &mut spare,
                (&uploads[index], lookup),
                &p,
            );
        }
        if let Some((w, h, x, y)) = zoom.and_then(|z| zoom_region(target, z)) {
            let params = PresentUniforms {
                window: [w, h, x, y].map(|v| v as f32),
            };
            self.pass(encoder, Pass::Present, &canvas, None, &spare, &params);
            std::mem::swap(&mut canvas, &mut spare);
        }
        cache.retain_texture(spare);
        canvas
    }

    // Match Frame::cover_resize_region's f32 operation order at texel
    // boundaries, doing O(width + height) work instead of copying pixels.
    fn capture_axes(&self, frame: &Frame, p: &PreparedLayer<'_>) -> wgpu::Buffer {
        let (w, h) = p.content_size();
        let s = p.sample;
        let scale =
            (s.full_w as f32 / frame.width as f32).max(s.full_h as f32 / frame.height as f32);
        let mut axes = Vec::with_capacity((1 + w + h) as usize);
        axes.push(w);
        for (source, full, start, count) in [
            (frame.width, s.full_w, s.x0, w),
            (frame.height, s.full_h, s.y0, h),
        ] {
            let visible = full as f32 / scale;
            let offset = (source as f32 - visible) * 0.5;
            axes.extend((0..count).map(|i| {
                let local = (start + i) % full;
                let pos = offset + (local as f32 + 0.5) / full as f32 * visible;
                (pos.floor() as u32).min(source - 1)
            }));
        }
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&axes),
                usage: wgpu::BufferUsages::STORAGE,
            })
    }

    fn texture(
        &self,
        cache: &mut RenderCache,
        (width, height): Size,
        usage: TextureUsages,
    ) -> wgpu::Texture {
        if let Some(i) = cache
            .textures
            .iter()
            .rposition(|t| t.width() == width && t.height() == height && t.usage() == usage)
        {
            return cache.textures.remove(i);
        }
        cache.texture_allocations += 1;
        debug_assert!(width.max(height) <= self.limits().effective_max_dim());
        debug_assert!(
            usage == UPLOAD || u64::from(width) * u64::from(height) <= GPU_MAX_LAYER_PIXELS
        );
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage,
            view_formats: &[],
        })
    }
    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&Default::default())
    }
    fn pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        kind: Pass<'_>,
        image: &wgpu::Texture,
        background: Option<&wgpu::Texture>,
        out: &wgpu::Texture,
        params: &impl bytemuck::Pod,
    ) {
        let buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::bytes_of(params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let input = image.create_view(&Default::default());
        let bg = background.map(|t| t.create_view(&Default::default()));
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&input),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: buffer.as_entire_binding(),
            },
        ];
        if let Some(view) = &bg {
            entries.push(wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(view),
            })
        }
        let pipeline = match kind {
            Pass::Layer(axes) => {
                entries.push(wgpu::BindGroupEntry {
                    binding: 3,
                    resource: axes.as_entire_binding(),
                });
                &self.layer
            }
            Pass::Blur => &self.blur,
            Pass::Present => &self.present,
        };
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        let view = out.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&pass_descriptor(&[Some(attachment(
            &view,
            wgpu::Color::TRANSPARENT,
        ))]));
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
    fn readback(
        &self,
        mut encoder: wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        cache: &mut RenderCache,
    ) -> Result<(Frame, wgpu::Buffer), RenderError> {
        let row = texture.width() * 4;
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let stride = row.div_ceil(alignment) * alignment;
        let size = (texture.width(), texture.height());
        let buffer = if let Some(i) = cache
            .staging
            .buffers
            .iter()
            .position(|(dims, _)| *dims == size)
        {
            cache.staging.buffers.remove(i).1
        } else {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: u64::from(stride) * u64::from(texture.height()),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            cache.staging.allocations = cache.staging.allocations.saturating_add(1);
            buffer
        };
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    bytes_per_row: Some(stride),
                    ..Default::default()
                },
            },
            texture.size(),
        );
        let commands = encoder.finish();
        self.check_device()?;
        self.queue.submit([commands]);
        cache.submits += 1;
        self.check_device()?;
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        cache.waits += 1;
        let poll = self.device.poll(wgpu::PollType::Wait);
        self.check_device()?;
        poll.map_err(|e| RenderError::Gpu(e.to_string()))?;
        rx.try_recv()
            .map_err(|e| RenderError::Gpu(e.to_string()))?
            .map_err(|e| RenderError::Gpu(e.to_string()))?;
        let mut data = Vec::with_capacity((row * texture.height()) as usize);
        for line in slice.get_mapped_range().chunks_exact(stride as usize) {
            data.extend_from_slice(&line[..row as usize])
        }
        buffer.unmap();
        Frame::from_rgba(texture.width(), texture.height(), data)
            .map(|frame| (frame, buffer))
            .map_err(|e| RenderError::Gpu(e.to_string()))
    }
    fn draw(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        cache: &mut RenderCache,
        canvas: &mut wgpu::Texture,
        spare: &mut wgpu::Texture,
        (input, axes): (&wgpu::Texture, &wgpu::Buffer),
        p: &PreparedLayer<'_>,
    ) {
        let (x, y, right, bottom) = p.work;
        let size = ((right - x) as u32, (bottom - y) as u32);
        let mut params = layer_params(p);
        if p.blur > 0 || p.shadow {
            let prepared = self.texture(cache, size, TARGET);
            params.rect[0] -= x as f32;
            params.rect[1] -= y as f32;
            params.options[1] = 1.;
            params.options[3] = 1.;
            self.pass(
                encoder,
                Pass::Layer(axes),
                input,
                Some(canvas),
                &prepared,
                &params,
            );
            // Scratch writes are encoder-ordered, so later passes and layers
            // can reuse them immediately. Any frame error clears the pool.
            if p.blur > 0 {
                let tmp = self.texture(cache, size, TARGET);
                for (src, dst, dx, dy) in [(&prepared, &tmp, 1., 0.), (&tmp, &prepared, 0., 1.)] {
                    let blur = BlurUniforms {
                        axis: [dx, dy, p.blur as f32, 0.],
                        ..Default::default()
                    };
                    self.pass(encoder, Pass::Blur, src, Some(canvas), dst, &blur);
                }
                cache.retain_texture(tmp);
            }
            if p.shadow {
                self.shadow(encoder, cache, canvas, spare, &prepared, p);
            }
            let w = size.0 as f32;
            let h = size.1 as f32;
            let plain = LayerUniforms {
                rect: [x as f32, y as f32, w, h],
                crop: [0., 0., w, h],
                options: [0., p.opacity, 0., 0.],
                ..Default::default()
            };
            self.pass(
                encoder,
                Pass::Layer(&self.identity_axes),
                &prepared,
                Some(canvas),
                spare,
                &plain,
            );
            cache.retain_texture(prepared);
        } else {
            self.pass(
                encoder,
                Pass::Layer(axes),
                input,
                Some(canvas),
                spare,
                &params,
            );
        }
        std::mem::swap(canvas, spare);
    }
    fn shadow(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        cache: &mut RenderCache,
        canvas: &mut wgpu::Texture,
        spare: &mut wgpu::Texture,
        src: &wgpu::Texture,
        p: &PreparedLayer<'_>,
    ) {
        let pad = self.software.shadow_pad();
        if i64::from(src.width().max(src.height())) + 2 * pad > 8192 {
            return;
        }
        let style = self.style();
        let [r, g, b, a] = style.shadow_color.map(|v| v as f32 / 255.);
        let radius = style.shadow_blur.min(MAX_BLUR_RADIUS) as f32;
        let x = p.work.0 as f32 + style.shadow_offset_x.round();
        let y = p.work.1 as f32 + style.shadow_offset_y.round();
        // The smaller cross product never exceeds max(source area, canvas area).
        let (size, first, second) =
            if canvas.width() * src.height() <= src.width() * canvas.height() {
                ((canvas.width(), src.height()), (1., 0., x), (0., 1., y))
            } else {
                ((src.width(), canvas.height()), (0., 1., y), (1., 0., x))
            };
        let tmp = self.texture(cache, size, TARGET);
        let first_pass = BlurUniforms {
            axis: [first.0, first.1, radius, 1.],
            shadow: [a * p.opacity * 0.65, 0., 0., first.2],
        };
        let second_pass = BlurUniforms {
            axis: [second.0, second.1, radius, 2.],
            shadow: [r, g, b, second.2],
        };
        self.pass(encoder, Pass::Blur, src, Some(canvas), &tmp, &first_pass);
        self.pass(encoder, Pass::Blur, &tmp, Some(canvas), spare, &second_pass);
        cache.retain_texture(tmp);
        std::mem::swap(canvas, spare);
    }
}

fn layer_params(p: &PreparedLayer<'_>) -> LayerUniforms {
    let region = p.region;
    let (l, t, r, b) = p
        .crop
        .unwrap_or((0, 0, region.full_w as i64, region.full_h as i64));
    let mut params = LayerUniforms {
        rect: [
            p.content.0 as f32,
            p.content.1 as f32,
            p.content_size().0 as f32,
            p.content_size().1 as f32,
        ],
        region: [region.x0, region.y0, region.full_w, region.full_h].map(|v| v as f32),
        crop: [l, t, r, b].map(|v| v as f32),
        options: [p.radius, p.opacity, 0., 0.],
        ..Default::default()
    };
    for (i, f) in p.filters.iter().filter(|f| f.enabled).enumerate() {
        match &f.kind {
            LayerFilterKind::ChromaKey {
                key_color,
                similarity,
                smoothness,
                spill,
            } => {
                let [r, g, b, _] = parse_color(key_color).map(|v| v as f32 / 255.);
                params.keys[i] = [r, g, b, 1.];
                params.params[i] = [*similarity, *smoothness, *spill, 0.];
            }
            LayerFilterKind::ColorCorrection {
                brightness,
                contrast,
                saturation,
                gamma,
            } => {
                params.params[i] = [*brightness, *contrast, *saturation, *gamma];
            }
            _ => unreachable!("unsupported filters are routed to software"),
        }
        params.options[2] += 1.;
    }
    params
}
fn attachment(view: &wgpu::TextureView, color: wgpu::Color) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        resolve_target: None,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(color),
            store: wgpu::StoreOp::Store,
        },
    }
}
fn pass_descriptor<'a>(
    attachments: &'a [Option<wgpu::RenderPassColorAttachment<'a>>],
) -> wgpu::RenderPassDescriptor<'a> {
    wgpu::RenderPassDescriptor {
        color_attachments: attachments,
        ..Default::default()
    }
}
impl Renderer for WgpuRenderer {
    fn render_slide(&self, slide: &Slide, width: u32, height: u32) -> Result<Frame, RenderError> {
        self.render_canvas(
            slide,
            (width, height),
            (width, height),
            false,
            &HashMap::new(),
        )
    }
    fn render_project(&self, p: &Project, index: usize) -> Result<Frame, RenderError> {
        let slide = project_slide(p, index)?;
        let size = project_size(p);
        let frames = HashMap::new();
        if plan_frame(slide, size, size, false, &frames, &self.limits())? != FramePath::Gpu {
            return self.software.render_project(p, index);
        }
        self.render(
            slide,
            size,
            size,
            false,
            &frames,
            (Some(&p.smart_zoom), WidgetSnapshot::new(p.comments.last()).with_subtitle_style(p.subtitle_style)),
        )
    }
    fn render_dual(&self, p: &Project, index: usize) -> Result<DualFrames, RenderError> {
        let slide = project_slide(p, index)?;
        if !plan_dual(p, slide, &self.limits())? {
            return self.software.render_dual(p, index);
        }
        let [landscape, portrait] = dual_sizes(p);
        let widgets = WidgetSnapshot::new(p.comments.last()).with_subtitle_style(p.subtitle_style);
        let draw = |target| {
            self.render(
                slide,
                project_size(p),
                target,
                p.dual_canvas.auto_reframe,
                &HashMap::new(),
                (Some(&p.smart_zoom), widgets),
            )
        };
        Ok(DualFrames {
            landscape: draw(landscape)?,
            portrait: draw(portrait)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flat_core::{Layer, LayerKind, Transform};

    #[test]
    fn capture_shadow_and_translucent_background() {
        let style = RenderStyle {
            shadow_color: [42, 78, 213, 192],
            shadow_offset_x: -3.0,
            ..Default::default()
        };
        let gpu = match WgpuRenderer::try_with_style(style.clone()) {
            Ok(gpu) => gpu,
            Err(WgpuInitError::NoAdapter | WgpuInitError::Limits(_)) => return,
            Err(e) => panic!("{e}"),
        };
        eprintln!("Adapter: {:?}", gpu.adapter_info());
        let software = SoftwareRenderer::with_style(style);
        let mut capture = Frame::filled(20, 20, [140, 60, 90, 180]);
        capture.fill_rect(0, 0, 10, 20, [45, 231, 0, 255], 1.);
        let frames = HashMap::from([("camera".to_owned(), capture)]);
        for (w, h) in [(64., 24.), (24., 64.)] {
            let mut slide = Slide::new("s", "S");
            slide.background = "#53617690".into();
            let kind = LayerKind::Camera {
                device_id: "camera".into(),
            };
            slide
                .layers
                .push(Layer::new("id", "cam", kind).with_transform(Transform {
                    corner_radius: 5.,
                    opacity: 0.7,
                    blur_radius: 4.,
                    ..Transform::new(10., 10., w, h)
                }));
            let size = (90, 90);
            let expected = software
                .render_canvas(&slide, size, size, false, &frames)
                .unwrap();
            let actual = gpu
                .render_canvas(&slide, size, size, false, &frames)
                .unwrap();
            let warm = gpu.texture_allocations();
            gpu.render_canvas(&slide, size, size, false, &frames)
                .unwrap();
            assert_eq!(gpu.last_frame_submits_waits(), (1, 1));
            assert_eq!(gpu.texture_allocations(), warm);
            let max_error = actual
                .data
                .iter()
                .zip(expected.data)
                .map(|(a, b)| a.abs_diff(b))
                .max()
                .unwrap();
            assert!(max_error <= 6, "maximum channel difference {max_error}");
        }
        assert_eq!(gpu.gpu_frame_count(), 4);
    }

    #[test]
    fn validation_error_discards_resources_and_device_loss_demotes_after_three() {
        let gpu = match WgpuRenderer::try_new() {
            Ok(gpu) => gpu,
            Err(WgpuInitError::NoAdapter | WgpuInitError::Limits(_)) => return,
            Err(e) => panic!("{e}"),
        };
        let scene = Slide::new("s", "S");
        let expected = gpu.render_slide(&scene, 16, 16).unwrap();
        // Force a real uncaptured validation error during the readback copy.
        let invalid = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 4096,
            usage: wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        gpu.cache().staging.buffers[0].1 = invalid;
        assert!(matches!(
            gpu.render_slide(&scene, 16, 16),
            Err(RenderError::Gpu(_))
        ));
        assert_eq!(gpu.gpu_frame_count(), 1);
        assert_eq!(gpu.staging_buffers_cached(), 0);
        assert!(gpu.cache().textures.is_empty());
        assert_eq!(
            gpu.render_slide(&scene, 16, 16).unwrap().data,
            expected.data
        );
        gpu.failure.lock().unwrap().lost = Some("device lost".into());
        assert!(gpu.cache().textures.is_empty());
        assert_eq!(gpu.staging_buffers_cached(), 0);
        let adapter = gpu.adapter_info().clone();
        let compositor =
            CompositorRenderer::with_gpu_backend(Box::new(gpu), adapter, RenderStyle::default());
        for n in 1..=3 {
            assert_eq!(
                compositor.render_slide(&scene, 16, 16).unwrap().data,
                expected.data
            );
            assert_eq!(compositor.info().gpu_error_count, n);
            assert_eq!(
                compositor.backend_kind() == RendererBackendKind::Software,
                n == 3
            );
        }
    }

    #[test]
    fn invalid_capture_dimensions_fall_back_without_overflow() {
        let mut slide = Slide::new("s", "S");
        let kind = LayerKind::Screen {
            source_id: "screen".into(),
        };
        slide.layers.push(
            Layer::new("id", "screen", kind).with_transform(Transform::full_canvas(16., 16.)),
        );
        let invalid = Frame {
            width: u32::MAX,
            height: u32::MAX,
            data: vec![],
        };
        let frames = HashMap::from([("screen".to_owned(), invalid)]);
        let size = (16, 16);
        let limits = GpuLimits {
            max_texture_dimension: 8192,
        };
        assert_eq!(
            plan_frame(&slide, size, size, false, &frames, &limits).unwrap(),
            FramePath::Software(CpuReason::SourceFrameUnsupported)
        );
        assert!(SoftwareRenderer::new()
            .render_canvas(&slide, size, size, false, &frames)
            .unwrap()
            .is_valid());
    }
}

#[test]
fn widget_dual_gpu_matches_software() {
    let gpu = match WgpuRenderer::try_new() {
        Ok(gpu) => gpu,
        Err(WgpuInitError::NoAdapter | WgpuInitError::Limits(_)) => return,
        Err(e) => panic!("{e}"),
    };
    eprintln!("Widget adapter: {:?}", gpu.adapter_info());
    let mut p = Project::from_json(r#"{
        "canvas_width":640, "canvas_height":360,
        "slides":[{"id":"s","name":"slide","layers":[
            {"id":"w","name":"widget","kind":{"kind":"widget","widget_kind":"stopwatch","elapsed_ms":3601000}}
        ]}]
    }"#).unwrap();
    p.slides[0].layers[0].transform = flat_core::Transform::new(224., 72., 192., 80.);
    p.dual_canvas.landscape.width = 640;
    p.dual_canvas.landscape.height = 360;
    p.dual_canvas.portrait.width = 360;
    p.dual_canvas.portrait.height = 640;
    p.comments
        .push(flat_core::CommentItem::new("c", "配信者", "こんにちは"));
    for kind in [
        flat_core::WidgetKind::Stopwatch,
        flat_core::WidgetKind::ChatAlert,
    ] {
        if let flat_core::LayerKind::Widget { widget_kind, .. } = &mut p.slides[0].layers[0].kind {
            *widget_kind = kind;
        }
        let actual = gpu.render_dual(&p, 0).unwrap();
        let expected = SoftwareRenderer::new().render_dual(&p, 0).unwrap();
        for (a, b) in [
            (actual.landscape, expected.landscape),
            (actual.portrait, expected.portrait),
        ] {
            assert_eq!(a.data.len(), b.data.len());
            assert!(a.data.iter().zip(b.data).all(|(x, y)| x.abs_diff(y) <= 2));
        }
    }
    assert_eq!(gpu.gpu_frame_count(), 4);
}
