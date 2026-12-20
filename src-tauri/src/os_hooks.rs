use crate::engine::{lock, StudioState};
use flat_core::{
    redact_sensitive_text, should_mask_window_title, PrivacyGuardConfig, SmartZoomConfig,
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

// Intentionally neither Debug nor Serialize: titles must never leave the evaluator.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OsSnapshot {
    pub foreground_title: Option<String>,
    pub cursor_norm: Option<(f32, f32)>,
    pub left_button_down: bool,
    pub timestamp_ms: u64,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OsMonitorStatus {
    pub running: bool,
    pub supported: bool,
    pub privacy_masked: bool,
    pub matched_keyword: Option<String>,
    pub active_window_label: Option<String>,
    pub smart_zoom_active: bool,
    pub smart_zoom_focus: Option<(f32, f32)>,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct OsAutomationEvaluator {
    status: OsMonitorStatus,
    prev_down: bool,
    target: Option<(f32, f32)>,
    hold_until_ms: u64,
    current: Option<SmartZoomConfig>,
    last_ms: Option<u64>,
}

impl OsAutomationEvaluator {
    pub fn evaluate(
        &mut self,
        event: &OsSnapshot,
        privacy: &PrivacyGuardConfig,
        zoom: &SmartZoomConfig,
    ) -> OsMonitorStatus {
        let title = event.foreground_title.as_deref();
        let masked = title.is_some_and(|t| should_mask_window_title(t, privacy));
        let keyword = title.and_then(|t| {
            let lower = t.to_lowercase();
            privacy
                .sensitive_window_keywords
                .iter()
                .map(|s| s.trim())
                .find(|word| !word.is_empty() && lower.contains(&word.to_lowercase()))
        });
        self.status.privacy_masked = masked;
        self.status.matched_keyword = keyword.filter(|_| masked).map(redact_sensitive_text);
        self.status.active_window_label = if masked || keyword.is_some() {
            Some("[保護対象ウィンドウ]".into())
        } else {
            title.map(redact_sensitive_text)
        };

        if zoom.enabled && !self.prev_down && event.left_button_down {
            if let Some((x, y)) = event
                .cursor_norm
                .filter(|(x, y)| x.is_finite() && y.is_finite())
            {
                self.target = Some((x.clamp(0., 1.), y.clamp(0., 1.)));
                self.hold_until_ms = event.timestamp_ms.saturating_add(3500);
                self.last_ms = None;
            }
        }
        self.prev_down = event.left_button_down;
        self.advance(event.timestamp_ms, zoom);
        self.status.clone()
    }

    fn advance(&mut self, now: u64, zoom: &SmartZoomConfig) {
        if !zoom.enabled {
            self.target = None;
        }
        self.current = self.target.and_then(|(x, y)| {
            let mut base = *zoom;
            base.sanitize();
            let returning = now >= self.hold_until_ms;
            // Manual zoom remains the baseline before and after a click.
            let mut goal = base;
            if !returning {
                goal.focus_x = x;
                goal.focus_y = y;
                goal.scale = (base.scale * 1.5).min(3.);
            }
            let elapsed = match self.last_ms.replace(now) {
                None => 16,
                Some(last) if returning => now.saturating_sub(last.max(self.hold_until_ms)),
                Some(last) => now.saturating_sub(last),
            };
            let weight = 1. - (1. - base.smoothing).powf(elapsed.max(1) as f32 / 16.);
            let mut current = self.current.unwrap_or(base);
            current.focus_x += (goal.focus_x - current.focus_x) * weight;
            current.focus_y += (goal.focus_y - current.focus_y) * weight;
            current.scale += (goal.scale - current.scale) * weight;
            if returning
                && (current.focus_x - base.focus_x).abs() < 0.001
                && (current.focus_y - base.focus_y).abs() < 0.001
                && (current.scale - base.scale).abs() < 0.001
            {
                None
            } else {
                Some(current)
            }
        });
        if self.current.is_none() {
            self.target = None;
        }
        self.status.smart_zoom_active = self.current.is_some();
        self.status.smart_zoom_focus = self.current.map(|z| (z.focus_x, z.focus_y));
    }
}

#[cfg(windows)]
fn probe(timestamp_ms: u64) -> Option<OsSnapshot> {
    use std::ffi::c_void;
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowTextW(hwnd: *mut c_void, text: *mut u16, count: i32) -> i32;
        fn GetCursorPos(point: *mut Point) -> i32;
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetSystemMetrics(index: i32) -> i32;
    }
    let mut text = [0u16; 32768];
    let mut point = Point { x: 0, y: 0 };
    // SAFETY: user32 writes only to the provided POINT and bounded UTF-16 buffer.
    unsafe {
        let hwnd = GetForegroundWindow();
        let foreground_title = if hwnd.is_null() {
            None
        } else {
            let n = GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32);
            (n > 0 && (n as usize) < text.len())
                .then(|| String::from_utf16_lossy(&text[..n as usize]))
        };
        let (width, height) = (GetSystemMetrics(0), GetSystemMetrics(1));
        let cursor_norm = (width > 0 && height > 0 && GetCursorPos(&mut point) != 0).then(|| {
            (
                point.x as f32 / width as f32,
                point.y as f32 / height as f32,
            )
        });
        Some(OsSnapshot {
            foreground_title,
            cursor_norm,
            left_button_down: GetAsyncKeyState(1) < 0,
            timestamp_ms,
        })
    }
}

