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
use wgpu::util::DeviceExt;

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

pub struct WgpuRenderer {
    software: SoftwareRenderer,
    adapter: GpuAdapterInfo,
    device: wgpu::Device,
    queue: wgpu::Queue,
    layer: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    present: wgpu::RenderPipeline,
    frames: AtomicU64,
    // Device error scopes are a stack shared across threads.
    render_lock: Mutex<StagingCache>,
    failure: Arc<Mutex<Option<String>>>,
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
fn pipeline(device: &wgpu::Device, shader: &ShaderSource) -> wgpu::RenderPipeline {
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
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(FORMAT.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview: None,
        cache: None,
    })
}
impl WgpuRenderer {
    pub fn with_segmenter(mut self, backend: std::sync::Arc<dyn crate::segment::Segmenter>) -> Self {
        self.software = self.software.with_segmenter(backend);
        self
    }

    pub fn segment_stats(&self) -> crate::segment::SegmentStats {
        self.software.segment_stats()
    }

    pub const STAGING_BUFFER_CACHE_CAPACITY: usize = 4;
    pub const STAGING_BUFFER_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;

    fn check_device(&self, cache: &mut StagingCache) -> Result<(), RenderError> {
        let failure = self
            .failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(error) = failure {
            cache.buffers.clear();
            return Err(RenderError::Gpu(error));
        }
        Ok(())
    }

