pub(crate) use crate::commands::media_bridge;
mod bridge;
pub use bridge::*;
mod http;
use crate::multistream::{StreamEncoder, StreamSpawner};
use flat_output::{whip::*, OutputError, OutputStats, StreamUrl};
use flat_render::Frame;
pub use http::*;
use std::{
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhipMediaConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_codec: flat_core::VideoCodec,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    pub sample_rate: u32,
    pub audio_channels: u16,
}
pub enum WhipReceiverFeedback {
    ReceiverReport {
        packet: Vec<u8>,
        arrival_ntp_short: u32,
        media_ssrc: u32,
    },
    Measured {
        rtt_ms: Option<f64>,
        packet_loss_pct: Option<f64>,
    },
}
#[derive(Default)]
pub struct WhipMediaSample {
    pub receiver_feedback: Option<WhipReceiverFeedback>, // fresh report only
    pub video_frames_sent: u64,
    pub audio_blocks_sent: u64,
    pub video_bytes_sent: u64,
    pub audio_bytes_sent: u64,
    pub encode_dropped_frames: u64,
    pub transport_dropped_frames: u64,
    pub network_drop_count_authoritative: bool, // explicit post-send frame counts cover loss
}
pub trait WhipMediaTransport: Send {
    fn start(
        &mut self,
        config: &WhipMediaConfig,
        ice_servers: &[WhipIceServer],
    ) -> Result<String, WhipError>; // fully gathered local offer
    fn accept_answer(
        &mut self,
        answer_sdp: &str,
        ice_servers: &[WhipIceServer],
    ) -> Result<(), WhipError>; // returns after connected
    fn send_video_audio(
        &mut self,
        frame: &flat_render::Frame,
        audio: &[&[f32]],
    ) -> Result<(), WhipError>;
    fn poll_telemetry(&mut self) -> Result<WhipMediaSample, WhipError>;
    fn stop(&mut self) -> Result<(), WhipError>; // confirms local peer closed
}
pub type WhipMediaFactory = dyn Fn(&WhipMediaConfig) -> Result<Box<dyn WhipMediaTransport>, WhipError>
    + Send
    + Sync
    + 'static;
impl crate::engine::StudioEngine {
    #[doc(hidden)]
    pub fn set_whip_media_factory(&self, factory: Option<Arc<WhipMediaFactory>>) {
        *self.whip_factory.lock().unwrap() = factory;
    }
    pub(crate) fn stream_spawner(&self) -> Arc<StreamSpawner> {
        let factory = self.whip_factory.lock().unwrap().clone();
        Arc::new(move |c, url| {
            if !url.is_whip() {
                return crate::multistream::spawn_stream(c, url);
            }
            let (width, height) = c.validated_output_size()?;
            let config = WhipMediaConfig {
                width,
                height,
                fps: c.fps,
                video_codec: c.video_codec,
                video_bitrate_kbps: c.video_bitrate_kbps,
                audio_bitrate_kbps: c.audio_bitrate_kbps,
                sample_rate: c.sample_rate,
                audio_channels: 2,
            };
            let transport = factory.as_ref().ok_or(WhipError::Unavailable)?(&config)?;
            Ok(Box::new(WhipEncoder::start(
                config,
                url.clone(),
                transport,
            )?))
        })
    }
}

#[derive(Default)]
struct Measurements {
    stats: OutputStats,
    fresh: Option<Instant>,
    baseline: Option<(u64, Option<u32>)>,
    carry: f64,
    estimated: u64,
    backlog: u64,
    error: Option<WhipError>,
}
impl Measurements {
    fn sample(&mut self, s: WhipMediaSample) {
        let frames = s.video_frames_sent;
        let stats = &mut self.stats;
        let feedback = match s.receiver_feedback {
            Some(WhipReceiverFeedback::Measured {
                rtt_ms,
                packet_loss_pct,
            }) => Some((rtt_ms, packet_loss_pct, None)),
            Some(WhipReceiverFeedback::ReceiverReport {
                packet,
                arrival_ntp_short,
                media_ssrc,
            }) => {
                let Ok(Some(rr)) =
                    parse_whip_receiver_report(&packet, arrival_ntp_short, media_ssrc)
                else {
                    return;
                };
                Some((rr.rtt_ms, rr.packet_loss_pct, Some(media_ssrc)))
            }
            None => None,
        };
        if frames < stats.video_frames
            || s.transport_dropped_frames
                < stats
                    .network_dropped_frames
                    .unwrap_or_default()
                    .saturating_sub(self.estimated)
        {
            self.baseline = None;
            self.carry = 0.;
        }
        if let Some((rtt, loss, ssrc)) = feedback {
            self.fresh = Some(Instant::now());
            stats.rtt_ms = rtt.filter(|n| n.is_finite() && *n >= 0.);
            stats.packet_loss_pct = loss.filter(|n| (0.0..=100.).contains(n));
            if let (Some((prev, _)), Some(pct)) = (
                self.baseline
                    .filter(|(_, id)| *id == ssrc && !s.network_drop_count_authoritative),
                stats.packet_loss_pct,
            ) {
                let count = frames.saturating_sub(prev) as f64 * pct / 100. + self.carry;
                self.estimated = self.estimated.saturating_add(count.floor() as u64);
                self.carry = count.fract();
            } else {
                self.carry = 0.
            }
            self.baseline = Some((frames, ssrc));
        }
        stats.video_frames = frames;
        stats.audio_blocks = s.audio_blocks_sent;
        stats.video_bytes = s.video_bytes_sent;
        stats.audio_bytes = s.audio_bytes_sent;
        stats.bytes_written = stats.video_bytes.saturating_add(stats.audio_bytes);
        stats.encode_dropped_frames = Some(s.encode_dropped_frames);
        let network = s.transport_dropped_frames.saturating_add(self.estimated);
        stats.network_dropped_frames = Some(network);
        stats.dropped_frames = network.saturating_add(s.encode_dropped_frames);
    }
    fn snapshot(&self) -> OutputStats {
        let mut stats = self.stats.clone();
        if self.error.is_some()
            || self
                .fresh
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
        {
            stats.rtt_ms = None;
            stats.packet_loss_pct = None
        }
        stats.network_dropped_frames = Some(
            stats
                .network_dropped_frames
                .unwrap_or_default()
                .saturating_add(self.backlog),
        );
        stats.dropped_frames = stats.dropped_frames.saturating_add(self.backlog);
        stats
    }
}
struct Generation {
    media: Box<dyn WhipMediaTransport>,
    session: Option<WhipSession>,
    stopped: Option<bool>,
}
impl Generation {
    fn close(&mut self) -> bool {
        if let Some(ok) = self.stopped {
            return ok;
        }
        let ok = self.media.stop().is_ok();
        self.stopped = Some(ok);
        if let Some(mut s) = self.session.take() {
            let _ = WhipSignalClient.delete_session(&mut s);
        }
        ok
    }
}
impl Drop for Generation {
    fn drop(&mut self) {
        self.close();
    }
}