#[cfg(not(windows))]
fn probe(_: u64) -> Option<OsSnapshot> {
    None
}

pub struct OsMonitorManager {
    scene: Arc<Mutex<StudioState>>,
    worker: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
}

impl OsMonitorManager {
    pub(crate) fn new(scene: Arc<Mutex<StudioState>>) -> Self {
        Self {
            scene,
            worker: None,
        }
    }

    pub fn start(&mut self) -> OsMonitorStatus {
        let scene = self.scene.clone();
        self.start_worker(&mut lock(&scene));
        self.status()
    }

    pub(crate) fn start_for_privacy_guard(&mut self) {
        let scene = self.scene.clone();
        let mut state = lock(&scene);
        if state.project.privacy_guard.enabled {
            self.start_worker(&mut state);
        }
    }

    fn start_worker(&mut self, state: &mut StudioState) {
        if self.worker.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let scene = self.scene.clone();
        let start = Instant::now();
        let initial = probe(0);
        state.os_evaluator.status.running = true;
        state.os_evaluator.status.last_error = None;
        state.update_os(initial, 0);
        match thread::Builder::new()
            .name("os-monitor".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(16))
                {
                    let now = start.elapsed().as_millis() as u64;
                    let event = probe(now);
                    let mut state = lock(&scene);
                    let timestamp = if event.is_some() {
                        now
                    } else {
                        state
                            .os_simulation_time
                            .0
                            .saturating_add(state.os_simulation_time.1.elapsed().as_millis() as u64)
                    };
                    state.update_os(event, timestamp);
                }
            }) {
            Ok(handle) => self.worker = Some((tx, handle)),
            Err(_) => {
                state.reset_os();
                state.os_evaluator.status.last_error =
                    Some("OS 監視を開始できませんでした。".into());
            }
        }
    }

    pub fn stop(&mut self) -> OsMonitorStatus {
        if let Some((tx, worker)) = self.worker.take() {
            let _ = tx.send(());
            let _ = worker.join();
        }
        lock(&self.scene).reset_os();
        self.status()
    }

    pub fn status(&self) -> OsMonitorStatus {
        OsMonitorStatus {
            supported: cfg!(windows),
            ..lock(&self.scene).os_evaluator.status.clone()
        }
    }

    pub fn simulate_event(&mut self, event: OsSnapshot) -> OsMonitorStatus {
        if self.worker.is_none() && !self.start().running {
            return self.status();
        }
        let mut scene = lock(&self.scene);
        scene.os_simulation_time = (event.timestamp_ms, Instant::now());
        scene.update_os(Some(event), 0);
        OsMonitorStatus {
            supported: cfg!(windows),
            ..scene.os_evaluator.status.clone()
        }
    }
}

impl Drop for OsMonitorManager {
    fn drop(&mut self) {
        self.stop();
    }
}

