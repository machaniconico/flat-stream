use super::*;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use tauri::{Emitter, WebviewWindow};

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WhipPeerStats {
    pub video_frames_sent: u64,
    pub audio_blocks_sent: u64,
    pub video_bytes_sent: u64,
    pub audio_bytes_sent: u64,
    pub encode_dropped_frames: u64,
    pub transport_dropped_frames: u64,
    #[serde(default)]
    pub fresh_remote_report: bool,
    #[serde(default)]
    pub rtt_ms: Option<f64>,
    #[serde(default)]
    pub packet_loss_pct: Option<f64>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhipPeerFailure {
    UnsupportedCodec,
    InvalidAnswer,
    MediaFailed,
}
#[derive(serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum WhipMediaReport {
    Offer { id: String, sdp: String },
    Connected { id: String },
    Sample { id: String, stats: WhipPeerStats },
    Failed { id: String, code: WhipPeerFailure },
    Stopped { id: String },
}

const INVALID: &str = "Invalid WHIP media bridge request";
#[derive(Default)]
pub(crate) struct Bridge {
    next: AtomicU64,
    available: AtomicBool,
    peers: Mutex<HashMap<String, Arc<Mutex<Slot>>>>,
}
enum Phase {
    Opening,
    Offered,
    Answering,
    Live,
    Failed,
    Closing,
    Closed,
}
struct Slot {
    phase: Phase,
    packet: Vec<u8>,
    dropped: u64,
    stats: WhipPeerStats,
    fresh: bool,
    reply: mpsc::SyncSender<Result<String, WhipError>>,
}
struct Peer {
    bridge: Arc<Bridge>,
    window: WebviewWindow,
    id: String,
    slot: Arc<Mutex<Slot>>,
    rx: mpsc::Receiver<Result<String, WhipError>>,
}
impl Bridge {
    pub(crate) fn destroy(&self) {
        self.available.store(false, Ordering::Release);
        for (_, peer) in self.peers.lock().unwrap().drain() {
            let mut slot = peer.lock().unwrap();
            slot.phase = Phase::Closed;
            let _ = slot.reply.try_send(Err(WhipError::MediaFailed));
        }
    }
    pub(crate) fn ready(
        self: &Arc<Self>,
        window: WebviewWindow,
        available: bool,
    ) -> Option<Arc<WhipMediaFactory>> {
        self.available.store(available, Ordering::Release);
        if !available {
            return None;
        }
        let bridge = self.clone();
        Some(Arc::new(move |_| {
            if !bridge.available.load(Ordering::Acquire) {
                return Err(WhipError::Unavailable);
            }
            let id = (bridge.next.fetch_add(1, Ordering::Relaxed) + 1).to_string();
            let (reply, rx) = mpsc::sync_channel(2);
            let slot = Arc::new(Mutex::new(Slot {
                phase: Phase::Opening,
                packet: Vec::new(),
                stats: Default::default(),
                fresh: false,
                dropped: 0,
                reply,
            }));
            bridge
                .peers
                .lock()
                .unwrap()
                .insert(id.clone(), slot.clone());
            Ok(Box::new(Peer {
                bridge: bridge.clone(),
                window: window.clone(),
                id,
                slot,
                rx,
            }))
        }))
    }
    pub(crate) fn pull(&self, id: &str) -> Result<Vec<u8>, String> {
        let peer = self.peers.lock().unwrap().get(id).cloned().ok_or(INVALID)?;
        let mut slot = peer.lock().unwrap();
        if !matches!(slot.phase, Phase::Live) {
            return Err(INVALID.into());
        }
        Ok(std::mem::take(&mut slot.packet))
    }
    pub(crate) fn report(&self, report: WhipMediaReport) -> Result<(), String> {
        use WhipMediaReport::*;
        let id = match &report {
            Offer { id, .. }
            | Connected { id }
            | Sample { id, .. }
            | Failed { id, .. }
            | Stopped { id } => id,
        };
        let peer = self.peers.lock().unwrap().get(id).cloned().ok_or(INVALID)?;
        let mut slot = peer.lock().unwrap();
        let reply = match report {
            Offer { sdp, .. }
                if matches!(slot.phase, Phase::Opening)
                    && !sdp.trim().is_empty()
                    && sdp.len() <= 256 * 1024 =>
            {
                slot.phase = Phase::Offered;
                Ok(sdp)
            }
            Connected { .. } if matches!(slot.phase, Phase::Answering) => {
                slot.phase = Phase::Live;
                Ok(String::new())
            }
            Sample { stats, .. } if matches!(slot.phase, Phase::Live) => {
                if [
                    stats.video_frames_sent,
                    stats.audio_blocks_sent,
                    stats.video_bytes_sent,
                    stats.audio_bytes_sent,
                    stats.encode_dropped_frames,
                    stats.transport_dropped_frames,
                ]
                .into_iter()
                .any(|n| n > 9007199254740991)
                {
                    return Err(INVALID.into());
                }
                slot.fresh = stats.fresh_remote_report
                    || stats.rtt_ms.is_some()
                    || stats.packet_loss_pct.is_some();
                slot.stats = stats;
                return Ok(());
            }
            Failed { code, .. }
                if !matches!(slot.phase, Phase::Closing | Phase::Closed | Phase::Failed) =>
            {
                slot.phase = Phase::Failed;
                Err(match code {
                    WhipPeerFailure::UnsupportedCodec => WhipError::UnsupportedCodec,
                    WhipPeerFailure::InvalidAnswer => WhipError::InvalidAnswer,
                    WhipPeerFailure::MediaFailed => WhipError::MediaFailed,
                })
            }
            Stopped { .. } if matches!(slot.phase, Phase::Closing) => {
                slot.phase = Phase::Closed;
                Ok(String::new())
            }
            _ => return Err(INVALID.into()),
        };
        slot.reply.try_send(reply).map_err(|_| INVALID.to_owned())
    }
}
fn ice(servers: &[WhipIceServer]) -> Vec<serde_json::Value> {
    servers
        .iter()
        .map(|s| {
            let mut v = json!({"urls":s.url});
            if let (Some(u), Some(c)) = (&s.username, &s.credential) {
                v["username"] = json!(u);
                v["credential"] = json!(c)
            }
            v
        })
        .collect()
}
impl Peer {
    fn command(&self, mut event: serde_json::Value, seconds: u64) -> Result<String, WhipError> {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        event["id"] = json!(self.id);
        self.window
            .emit_to("main", "whip-media-control", event)
            .map_err(|_| WhipError::MediaFailed)?;
        self.rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| WhipError::Timeout)?
    }
}
impl WhipMediaTransport for Peer {
    fn start(
        &mut self,
        config: &WhipMediaConfig,
        servers: &[WhipIceServer],
    ) -> Result<String, WhipError> {
        self.command(
            json!({"kind":"open","config":config,"iceServers":ice(servers)}),
            4,
        )
    }
    fn accept_answer(&mut self, sdp: &str, servers: &[WhipIceServer]) -> Result<(), WhipError> {
        {
            let mut slot = self.slot.lock().unwrap();
            if !matches!(slot.phase, Phase::Offered) {
                return Err(WhipError::MediaFailed);
            }
            slot.phase = Phase::Answering;
        }
        self.command(
            json!({"kind":"answer","sdp":sdp,"iceServers":ice(servers)}),
            7,
        )
        .map(|_| ())
    }
    fn send_video_audio(&mut self, frame: &Frame, audio: &[&[f32]]) -> Result<(), WhipError> {
        let mut slot = self.slot.lock().unwrap();
        let pcm = audio.first().copied().unwrap_or_default();
        if !matches!(slot.phase, Phase::Live)
            || frame.data.len() != frame.width as usize * frame.height as usize * 4
            || pcm.len() & 1 != 0
        {
            return Err(WhipError::MediaFailed);
        }
        if !slot.packet.is_empty() {
            slot.dropped = slot.dropped.saturating_add(1)
        }
        let packet = &mut slot.packet;
        packet.clear();
        packet.reserve(8 + frame.data.len() + pcm.len() * 4);
        packet.extend((frame.data.len() as u32).to_le_bytes());
        packet.extend((pcm.len() as u32).to_le_bytes());
        packet.extend_from_slice(&frame.data);
        for sample in pcm {
            packet.extend(sample.to_le_bytes())
        }
        Ok(())
    }
    fn poll_telemetry(&mut self) -> Result<WhipMediaSample, WhipError> {
        let mut slot = self.slot.lock().unwrap();
        if !matches!(slot.phase, Phase::Live) {
            return Err(WhipError::MediaFailed);
        }
        let fresh = std::mem::take(&mut slot.fresh);
        let s = &slot.stats;
        Ok(WhipMediaSample {
            receiver_feedback: fresh.then_some(WhipReceiverFeedback::Measured {
                rtt_ms: s.rtt_ms,
                packet_loss_pct: s.packet_loss_pct,
            }),
            video_frames_sent: s.video_frames_sent,
            audio_blocks_sent: s.audio_blocks_sent,
            video_bytes_sent: s.video_bytes_sent,
            audio_bytes_sent: s.audio_bytes_sent,
            encode_dropped_frames: s.encode_dropped_frames,
            transport_dropped_frames: s.transport_dropped_frames.saturating_add(slot.dropped),
            network_drop_count_authoritative: false,
        })
    }
    fn stop(&mut self) -> Result<(), WhipError> {
        {
            let mut slot = self.slot.lock().unwrap();
            if matches!(slot.phase, Phase::Closed) {
                return Ok(());
            }
            slot.phase = Phase::Closing;
            slot.packet.clear();
            while self.rx.try_recv().is_ok() {}
        }
        let _ = self.command(json!({"kind":"stop"}), 1);
        self.bridge.peers.lock().unwrap().remove(&self.id);
        if matches!(self.slot.lock().unwrap().phase, Phase::Closed) {
            Ok(())
        } else {
            Err(WhipError::StopUnconfirmed)
        }
    }
}
