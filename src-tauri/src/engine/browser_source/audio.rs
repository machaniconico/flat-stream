use super::*;
use flat_audio::BrowserAudioConverter;
use flat_capture::browser_host::BrowserPcmBlock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserAudioState {
    Disabled,
    Muted,
    Silent,
    Unavailable,
    Starved,
    Waiting,
    Active,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowserAudioStatus {
    pub routing: Routing,
    pub muted: bool,
    pub state: BrowserAudioState,
}

#[derive(Default)]
pub(super) struct Audio {
    routing: Routing,
    muted: bool,
    eligible: bool,
    format: (u32, u16),
    converter: Option<BrowserAudioConverter>,
    epoch: u64,
    seq: u64,
    pending: bool,
    ack: Option<u64>,
    starved: bool,
    hold: bool,
    held: Option<Vec<BrowserPcmBlock>>,
}
impl Audio {
    pub(super) fn configure(&mut self, routing: Routing, eligible: bool, format: (u32, u16)) {
        if self.routing != routing || self.eligible != eligible || self.format != format {
            self.invalidate();
            self.routing = routing;
            self.eligible = eligible;
            self.format = format;
            self.converter = BrowserAudioConverter::new(format.0, format.1).ok();
        }
    }
    fn enabled(&self) -> bool {
        self.eligible
            && !self.muted
            && self.routing != Routing::Disabled
            && self.converter.is_some()
    }
    pub(super) fn invalidate(&mut self) {
        if let Some(c) = &mut self.converter {
            c.reset()
        }
        self.ack = None;
        self.seq = 0;
        self.pending = true;
        self.starved = false;
    }
    pub(super) fn restart(&mut self) {
        self.invalidate();
        self.epoch = 0;
    }
    fn expire(&mut self, now: u64) {
        if self.ack.is_some_and(|at| now.saturating_sub(at) >= 100) {
            self.invalidate();
            self.starved = true;
        }
    }
    fn state(&self, state: State, extended: bool) -> BrowserAudioState {
        use BrowserAudioState::*;
        if self.routing == Routing::Disabled {
            Disabled
        } else if self.muted {
            Muted
        } else if !extended
            || matches!(
                state,
                State::Unavailable | State::Failed | State::Blocked | State::Unconfigured
            )
        {
            Unavailable
        } else if !self.eligible {
            Silent
        } else if self.starved {
            Starved
        } else if self.ack.is_some() && self.converter.as_ref().is_some_and(|c| c.available()) {
            Active
        } else {
            Waiting
        }
    }
}
impl Live {
    pub(super) fn receive(&mut self, blocks: Vec<BrowserPcmBlock>, now: u64) {
        let a = &mut self.audio;
        a.expire(now);
        if a.ack.is_none() || self.state.state != State::Ready || !a.enabled() {
            return;
        }
        for b in blocks {
            if Some(b.generation) != self.generation || b.epoch != a.epoch || b.seq <= a.seq {
                continue;
            }
            if let Some(c) = &mut a.converter {
                if b.seq != a.seq + 1 {
                    c.reset()
                }
                c.push(&b.samples);
                a.ack = Some(now);
                a.seq = b.seq;
                a.starved = false;
            }
        }
    }
}
pub(super) fn gate(peer: &mut Peer, live: &Shared, cfg: &Config) -> Result<(), Reason> {
    let (epoch, enabled) = {
        let mut l = lock(live);
        if l.generation != Some(peer.generation) {
            return Ok(());
        }
        let ready = l.state.state == State::Ready;
        let a = &mut l.audio;
        a.expire(cfg.now());
        let enabled = ready && a.enabled();
        if !a.pending || !enabled && a.epoch == 0 {
            return Ok(());
        }
        if a.epoch >= MAX {
            return Err(Reason::HostFailed);
        }
        a.epoch += 1;
        a.pending = false;
        (a.epoch, enabled)
    };
    if peer.rpc("audio_gate", json!({"epoch":epoch,"enabled":enabled}), 500)? != epoch {
        return Err(Reason::ProtocolError);
    }
    let mut l = lock(live);
    if enabled
        && l.generation == Some(peer.generation)
        && !l.audio.pending
        && l.audio.epoch == epoch
    {
        l.audio.ack = Some(cfg.now())
    }
    Ok(())
}
pub(super) fn scan(peer: &mut Peer, live: &Shared, cfg: &Config, limit: u64) -> Result<(), Reason> {
    let (epoch, last) = {
        let l = lock(live);
        if l.audio.ack.is_none() || l.generation != Some(peer.generation) {
            return Ok(());
        }
        (l.audio.epoch, l.audio.seq)
    };
    let blocks = peer.pcm(epoch, last)?;
    if blocks.is_empty() {
        return Ok(());
    }
    if blocks.last().is_some_and(|b| b.seq > limit) {
        return Err(Reason::ProtocolError);
    }
    let mut l = lock(live);
    if std::mem::take(&mut l.audio.hold) {
        l.audio.held = Some(blocks)
    } else {
        l.receive(blocks, cfg.now())
    }
    Ok(())
}
impl StudioState {
    pub(crate) fn browser_inputs(&mut self, frames: usize) -> Vec<(Routing, Vec<f32>)> {
        let mut inputs = Vec::new();
        let now = self.browser.cfg.now();
        // The mixer can acquire the scene lock before the visibility timer does.
        let deadline = *lock(&self.browser.deadline);
        if let Some(at) = deadline {
            let instant = self
                .assets
                .now()
                .max(self.browser.cfg.start + Duration::from_millis(now));
            if instant >= at {
                self.finish_due_swap();
                self.sync_browser_at(instant);
            }
        }
        for slide in &self.project.slides {
            for layer in &slide.layers {
                if !matches!(layer.kind, LayerKind::Browser { .. }) {
                    continue;
                }
                let Some(b) = self.browser.bindings.get(&key(&slide.id, &layer.id)) else {
                    continue;
                };
                let mut l = lock(&b.live);
                if !b.active || l.state.state != State::Ready || l.generation.is_none() {
                    continue;
                }
                let a = &mut l.audio;
                a.expire(now);
                if a.enabled()
                    && a.ack.is_some()
                    && a.format == (self.mixer.sample_rate(), self.mixer.channels())
                {
                    if let Some(c) = &mut a.converter {
                        inputs.push((a.routing, c.pull(frames)))
                    }
                }
            }
        }
        inputs
    }
}
impl StudioEngine {
    pub fn get_browser_audio_status(&self, s: &str, l: &str) -> StudioResult<BrowserAudioStatus> {
        let mut scene = lock(&self.scene);
        let extended = scene.browser.cfg.extended;
        let live = lock(&scene.browser.get(&key(s, l))?.live);
        let a = &live.audio;
        Ok(BrowserAudioStatus {
            routing: a.routing,
            muted: a.muted,
            state: a.state(live.state.state, extended),
        })
    }
    pub fn set_browser_audio_muted(&self, s: &str, l: &str, muted: bool) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        let k = key(s, l);
        {
            let mut live = lock(&scene.browser.get(&k)?.live);
            if live.audio.muted == muted {
                return Ok(());
            }
            live.audio.muted = muted;
            live.audio.invalidate();
        }
        scene.browser.notify(&k);
        Ok(())
    }
}
impl BrowserSourceTestControl {
    pub fn audio_step(&self, s: &str, l: &str, t: u64) -> StudioResult<u64> {
        if !self.cfg.extended {
            return Err("unavailable".into());
        }
        self.job(s, l, Job::Audio(t))
    }
    pub fn mix_audio_for_test(
        &self,
        frames: usize,
        mask: u8,
    ) -> StudioResult<(flat_audio::BusOutputs, Vec<Vec<f32>>)> {
        lock(self.scene.upgrade().ok_or("not_found")?.as_ref()).mix_tracks(frames, mask)
    }
    pub fn hold_next_pcm(&self, s: &str, l: &str) -> StudioResult<()> {
        let live = self.live(s, l)?;
        lock(&live).audio.hold = true;
        *lock(&self.pcm) = Some(live);
        Ok(())
    }
    pub fn release_pcm(&self) -> StudioResult<()> {
        let live = lock(&self.pcm).take().ok_or("not_found")?;
        let mut l = lock(&live);
        let blocks = l.audio.held.take().ok_or("not_found")?;
        l.receive(blocks, self.cfg.now());
        Ok(())
    }
    pub fn skip_next_ring_scan(&self, s: &str, l: &str) -> StudioResult<()> {
        lock(self.live(s, l)?.as_ref()).skip_scan = true;
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn first_mix_at_take_deadline_excludes_outgoing_pcm() {
    for routing in [Routing::Stream, Routing::Record] {
        let (engine, ctl) =
            StudioEngine::with_browser_host_p6a2_for_test(PathBuf::new(), PathBuf::new()).unwrap();
        let mut outgoing = Slide::new("out", "Outgoing");
        outgoing.layers.push(Layer::new(
            "browser",
            "Browser",
            LayerKind::Browser {
                url: "https://example.com".into(),
                width: 64,
                height: 64,
                fps: 30,
                css: String::new(),
                shutdown_when_hidden: false,
                refresh_on_activate: false,
                local_html: false,
                audio_routing: routing,
            },
        ));
        let project = flat_core::Project {
            slides: vec![outgoing, Slide::new("in", "Incoming")],
            ..Default::default()
        };
        engine
            .import_project_json(&serde_json::to_string(&project).unwrap())
            .unwrap();
        engine.select_slide("out").unwrap();
        engine.set_studio_mode(true);
        engine.select_slide("in").unwrap();
        assert!(engine.transition_to_program(Some(500), None).transitioning);

        // Leave the visibility timer unsignalled and PCM well inside its 100 ms timeout.
        let set_time = |ms| {
            ctl.cfg.time.store(ms, Ordering::SeqCst);
            ctl.clock.set_ms(ms);
        };
        set_time(499);
        {
            let live = ctl.live("out", "browser").unwrap();
            let mut l = lock(&live);
            l.state = status(State::Ready, None);
            l.generation = Some(1);
            l.audio.ack = Some(499);
            l.audio.converter.as_mut().unwrap().push(&[0.25; 128]);
        }
        let (before, _) = ctl.mix_audio_for_test(4, 0x3f).unwrap();
        let bus = if routing == Routing::Stream {
            before.stream
        } else {
            before.record
        };
        assert!(bus.iter().any(|&v| v != 0.0));

        set_time(500);
        let (buses, tracks) = ctl.mix_audio_for_test(4, 0x3f).unwrap();
        assert_eq!(tracks.len(), 6);
        for samples in [&buses.monitor, &buses.stream, &buses.record]
            .into_iter()
            .chain(&tracks)
        {
            assert!(!samples.is_empty());
            assert!(samples.iter().all(|v| v.to_bits() == 0));
        }
    }
}