pub struct WhipEncoder {
    tx: Option<mpsc::SyncSender<(Frame, Vec<f32>)>>,
    state: Arc<Mutex<Measurements>>,
    worker: Option<thread::JoinHandle<bool>>,
    secrets: Vec<String>,
}
impl WhipEncoder {
    pub fn start(
        config: WhipMediaConfig,
        endpoint: StreamUrl,
        transport: Box<dyn WhipMediaTransport>,
    ) -> Result<Self, WhipError> {
        let mut generation = Generation {
            media: transport,
            session: None,
            stopped: None,
        };
        let ice = WhipSignalClient.discover_ice_servers(&endpoint);
        let setup = (|| {
            let offer = generation.media.start(&config, &ice)?;
            let session = WhipSignalClient.create(&endpoint, &offer, || {
                generation.close();
            })?;
            let session = generation.session.insert(session);
            generation
                .media
                .accept_answer(session.answer_sdp(), session.ice_servers())?;
            Ok(offer)
        })();
        let offer = setup.map_err(|e| {
            if generation.close() {
                e
            } else {
                WhipError::StopUnconfirmed
            }
        })?;
        let session = generation.session.as_ref().unwrap();
        let mut secrets = session.candidates.clone();
        for server in ice.iter().chain(session.ice_servers()) {
            secrets.extend(server.username.clone());
            secrets.extend(server.credential.clone());
        }
        for line in offer.lines().chain(session.answer_sdp().lines()) {
            if let Some(value) = line.strip_prefix("a=ice-pwd:") {
                secrets.push(value.into())
            }
        }
        let (tx, rx) = mpsc::sync_channel::<(Frame, Vec<f32>)>(1);
        let state = Arc::new(Mutex::new(Measurements {
            stats: OutputStats::new(),
            ..Default::default()
        }));
        let shared = state.clone();
        let worker = thread::Builder::new()
            .name("whip-media".into())
            .spawn(move || {
                while let Ok((frame, pcm)) = rx.recv() {
                    let frame = if (frame.width, frame.height) == (config.width, config.height) {
                        frame
                    } else {
                        frame.cover_resize(config.width, config.height)
                    };
                    let result = generation
                        .media
                        .send_video_audio(&frame, &[&pcm])
                        .and_then(|_| generation.media.poll_telemetry());
                    let mut data = shared.lock().unwrap();
                    match result {
                        Ok(sample) => data.sample(sample),
                        Err(error) => {
                            data.error = Some(error);
                            break;
                        }
                    }
                }
                generation.close()
            })
            .map_err(|_| WhipError::MediaFailed)?;
        Ok(Self {
            tx: Some(tx),
            state,
            worker: Some(worker),
            secrets,
        })
    }
    fn shutdown(&mut self) -> bool {
        self.tx.take();
        self.worker.take().is_none_or(|w| w.join().unwrap_or(false))
    }
}
impl Drop for WhipEncoder {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl StreamEncoder for WhipEncoder {
    fn write(&mut self, frame: &Frame, audio: &[&[f32]]) -> Result<(), OutputError> {
        if let Some(error) = self.state.lock().unwrap().error.clone() {
            return Err(error.into());
        }
        match self
            .tx
            .as_ref()
            .ok_or(OutputError::AlreadyFinished)?
            .try_send((
                frame.clone(),
                audio.first().copied().unwrap_or_default().to_vec(),
            )) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => {
                let mut data = self.state.lock().unwrap();
                data.backlog = data.backlog.saturating_add(1);
                Ok(())
            }
            Err(_) => Err(WhipError::MediaFailed.into()),
        }
    }
    fn stats(&self) -> OutputStats {
        self.state.lock().unwrap().snapshot()
    }
    fn secret_candidates(&self) -> Vec<String> {
        self.secrets.clone()
    }
    fn finish(mut self: Box<Self>) -> Result<OutputStats, OutputError> {
        if !self.shutdown() {
            return Err(OutputError::ReapFailed);
        }
        let mut stats = self.stats();
        stats.finish();
        stats.rtt_ms = None;
        stats.packet_loss_pct = None;
        Ok(stats)
    }
}
