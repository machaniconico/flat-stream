//! A session owns one mailbox. Workers only hold weak references to it, so
//! cancellation never waits for a driver and old generations cannot publish.
#![forbid(unsafe_code)]
mod probe;
use super::{lock, StudioEngine, StudioResult};
use flat_capture::{
    NativeCaptureBackend, NativeCaptureCapability, NativeCapturePolicy, NativeCaptureTarget,
};
use flat_core::game_capture::{
    classify_anti_cheat_process, AntiCheatMatch, GameCaptureDetailsV2, GameCaptureFrameDetailsV2,
    GameCaptureV2FrameInfo, GameGraphicsApi, VendorApproval, VulkanLayerStatus, GAME_GRAPHICS_APIS,
};
use flat_core::{
    game_capture::{canonical_game_window, is_game_capture_protected_process},
    GameCaptureCapability, GameCaptureMode, GameCaptureReason as Reason, GameCaptureStartRequest,
    GameCaptureState as State, GameCaptureStatus, LayerKind, Project, Slide,
};
use flat_render::Frame;
pub use probe::*;
use std::{
    sync::{mpsc, Arc, Mutex, Weak},
    thread,
    time::{Duration, Instant},
};
pub struct GameCaptureEvidence {
    pub target_executable: Option<String>,
    pub running_executables: Vec<String>,
    pub inventory_complete: bool,
    pub helper_ev: bool,
    pub hook_ev: bool,
    pub hook_provider: bool,
}
pub enum GameCaptureFixtureEvent {
    Pending,
    Frame(flat_render::Frame),
    Exited,
    Failed,
}
pub trait GameCaptureFeed: Send {
    fn poll(&mut self) -> GameCaptureFixtureEvent;
    fn poll_v2_frame_info(&mut self) -> Option<GameCaptureV2FrameInfo> {
        None
    }
}
#[allow(clippy::result_unit_err)]
pub trait GameCaptureDriver: Send + Sync + 'static {
    fn capability(&self) -> GameCaptureCapability;
    fn vulkan_layer_status(&self) -> VulkanLayerStatus {
        VulkanLayerStatus::Unsupported
    }
    fn target_graphics_api(&self, _: &NativeCaptureTarget) -> Option<GameGraphicsApi> {
        None
    }
    fn vendor_approval(&self, _: &NativeCaptureTarget) -> Option<VendorApproval> {
        None
    }
    fn evidence(&self, target: &flat_capture::NativeCaptureTarget) -> GameCaptureEvidence;
    fn target_matches(&self, target: &flat_capture::NativeCaptureTarget) -> bool;
    fn open_hook(
        &self,
        target: &flat_capture::NativeCaptureTarget,
    ) -> Result<Box<dyn GameCaptureFeed>, ()>;
    fn open_wgc(
        &self,
        target: &flat_capture::NativeCaptureTarget,
    ) -> Result<Box<dyn GameCaptureFeed>, ()>;
}
const INVALID: &str = "GAME_CAPTURE_INVALID_REQUEST";
const UNAVAILABLE: &str = "GAME_CAPTURE_UNAVAILABLE";

pub(crate) fn available(n: &NativeCaptureCapability) -> bool {
    cfg!(windows)
        && NativeCapturePolicy::from_env() != NativeCapturePolicy::Off
        && n.available
        && n.window
        && n.backend == Some(NativeCaptureBackend::WindowsGraphicsCapture)
}
fn capability(n: &NativeCaptureCapability) -> GameCaptureCapability {
    let available = available(n);
    GameCaptureCapability {
        available,
        wgc_available: available,
        hook_available: false,
        default_mode: GameCaptureMode::Auto,
        reason: (!available).then_some(if cfg!(windows) {
            Reason::WgcUnavailable
        } else {
            Reason::UnsupportedPlatform
        }),
    }
}

