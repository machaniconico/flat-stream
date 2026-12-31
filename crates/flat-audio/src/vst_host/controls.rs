use super::*;
use flat_core::audio_plugin_protocol::{
    valid_id, AudioPluginEditorMode, AudioPluginEditorState, AudioPluginParamDescriptor,
    AudioPluginParamSnapshot, Call, Fault, Reply,
};
use transport::CONTROL;
use AudioPluginControlError as Error;

#[derive(Debug, Copy, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudioPluginControlError {
    #[error("Audio plugin slot not found")]
    SlotMissing,
    #[error("Audio plugin host unavailable")]
    Unavailable,
    #[error("Audio plugin control busy")]
    Busy,
    #[error("Invalid audio plugin parameter")]
    InvalidParam,
    #[error("Invalid audio plugin editor mode")]
    InvalidMode,
    #[error("Audio plugin editor unsupported")]
    EditorUnsupported,
    #[error("Audio plugin control failed")]
    Failed,
}

pub struct AudioPluginControls {
    shared: Arc<(Mutex<Runtime>, Condvar)>,
    generation: u64,
    plugin: String,
    probe: Arc<HostProbe>,
}
pub struct AudioPluginParamEdit {
    shared: Arc<(Mutex<Runtime>, Condvar)>,
    generation: u64,
    token: Arc<()>,
    snapshot: AudioPluginParamSnapshot,
}
impl std::fmt::Debug for AudioPluginControls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AudioPluginControls(..)")
    }
}
impl std::fmt::Debug for AudioPluginParamEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AudioPluginParamEdit(..)")
    }
}

enum Response {
    Read(Reply),
    Edit(AudioPluginParamSnapshot),
}
pub(super) struct Request {
    call: Call,
    plugin: String,
    end: Instant,
    reply: SyncSender<Result<Result<Response, Error>, Failure>>,
}
impl Request {
    pub(super) fn execute(self, peer: &mut Peer) {
        let result = self.transaction(peer);
        let _ = self.reply.send(result);
    }
    fn transaction(&self, peer: &mut Peer) -> Result<Result<Response, Error>, Failure> {
        let end = self.end;
        let call = &self.call;
        let edit = matches!(call, Call::SetParam { .. });
        let reply = match peer.exchange(call, end)? {
            Ok(reply) => reply,
            Err(f) if f.fatal() => return Err(Failure::Protocol),
            Err(Fault::EditorUnsupported) => return Ok(Err(Error::EditorUnsupported)),
            Err(Fault::Method) => return Ok(Err(Error::Unavailable)),
            Err(_) if edit => return Ok(Err(Error::InvalidParam)),
            Err(_) => return Ok(Err(Error::Unavailable)),
        };
        let Call::SetParam { param_id, value } = call else {
            return Ok(Ok(Response::Read(reply)));
        };
        // From this point any rejection leaves the peer potentially dirty.
        let Ok(Reply::State { state_b64 }) = peer.exchange(&Call::GetState {}, end)? else {
            return Err(Failure::Protocol);
        };
        let Ok(Reply::Params { params }) = peer.exchange(&Call::ListParams {}, end)? else {
            return Err(Failure::Protocol);
        };
        let snapshot = checked_snapshot(&self.plugin, param_id, *value, params, state_b64)?;
        Ok(Ok(Response::Edit(snapshot)))
    }
}

// JSON parsing can move a decimal by a few representable steps. Count
// steps from zero in either direction so both signed zeros have rank 0.
fn param_matches(value: f64, param: &AudioPluginParamDescriptor) -> bool {
    fn rank(value: f64) -> i64 {
        let magnitude = value.abs().to_bits() as i64;
        if value < 0.0 {
            -magnitude
        } else {
            magnitude
        }
    }
    value.is_finite()
        && param.value.is_finite()
        && (param.min..=param.max).contains(&value)
        && (param.min..=param.max).contains(&param.value)
        && rank(value).abs_diff(rank(param.value)) <= 4
}

fn checked_snapshot(
    plugin: &str,
    param_id: &str,
    requested: f64,
    params: Vec<AudioPluginParamDescriptor>,
    state_b64: String,
) -> Result<AudioPluginParamSnapshot, Failure> {
    // Check the request against the plugin's own range: the listed range comes
    // from the peer, which could widen it to let the tolerance pass a limit.
    if sidecar::canonical(plugin, param_id, requested).is_none() {
        return Err(Failure::Protocol);
    }
    let mut param = params
        .into_iter()
        .find(|p| p.id == param_id)
        .ok_or(Failure::Protocol)?;
    // The state holds the exact bits the sidecar applied. The request and the
    // listed value each crossed JSON separately, so both may have drifted.
    // Decoding also rejects ids the plugin does not own, including every id of
    // a plugin without a canonical state.
    let applied = sidecar::decode(plugin, param_id, &state_b64).ok_or(Failure::Protocol)?;
    let reported = std::mem::replace(&mut param.value, applied);
    if !param_matches(requested, &param) || !param_matches(reported, &param) {
        return Err(Failure::Protocol);
    }
    Ok(AudioPluginParamSnapshot { param, state_b64 })
}

