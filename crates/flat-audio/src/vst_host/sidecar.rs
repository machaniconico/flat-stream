use super::ring::ShmPcmRing;
use flat_core::audio_plugin_protocol::*;
use std::io::{self, Write};

pub(super) fn supported(id: &str) -> bool {
    matches!(
        id,
        "mock.gain"
            | "mock.invert"
            | "mock.delay_hang"
            | "mock.crash"
            | "mock.nan_poison"
            | "mock.stateful"
    )
}
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn parameter(plugin: &str) -> Option<(&'static [u8; 4], AudioPluginParamDescriptor)> {
    let (tag, id, name, min, max, default_value, unit) = match plugin {
        "mock.gain" => (b"FS3G", "gain_db", "Gain", -24., 24., 0., "dB"),
        "mock.stateful" => (b"FS3M", "mix", "Mix", 0., 1., 1., ""),
        _ => return None,
    };
    Some((
        tag,
        AudioPluginParamDescriptor {
            id: id.into(),
            name: name.into(),
            min,
            max,
            default_value,
            value: default_value,
            unit: unit.into(),
        },
    ))
}

pub(super) fn canonical(plugin: &str, id: &str, value: f64) -> Option<String> {
    let (tag, param) = parameter(plugin)?;
    if param.id != id || !(param.min..=param.max).contains(&value) {
        return None;
    }
    let bits =
        (u128::from(u32::from_be_bytes(*tag)) << 64) | u128::from(normalize(value).to_bits());
    Some(
        (0..16)
            .rev()
            .map(|i| ALPHABET[((bits >> (6 * i)) & 63) as usize] as char)
            .collect(),
    )
}
fn normalize(value: f64) -> f64 {
    if value == 0. {
        0.
    } else {
        value
    }
}

/// Inverse of `canonical`: `None` unless `state` is byte-for-byte its output
/// for this plugin's own parameter `id`.
pub(super) fn decode(plugin: &str, id: &str, state: &str) -> Option<f64> {
    if state.len() != 16 {
        return None;
    }
    let mut bits = 0u128;
    for b in state.bytes() {
        bits = (bits << 6) | ALPHABET.iter().position(|v| *v == b)? as u128;
    }
    let value = f64::from_bits(bits as u64);
    // Encoding again checks the id, tag, range and +0.0 normalization.
    (canonical(plugin, id, value)? == state).then_some(value)
}

fn restore(plugin: &str, state: &str) -> Result<Option<AudioPluginParamDescriptor>, Fault> {
    let Some((_, mut param)) = parameter(plugin) else {
        return state.is_empty().then_some(None).ok_or(Fault::Params);
    };
    if state.is_empty() {
        return Ok(Some(param));
    }
    if let Some(value) = decode(plugin, &param.id, state) {
        param.value = value;
        return Ok(Some(param));
    }
    (plugin == "mock.stateful")
        .then_some(Some(param))
        .ok_or(Fault::Params)
}

// Native attachment and window ownership stay behind this instance boundary.
struct Editor(AudioPluginEditorState);
impl Editor {
    fn change(&mut self, mode: Option<AudioPluginEditorMode>) -> Result<Reply, Fault> {
        use AudioPluginEditorState::*;
        if self.0 == Unsupported {
            return Err(Fault::EditorUnsupported);
        }
        self.0 = match mode {
            None => Closed,
            Some(AudioPluginEditorMode::Floating) => Floating {
                width: 640,
                height: 480,
            },
            Some(AudioPluginEditorMode::Embedded) => Embedded {
                width: 480,
                height: 320,
            },
        };
        Ok(Reply::Editor { editor: self.0 })
    }
}
struct Instance {
    ring: ShmPcmRing,
    plugin: String,
    param: Option<AudioPluginParamDescriptor>,
    editor: Editor,
    state: String,
}
impl Instance {
    fn process(&mut self, seq: u64, frames: u32) -> Result<(), Fault> {
        let h = self.ring.header;
        if seq != h.seq + 1 {
            return Err(Fault::Ring);
        }
        let mut pcm = self.ring.receive(h.at(seq, 1)?, frames)?;
        match self.plugin.as_str() {
            "mock.invert" => pcm.iter_mut().for_each(|v| *v = -*v),
            "mock.gain" => {
                let gain = crate::db_to_linear(self.param.as_ref().unwrap().value as f32);
                pcm.iter_mut().for_each(|v| *v *= gain)
            }
            "mock.delay_hang" => std::thread::sleep(std::time::Duration::from_secs(2)),
            "mock.crash" => std::process::exit(73),
            _ => {}
        }
        if pcm.iter().any(|v| !v.is_finite()) {
            return Err(Fault::Output);
        }
        if self.plugin == "mock.nan_poison" {
            pcm[0] = f32::from_bits(0x7fc00000);
            if let Some(v) = pcm.get_mut(1) {
                *v = f32::INFINITY
            }
        }
        self.ring.publish(h.at(seq, 2)?, &pcm)
    }
}