#[derive(PartialEq)]
struct Binding {
    slide: String,
    layer: String,
    source: String,
}
struct Live {
    details: Option<GameCaptureFrameDetailsV2>,
    status: GameCaptureStatus,
    frame: Option<Arc<Frame>>,
}
#[derive(Default)]
pub(super) struct Session {
    generation: u32,
    bound: Option<(Binding, Arc<Mutex<Live>>)>,
}
pub(super) struct Sample<'a> {
    binding: &'a Binding,
    pub key: String,
    pub frame: Option<Arc<Frame>>,
    transition: bool,
}
impl Sample<'_> {
    pub(super) fn matches(&self, id: &str, source: &str) -> bool {
        source == self.binding.source
            && (id == self.binding.layer
                || self.transition
                    && ["magic-from-", "magic-to-"]
                        .iter()
                        .any(|p| id.strip_prefix(p) == Some(&self.binding.layer)))
    }
}
enum Admission {
    Active(GameCaptureStatus),
    New { reuse: bool },
}
impl Session {
    fn admit(&self, project: &Project, binding: &Binding) -> StudioResult<Admission> {
        let slide = project.slide(&binding.slide).ok_or(INVALID)?;
        let reuse = self.bound.as_ref().is_some_and(|(b, _)| b == binding);
        let status = self.status();
        if !matches!(status.state, State::Idle | State::Unavailable) {
            return if reuse {
                Ok(Admission::Active(status))
            } else {
                Err("GAME_CAPTURE_BUSY".into())
            };
        }
        if !reuse && slide.layers.iter().any(|l| l.id == binding.layer) {
            return Err(INVALID.into());
        }
        Ok(Admission::New { reuse })
    }