impl StudioState {
    fn reset_os(&mut self) {
        self.os_evaluator = OsAutomationEvaluator::default();
        self.os_privacy_masked = false;
        self.os_smart_zoom_override = None;
    }

    fn update_os(&mut self, event: Option<OsSnapshot>, now: u64) {
        let privacy = &self.project.privacy_guard;
        let zoom = &self.project.smart_zoom;
        if let Some(event) = event {
            self.os_evaluator.evaluate(&event, privacy, zoom);
        } else {
            self.os_evaluator.advance(now, zoom);
            if !privacy.enabled {
                self.os_evaluator.status.privacy_masked = false;
                self.os_evaluator.status.matched_keyword = None;
            }
        }
        self.os_privacy_masked = self.os_evaluator.status.privacy_masked;
        self.os_smart_zoom_override = self.os_evaluator.current;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_filtered_before_serialization() {
        let mut evaluator = OsAutomationEvaluator::default();
        let privacy = PrivacyGuardConfig {
            enabled: true,
            ..Default::default()
        };
        let mut event = OsSnapshot {
            foreground_title: Some("aWs - confidential document".into()),
            ..Default::default()
        };
        let status = evaluator.evaluate(&event, &privacy, &Default::default());
        assert!(status.privacy_masked);
        assert_eq!(status.matched_keyword.as_deref(), Some("AWS"));
        assert_eq!(
            status.active_window_label.as_deref(),
            Some("[保護対象ウィンドウ]")
        );
        assert!(!serde_json::to_string(&status)
            .unwrap()
            .contains("confidential"));
        event.foreground_title = Some("Editor ghp_secret".into());
        let status = evaluator.evaluate(&event, &privacy, &Default::default());
        assert!(!status.privacy_masked);
        assert_eq!(status.matched_keyword, None);
        assert_eq!(
            status.active_window_label.as_deref(),
            Some("Editor [REDACTED]")
        );
    }

    #[test]
    fn held_button_does_not_retarget_or_extend_zoom() {
        let mut evaluator = OsAutomationEvaluator::default();
        let zoom = SmartZoomConfig {
            enabled: true,
            ..Default::default()
        };
        let mut event = OsSnapshot {
            cursor_norm: Some((1., 0.)),
            left_button_down: true,
            timestamp_ms: 100,
            ..Default::default()
        };
        let privacy = Default::default();
        let status = evaluator.evaluate(&event, &privacy, &zoom);
        assert!(status.smart_zoom_active);
        let (x, y) = status.smart_zoom_focus.unwrap();
        assert!(x > 0.5 && x < 1. && y < 0.5);
        assert!(evaluator.current.unwrap().scale > zoom.scale);
        event.cursor_norm = Some((0., 1.));
        event.timestamp_ms = 3599;
        evaluator.evaluate(&event, &privacy, &zoom);
        assert_eq!(evaluator.target, Some((1., 0.)));
        event.timestamp_ms = 3616;
        let returning = evaluator
            .evaluate(&event, &privacy, &zoom)
            .smart_zoom_focus
            .unwrap();
        assert!(returning.0 < 1. && returning.0 > 0.5);
        event.timestamp_ms = 5000;
        assert!(
            !evaluator
                .evaluate(&event, &privacy, &zoom)
                .smart_zoom_active
        );
        assert!(evaluator.current.is_none());
    }

    #[test]
    fn ignores_invalid_clicks_and_clamps_coordinates() {
        let mut evaluator = OsAutomationEvaluator::default();
        let zoom = SmartZoomConfig {
            enabled: true,
            smoothing: 1.,
            ..Default::default()
        };
        let mut event = OsSnapshot {
            cursor_norm: Some((f32::NAN, 0.)),
            left_button_down: true,
            ..Default::default()
        };
        let privacy = Default::default();
        assert!(
            !evaluator
                .evaluate(&event, &privacy, &zoom)
                .smart_zoom_active
        );
        event.left_button_down = false;
        evaluator.evaluate(&event, &privacy, &zoom);
        event.left_button_down = true;
        event.cursor_norm = Some((-1., 2.));
        assert_eq!(
            evaluator.evaluate(&event, &privacy, &zoom).smart_zoom_focus,
            Some((0., 1.))
        );
    }
}