    fn staging_cache(&self) -> std::sync::MutexGuard<'_, StagingCache> {
        let mut cache = self.render_lock.lock().unwrap_or_else(|e| e.into_inner());
        // Metrics remain available after device loss, with no retained buffers.
        let _ = self.check_device(&mut cache);
        cache
    }

    pub fn staging_buffer_allocations(&self) -> u64 {
        self.staging_cache().allocations
    }

    pub fn staging_buffers_cached(&self) -> usize {
        self.staging_cache().buffers.len()
    }

    pub fn staging_buffer_bytes_cached(&self) -> u64 {
        self.staging_cache().bytes()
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
        let failure = Arc::new(Mutex::new(None));
        let errors = failure.clone();
        device.on_uncaptured_error(Box::new(move |e| {
            *errors.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string())
        }));
        let lost = failure.clone();
        device.set_device_lost_callback(move |reason, msg| {
            *lost.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(format!("device lost ({reason:?}): {msg}"))
        });
        let [layer, blur, present] = scoped(&device, || {
            [0, 1, 2].map(|i| pipeline(&device, &SHADER_SOURCES[i]))
        })
        .map_err(WgpuInitError::Device)?;
        if let Some(e) = failure.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Err(WgpuInitError::Device(e));
        }
        Ok(Self {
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
        self.check_device(&mut cache)?;
        let result = scoped(&self.device, || {
            let mut canvas = self.texture(target);
            let mut spare = self.texture(target);
            let [r, g, b, a] = parse_color(&slide.background).map(|c| f64::from(c) / 255.);
            let mut encoder = self.encoder();
            let view = canvas.create_view(&Default::default());
            encoder.begin_render_pass(&pass_descriptor(&[Some(attachment(
                &view,
                wgpu::Color { r, g, b, a },
            ))]));
            self.queue.submit([encoder.finish()]);
            let map = SoftwareRenderer::mapping(source.0, source.1, target.0, target.1, cover);
            for layer in draw_order(slide) {
                if let Some(prepared) =
                    self.software
                        .prepare_layer(target, layer, map, capture(layer, frames), widgets)
                {
                    self.draw(&mut canvas, &mut spare, prepared)?;
                }
            }
            if let Some((w, h, x, y)) = zoom.and_then(|z| zoom_region(target, z)) {
                let params = PresentUniforms {
                    window: [w, h, x, y].map(|v| v as f32),
                };
                let mut encoder = self.encoder();
                self.pass(&mut encoder, &self.present, &canvas, None, &spare, &params);
                self.queue.submit([encoder.finish()]);
                canvas = spare;
            }
            self.readback(&canvas, &mut cache)
        });
        self.check_device(&mut cache)?;
        let (frame, buffer) = result.map_err(RenderError::Gpu)??;
        cache.put(target, buffer);
        self.frames.fetch_add(1, Ordering::Relaxed);
        Ok(frame)
    }

    fn texture(&self, (width, height): Size) -> wgpu::Texture {
        debug_assert!(width.max(height) <= self.limits().effective_max_dim());
        debug_assert!(u64::from(width) * u64::from(height) <= GPU_MAX_LAYER_PIXELS);
        use wgpu::TextureUsages as U;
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
            usage: U::TEXTURE_BINDING | U::RENDER_ATTACHMENT | U::COPY_SRC | U::COPY_DST,
            view_formats: &[],
        })
    }
    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&Default::default())
    }
    fn pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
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
    fn wait(&self) -> Result<(), RenderError> {
        self.device
            .poll(wgpu::PollType::Wait)
            .map_err(|e| RenderError::Gpu(e.to_string()))?;
        Ok(())
    }
    fn readback(
        &self,
        texture: &wgpu::Texture,
        cache: &mut StagingCache,
    ) -> Result<(Frame, wgpu::Buffer), RenderError> {
        let row = texture.width() * 4;
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let stride = row.div_ceil(alignment) * alignment;
        let size = (texture.width(), texture.height());
        let buffer = if let Some(i) = cache.buffers.iter().position(|(dims, _)| *dims == size) {
            cache.buffers.remove(i).1
        } else {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: u64::from(stride) * u64::from(texture.height()),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            cache.allocations = cache.allocations.saturating_add(1);
            buffer
        };
        let mut encoder = self.encoder();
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
        self.queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        self.wait()?;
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
        canvas: &mut wgpu::Texture,
        spare: &mut wgpu::Texture,
        p: PreparedLayer<'_>,
    ) -> Result<(), RenderError> {
        let (x, y, right, bottom) = p.work;
        let size = ((right - x) as u32, (bottom - y) as u32);
        let input = self.texture(size);
        self.queue.write_texture(
            input.as_image_copy(),
            &p.image.data,
            wgpu::TexelCopyBufferLayout {
                bytes_per_row: Some(p.image.width * 4),
                ..Default::default()
            },
            wgpu::Extent3d {
                width: p.image.width,
                height: p.image.height,
                depth_or_array_layers: 1,
            },
        );
        let mut encoder = self.encoder();
        let mut params = layer_params(&p);
        if p.blur > 0 || p.shadow {
            let prepared = self.texture(size);
            params.rect[0] -= x as f32;
            params.rect[1] -= y as f32;
            params.options[1] = 1.;
            params.options[3] = 1.;
            self.pass(
                &mut encoder,
                &self.layer,
                &input,
                Some(canvas),
                &prepared,
                &params,
            );
            if p.blur > 0 {
                for (src, dst, dx, dy) in [(&prepared, &input, 1., 0.), (&input, &prepared, 0., 1.)]
                {
                    let blur = BlurUniforms {
                        axis: [dx, dy, p.blur as f32, 0.],
                        ..Default::default()
                    };
                    self.pass(&mut encoder, &self.blur, src, Some(canvas), dst, &blur);
                }
            }
            drop(input);
            if p.shadow {
                self.queue.submit([encoder.finish()]);
                self.wait()?;
                encoder = self.encoder();
                self.shadow(&mut encoder, canvas, spare, &prepared, &p);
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
                &mut encoder,
                &self.layer,
                &prepared,
                Some(canvas),
                spare,
                &plain,
            );
        } else {
            self.pass(
                &mut encoder,
                &self.layer,
                &input,
                Some(canvas),
                spare,
                &params,
            );
        }
        self.queue.submit([encoder.finish()]);
        std::mem::swap(canvas, spare);
        // Retire this layer before allocating the next pair of work textures.
        self.wait()
    }
    fn shadow(
        &self,
        encoder: &mut wgpu::CommandEncoder,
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
        let tmp = self.texture(size);
        let first_pass = BlurUniforms {
            axis: [first.0, first.1, radius, 1.],
            shadow: [a * p.opacity * 0.65, 0., 0., first.2],
        };
        let second_pass = BlurUniforms {
            axis: [second.0, second.1, radius, 2.],
            shadow: [r, g, b, second.2],
        };
        self.pass(encoder, &self.blur, src, Some(canvas), &tmp, &first_pass);
        self.pass(encoder, &self.blur, &tmp, Some(canvas), spare, &second_pass);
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
            p.image.width as f32,
            p.image.height as f32,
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
        self.render(slide, size, size, false, &frames, (Some(&p.smart_zoom), WidgetSnapshot::new(p.comments.last())))
    }
    fn render_dual(&self, p: &Project, index: usize) -> Result<DualFrames, RenderError> {
        let slide = project_slide(p, index)?;
        if !plan_dual(p, slide, &self.limits())? {
            return self.software.render_dual(p, index);
        }
        let [landscape, portrait] = dual_sizes(p);
        let widgets = WidgetSnapshot::new(p.comments.last());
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
            let max_error = actual
                .data
                .iter()
                .zip(expected.data)
                .map(|(a, b)| a.abs_diff(b))
                .max()
                .unwrap();
            assert!(max_error <= 6, "maximum channel difference {max_error}");
        }
        assert_eq!(gpu.gpu_frame_count(), 2);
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
    p.comments.push(flat_core::CommentItem::new("c", "配信者", "こんにちは"));
    for kind in [flat_core::WidgetKind::Stopwatch, flat_core::WidgetKind::ChatAlert] {
        if let flat_core::LayerKind::Widget { widget_kind, .. } = &mut p.slides[0].layers[0].kind {
            *widget_kind = kind;
        }
        let actual = gpu.render_dual(&p, 0).unwrap();
        let expected = SoftwareRenderer::new().render_dual(&p, 0).unwrap();
        for (a, b) in [(actual.landscape, expected.landscape), (actual.portrait, expected.portrait)] {
            assert_eq!(a.data.len(), b.data.len());
            assert!(a.data.iter().zip(b.data).all(|(x, y)| x.abs_diff(y) <= 2));
        }
    }
    assert_eq!(gpu.gpu_frame_count(), 4);
}