    pub(super) fn cancel(&mut self) {
        self.bound = None
    }
    pub(super) fn reconcile(&mut self, project: &Project) {
        if let Some((b, _)) = &self.bound {
            if !project.slide(&b.slide).is_some_and(|s| {
                s.layers.iter().any(|l| {
                    l.id == b.layer
                        && matches!(&l.kind, LayerKind::Window { source_id, .. } if source_id == &b.source)
                })
            }) {
                self.cancel()
            }
        }
    }
    pub(super) fn sample(&self, slide: &Slide, from: Option<&Slide>) -> Option<Sample<'_>> {
        let (binding, live) = self.bound.as_ref()?;
        if slide.id != binding.slide && from.is_none_or(|s| s.id != binding.slide) {
            return None;
        }
        Some(Sample {
            binding,
            key: format!("Game:{}", self.generation),
            frame: lock(live).frame.clone(),
            transition: from.is_some(),
        })
    }
    fn status(&self) -> GameCaptureStatus {
        self.bound
            .as_ref()
            .map(|(_, live)| lock(live).status.clone())
            .unwrap_or(GameCaptureStatus {
                generation: self.generation,
                mode: GameCaptureMode::Auto,
                state: State::Idle,
                reason: None,
            })
    }
}
impl StudioEngine {
    #[doc(hidden)]
    pub fn with_game_capture_driver(driver: Arc<dyn GameCaptureDriver>) -> Self {
        let mut engine = Self::new();
        engine.game_driver = Some(driver);
        engine
    }
    pub fn get_game_capture_capability(&self) -> GameCaptureCapability {
        self.game_driver.as_ref().map_or_else(
            || capability(&self.native_capture_capability()),
            |d| d.capability(),
        )
    }
    pub fn get_game_capture_details_v2(&self) -> GameCaptureDetailsV2 {
        let available = self.get_game_capture_capability().available;
        let vulkan_layer = self
            .game_driver
            .as_ref()
            .map_or_else(probe::native_status, |d| d.vulkan_layer_status());
        let scene = lock(&self.scene);
        let (status, frame) = match &scene.game.bound {
            Some((_, live)) => {
                let snapshot = lock(live);
                (snapshot.status.clone(), snapshot.details)
            }
            None => (scene.game.status(), None),
        };
        GameCaptureDetailsV2 {
            schema_version: 2,
            supported_graphics_apis: if available {
                GAME_GRAPHICS_APIS.to_vec()
            } else {
                vec![]
            },
            vulkan_layer,
            status,
            frame,
        }
    }
    pub fn get_game_capture_status(&self) -> GameCaptureStatus {
        lock(&self.scene).game.status()
    }
    pub fn stop_game_capture(&self) -> StudioResult<GameCaptureStatus> {
        let mut scene = lock(&self.scene);
        scene.game.cancel();
        Ok(scene.game.status())
    }
    pub fn start_game_capture(
        &self,
        request: GameCaptureStartRequest,
    ) -> StudioResult<GameCaptureStatus> {
        let GameCaptureStartRequest {
            slide_id,
            mut layer,
            mode,
        } = request;
        let LayerKind::Window { source_id, .. } = &layer.kind else {
            return Err(INVALID.into());
        };
        if !canonical_game_window(source_id) {
            return Err(INVALID.into());
        }
        let target = NativeCaptureTarget::parse(source_id).map_err(|_| INVALID)?;
        if !matches!(target, NativeCaptureTarget::WgcWindow { .. }) {
            return Err(INVALID.into());
        }
        let binding = Binding {
            slide: slide_id,
            layer: layer.id.clone(),
            source: source_id.clone(),
        };
        layer.validate_filter_ids().map_err(|_| INVALID)?;
        layer.sanitize();
        {
            let scene = lock(&self.scene);
            if let Admission::Active(status) = scene.game.admit(&scene.project, &binding)? {
                return Ok(status);
            }
        }
        // Native capability probing can wait on the OS. Recheck admission
        // under the scene lock before committing any project changes.
        let driver = self
            .game_driver
            .clone()
            .unwrap_or_else(|| Arc::new(Native::default()));
        let cap = driver.capability();
        let mut scene = lock(&self.scene);
        let same = match scene.game.admit(&scene.project, &binding)? {
            Admission::Active(status) => return Ok(status),
            Admission::New { reuse } => reuse,
        };
        if !cap.available || !cap.wgc_available {
            return Err(UNAVAILABLE.into());
        }
        let generation = scene.game.generation.checked_add(1).ok_or(UNAVAILABLE)?;
        let status = GameCaptureStatus {
            generation,
            mode,
            state: State::Starting,
            reason: None,
        };
        let live = Arc::new(Mutex::new(Live {
            details: None,
            status: status.clone(),
            frame: None,
        }));
        let worker = Worker {
            injected: self.game_driver.is_some(),
            live: Arc::downgrade(&live),
            driver,
            target,
        };
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("game-capture".into())
            .spawn(move || {
                if rx.recv().is_ok() {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker.run(cap.hook_available)
                    }));
                    if result.is_err() {
                        worker.publish(State::Unavailable, Some(Reason::WgcUnavailable), None);
                    }
                }
            })
            .map_err(|_| UNAVAILABLE)?;
        if !same {
            scene.slide_mut(&binding.slide)?.layers.push(layer);
            scene.publish_items();
        }
        scene.game = Session {
            generation,
            bound: Some((binding, live)),
        };
        let _ = tx.send(());
        Ok(status)
    }
}

