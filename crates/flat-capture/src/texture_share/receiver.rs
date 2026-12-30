use super::*;
use crate::{
    validate_raw_layout, FrameSink, NativeBackend, NativeCaptureConfig,
    NativeCaptureError as Capture, NativeCaptureTarget, NativePixelFormat::*, NativeSession,
    NATIVE_STOP_TIMEOUT,
};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Instant,
};
pub struct TextureShareNativeBackend {
    backend: Option<Arc<dyn TextureShareBackend>>,
    game: Option<GameCaptureReceiver>,
    lost_timeout: Duration,
}
impl TextureShareNativeBackend {
    pub fn for_game_capture(receiver: GameCaptureReceiver) -> Self {
        Self {
            backend: None,
            game: Some(receiver),
            lost_timeout: Duration::ZERO,
        }
    }

    pub fn new(backend: Arc<dyn TextureShareBackend>, lost_timeout: Duration) -> Self {
        Self {
            backend: Some(backend),
            game: None,
            lost_timeout,
        }
    }
}
fn map(error: Error) -> Capture {
    match error {
        Error::NotFound(s) | Error::InvalidName(s) => Capture::InvalidTarget(s),
        Error::Unsupported(s) => Capture::Unsupported(s),
        e => Capture::Backend(e.to_string()),
    }
}
struct Session {
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl NativeSession for Session {
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let start = Instant::now();
            while !worker.is_finished() {
                if start.elapsed() >= NATIVE_STOP_TIMEOUT {
                    return;
                }
                thread::sleep(Duration::from_millis(2))
            }
            let _ = worker.join();
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop()
    }
}
impl NativeBackend for TextureShareNativeBackend {
    fn start(
        &mut self,
        cfg: &NativeCaptureConfig,
        sink: FrameSink,
    ) -> Result<Box<dyn NativeSession>, Capture> {
        let backend = self.backend.clone();
        let (name, mut receiver): (String, Box<dyn TextureReceiver>) =
            if let Some(backend) = &backend {
                let name = match &cfg.target {
                    NativeCaptureTarget::Spout { sender }
                    | NativeCaptureTarget::Syphon { sender } => sender.clone(),
                    _ => return Err(Capture::InvalidTarget(cfg.target.to_spec())),
                };
                validate_texture_sender_name(&name).map_err(map)?;

                if backend.kind().native() != cfg.target.backend() {
                    return Err(Capture::Unsupported(cfg.target.to_spec()));
                }
                let receiver = backend.open_receiver(&name).map_err(map)?;

                (name, receiver)
            } else {
                if !matches!(cfg.target, NativeCaptureTarget::WgcWindow { .. }) {
                    return Err(Capture::InvalidTarget("game capture".into()));
                }
                (
                    String::new(),
                    Box::new(
                        self.game
                            .take()
                            .ok_or_else(|| Capture::TargetClosed("game capture".into()))?,
                    ),
                )
            };
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let timeout = self.lost_timeout;
        let worker = thread::Builder::new()
            .name("texture-receiver".into())
            .spawn(move || {
                let run = || {
                    let mut lost = None;
                    let poll = Duration::from_millis(10);
                    while !stopping.load(Ordering::Acquire) && !sink.is_stopped() {
                        let result = receiver.receive(poll, &mut |v| {
                            if stopping.load(Ordering::Acquire) || sink.is_stopped() {
                                return;
                            }
                            if !matches!(v.format, Bgra8 | Bgrx8 | Rgba8 | Rgbx8)
                                || validate_raw_layout(v.width, v.height, v.stride, v.data.len())
                                    .is_err()
                            {
                                // FrameSink counts consecutive failures and resets on a valid submit.
                                sink.fail(Capture::Backend("invalid texture frame".into()));
                            } else {
                                let _ = sink.submit(v);
                            }
                        });
                        match result {
                            Ok(true) => lost = None,
                            Ok(false) if lost.is_none() => continue,
                            Err(_) if backend.is_none() => {
                                sink.fail(Capture::TargetClosed("game capture".into()));
                                break;
                            }
                            Err(Error::NotFound(_)) | Ok(false) => {
                                let Some(backend) = &backend else { break };
                                if lost.get_or_insert_with(Instant::now).elapsed() >= timeout {
                                    sink.fail(Capture::TargetClosed(name.clone()));
                                    break;
                                }
                                thread::sleep(poll);
                                if let Ok(new) = backend.open_receiver(&name) {
                                    receiver = new;
                                    lost = None;
                                }
                            }
                            Err(e) => {
                                sink.fail(map(e));
                                thread::sleep(poll)
                            }
                        }
                    }
                };
                if catch_unwind(AssertUnwindSafe(run)).is_err() {
                    sink.fail(Capture::TargetClosed("texture receiver panic".into()))
                }
            })
            .map_err(|e| Capture::Backend(e.to_string()))?;
        Ok(Box::new(Session {
            stop,
            worker: Some(worker),
        }))
    }
}
