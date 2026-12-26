use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::AtomicBool;
pub use wgpu::SurfaceError;

const BGRA: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

pub struct SurfacePaneDraw<'a> {
    pub rect: [u32; 4],
    pub scene: SceneDraw<'a>,
}

fn viewport([x, y, w, h]: [u32; 4], size: Size) -> Option<PresentUniforms> {
    (w > 0 && h > 0 && x.checked_add(w)? <= size.0 && y.checked_add(h)? <= size.1).then_some(
        PresentUniforms {
            window: [w, h, x, y].map(|v| v as f32),
        },
    )
}

pub struct PreviewSurfaceRenderer {
    surface: wgpu::Surface<'static>,
    gpu: WgpuRenderer,
    blit: wgpu::RenderPipeline,
    alpha: wgpu::CompositeAlphaMode,
    configured: Mutex<Option<Size>>,
    dirty: AtomicBool,
}

impl PreviewSurfaceRenderer {
    /// # Safety
    /// visual must be a live IDCompositionVisual. wgpu retains a reference.
    #[cfg(windows)]
    pub unsafe fn new(visual: *mut std::ffi::c_void) -> Result<Self, RenderError> {
        catch_unwind(|| {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::DX12,
                ..Default::default()
            });
            let surface = unsafe {
                instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(visual))
            }
            .map_err(|e| RenderError::Gpu(e.to_string()))?;
            let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
            }))
            .map_err(|e| RenderError::Gpu(e.to_string()))?;
            let caps = surface.get_capabilities(&adapter);
            if !matches!(
                adapter.get_info().device_type,
                wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
            ) || !caps.formats.contains(&BGRA)
                || !caps.present_modes.contains(&wgpu::PresentMode::Fifo)
            {
                return Err(RenderError::Gpu("no hardware BGRA FIFO surface".into()));
            }
            let alpha = caps
                .alpha_modes
                .iter()
                .copied()
                .find(|a| *a == wgpu::CompositeAlphaMode::PreMultiplied)
                .or_else(|| caps.alpha_modes.first().copied())
                .ok_or_else(|| RenderError::Gpu("no alpha mode".into()))?;
            let gpu = WgpuRenderer::from_adapter(RenderStyle::default(), &adapter)
                .map_err(|e| RenderError::Gpu(e.to_string()))?;
            let blit = scoped(&gpu.device, || {
                pipeline(&gpu.device, &SHADER_SOURCES[2], BGRA, "fs_blit")
            })
            .map_err(RenderError::Gpu)?;
            Ok(Self {
                surface,
                gpu,
                blit,
                alpha,
                configured: Mutex::default(),
                dirty: AtomicBool::new(false),
            })
        })
        .unwrap_or_else(|e| Err(RenderError::Gpu(panic_message(e))))
    }

    /// A reconfigured swap chain must be committed to the visual tree.
    pub fn needs_commit(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }

    /// Only the GPU path presents a frame. A software path leaves the surface untouched.
    pub fn render_panes_to_surface(
        &self,
        size: Size,
        panes: &[SurfacePaneDraw<'_>],
    ) -> Result<FramePath, RenderError> {
        catch_unwind(AssertUnwindSafe(|| self.present(size, panes)))
            .unwrap_or_else(|e| Err(RenderError::Gpu(panic_message(e))))
    }

    fn present(&self, size: Size, panes: &[SurfacePaneDraw<'_>]) -> Result<FramePath, RenderError> {
        let gpu = &self.gpu;
        gpu.check_device()?;
        let mut configured = self.configured.lock().unwrap();
        if size.0.max(size.1) > gpu.adapter.max_texture_dimension
            || !(1..=2).contains(&panes.len())
            || panes.iter().any(|p| viewport(p.rect, size).is_none())
        {
            return Err(RenderError::InvalidDimensions {
                width: size.0,
                height: size.1,
            });
        }
        for p in panes {
            let s = p.scene;
            let path = plan_frame(
                s.slide,
                s.source,
                s.target,
                s.cover,
                s.frames,
                &gpu.limits(),
            )?;
            if path != FramePath::Gpu {
                return Ok(path);
            }
        }
        if *configured != Some(size) {
            self.surface.configure(
                &gpu.device,
                &wgpu::SurfaceConfiguration {
                    width: size.0,
                    height: size.1,
                    usage: TextureUsages::RENDER_ATTACHMENT,
                    format: BGRA,
                    present_mode: wgpu::PresentMode::Fifo,
                    desired_maximum_frame_latency: 2,
                    alpha_mode: self.alpha,
                    view_formats: vec![],
                },
            );
            *configured = Some(size);
            self.dirty.store(true, Ordering::Relaxed);
        }
        let frame = self.surface.get_current_texture().inspect_err(|e| {
            if matches!(e, wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) {
                *configured = None;
            }
        })?;
        if frame.suboptimal {
            *configured = None;
        }
        let mut cache = gpu.cache();
        let mut encoder = gpu.encoder();
        let mut textures = vec![];
        let mut groups = Vec::with_capacity(panes.len());
        for pane in panes {
            let canvas =
                gpu.encode_scene_to_texture(&mut encoder, &mut cache, &mut textures, pane.scene);
            let view = canvas.create_view(&Default::default());
            let params = viewport(pane.rect, size).unwrap();
            let buffer = gpu
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: None,
                    contents: bytemuck::bytes_of(&params),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            groups.push(gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.blit.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: buffer.as_entire_binding(),
                    },
                ],
            }));
            textures.push(canvas);
        }
        {
            let target = frame.texture.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&pass_descriptor(&[Some(attachment(
                &target,
                wgpu::Color::TRANSPARENT,
            ))]));
            pass.set_pipeline(&self.blit);
            for (pane, group) in panes.iter().zip(&groups) {
                let [x, y, w, h] = pane.rect;
                pass.set_viewport(x as _, y as _, w as _, h as _, 0., 1.);
                pass.set_scissor_rect(x, y, w, h);
                pass.set_bind_group(0, group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        gpu.queue.submit([encoder.finish()]);
        frame.present();
        gpu.check_device()?;
        for t in textures {
            cache.retain_texture(t);
        }
        Ok(FramePath::Gpu)
    }
}

#[test]
fn independent_pane_uvs_and_scissors() {
    for rect in [[10, 20, 320, 180], [350, 20, 180, 320]] {
        let [w, h, x, y] = viewport(rect, (530, 340)).unwrap().window;
        assert_eq!([x, y, w, h], rect.map(|v| v as f32));
        let [left, top, width, height] = rect.map(|v| v as f32);
        assert_eq!(
            [(left + width / 2. - x) / w, (top + height / 2. - y) / h],
            [0.5, 0.5]
        );
    }
    assert!(viewport([u32::MAX, 0, 2, 3], (530, 340)).is_none());
    assert!(viewport([350, 20, 181, 320], (530, 340)).is_none());
}