fn gate(
    e: GameCaptureEvidence,
    hook_available: bool,
    approval: Option<VendorApproval>,
    injected: bool,
) -> Option<Reason> {
    // Pre-approval fixtures also supplied opaque diagnostic strings in the inventory.
    // Only those drivers retain the legacy inventory format.
    let legacy_fixture = injected && approval.is_none();
    let mut unknown = e.target_executable.is_none();
    for name in e.target_executable.iter().chain(&e.running_executables) {
        if is_game_capture_protected_process(name) {
            return Some(Reason::AntiCheatGuard);
        }
        match classify_anti_cheat_process(name) {
            AntiCheatMatch::Protected(_) => return Some(Reason::AntiCheatGuard),
            AntiCheatMatch::Invalid => {
                unknown |= !legacy_fixture || e.target_executable.as_ref() == Some(name);
            }
            AntiCheatMatch::Unlisted => {}
        }
    }
    if !e.helper_ev || !e.hook_ev {
        Some(Reason::UnsignedHook)
    } else if (!legacy_fixture && approval != Some(VendorApproval::Approved))
        || unknown
        || !hook_available
        || !e.hook_provider
        || !e.inventory_complete
    {
        Some(Reason::HookUnavailable)
    } else {
        None
    }
}
struct Worker {
    injected: bool,
    live: Weak<Mutex<Live>>,
    driver: Arc<dyn GameCaptureDriver>,
    target: NativeCaptureTarget,
}
impl Worker {
    fn publish(
        &self,
        state: State,
        reason: Option<Reason>,
        frame: Option<(Frame, Option<GameCaptureFrameDetailsV2>)>,
    ) -> bool {
        let Some(live) = self.live.upgrade() else {
            return false;
        };
        let mut current = lock(&live);
        current.status.state = state;
        current.status.reason = reason;
        current.details = frame.as_ref().and_then(|(_, d)| *d);
        current.frame = frame.map(|(f, _)| Arc::new(f));
        true
    }
    fn run(&self, hook_available: bool) {
        if self.live.strong_count() == 0 {
            return;
        }
        let start = Instant::now();
        let evidence = self.driver.evidence(&self.target);
        let approval = self.driver.vendor_approval(&self.target);
        let legacy_fixture = self.injected && approval.is_none();
        let switch = gate(evidence, hook_available, approval, self.injected)
            .or_else(|| {
                (self.driver.target_graphics_api(&self.target) == Some(GameGraphicsApi::Vulkan)
                    && self.driver.vulkan_layer_status() != VulkanLayerStatus::Ready)
                    .then_some(Reason::HookUnavailable)
            })
            .or_else(|| self.leg(None, start));
        let Some(reason) = switch else { return };
        // A lost pin is terminal, even if the handle is reused before WGC opens.
        // Older fixture drivers model a transient mismatch followed by recovery.
        if reason == Reason::ProcessExited && !legacy_fixture {
            self.publish(State::Unavailable, Some(reason), None);
            return;
        }
        if !self.publish(State::WgcStarting, Some(reason), None) {
            return;
        }
        if let Some(loss) = self.leg(switch, Instant::now()) {
            let final_reason = if reason == Reason::ProcessExited
                || loss == Reason::ProcessExited
                || !self.driver.target_matches(&self.target)
            {
                Reason::ProcessExited
            } else {
                Reason::WgcUnavailable
            };
            self.publish(State::Unavailable, Some(final_reason), None);
        }
    }
    // Legs run serially. Only this worker may publish to its generation's mailbox.
    fn leg(&self, switch: Option<Reason>, start: Instant) -> Option<Reason> {
        use GameCaptureFixtureEvent::*;
        let hook = switch.is_none();
        let mut deadline = Some(start + Duration::from_millis(if hook { 800 } else { 2000 }));
        if self.live.strong_count() == 0 {
            return None;
        }
        if !self.driver.target_matches(&self.target) {
            return Some(Reason::ProcessExited);
        }
        let mut feed = if hook {
            self.driver.open_hook(&self.target)
        } else {
            self.driver.open_wgc(&self.target)
        }
        .ok();
        loop {
            if self.live.strong_count() == 0 {
                return None;
            }
            // Keep checking the window even when a static WGC feed stays pending.
            if !self.driver.target_matches(&self.target) {
                return Some(Reason::ProcessExited);
            }
            let event = feed.as_mut().map_or(Failed, |f| f.poll());
            let info = if hook && matches!(event, Frame(_)) {
                feed.as_mut().and_then(|f| f.poll_v2_frame_info())
            } else {
                None
            };
            let details = match info {
                Some(i) => match GameCaptureFrameDetailsV2::from_info(i) {
                    Some(f) => Some(f),
                    None => return Some(Reason::HookUnavailable),
                },
                None => None,
            };
            match event {
                Exited if !hook => return Some(Reason::ProcessExited),
                Failed | Exited => return Some(Reason::HookUnavailable),
                Frame(ref f)
                    if !f.is_valid() || !flat_core::canvas_size_supported(f.width, f.height) =>
                {
                    return Some(Reason::HookUnavailable)
                }
                _ => (),
            }
            let now = Instant::now();
            if deadline.is_some_and(|d| now >= d) {
                return Some(Reason::HookTimeout);
            }
            if let Frame(f) = event {
                if !self.driver.target_matches(&self.target) {
                    return Some(Reason::ProcessExited);
                }
                if !self.publish(
                    if hook {
                        State::HookActive
                    } else {
                        State::WgcFallback
                    },
                    switch,
                    Some((f, details)),
                ) {
                    return None;
                }
                deadline = hook.then(|| now + Duration::from_millis(750));
            }
            thread::sleep(Duration::from_millis(5))
        }
    }
}