impl AudioPluginControls {
    fn current(&self, r: &Runtime) -> bool {
        r.sender.is_some() && self.generation == r.generation
    }
    fn request(&self, call: Call, token: Option<Arc<()>>) -> Result<Response, Error> {
        let mut r = self.shared.0.lock().unwrap();
        if !self.current(&r) {
            return Err(Error::Unavailable);
        }
        if matches!(call, Call::GetEditorState {}) {
            if let Some(editor) = r.editor {
                return Ok(Response::Read(Reply::Editor { editor }));
            }
        }
        if r.busy {
            return Err(Error::Busy);
        }
        let end = Instant::now() + CONTROL;
        let (reply, rx) = mpsc::sync_channel(1);
        let request = Request {
            call,
            end,
            reply,
            plugin: self.plugin.clone(),
        };
        if r.sender
            .as_ref()
            .unwrap()
            .try_send(Job::Control(request))
            .is_err()
        {
            r.fail(Failure::Crashed, &self.probe.options);
            return Err(Error::Failed);
        }
        r.busy = true;
        drop(r);
        let result = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap_or(Err(Failure::Timeout));
        let mut r = self.shared.0.lock().unwrap();
        if !self.current(&r) {
            return Err(Error::Unavailable);
        }
        r.busy = false;
        let result = if Instant::now() >= end {
            Err(Failure::Timeout)
        } else {
            result
        };
        let response = result.map_err(|failure| {
            r.fail(failure, &self.probe.options);
            Error::Failed
        })??;
        match &response {
            Response::Read(Reply::Editor { editor }) => r.editor = Some(*editor),
            Response::Edit(_) => {
                r.busy = true;
                r.staged = Some((token.unwrap(), Instant::now() + CONTROL))
            }
            _ => {}
        }
        Ok(response)
    }
    pub fn get_audio_plugin_params(&self) -> Result<Vec<AudioPluginParamDescriptor>, Error> {
        match self.request(Call::ListParams {}, None)? {
            Response::Read(Reply::Params { params }) => Ok(params),
            _ => Err(Error::Failed),
        }
    }
    pub fn prepare_audio_plugin_param(
        &self,
        param_id: &str,
        value: f64,
    ) -> Result<AudioPluginParamEdit, Error> {
        if !self.current(&self.shared.0.lock().unwrap()) {
            return Err(Error::Unavailable);
        }
        if !valid_id(param_id, 64) || !value.is_finite() {
            return Err(Error::InvalidParam);
        }
        let token = Arc::new(());
        let Response::Edit(snapshot) = self.request(
            Call::SetParam {
                param_id: param_id.into(),
                value,
            },
            Some(token.clone()),
        )?
        else {
            return Err(Error::Failed);
        };
        Ok(AudioPluginParamEdit {
            shared: self.shared.clone(),
            generation: self.generation,
            token,
            snapshot,
        })
    }
    fn editor(&self, call: Call) -> Result<AudioPluginEditorState, Error> {
        match self.request(call, None)? {
            Response::Read(Reply::Editor { editor }) => Ok(editor),
            _ => Err(Error::Failed),
        }
    }
    pub fn get_audio_plugin_editor_state(&self) -> Result<AudioPluginEditorState, Error> {
        match self.editor(Call::GetEditorState {}) {
            Err(Error::Unavailable) => Ok(AudioPluginEditorState::Unavailable),
            other => other,
        }
    }
    pub fn open_audio_plugin_editor(
        &self,
        mode: AudioPluginEditorMode,
    ) -> Result<AudioPluginEditorState, Error> {
        self.editor(Call::OpenEditor { mode })
    }
    pub fn close_audio_plugin_editor(&self) -> Result<AudioPluginEditorState, Error> {
        self.editor(Call::CloseEditor {})
    }
}

