use super::{ring::ShmPcmRing, AudioPluginFailure as Failure, AudioPluginHostOptions};
use flat_core::{audio_plugin_protocol::*, AudioPluginSlot};
use std::{
    io::{BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

pub(super) const CONTROL: Duration = Duration::from_millis(250);
fn classify(f: Fault) -> Failure {
    match f {
        Fault::Input | Fault::Ring => Failure::Ring,
        Fault::Output => Failure::NonFiniteOutput,
        Fault::Internal => Failure::Crashed,
        _ => Failure::Protocol,
    }
}

// Keep process ownership independent of either potentially blocked pipe.
pub(super) struct Peer {
    child: Child,
    writer: SyncSender<Vec<u8>>,
    reader: Receiver<Result<Vec<u8>, Failure>>,
    id: u64,
    ring: Option<ShmPcmRing>,
}
impl Peer {
    fn spawn(options: &AudioPluginHostOptions) -> Result<Self, Failure> {
        let path = options
            .executable
            .clone()
            .or_else(|| {
                std::env::current_exe().ok().map(|p| {
                    p.with_file_name(format!("flat_vst_host{}", std::env::consts::EXE_SUFFIX))
                })
            })
            .filter(|p| p.is_absolute() && p.is_file())
            .ok_or(Failure::HostUnavailable)?;
        let mut cmd = Command::new(path);
        flat_core::probe::apply_no_window(&mut cmd);
        let mut child = cmd
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failure::Crashed)?;
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (writer, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let (tx, reader) = mpsc::sync_channel(1);
        let errors = tx.clone();
        thread::spawn(move || {
            for frame in rx {
                if input.write_all(&frame).and_then(|_| input.flush()).is_err() {
                    let _ = errors.send(Err(Failure::Crashed));
                    break;
                }
            }
        });
        thread::spawn(move || loop {
            let reply = read_frame(&mut output)
                .map_err(classify)
                .and_then(|v| v.ok_or(Failure::Crashed));
            let end = reply.is_err();
            if tx.send(reply).is_err() || end {
                break;
            }
        });
        Ok(Self {
            child,
            writer,
            reader,
            id: 0,
            ring: None,
        })
    }
    fn rpc(&mut self, call: Call, deadline: Instant) -> Result<(), Failure> {
        self.exchange(&call, deadline)?.map(drop).map_err(classify)
    }
    pub(super) fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
    pub(super) fn exchange(
        &mut self,
        call: &Call,
        deadline: Instant,
    ) -> Result<Result<Reply, Fault>, Failure> {
        self.id += 1;
        let bytes = call.encode(self.id).map_err(classify)?;
        if Instant::now() >= deadline {
            return Err(Failure::Timeout);
        }
        self.writer.try_send(bytes).map_err(|e| match e {
            mpsc::TrySendError::Full(_) => Failure::Timeout,
            _ => Failure::Crashed,
        })?;
        let line = self
            .reader
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => Failure::Timeout,
                _ => Failure::Crashed,
            })??;
        let reply = call.decode_reply(self.id, &line);
        if Instant::now() >= deadline {
            return Err(Failure::Timeout);
        }
        Ok(reply)
    }
    fn hello(&mut self, end: Instant) -> Result<(), Failure> {
        self.rpc(
            Call::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
            end.min(Instant::now() + CONTROL),
        )
    }
    pub fn probe(options: &AudioPluginHostOptions) -> bool {
        let end = Instant::now() + CONTROL;
        let Ok(mut peer) = Self::spawn(options) else {
            return false;
        };
        let valid = peer.hello(end).is_ok();
        peer.retire(valid, |_| {});
        valid
    }
    pub fn start(
        options: &AudioPluginHostOptions,
        slot: &AudioPluginSlot,
        header: ShmPcmHeader,
        quarantine: impl Fn(bool),
    ) -> Result<Self, Failure> {
        let end = Instant::now() + CONTROL * 3;
        let mut peer = Self::spawn(options)?;
        let setup = (|| {
            peer.hello(end)?;
            let ring = ShmPcmRing::create(&options.temp_root, header).map_err(classify)?;
            let shm_path = ring.path().map_err(classify)?;
            peer.ring = Some(ring);
            peer.rpc(
                Call::LoadPlugin {
                    plugin_id: slot.plugin_id.clone(),
                    format: slot.format,
                    shm_path,
                    sample_rate: header.sample_rate,
                    channels: header.channels,
                    block_frames: header.block_frames,
                },
                end.min(Instant::now() + CONTROL),
            )?;
            if let Some(state) = &slot.state_b64 {
                peer.rpc(
                    Call::SetState {
                        state_b64: state.clone(),
                    },
                    end.min(Instant::now() + CONTROL),
                )?;
            }
            Ok(())
        })();
        if let Err(e) = setup {
            peer.retire(false, quarantine);
            return Err(e);
        }
        Ok(peer)
    }
    pub fn exhausted(&self) -> bool {
        self.id >= MAX_SEQ - 1
    }
    pub fn process(&mut self, pcm: &[f32], end: Instant) -> Result<Vec<f32>, Failure> {
        let ring = self.ring.as_mut().ok_or(Failure::Ring)?;
        let seq = ring.header.seq + 1;
        let frames = (pcm.len() / usize::from(ring.header.channels)) as u32;
        let input = ring.header.at(seq, 1).map_err(classify)?;
        ring.publish(input, pcm).map_err(classify)?;
        self.rpc(Call::ProcessBlock { seq, frames }, end)?;
        self.ring
            .as_mut()
            .unwrap()
            .receive(input.at(seq, 2).map_err(classify)?, frames)
            .map_err(classify)
    }
    pub fn retire(mut self, graceful: bool, quarantine: impl Fn(bool)) {
        let grace = Instant::now() + CONTROL;
        if graceful {
            let _ = self.rpc(Call::Shutdown {}, grace);
            while Instant::now() < grace {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(1))
            }
        }
        let _ = self.child.kill();
        let end = Instant::now() + CONTROL;
        while !matches!(self.child.try_wait(), Ok(Some(_))) {
            if Instant::now() >= end {
                quarantine(true);
                while self.child.wait().is_err() {
                    thread::sleep(CONTROL)
                }
                quarantine(false);
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}