fn dispatch(instance: &mut Option<Instance>, call: &Call) -> Result<Option<Reply>, Fault> {
    use Call::*;
    match call {
        LoadPlugin {
            plugin_id,
            shm_path,
            sample_rate,
            channels,
            block_frames,
            ..
        } => {
            if !supported(plugin_id) {
                return Err(Fault::Unavailable);
            }
            let h = ShmPcmHeader::new(*sample_rate, *channels, *block_frames, 0, 0)?;
            *instance = Some(Instance {
                ring: ShmPcmRing::open(shm_path, h)?,
                plugin: plugin_id.clone(),
                param: restore(plugin_id, "")?,
                editor: Editor(if parameter(plugin_id).is_some() {
                    AudioPluginEditorState::Closed
                } else {
                    AudioPluginEditorState::Unsupported
                }),
                state: String::new(),
            })
        }
        UnloadPlugin {} => *instance = None,
        Hello { .. } | Ping {} | Shutdown {} => {}
        _ => {
            let plugin = instance.as_mut().ok_or(Fault::Unloaded)?;
            match call {
                ListParams {} => {
                    return Ok(Some(Reply::Params {
                        params: plugin.param.clone().into_iter().collect(),
                    }))
                }
                GetEditorState {} => {
                    return Ok(Some(Reply::Editor {
                        editor: plugin.editor.0,
                    }))
                }
                OpenEditor { mode } => return plugin.editor.change(Some(*mode)).map(Some),
                CloseEditor {} => return plugin.editor.change(None).map(Some),
                SetParam { param_id, value } => {
                    plugin.state =
                        canonical(&plugin.plugin, param_id, *value).ok_or(Fault::Params)?;
                    plugin.param.as_mut().unwrap().value = normalize(*value);
                }
                SetState { state_b64 } => {
                    plugin.param = restore(&plugin.plugin, state_b64)?;
                    plugin.state.clone_from(state_b64)
                }
                GetState {} => {}
                ProcessBlock { seq, frames } => plugin.process(*seq, *frames)?,
                _ => return Err(Fault::Params),
            }
        }
    }
    Ok(None)
}

pub fn serve() -> Result<(), Fault> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut instance: Option<Instance> = None;
    for id in 1..=MAX_SEQ {
        let mut shutdown = false;
        let result = (|| {
            let Some(line) = read_frame(&mut input).map_err(|f| (None, f))? else {
                return Ok(None);
            };
            let call = decode_call(
                &line,
                id,
                instance.as_ref().map(|p| p.ring.header.block_frames),
            )?;
            let reply = dispatch(&mut instance, &call).map_err(|f| (Some(id), f))?;
            shutdown = matches!(call, Call::Shutdown {});
            match reply {
                Some(r) => call.reply_with(id, &r),
                None => call.reply(id, instance.as_ref().map_or("", |p| p.state.as_str())),
            }
            .map(Some)
            .map_err(|f| (Some(id), f))
        })();
        let (reply, fatal) = match result {
            Ok(None) => return Ok(()),
            Ok(Some(bytes)) => (bytes, None),
            Err((request, f)) => (
                error_reply(request, f)?,
                (f.fatal() || id == 1).then_some(f),
            ),
        };
        output
            .write_all(&reply)
            .and_then(|_| output.flush())
            .map_err(|_| Fault::Internal)?;
        if let Some(f) = fatal {
            return Err(f);
        }
        if shutdown {
            return Ok(());
        }
    }
    Ok(())
}
