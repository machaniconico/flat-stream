#![forbid(unsafe_code)]
mod controls;
pub use controls::{AudioPluginControlError, AudioPluginControls, AudioPluginParamEdit};
mod ring;
mod sidecar;
mod transport;
use crate::{AudioError, MixerSource};
use flat_core::{audio_plugin_protocol::ShmPcmHeader, AudioPluginSlot};
use serde::Serialize;
pub use sidecar::serve;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use transport::Peer;

// Runtime-only types reused in Tauri.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AudioPluginSlotState {
    Disabled,
    Unavailable,
    Starting,
    Active,
    BypassedTimeout,
    BypassedCrashed,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AudioPluginFailure {
    HostUnavailable,
    PluginUnavailable,
    Capacity,
    Timeout,
    Crashed,
    Protocol,
    Ring,
    NonFiniteOutput,
}
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AudioPluginRecovery {
    Idle,
    Scheduled,
    Starting,
    Cooldown,
    Exhausted,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AudioPluginSlotStatus {
    pub source_id: String,
    pub slot_id: String,
    pub state: AudioPluginSlotState,
    pub failure: Option<AudioPluginFailure>,
    pub recovery: AudioPluginRecovery,
    pub auto_restart_attempts: u8,
    pub retry_in_ms: Option<u32>,
    pub can_restart: bool,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AudioPluginHostStatus {
    pub available: bool,
    pub slots: Vec<AudioPluginSlotStatus>,
}

use AudioPluginFailure as Failure;
use AudioPluginRecovery as Recovery;
use AudioPluginSlotState as State;

#[derive(Debug, Clone)]
pub struct AudioPluginHostOptions {
    pub executable: Option<PathBuf>,
    pub temp_root: PathBuf,
    pub block_timeout: Duration,
    pub max_auto_restarts: u8,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub cooldown: Duration,
}
impl Default for AudioPluginHostOptions {
    fn default() -> Self {
        Self {
            executable: None,
            temp_root: std::env::temp_dir(),
            block_timeout: Duration::from_millis(10),
            max_auto_restarts: 3,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(400),
            cooldown: Duration::from_secs(30),
        }
    }
}
impl AudioPluginHostOptions {
    pub(crate) fn validate(&self) -> Result<(), AudioError> {
        let valid = |d: Duration, max| {
            (1..=max).contains(&d.as_millis()) && Duration::from_millis(d.as_millis() as u64) == d
        };
        if self.max_auto_restarts > 3
            || !valid(self.block_timeout, 250)
            || !valid(self.initial_backoff, 30000)
            || !valid(self.max_backoff, 30000)
            || self.initial_backoff > self.max_backoff
            || !valid(self.cooldown, 300000)
        {
            return Err(AudioError::InvalidConfig(
                "Invalid plugin host options".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct Cache {
    checked: Option<Instant>,
    available: bool,
    running: bool,
}
#[derive(Debug)]
pub struct HostProbe {
    options: AudioPluginHostOptions,
    cache: Mutex<Cache>,
    done: Condvar,
    lanes: AtomicUsize,
}
impl HostProbe {
    fn refresh(self: &Arc<Self>, wait: bool) -> bool {
        let mut c = self.cache.lock().unwrap();
        if !c.running
            && c.checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            c.running = true;
            let probe = self.clone();
            thread::spawn(move || {
                let available = Peer::probe(&probe.options);
                *probe.cache.lock().unwrap() = Cache {
                    checked: Some(Instant::now()),
                    available,
                    running: false,
                };
                probe.done.notify_all();
            });
        }
        if wait && c.running {
            c = self
                .done
                .wait_timeout_while(c, Duration::from_millis(850), |c| c.running)
                .unwrap()
                .0;
        }
        c.available
    }
    /// Wait once for all signalled lanes, outside the scene lock.
    pub fn wait_for_shutdown(&self) {
        let deadline = Instant::now() + Duration::from_millis(1250);
        while self.lanes.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn available(self: &Arc<Self>) -> bool {
        self.refresh(true)
    }
}

enum Job {
    Control(controls::Request),
    Pcm {
        end: Instant,
        pcm: Vec<f32>,
        reply: SyncSender<Result<Vec<f32>, Failure>>,
    },
}
#[derive(Debug)]
struct Runtime {
    row: AudioPluginSlotStatus,
    due: Option<Instant>,
    quarantined: bool,
    closed: bool,
    commits: u8,
    generation: u64,
    baseline: Option<String>,
    busy: bool,
    // Only the staged edit owns a second token reference. Its destruction
    // signals cancellation without locking a possibly replaced PCM lane.
    staged: Option<(Arc<()>, Instant)>,
    editor: Option<crate::AudioPluginEditorState>,
    // Dropping this unique sender revokes the generation. A later generation
    // receives a new channel and can never consume a stale job or reply.
    sender: Option<SyncSender<Job>>,
}
impl Runtime {
    fn snapshot(&mut self) -> AudioPluginSlotStatus {
        let now = Instant::now();
        if self.row.recovery == Recovery::Cooldown && self.due.is_some_and(|t| t <= now) {
            self.row.recovery = Recovery::Exhausted;
            self.due = None;
        }
        let mut row = self.row.clone();
        row.can_restart = !self.quarantined
            && (row.state == State::Active
                || matches!(row.recovery, Recovery::Scheduled | Recovery::Exhausted));
        row.retry_in_ms = self.due.map(|t| {
            t.saturating_duration_since(now)
                .as_micros()
                .div_ceil(1000)
                .max(1) as u32
        });
        row
    }
    fn revoke(&mut self) {
        self.sender = None;
        self.busy = false;
        self.staged = None;
        self.editor = None;
    }
    fn fail(&mut self, f: Failure, options: &AudioPluginHostOptions) {
        self.revoke();
        self.commits = 0;
        self.row.state = if f == Failure::Timeout {
            State::BypassedTimeout
        } else {
            State::BypassedCrashed
        };
        self.row.failure = Some(f);
        let attempts = self.row.auto_restart_attempts;
        let delay = if attempts < options.max_auto_restarts {
            self.row.recovery = Recovery::Scheduled;
            options
                .initial_backoff
                .saturating_mul(1 << attempts)
                .min(options.max_backoff)
        } else {
            self.row.recovery = Recovery::Cooldown;
            options.cooldown
        };
        self.due = Some(Instant::now() + delay);
    }
    fn restart(&mut self) -> Result<(), AudioError> {
        let row = self.snapshot();
        if row.can_restart {
            self.revoke();
            self.commits = 0;
            self.due = None;
            if row.state == State::Active {
                self.row.state = State::Starting
            }
            self.row.recovery = Recovery::Starting;
            self.row.auto_restart_attempts = 0;
        } else if self.quarantined
            || !(row.state == State::Starting || row.recovery == Recovery::Starting)
        {
            return Err(AudioError::RestartUnavailable);
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Lane {
    slot: AudioPluginSlot,
    source: String,
    admitted: bool,
    shared: Arc<(Mutex<Runtime>, Condvar)>,
}
impl Drop for Lane {
    fn drop(&mut self) {
        let mut r = self.shared.0.lock().unwrap();
        r.closed = true;
        r.revoke();
        self.shared.1.notify_one();
    }
}
impl Lane {
    fn new(
        source: String,
        slot: AudioPluginSlot,
        admitted: bool,
        probe: Arc<HostProbe>,
        header: ShmPcmHeader,
    ) -> Self {
        let (state, failure) = if !slot.enabled {
            (State::Disabled, None)
        } else if !sidecar::supported(&slot.plugin_id) {
            (State::Unavailable, Some(Failure::PluginUnavailable))
        } else if !admitted {
            (State::Unavailable, Some(Failure::Capacity))
        } else {
            (State::Starting, None)
        };
        let row = AudioPluginSlotStatus {
            source_id: source.clone(),
            slot_id: slot.id.clone(),
            state,
            failure,
            recovery: Recovery::Idle,
            auto_restart_attempts: 0,
            retry_in_ms: None,
            can_restart: false,
        };
        let shared = Arc::new((
            Mutex::new(Runtime {
                row,
                due: None,
                quarantined: false,
                closed: false,
                commits: 0,
                generation: 0,
                baseline: slot.state_b64.clone(),
                busy: false,
                staged: None,
                editor: None,
                sender: None,
            }),
            Condvar::new(),
        ));
        if admitted {
            let state = shared.clone();
            let config = slot.clone();
            thread::spawn(move || supervise(&state, &config, &probe, header));
        }
        Self {
            slot,
            source,
            admitted,
            shared,
        }
    }
    fn process(
        &self,
        block: &mut [f32],
        budget: &mut Option<Instant>,
        options: &AudioPluginHostOptions,
    ) {
        let mut r = self.shared.0.lock().unwrap();
        if r.busy {
            return;
        }
        let Some(sender) = &r.sender else { return };
        let end = *budget.get_or_insert_with(|| Instant::now() + options.block_timeout);
        if Instant::now() >= end {
            return;
        }
        for v in block.iter_mut() {
            if !v.is_finite() {
                *v = 0.
            }
        }
        let (reply, rx) = mpsc::sync_channel(1);
        let result = sender
            .try_send(Job::Pcm {
                end,
                pcm: block.to_vec(),
                reply,
            })
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => Failure::Timeout,
                _ => Failure::Crashed,
            })
            .and_then(|_| {
                rx.recv_timeout(end.saturating_duration_since(Instant::now()))
                    .map_err(|e| match e {
                        mpsc::RecvTimeoutError::Timeout => Failure::Timeout,
                        _ => Failure::Crashed,
                    })?
            });
        match result {
            Ok(wet) if Instant::now() < end => {
                block.copy_from_slice(&wet);
                r.row.state = State::Active;
                r.row.recovery = Recovery::Idle;
                r.row.failure = None;
                r.commits = r.commits.saturating_add(1);
                if r.commits >= 32 {
                    r.row.auto_restart_attempts = 0
                }
            }
            other => r.fail(other.err().unwrap_or(Failure::Timeout), options),
        }
    }
}

fn run(
    peer: &mut Peer,
    rx: Receiver<Job>,
    lock: &Mutex<Runtime>,
    options: &AudioPluginHostOptions,
) -> bool {
    loop {
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Job::Pcm { pcm, end, reply }) => {
                let result = peer.process(&pcm, end);
                let failed = result.is_err();
                if reply.send(result).is_err() || failed {
                    return false;
                }
            }
            Ok(Job::Control(request)) => request.execute(peer),
            Err(mpsc::RecvTimeoutError::Disconnected) => return true,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // PCM holds this mutex until we answer its job. Never block here.
                let exited = peer.exited();
                if let Ok(mut r) = lock.try_lock() {
                    if r.sender.is_some() {
                        if exited {
                            r.fail(Failure::Crashed, options);
                            return false;
                        }
                        // An abandoned edit is not a plugin failure. The lane
                        // stays busy, hence dry, until `supervise` revokes it
                        // and restarts from the committed baseline.
                        if r.staged.as_ref().is_some_and(|(token, end)| {
                            Arc::strong_count(token) == 1 || Instant::now() >= *end
                        }) {
                            return true;
                        }
                    }
                }
            }
        }
        if peer.exhausted() {
            return true;
        }
    }
}

fn supervise(
    shared: &(Mutex<Runtime>, Condvar),
    slot: &AudioPluginSlot,
    probe: &Arc<HostProbe>,
    header: ShmPcmHeader,
) {
    let (lock, wake) = shared;
    let options = &probe.options;
    let quarantine = |q| lock.lock().unwrap().quarantined = q;
    let mut reserved = false;
    loop {
        let mut r = lock.lock().unwrap();
        if r.closed {
            break;
        }
        if !reserved {
            drop(r);
            let available = probe.available();
            r = lock.lock().unwrap();
            if r.closed {
                break;
            }
            if !available
                || probe
                    .lanes
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                        (n < 16).then_some(n + 1)
                    })
                    .is_err()
            {
                r.row.state = State::Unavailable;
                r.row.failure = Some(if available {
                    Failure::Capacity
                } else {
                    Failure::HostUnavailable
                });
                let delay = if available {
                    Duration::from_millis(10)
                } else {
                    Duration::from_secs(5)
                };
                drop(wake.wait_timeout(r, delay).unwrap());
                continue;
            }
            reserved = true;
            r.row.state = State::Starting;
            r.row.failure = None;
        }
        match r.row.recovery {
            Recovery::Scheduled => {
                let delay = r.due.unwrap().saturating_duration_since(Instant::now());
                if !delay.is_zero() {
                    drop(wake.wait_timeout(r, delay).unwrap());
                    continue;
                }
                r.due = None;
                r.row.auto_restart_attempts += 1;
                r.row.recovery = Recovery::Starting;
            }
            Recovery::Cooldown | Recovery::Exhausted => {
                drop(wake.wait(r).unwrap());
                continue;
            }
            _ => {}
        }
        let mut config = slot.clone();
        config.state_b64.clone_from(&r.baseline);
        drop(r);
        let mut peer = match Peer::start(options, &config, header, quarantine) {
            Ok(peer) => peer,
            Err(e) => {
                lock.lock().unwrap().fail(e, options);
                continue;
            }
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let mut r = lock.lock().unwrap();
        if r.closed {
            drop(r);
            peer.retire(true, quarantine);
            break;
        }
        r.generation += 1;
        r.sender = Some(tx);
        drop(r);
        let graceful = run(&mut peer, rx, lock, options);
        // Synchronize with the mixer's commit/failure decision before retirement.
        let mut r = lock.lock().unwrap();
        // A live sender means this generation never failed; `row.failure` may
        // still describe an earlier one until the first processed block.
        let live = r.sender.is_some();
        if live {
            r.revoke();
            r.row.state = State::Starting;
            r.commits = 0
        }
        let graceful = graceful && (live || r.row.failure.is_none());
        drop(r);
        peer.retire(graceful, quarantine);
    }
    if reserved {
        probe.lanes.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug)]
pub(crate) struct Host {
    pub probe: Arc<HostProbe>,
    header: ShmPcmHeader,
    lanes: Vec<Lane>,
}
impl Clone for Host {
    fn clone(&self) -> Self {
        let mut host = Self::new(
            self.probe.options.clone(),
            self.header.sample_rate,
            self.header.channels,
        );
        for l in &self.lanes {
            host.lanes.push(Lane::new(
                l.source.clone(),
                l.slot.clone(),
                l.admitted,
                host.probe.clone(),
                host.header,
            ))
        }
        host
    }
}
impl Host {
    pub fn new(options: AudioPluginHostOptions, rate: u32, channels: u16) -> Self {
        Self {
            probe: Arc::new(HostProbe {
                options,
                cache: Mutex::default(),
                done: Condvar::new(),
                lanes: AtomicUsize::new(0),
            }),
            header: ShmPcmHeader::new(rate, channels, 8192, 0, 0).unwrap(),
            lanes: vec![],
        }
    }
    pub fn reconcile(&mut self, sources: &[MixerSource]) {
        let mut old = std::mem::take(&mut self.lanes);
        let mut count = 0;
        for source in sources {
            let id = &source.config.id;
            for slot in &source.config.plugin_chain {
                let admitted = slot.enabled && sidecar::supported(&slot.plugin_id) && count < 16;
                count += usize::from(admitted);
                let lane = if let Some(i) = old.iter().position(|l| {
                    l.source == *id
                        && l.slot.id == slot.id
                        && l.slot.plugin_id == slot.plugin_id
                        && l.slot.enabled == slot.enabled
                        && l.slot.format == slot.format
                        && l.slot.state_b64 == slot.state_b64
                        && l.admitted == admitted
                }) {
                    old.swap_remove(i)
                } else {
                    Lane::new(
                        id.clone(),
                        slot.clone(),
                        admitted,
                        self.probe.clone(),
                        self.header,
                    )
                };
                self.lanes.push(lane);
            }
        }
    }
    pub fn shutdown(&mut self) {
        self.lanes.clear();
    }

    pub fn status(&self) -> AudioPluginHostStatus {
        let available = if self.lanes.is_empty() {
            self.probe.cache.lock().unwrap().available
        } else {
            self.probe.refresh(false)
        };
        let slots = self
            .lanes
            .iter()
            .map(|l| l.shared.0.lock().unwrap().snapshot())
            .collect();
        AudioPluginHostStatus { available, slots }
    }
    pub fn restart(&self, source: &str, slot: &str) -> Result<AudioPluginHostStatus, AudioError> {
        let lane = self
            .lanes
            .iter()
            .find(|l| l.source == source && l.slot.id == slot)
            .ok_or(AudioError::SlotMissing)?;
        lane.shared.0.lock().unwrap().restart()?;
        lane.shared.1.notify_one();
        Ok(self.status())
    }
    pub fn process(&self, id: &str, pcm: &mut [f32], budget: &mut Option<Instant>) {
        let channels = self.header.channels as usize;
        let end = pcm.len() / channels * channels;
        for block in pcm[..end].chunks_mut(8192 * channels) {
            for lane in self.lanes.iter().filter(|l| l.source == id && l.admitted) {
                lane.process(block, budget, &self.probe.options)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioMixer;
    use flat_core::{AudioPluginFormat, AudioSourceConfig};

    /// Decodes the "executable" string of one compact Cargo JSON message; `None` if null or malformed.
    fn executable_path(line: &str) -> Option<PathBuf> {
        // Quotes inside JSON strings are escaped, so this can only match a real key.
        let (_, value) = line.split_once(r#""executable":""#)?;
        let mut chars = value.chars();
        // UTF-16 units let \uXXXX surrogate pairs recombine.
        let mut units = Vec::new();
        loop {
            let decoded = match chars.next()? {
                '"' => return String::from_utf16(&units).ok().map(PathBuf::from),
                '\\' => match chars.next()? {
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let unit = (0..4)
                            .try_fold(0, |unit, _| Some(unit * 16 + chars.next()?.to_digit(16)?))?;
                        units.push(u16::try_from(unit).ok()?);
                        continue;
                    }
                    literal @ ('"' | '\\' | '/') => literal,
                    _ => return None,
                },
                literal => literal,
            };
            units.extend_from_slice(decoded.encode_utf16(&mut [0; 2]));
        }
    }

    /// Unit tests get no CARGO_BIN_EXE_*, so build the sidecar once through Cargo.
    fn host_binary() -> PathBuf {
        static HOST: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let executable = HOST
            .get_or_init(|| {
                // Always ask Cargo: it rebuilds stale hosts and reports the real output path.
                let test_binary = std::env::current_exe().expect("locate the test executable");
                let profile = test_binary
                    .ancestors()
                    .nth(2)
                    .and_then(|dir| dir.file_name())
                    .and_then(|name| name.to_str());
                let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
                let mut command = std::process::Command::new(cargo);
                command.current_dir(env!("CARGO_MANIFEST_DIR")).args([
                    "build",
                    "--locked",
                    "-p",
                    "flat-audio",
                    "--bin",
                    "flat_vst_host",
                    "--message-format=json-render-diagnostics",
                ]);
                match profile {
                    Some("debug") => {}
                    Some("release") => {
                        command.arg("--release");
                    }
                    Some(other) => {
                        command.args(["--profile", other]);
                    }
                    None => panic!("unsupported Cargo profile directory: {test_binary:?}"),
                }
                let output = command.output().expect("run Cargo to build flat_vst_host");
                assert!(
                    output.status.success(),
                    "building flat_vst_host failed: {}\n{}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter(|line| {
                        line.contains(r#""reason":"compiler-artifact""#)
                            && line.contains(r#""name":"flat_vst_host""#)
                    })
                    .find_map(executable_path)
                    .expect("Cargo reported no flat_vst_host executable")
            })
            .clone();
        assert!(
            executable.is_absolute() && executable.is_file(),
            "{executable:?}"
        );
        executable
    }

    pub(super) fn host_mixer() -> AudioMixer {
        AudioMixer::with_plugin_host(
            48_000,
            2,
            AudioPluginHostOptions {
                executable: Some(host_binary()),
                block_timeout: Duration::from_millis(100),
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// Adds a source named after `plugin` with that plugin in slot `fx`.
    pub(super) fn add_plugin(mixer: &mut AudioMixer, plugin: &str) {
        mixer
            .add_source(AudioSourceConfig {
                plugin_chain: vec![AudioPluginSlot {
                    id: "fx".into(),
                    plugin_id: plugin.into(),
                    name: "fx".into(),
                    format: AudioPluginFormat::Vst3,
                    enabled: true,
                    bypass_on_error: true,
                    state_b64: None,
                }],
                ..AudioSourceConfig::new(plugin, plugin)
            })
            .unwrap();
    }

    pub(super) fn ready(mixer: &AudioMixer, source: &str) -> AudioPluginControls {
        let start = Instant::now();
        loop {
            if let Ok(controls) = mixer.audio_plugin_controls(source, "fx") {
                if mixer.audio_plugin_controls_are_current(&controls) {
                    return controls;
                }
            }
            assert!(start.elapsed() < Duration::from_secs(5), "host not ready");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn abandoned_edit_restarts_cleanly_without_recording_a_failure() {
        let mut mixer = host_mixer();
        add_plugin(&mut mixer, "mock.gain");
        let edit = ready(&mixer, "mock.gain")
            .prepare_audio_plugin_param("gain_db", -12.)
            .unwrap();
        let committed = mixer.commit_audio_plugin_param(edit).unwrap();

        // More rollbacks than automatic restarts: none may use up an attempt.
        for expire in [false, true, false, false, false] {
            let controls = ready(&mixer, "mock.gain");
            let edit = controls.prepare_audio_plugin_param("gain_db", 6.).unwrap();
            let held = expire.then_some(edit);
            let healthy = || {
                let row = mixer.audio_plugin_status().slots.remove(0);
                assert_eq!(row.state, State::Starting);
                assert_eq!(row.failure, None);
                assert_eq!(row.recovery, Recovery::Idle);
                assert_eq!(row.auto_restart_attempts, 0);
                assert_eq!(row.retry_in_ms, None);
            };
            let start = Instant::now();
            while mixer.audio_plugin_controls_are_current(&controls) {
                healthy();
                assert!(start.elapsed() < Duration::from_secs(5), "not rolled back");
                thread::sleep(Duration::from_millis(1));
            }
            healthy();
            let recovered = ready(&mixer, "mock.gain");
            healthy();
            let params = recovered.get_audio_plugin_params().unwrap();
            assert_eq!(params, vec![committed.param.clone()]);
            if let Some(edit) = held {
                assert!(mixer.commit_audio_plugin_param(edit).is_err());
            }
        }
    }
}