#[derive(Default)]
struct Native {
    #[cfg(windows)]
    owner: Mutex<Option<flat_capture::devices::GameWindowOwner>>,
}
impl GameCaptureDriver for Native {
    fn capability(&self) -> GameCaptureCapability {
        capability(&flat_capture::detect_native_capture_capability())
    }
    fn vendor_approval(&self, _: &NativeCaptureTarget) -> Option<VendorApproval> {
        Some(VendorApproval::PendingVendorApproval)
    }
    fn evidence(&self, _target: &NativeCaptureTarget) -> GameCaptureEvidence {
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut e = GameCaptureEvidence {
            target_executable: None,
            running_executables: vec![],
            inventory_complete: false,
            helper_ev: false,
            hook_ev: false,
            hook_provider: false,
        };
        #[cfg(windows)]
        if let Some(owner) = flat_capture::devices::GameWindowOwner::pin(
            _target,
            &mut e.target_executable,
            &mut e.running_executables,
        ) {
            *lock(&self.owner) = Some(owner);
        }
        e
    }
    fn target_matches(&self, _target: &NativeCaptureTarget) -> bool {
        #[cfg(windows)]
        {
            lock(&self.owner)
                .as_ref()
                .is_some_and(|o| o.matches(_target))
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
    fn open_hook(&self, _: &NativeCaptureTarget) -> Result<Box<dyn GameCaptureFeed>, ()> {
        Err(())
    }
    fn open_wgc(&self, target: &NativeCaptureTarget) -> Result<Box<dyn GameCaptureFeed>, ()> {
        #[cfg(windows)]
        let owner = lock(&self.owner).clone().ok_or(())?;
        let target = target.clone();
        let events = Arc::new(Mutex::new(GameCaptureFixtureEvent::Pending));
        let weak = Arc::downgrade(&events);
        thread::Builder::new()
            .name("game-wgc".into())
            .spawn(move || {
                use flat_capture::{HybridCaptureSource, NativeCaptureConfig, VideoSource};
                let run = || {
                    #[cfg(windows)]
                    if !owner.verify(&target) {
                        return GameCaptureFixtureEvent::Exited;
                    }
                    let mut config = NativeCaptureConfig::new(target.clone(), 1280, 720, 30);
                    config.start_timeout = Duration::from_secs(2);
                    let Ok(mut source) = HybridCaptureSource::open_with_policy(
                        config,
                        None,
                        NativeCapturePolicy::Auto,
                    ) else {
                        return GameCaptureFixtureEvent::Failed;
                    };
                    let mut count = 0;
                    while weak.strong_count() > 0 {
                        let Ok(frame) = source.capture_frame() else {
                            return GameCaptureFixtureEvent::Failed;
                        };
                        let next = source.stats().native_frames;
                        if next > count {
                            #[cfg(windows)]
                            if count == 0 && !owner.verify(&target) {
                                return GameCaptureFixtureEvent::Exited;
                            }
                            count = next;
                            if let Some(slot) = weak.upgrade() {
                                *lock(&slot) = GameCaptureFixtureEvent::Frame(frame)
                            }
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    GameCaptureFixtureEvent::Pending
                };
                let end = run();
                if let Some(slot) = weak.upgrade() {
                    *lock(&slot) = end;
                }
            })
            .map_err(|_| ())?;
        Ok(Box::new(WgcFeed(events)))
    }
}
struct WgcFeed(Arc<Mutex<GameCaptureFixtureEvent>>);
impl GameCaptureFeed for WgcFeed {
    fn poll(&mut self) -> GameCaptureFixtureEvent {
        std::mem::replace(&mut *lock(&self.0), GameCaptureFixtureEvent::Pending)
    }
}
