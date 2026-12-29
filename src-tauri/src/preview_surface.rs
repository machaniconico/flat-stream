use crate::engine::{lock, StudioEngine};
#[cfg(any(windows, test))]
use flat_render::{FramePath, RenderError, SurfaceError};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

#[derive(Clone, Debug, Deserialize)]
pub struct PreviewPaneLayout {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    vertical: bool,
    program: bool,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSurfaceLayout {
    generation: u64,
    seq: u64,
    client_width: u32,
    client_height: u32,
    visible: bool,
    panes: Vec<PreviewPaneLayout>,
}

impl PreviewSurfaceLayout {
    fn active(&self) -> bool {
        self.visible && self.client_width != 0 && self.client_height != 0 && !self.panes.is_empty()
    }
    fn valid(&self) -> bool {
        if self.generation == 0
            || self.seq == 0
            || self.panes.len() > 2
            || self.client_width.max(self.client_height) > 16384
        {
            return false;
        }
        if !self.active() {
            return true;
        }
        if let [a, b] = self.panes.as_slice() {
            if (a.program, a.vertical) == (b.program, b.vertical) {
                return false;
            }
        }
        self.panes.iter().all(|p| {
            p.width > 0
                && p.height > 0
                && p.x
                    .checked_add(p.width)
                    .is_some_and(|v| v <= self.client_width)
                && p.y
                    .checked_add(p.height)
                    .is_some_and(|v| v <= self.client_height)
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSurfaceStats {
    mode: &'static str,
    reason: Option<String>,
    generation: u64,
    presented_seq: u64,
    fps: f64,
    last_present_age_ms: Option<u64>,
}

#[derive(Default)]
struct State {
    layout: PreviewSurfaceLayout,
    minimized: bool,
    running: bool,
    closed: bool,
    reason: Option<String>,
    presented: u64,
    last: Option<Instant>,
    fps: f64,
}
impl State {
    fn reset(&mut self) {
        self.presented = 0;
        self.last = None;
        self.fps = 0.;
    }
    #[cfg(any(windows, test))]
    fn finish_frame(&mut self, result: Result<FramePath, RenderError>) -> Result<(), RenderError> {
        let reason = match result {
            Ok(FramePath::Gpu) => {
                self.last = Some(Instant::now());
                self.presented = self.layout.seq;
                self.reason = None;
                return Ok(());
            }
            Ok(FramePath::Software(_)) => "software_scene",
            Err(RenderError::Surface(
                SurfaceError::Timeout | SurfaceError::Outdated | SurfaceError::Lost,
            )) => "surface_retry",
            Err(e) => return Err(e),
        };
        self.reason = Some(reason.into());
        self.reset();
        Ok(())
    }
    fn stats(&self) -> PreviewSurfaceStats {
        PreviewSurfaceStats {
            mode: if self.reason.is_none() && self.running {
                "native"
            } else {
                "legacy"
            },
            reason: self.reason.clone(),
            generation: self.layout.generation,
            presented_seq: self.presented,
            fps: self.fps,
            last_present_age_ms: self.last.map(|t| t.elapsed().as_millis() as u64),
        }
    }
}

#[derive(Default)]
pub struct PreviewSurfaceManager {
    shared: Arc<(Mutex<State>, Condvar)>,
    #[cfg(windows)]
    visual: Option<Arc<Mutex<wry::WindowsPreviewVisual>>>,
    #[cfg(windows)]
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl PreviewSurfaceManager {
    pub fn new(studio: Arc<StudioEngine>) -> Self {
        let manager = Self {
            #[cfg(windows)]
            visual: wry::take_windows_preview_visual("main").map(|v| Arc::new(Mutex::new(v))),
            ..Default::default()
        };
        let gpu = studio.renderer_info().backend == "wgpu";
        manager.select(studio, gpu);
        manager
    }
    pub fn set_layout(&self, layout: PreviewSurfaceLayout) -> Result<PreviewSurfaceStats, String> {
        if !layout.valid() {
            return Err("Invalid preview layout".into());
        }
        let mut s = lock(&self.shared.0);
        if (layout.generation, layout.seq) > (s.layout.generation, s.layout.seq) {
            s.layout = layout;
            s.reset();
            self.shared.1.notify_one();
        }
        Ok(s.stats())
    }
    pub fn stats(&self) -> PreviewSurfaceStats {
        lock(&self.shared.0).stats()
    }
    pub fn resize(&self, minimized: bool) {
        let mut s = lock(&self.shared.0);
        s.minimized = minimized;
        if minimized {
            s.reset();
        }
        self.shared.1.notify_one();
    }
    pub fn stop(&self) {
        #[cfg(windows)]
        let mut handle = lock(&self.worker);
        lock(&self.shared.0).closed = true;
        self.signal_stop("stopped");
        #[cfg(windows)]
        if let Some(worker) = handle.take() {
            let _ = worker.join();
        }
    }
    fn signal_stop(&self, reason: &str) {
        let mut s = lock(&self.shared.0);
        s.running = false;
        s.reason = Some(reason.into());
        s.reset();
        self.shared.1.notify_one();
    }
    pub fn select(&self, _studio: Arc<StudioEngine>, gpu: bool) {
        #[cfg(windows)]
        let mut handle = lock(&self.worker);
        if lock(&self.shared.0).closed {
            return;
        }
        self.signal_stop(if gpu {
            "composition unavailable"
        } else {
            "software"
        });
        #[cfg(windows)]
        {
            if let Some(worker) = handle.take() {
                let _ = worker.join();
            }
            let Some(visual) = self.visual.clone().filter(|_| gpu) else {
                return;
            };
            let shared = self.shared.clone();
            {
                let mut s = lock(&shared.0);
                s.running = true;
                s.reason = None;
            }
            match std::thread::Builder::new()
                .name("preview-surface".into())
                .spawn(move || {
                    let visual = lock(&visual);
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run(&_studio, &shared, &visual)
                    }));
                    visual.clear();
                    let mut s = lock(&shared.0);
                    if s.running {
                        s.running = false;
                        s.reason =
                            Some(result.unwrap_or_else(|_| "preview worker panicked".into()));
                        s.reset();
                    }
                }) {
                Ok(worker) => *handle = Some(worker),
                Err(e) => self.signal_stop(&e.to_string()),
            }
        }
    }
}

#[cfg(windows)]
fn run(
    studio: &StudioEngine,
    (mutex, wake): &(Mutex<State>, Condvar),
    visual: &wry::WindowsPreviewVisual,
) -> String {
    use flat_render::{PreviewSurfaceRenderer, SceneDraw, SurfacePaneDraw, WidgetSnapshot};
    use std::time::Duration;
    // The owning visual remains locked until the surface has been dropped.
    let renderer = match unsafe { PreviewSurfaceRenderer::new(visual.as_raw()) } {
        Ok(r) => r,
        Err(e) => return e.to_string(),
    };
    let profile = std::env::var("FLAT_STREAM_PREVIEW_PROFILE").as_deref() == Ok("1");
    let mut start = Instant::now();
    let mut count = 0u32;
    // FIFO follows the monitor, which may refresh well above 60 Hz.
    // Absolute deadlines avoid accumulating sleep and submission jitter.
    let period = Duration::from_secs_f64(1.0 / 60.0);
    let mut next = start;
    loop {
        let layout = {
            let mut s = lock(mutex);
            while s.running && (s.minimized || !s.layout.active()) {
                s = wake.wait(s).unwrap_or_else(|e| e.into_inner());
                start = Instant::now();
                next = start;
                count = 0;
            }
            if !s.running {
                return "stopped".into();
            }
            s.layout.clone()
        };
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next += period;
        if next < Instant::now() {
            next = Instant::now() + period;
        }
        let samples = {
            let mut scene = lock(&studio.scene);
            layout
                .panes
                .iter()
                .map(|p| scene.surface_sample(p.program, p.vertical))
                .collect::<Result<Vec<_>, _>>()
        };
        let samples = match samples {
            Ok(samples) => samples,
            Err(reason) => {
                let mut s = lock(mutex);
                if !s.running {
                    return "stopped".into();
                }
                count = 0;
                s.reason = Some(reason);
                s.reset();
                drop(wake.wait_timeout(s, Duration::from_millis(50)));
                continue;
            }
        };
        let panes: Vec<_> = layout
            .panes
            .iter()
            .zip(&samples)
            .map(|(p, s)| SurfacePaneDraw {
                rect: [p.x, p.y, p.width, p.height],
                scene: SceneDraw {
                    slide: &s.slide,
                    source: s.source,
                    target: s.target,
                    cover: s.cover,
                    frames: &s.frames,
                    zoom: Some(&s.zoom),
                    widgets: WidgetSnapshot::new(s.comment.as_ref()).with_subtitle_style(s.subtitle_style),
                },
            })
            .collect();
        let size = (layout.client_width, layout.client_height);
        {
            let s = lock(mutex);
            if !s.running
                || s.minimized
                || (s.layout.generation, s.layout.seq) != (layout.generation, layout.seq)
            {
                continue;
            }
        }
        let result = renderer.render_panes_to_surface(size, &panes);
        if matches!(result, Ok(FramePath::Gpu)) && renderer.needs_commit() {
            if let Err(e) = visual.commit() {
                return e.to_string();
            }
        }
        let mut s = lock(mutex);
        if !s.running
            || s.minimized
            || (s.layout.generation, s.layout.seq) != (layout.generation, layout.seq)
        {
            continue;
        }
        if let Err(e) = s.finish_frame(result) {
            return e.to_string();
        }
        if s.reason.is_some() {
            count = 0;
            drop(wake.wait_timeout(s, Duration::from_millis(50)));
            continue;
        }
        // Start the sampling interval at the first completed Present.
        if count == 0 {
            start = Instant::now();
        }
        count += 1;
        if start.elapsed().as_secs() >= 1 {
            s.fps = f64::from(count - 1) / start.elapsed().as_secs_f64();
            let fps = s.fps;
            drop(s);
            if profile {
                StudioEngine::log_preview(&format!(
                    "preview renderer_kind=native fps={fps:.2} panes={}",
                    panes.len()
                ));
            }
            count = 1;
            start = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn layout() -> PreviewSurfaceLayout {
        PreviewSurfaceLayout {
            generation: 1,
            seq: 2,
            client_width: 640,
            client_height: 360,
            visible: true,
            panes: vec![PreviewPaneLayout {
                x: 0,
                y: 0,
                width: 640,
                height: 360,
                vertical: false,
                program: false,
            }],
        }
    }
    #[test]
    fn validates_bounds_and_rejects_stale_updates() {
        let manager = PreviewSurfaceManager::default();
        assert_eq!(manager.stats().mode, "legacy");
        let mut l = layout();
        manager.set_layout(l.clone()).unwrap();
        l.seq = 1;
        l.visible = false;
        manager.set_layout(l).unwrap();
        assert!(lock(&manager.shared.0).layout.active());
        let mut l = layout();
        l.panes[0].x = u32::MAX;
        assert!(!l.valid());
        l.panes = vec![layout().panes.remove(0); 3];
        assert!(!l.valid());
        let mut l = layout();
        l.client_width = 0;
        assert!(l.valid() && !l.active());
        assert!(!PreviewSurfaceLayout {
            panes: vec![],
            ..layout()
        }
        .active());
    }
    #[test]
    fn resumes_native_after_software_scene_and_repeated_surface_errors() {
        let mut state = State {
            running: true,
            layout: layout(),
            ..State::default()
        };
        state.finish_frame(Ok(FramePath::Gpu)).unwrap();
        state
            .finish_frame(Ok(FramePath::Software(
                flat_render::CpuReason::UnsupportedFilter,
            )))
            .unwrap();
        let fallback = state.stats();
        assert_eq!(fallback.mode, "legacy");
        assert_eq!(fallback.reason.as_deref(), Some("software_scene"));
        assert_eq!(fallback.presented_seq, 0);
        assert_eq!(fallback.last_present_age_ms, None);
        state.finish_frame(Ok(FramePath::Gpu)).unwrap();
        assert_eq!(state.stats().mode, "native");
        assert_eq!(state.stats().presented_seq, 2);

        for _ in 0..8 {
            for error in [
                SurfaceError::Timeout,
                SurfaceError::Outdated,
                SurfaceError::Lost,
            ] {
                state
                    .finish_frame(Err(RenderError::Surface(error)))
                    .unwrap();
                assert_eq!(state.stats().mode, "legacy");
                assert!(state.running);
            }
        }
        state.finish_frame(Ok(FramePath::Gpu)).unwrap();
        assert_eq!(state.stats().mode, "native");
        assert_eq!(state.stats().reason, None);
        assert_eq!(state.stats().presented_seq, 2);
        assert!(state
            .finish_frame(Err(RenderError::Surface(SurfaceError::OutOfMemory)))
            .is_err());
    }

    #[test]
    fn legacy_without_gpu_or_windows() {
        let studio = Arc::new(StudioEngine::new());
        let manager = PreviewSurfaceManager::default();
        manager.select(studio.clone(), false);
        assert_eq!(manager.stats().mode, "legacy");
        assert_eq!(manager.stats().reason.as_deref(), Some("software"));
        #[cfg(not(windows))]
        {
            manager.select(studio, true);
            assert_eq!(manager.stats().mode, "legacy");
        }
    }
}
