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
struct Instance {
    ring: ShmPcmRing,
    plugin: String,
    gain: f32,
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
            "mock.gain" if self.gain != 1. => pcm.iter_mut().for_each(|v| *v *= self.gain),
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

fn dispatch(instance: &mut Option<Instance>, call: &Call) -> Result<(), Fault> {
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
                gain: 1.,
                state: String::new(),
            })
        }
        UnloadPlugin {} => *instance = None,
        Hello { .. } | Ping {} | Shutdown {} => {}
        _ => {
            let plugin = instance.as_mut().ok_or(Fault::Unloaded)?;
            match call {
                SetParam { value, .. } if plugin.plugin == "mock.gain" => {
                    plugin.gain = crate::db_to_linear(*value as f32)
                }
                SetState { state_b64 }
                    if plugin.plugin == "mock.stateful" || state_b64.is_empty() =>
                {
                    plugin.state.clone_from(state_b64)
                }
                GetState {} => {}
                ProcessBlock { seq, frames } => plugin.process(*seq, *frames)?,
                _ => return Err(Fault::Params),
            }
        }
    }
    Ok(())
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
            dispatch(&mut instance, &call).map_err(|f| (Some(id), f))?;
            shutdown = matches!(call, Call::Shutdown {});
            call.reply(id, instance.as_ref().map_or("", |p| p.state.as_str()))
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
