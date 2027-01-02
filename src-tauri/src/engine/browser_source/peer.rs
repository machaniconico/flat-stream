//! Process ownership stays on the supervisor, separate from blocking pipe I/O.
use super::{Config, Reason, Reason::*};
use flat_capture::browser_host::{
    read_browser_frame_with_format, read_browser_pcm, BrowserFrame, BrowserPcmBlock,
    BrowserSessionDir, BrowserVideoFormat,
};
use flat_core::browser_source::wire::{self, Fault};
use serde_json::{json, Value};
use std::{
    io::{BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender},
    thread,
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, Reason>;
pub(super) struct Peer {
    child: Child,
    dir: std::sync::Arc<BrowserSessionDir>,
    pipes: Vec<thread::JoinHandle<()>>,
    counts: super::Counts,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub active: bool,
    ring: Option<SyncSender<(u32, u32, u64)>>,
    frames: Receiver<Result<Option<BrowserFrame>>>,
    scanning: bool,
    scanner: Option<thread::JoinHandle<()>>,
    input: Option<SyncSender<Vec<u8>>>,
    output: Receiver<Result<Value>>,
    id: u64,
    pub generation: u64,
    synthetic: bool,
}
impl Peer {
    pub fn spawn(
        cfg: &Config,
        generation: u64,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Self> {
        if !cfg.available() {
            return Err(HostUnavailable);
        }
        let dir = BrowserSessionDir::create(&cfg.root).map_err(|_| RingError)?;
        let mut cmd = Command::new(&cfg.exe);
        flat_core::probe::apply_no_window(&mut cmd);
        cmd.arg("--stdio").arg("--session-dir").arg(dir.path());
        if cfg.manual {
            cmd.arg("--synthetic");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| HostFailed)?;
        let (input, rx) = sync_channel::<Vec<u8>>(1);
        let (tx, output) = sync_channel(1);
        let mut writer = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let (ring, requests) = sync_channel(1);
        let (samples, frames) = sync_channel(1);
        let dir = std::sync::Arc::new(dir);
        let format = if cfg.extended {
            BrowserVideoFormat::Premultiplied
        } else {
            BrowserVideoFormat::Opaque
        };
        let mut peer = Self {
            dir: dir.clone(),
            pipes: vec![],
            counts: cfg.counts.clone(),
            cancelled,
            active: true,
            child,
            ring: Some(ring),
            frames,
            scanning: false,
            scanner: None,
            input: Some(input),
            output,
            id: 0,
            generation,
            synthetic: cfg.manual,
        };
        // At most one outstanding read per child. The session is returned
        // to the supervisor for cleanup only after the last handle closes.
        peer.scanner = Some(
            thread::Builder::new()
                .spawn(move || {
                    for (w, h, last) in requests {
                        let result = (|| {
                            dir.verify()?;
                            let frame = read_browser_frame_with_format(
                                dir.path(),
                                generation,
                                w,
                                h,
                                last,
                                format,
                            )?;
                            dir.verify()?;
                            Ok::<_, flat_capture::browser_host::BrowserHostError>(frame)
                        })()
                        .map_err(|_| RingError);
                        if samples.send(result).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|_| HostFailed)?,
        );
        peer.counts.start();
        let errors = tx.clone();
        peer.pipes.push(
            thread::Builder::new()
                .spawn(move || {
                    for bytes in rx {
                        if writer
                            .write_all(&bytes)
                            .and_then(|_| writer.flush())
                            .is_err()
                        {
                            let _ = errors.try_send(Err(Crashed));
                            break;
                        }
                    }
                })
                .map_err(|_| HostFailed)?,
        );
        peer.counts.start();
        peer.pipes.push(
            thread::Builder::new()
                .spawn(move || loop {
                    let reply = match wire::line(&mut reader) {
                        Ok(Some(line)) => wire::decode(&line).map_err(|_| ProtocolError),
                        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err(ProtocolError),
                        _ => Err(Crashed),
                    };
                    let end = reply.is_err();
                    if tx.try_send(reply).is_err() || end {
                        break;
                    }
                })
                .map_err(|_| HostFailed)?,
        );
        peer.counts.start();
        Ok(peer)
    }
    pub fn rpc(&mut self, method: &str, params: Value, ms: u64) -> Result<u64> {
        let end = Instant::now() + Duration::from_millis(ms);
        self.id += 1;
        if self.id > 2147483647 {
            return Err(ProtocolError);
        }
        let mut bytes = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
            .to_string()
            .into_bytes();
        bytes.push(b'\n');
        if bytes.len() as u64 > wire::LIMIT {
            return Err(ProtocolError);
        }
        self.input
            .as_ref()
            .ok_or(Crashed)?
            .try_send(bytes)
            .map_err(|_| Crashed)?;
        let v = loop {
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero()
                || method != "shutdown" && self.cancelled.load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(Timeout);
            }
            match self
                .output
                .recv_timeout(remaining.min(Duration::from_millis(10)))
            {
                Ok(v) => break v?,
                Err(RecvTimeoutError::Disconnected) => return Err(Crashed),
                Err(RecvTimeoutError::Timeout) => continue,
            }
        };
        let result = self.validate(method, &v);
        if Instant::now() >= end {
            return Err(Timeout);
        }
        result
    }
    fn validate(&self, method: &str, v: &Value) -> Result<u64> {
        if v["jsonrpc"] != "2.0"
            || v["id"].as_u64() != Some(self.id)
            || v.as_object().map(|o| o.len()) != Some(3)
        {
            return Err(ProtocolError);
        }
        if let Some(e) = v.get("error") {
            for (fault, reason) in [
                (Fault::Ring, RingError),
                (Fault::Host, HostFailed),
                (Fault::Denied, UrlDenied),
                (Fault::Unavailable, NativeUnavailable),
            ] {
                if *e == fault.value()
                    && (method == "open" || matches!(fault, Fault::Ring | Fault::Host))
                {
                    return Err(reason);
                }
            }
            return Err(ProtocolError);
        }
        let r = v.get("result").ok_or(ProtocolError)?;
        match method {
            "hello"
                if *r
                    == json!({"version":1,"mode":if self.synthetic{"synthetic"}else{"native"}}) =>
            {
                Ok(0)
            }
            "hello"
                if r.as_object().is_some_and(|o| o.len() == 2)
                    && r["version"].is_u64()
                    && r["mode"].is_string() =>
            {
                Err(HostUnavailable)
            }
            "open" if *r == json!({"generation":self.generation}) => Ok(0),
            "audio_gate" if r.as_object().is_some_and(|o| o.len() == 1) => {
                r["epoch"].as_u64().ok_or(ProtocolError)
            }
            "set_visibility" | "ping" | "shutdown" if *r == json!({}) => Ok(0),
            "audio_step" | "step" if r.as_object().is_some_and(|o| o.len() == 1) => r["seq"]
                .as_u64()
                .filter(|n| *n <= wire::MAX)
                .ok_or(ProtocolError),
            _ => Err(ProtocolError),
        }
    }
    pub fn pcm(&self, epoch: u64, last: u64) -> Result<Vec<BrowserPcmBlock>> {
        self.dir.verify().map_err(|_| RingError)?;
        let blocks = read_browser_pcm(self.dir.path(), self.generation, epoch, last)
            .map_err(|_| RingError)?;
        self.dir.verify().map_err(|_| RingError)?;
        Ok(blocks)
    }
    pub fn frame(&mut self, w: u32, h: u32, last: u64) -> Result<Option<BrowserFrame>> {
        if !self.scanning {
            self.ring
                .as_ref()
                .ok_or(HostFailed)?
                .try_send((w, h, last))
                .map_err(|_| HostFailed)?;
            self.scanning = true;
        }
        let result = if self.synthetic {
            self.frames
                .recv_timeout(Duration::from_secs(5))
                .map_err(|e| {
                    if e == RecvTimeoutError::Timeout {
                        Timeout
                    } else {
                        HostFailed
                    }
                })?
        } else {
            match self.frames.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(None),
                Err(_) => return Err(HostFailed),
            }
        };
        self.scanning = false;
        result
    }
    pub fn check(&mut self) -> Result<()> {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return Err(Crashed);
        }
        match self.output.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(()),
            Ok(Err(e)) => Err(e),
            Ok(Ok(_)) => Err(ProtocolError),
            _ => Err(Crashed),
        }
    }
    pub fn shutdown(&mut self) {
        let until = Instant::now() + Duration::from_millis(250);
        let _ = self.rpc("shutdown", json!({}), 250);
        self.input.take();
        while Instant::now() < until && matches!(self.child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(2))
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for handle in self.pipes.drain(..) {
            self.counts.join(handle);
        }
        self.ring.take();
        if let Some(scanner) = self.scanner.take() {
            self.counts.join(scanner);
        }
    }
}