impl AudioPluginParamEdit {
    fn active(&self, r: &Runtime) -> bool {
        r.generation == self.generation
            && r.staged
                .as_ref()
                .is_some_and(|(t, _)| Arc::ptr_eq(t, &self.token))
    }
}
impl Host {
    pub(crate) fn controls(&self, source: &str, slot: &str) -> Result<AudioPluginControls, Error> {
        let lane = self
            .lanes
            .iter()
            .find(|l| l.source == source && l.slot.id == slot)
            .ok_or(Error::SlotMissing)?;
        let generation = lane.shared.0.lock().unwrap().generation;
        Ok(AudioPluginControls {
            generation,
            shared: lane.shared.clone(),
            plugin: lane.slot.plugin_id.clone(),
            probe: self.probe.clone(),
        })
    }
    pub(crate) fn current(&self, c: &AudioPluginControls) -> bool {
        self.lanes.iter().any(|l| Arc::ptr_eq(&l.shared, &c.shared))
            && c.current(&c.shared.0.lock().unwrap())
    }
    pub(crate) fn commit(
        &mut self,
        sources: &mut [MixerSource],
        edit: AudioPluginParamEdit,
    ) -> Result<AudioPluginParamSnapshot, Error> {
        let lane = self
            .lanes
            .iter_mut()
            .find(|l| Arc::ptr_eq(&l.shared, &edit.shared))
            .ok_or(Error::Unavailable)?;
        let slot = sources
            .iter_mut()
            .find(|s| s.config.id == lane.source)
            .and_then(|s| {
                s.config
                    .plugin_chain
                    .iter_mut()
                    .find(|slot| slot.id == lane.slot.id)
            })
            .ok_or(Error::Unavailable)?;
        let mut r = lane.shared.0.lock().unwrap();
        if !edit.active(&r)
            || r.staged
                .as_ref()
                .is_none_or(|(_, end)| Instant::now() >= *end)
            || slot.plugin_id != lane.slot.plugin_id
            || slot.format != lane.slot.format
            || !slot.enabled
            || slot.state_b64 != r.baseline
        {
            return Err(Error::Unavailable);
        }
        let snapshot = edit.snapshot;
        r.baseline = Some(snapshot.state_b64.clone());
        lane.slot.state_b64.clone_from(&r.baseline);
        slot.state_b64.clone_from(&r.baseline);
        r.staged = None;
        r.busy = false;
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{add_plugin, host_mixer, ready};
    use super::*;
    use flat_core::audio_plugin_protocol::decode_call;

    fn gain(value: f64) -> AudioPluginParamDescriptor {
        AudioPluginParamDescriptor {
            id: "gain_db".into(),
            name: "Gain".into(),
            min: -24.,
            max: 24.,
            default_value: 0.,
            value,
            unit: "dB".into(),
        }
    }

    #[test]
    fn decimal_edit_accepts_wire_value_only_with_its_canonical_state() {
        let requested = 1.8999999999999986;
        let set = Call::SetParam {
            param_id: "gain_db".into(),
            value: requested,
        };
        let Call::SetParam { param_id, value } =
            decode_call(&set.encode(3).unwrap(), 3, Some(256)).unwrap()
        else {
            panic!()
        };
        let state = sidecar::canonical("mock.gain", &param_id, value).unwrap();
        let list = Call::ListParams {};
        let wire = list
            .reply_with(
                4,
                &Reply::Params {
                    params: vec![gain(value)],
                },
            )
            .unwrap();
        let Reply::Params { params } = list.decode_reply(4, &wire).unwrap() else {
            panic!()
        };
        let snapshot =
            checked_snapshot("mock.gain", &param_id, requested, params, state.clone()).unwrap();
        assert_eq!(snapshot.param.value, value);
        assert_eq!(snapshot.state_b64, state);

        let other = sidecar::canonical("mock.gain", &param_id, step(value, 5)).unwrap();
        assert!(matches!(
            checked_snapshot("mock.gain", &param_id, requested, vec![gain(value)], other),
            Err(Failure::Protocol)
        ));
    }

    // Each of these moves by one step in both JSON parses with serde_json's
    // default float parser, so the listed value differs from the state.
    const NEAR_ZERO: [f64; 2] = [1.0728033909883962e-07, 2.0659862709493382e-13];

    fn step(value: f64, ulps: i64) -> f64 {
        f64::from_bits(value.to_bits().checked_add_signed(ulps).unwrap())
    }

    #[test]
    fn near_zero_edit_commits_through_real_sidecar() {
        let mut mixer = host_mixer();
        for (plugin, param_id) in [("mock.gain", "gain_db"), ("mock.stateful", "mix")] {
            add_plugin(&mut mixer, plugin);
            let controls = ready(&mixer, plugin);
            let opened = controls
                .open_audio_plugin_editor(AudioPluginEditorMode::Floating)
                .unwrap();
            for requested in NEAR_ZERO {
                let edit = controls
                    .prepare_audio_plugin_param(param_id, requested)
                    .unwrap_or_else(|e| panic!("{plugin} {requested:e}: {e}"));
                let snapshot = mixer.commit_audio_plugin_param(edit).unwrap();
                assert!(param_matches(requested, &snapshot.param));
                assert_eq!(
                    sidecar::canonical(plugin, param_id, snapshot.param.value).as_ref(),
                    Some(&snapshot.state_b64)
                );
                assert_eq!(controls.get_audio_plugin_editor_state(), Ok(opened));
                assert!(mixer.audio_plugin_controls_are_current(&controls));
            }
        }
        let status = mixer.audio_plugin_status();
        assert_eq!(status.slots.len(), 2);
        assert!(status.slots.iter().all(|slot| slot.failure.is_none()));
    }

    #[test]
    fn state_value_is_authoritative_within_tolerance_only() {
        let check = |requested, reported, state: &str| {
            checked_snapshot(
                "mock.gain",
                "gain_db",
                requested,
                vec![gain(reported)],
                state.into(),
            )
        };
        for applied in NEAR_ZERO {
            let state = sidecar::canonical("mock.gain", "gain_db", applied).unwrap();
            for ulps in [-4, -1, 0, 1, 4] {
                let snapshot = check(step(applied, ulps), step(applied, -ulps), &state).unwrap();
                assert_eq!(snapshot.param.value.to_bits(), applied.to_bits());
                assert_eq!(snapshot.state_b64, state);
            }
            for ulps in [-5, 5] {
                let drifted = step(applied, ulps);
                assert!(check(drifted, applied, &state).is_err());
                assert!(check(applied, drifted, &state).is_err());
                let tampered = sidecar::canonical("mock.gain", "gain_db", drifted).unwrap();
                assert!(check(applied, applied, &tampered).is_err());
            }
            let wrong_tag = sidecar::canonical("mock.stateful", "mix", applied).unwrap();
            for bad in [
                "",
                "!!!!!!!!!!!!!!!!",
                &wrong_tag,
                &state[..12],
                &format!("{state}AAAA"),
                &format!("{}=", &state[..15]),
            ] {
                assert!(check(applied, applied, bad).is_err(), "{bad}");
            }
        }
        // Correctly tagged, but encoding -0.0, NaN and 25.0.
        for bad in ["RlMzR4AAAAAAAAAA", "RlMzR3/4AAAAAAAA", "RlMzR0A5AAAAAAAA"] {
            assert!(check(0., 0., bad).is_err(), "{bad}");
        }
        assert!(check(-0., 0., "RlMzRwAAAAAAAAAA").is_ok());
    }

    #[test]
    fn foreign_param_id_is_rejected_even_with_the_plugins_canonical_state() {
        let mix = |value| AudioPluginParamDescriptor {
            id: "mix".into(),
            name: "Mix".into(),
            min: 0.,
            max: 1.,
            default_value: 1.,
            value,
            unit: String::new(),
        };
        for (plugin, own, foreign) in [
            ("mock.gain", gain(0.), mix(0.)),
            ("mock.stateful", mix(0.), gain(0.)),
        ] {
            let state = sidecar::canonical(plugin, &own.id, 0.).unwrap();
            assert_eq!(sidecar::decode(plugin, &own.id, &state), Some(0.));
            assert_eq!(sidecar::decode(plugin, &foreign.id, &state), None);
            // The peer echoes the requested id, with or without its real one.
            for params in [vec![foreign.clone()], vec![own.clone(), foreign.clone()]] {
                assert!(matches!(
                    checked_snapshot(plugin, &foreign.id, 0., params, state.clone()),
                    Err(Failure::Protocol)
                ));
            }
            assert!(checked_snapshot(plugin, &own.id, 0., vec![own.clone()], state).is_ok());
        }
    }

    #[test]
    fn out_of_range_request_is_rejected_even_when_the_peer_widens_the_range() {
        assert_eq!(step(24., 1), 24.000000000000004);
        for limit in [-24f64, 24.] {
            let state = sidecar::canonical("mock.gain", "gain_db", limit).unwrap();
            let check = |requested, param| {
                checked_snapshot(
                    "mock.gain",
                    "gain_db",
                    requested,
                    vec![param],
                    state.clone(),
                )
            };
            let widened = AudioPluginParamDescriptor {
                min: -25.,
                max: 25.,
                ..gain(limit)
            };
            // One step outside the plugin's range, inside the peer's claim.
            let outside = step(limit, 1);
            assert!(param_matches(outside, &widened));
            assert!(matches!(check(outside, widened), Err(Failure::Protocol)));
            // The limit itself stays editable.
            assert_eq!(check(limit, gain(limit)).unwrap().param.value, limit);
        }
    }

    #[test]
    fn edit_tolerance_is_bounded_and_respects_range() {
        assert!(param_matches(1.8999999999999986, &gain(1.8999999999999984)));
        assert!(param_matches(-0., &gain(0.)));
        assert!(param_matches(
            -1.,
            &gain(f64::from_bits((-1f64).to_bits() + 4))
        ));
        assert!(!param_matches(
            -1.,
            &gain(f64::from_bits((-1f64).to_bits() + 5))
        ));
        assert!(!param_matches(step(24., 1), &gain(24.)));
        assert!(!param_matches(0., &gain(f64::NAN)));
    }
}
