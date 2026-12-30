use super::*;
use flat_audio::{
    AudioCapture, GuestAudioSource, GUEST_AUDIO_MAX_CHUNK_FRAMES, GUEST_AUDIO_MAX_RATE,
    GUEST_AUDIO_MIN_RATE,
};
use flat_core::BusRouting;
use std::time::Duration;

pub(super) const GUEST_FRAME_STALE: Duration = Duration::from_secs(3);
pub const MAX_GUEST_FRAME_BASE64: usize = 4_000_000;
pub const MAX_GUESTS: usize = 4;
pub const GUEST_AUDIO_STALE: Duration = Duration::from_secs(5);
pub const GUEST_AUDIO_MAX_B64_LEN: usize = 102_400;
pub const GUEST_SOURCE_PREFIX: &str = "guest:";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GuestMixSettings {
    pub muted: bool,
    pub gain_db: f32,
    pub buses: BusRouting,
    pub record_tracks: u8,
}

impl Default for GuestMixSettings {
    fn default() -> Self {
        Self {
            muted: false,
            gain_db: 0.,
            buses: BusRouting::all(),
            record_tracks: 1,
        }
    }
}

impl GuestMixSettings {
    fn apply(self, source: &mut AudioSourceConfig) {
        source.gain_db = self.gain_db;
        source.muted = self.muted;
        source.buses = self.buses;
        source.record_tracks = self.record_tracks;
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuestAudioStatus {
    pub room_id: String,
    pub source_id: String,
    pub buffered_ms: u32,
    pub dropped_frames: u64,
    pub underruns: u64,
    pub muted: bool,
}

fn source_id(room: &str) -> String {
    format!("{GUEST_SOURCE_PREFIX}{room}")
}

pub(super) fn guest_name<'a>(project: &'a Project, room: &str) -> Option<&'a str> {
    project
        .slides
        .iter()
        .flat_map(|s| &s.layers)
        .find_map(|layer| match &layer.kind {
            LayerKind::Guest {
                room_id,
                guest_name,
                ..
            } if room_id == room => Some(if guest_name.is_empty() {
                room_id.as_str()
            } else {
                guest_name.as_str()
            }),
            _ => None,
        })
}

impl StudioState {
    pub(super) fn commit_guest_frame(
        &mut self,
        id: String,
        epoch: u64,
        frame: Frame,
    ) -> StudioResult<()> {
        if self.project_epoch != epoch || guest_name(&self.project, &id).is_none() {
            return Ok(());
        }
        self.guest_frames
            .retain(|_, (at, _)| at.elapsed() <= GUEST_FRAME_STALE);
        if self.guest_frames.len() >= MAX_GUESTS && !self.guest_frames.contains_key(&id) {
            return Err("Guest frame limit reached".into());
        }
        self.guest_frames.insert(id, (Instant::now(), frame));
        Ok(())
    }

    fn register_guest(
        project: &Project,
        mixes: &HashMap<String, GuestMixSettings>,
        mixer: &mut AudioMixer,
        room: &str,
    ) -> StudioResult<GuestAudioSource> {
        let name = guest_name(project, room).ok_or("Unknown guest room")?;
        let source =
            GuestAudioSource::new(name, mixer.sample_rate(), mixer.channels()).map_err(err)?;
        let mut config = AudioSourceConfig::new(source_id(room), name);
        config.limiter_enabled = true;
        mixes
            .get(room)
            .copied()
            .unwrap_or_default()
            .apply(&mut config);
        mixer.stage_source(config).map_err(err)?;
        Ok(source)
    }

    pub(super) fn rebuild_guests(&mut self, mixer: &mut AudioMixer) -> StudioResult<()> {
        self.prune_guests(GUEST_AUDIO_STALE);
        self.guests = self
            .guests
            .iter()
            .map(|(id, (_, last))| {
                Ok((
                    id.clone(),
                    (
                        Self::register_guest(&self.project, &self.guest_mix, mixer, id)?,
                        *last,
                    ),
                ))
            })
            .collect::<StudioResult<_>>()?;
        Ok(())
    }

    fn remove_guest(&mut self, room: &str) -> bool {
        self.guests.remove(room).is_some() && self.mixer.remove_source(&source_id(room))
    }

    pub(super) fn prune_guests(&mut self, idle: Duration) -> Vec<String> {
        self.guest_mix
            .retain(|room, _| guest_name(&self.project, room).is_some());
        let mut removed: Vec<_> = self
            .guests
            .iter()
            .filter(|(id, (_, last))| {
                last.elapsed() >= idle || guest_name(&self.project, id).is_none()
            })
            .map(|(id, _)| id.clone())
            .collect();
        removed.sort();
        for room in &removed {
            self.remove_guest(room);
        }
        removed
    }

    fn guest_status(&self, room: &str, source: &GuestAudioSource) -> GuestAudioStatus {
        let stats = source.stats();
        GuestAudioStatus {
            room_id: room.into(),
            source_id: source_id(room),
            buffered_ms: (stats.buffered_frames * 1000 / source.sample_rate() as usize) as u32,
            dropped_frames: stats.dropped_frames,
            underruns: stats.underruns,
            muted: self.guest_mix.get(room).is_some_and(|m| m.muted),
        }
    }
}

impl StudioEngine {
    pub fn push_guest_audio_pcm(
        &self,
        room: &str,
        pcm: &str,
        rate: u32,
        channels: u16,
    ) -> StudioResult<GuestAudioStatus> {
        crate::signaling::validate_room_id(room)?;
        if !(1..=2).contains(&channels)
            || !(GUEST_AUDIO_MIN_RATE..=GUEST_AUDIO_MAX_RATE).contains(&rate)
        {
            return Err("Unsupported guest audio format".into());
        }
        if pcm.len() > GUEST_AUDIO_MAX_B64_LEN {
            return Err("Guest audio chunk too large".into());
        }
        let bytes = STANDARD
            .decode(pcm)
            .map_err(|_| "Invalid guest audio chunk")?;
        let stride = 4 * channels as usize;
        if bytes.is_empty() || !bytes.chunks_exact(stride).remainder().is_empty() {
            return Err("Invalid guest audio chunk".into());
        }
        if bytes.len() / stride > GUEST_AUDIO_MAX_CHUNK_FRAMES {
            return Err("Guest audio chunk too large".into());
        }
        let samples: Vec<_> = bytes
            .chunks_exact(4)
            .map(|v| f32::from_le_bytes([v[0], v[1], v[2], v[3]]))
            .collect();
        let mut scene = lock(&self.scene);
        scene.prune_guests(GUEST_AUDIO_STALE);
        let scene = &mut *scene;
        let mix = scene.guest_mix.get(room).copied().unwrap_or_default();
        if !scene.guests.contains_key(room) {
            guest_name(&scene.project, room).ok_or("Unknown guest room")?;
            if scene.guests.len() >= MAX_GUESTS {
                return Err("Guest limit reached".into());
            }
            let source = StudioState::register_guest(
                &scene.project,
                &scene.guest_mix,
                &mut scene.mixer,
                room,
            )?;
            scene.guests.insert(room.into(), (source, Instant::now()));
        }
        let (source, last) = scene.guests.get_mut(room).ok_or("Unknown guest room")?;
        if mix.muted {
            source.clear();
        } else {
            source
                .push_interleaved(&samples, rate, channels)
                .map_err(err)?;
        }
        *last = Instant::now();
        Ok(scene.guest_status(room, &scene.guests[room].0))
    }

    pub fn set_guest_audio_mix(
        &self,
        room: &str,
        mut mix: GuestMixSettings,
    ) -> StudioResult<GuestMixSettings> {
        let mut scene = lock(&self.scene);
        guest_name(&scene.project, room).ok_or("Unknown guest room")?;
        mix.gain_db = if mix.gain_db.is_finite() {
            mix.gain_db.clamp(-96., 24.)
        } else {
            0.
        };
        mix.record_tracks &= 0x3f;
        scene.guest_mix.insert(room.into(), mix);
        if let Some((source, _)) = scene.guests.get(room) {
            if mix.muted {
                source.clear();
            }
            if let Some(channel) = scene.mixer.source_mut(&source_id(room)) {
                mix.apply(&mut channel.config);
            }
        }
        Ok(mix)
    }

    pub fn stop_guest_audio(&self, room: &str) -> bool {
        lock(&self.scene).remove_guest(room)
    }

    pub fn guest_audio_status(&self) -> Vec<GuestAudioStatus> {
        let scene = lock(&self.scene);
        let mut statuses: Vec<_> = scene
            .guests
            .iter()
            .map(|(room, (source, _))| scene.guest_status(room, source))
            .collect();
        statuses.sort_by(|a, b| a.room_id.cmp(&b.room_id));
        statuses
    }

    #[doc(hidden)]
    pub fn prune_guest_audio(&self, idle: Duration) -> Vec<String> {
        lock(&self.scene).prune_guests(idle)
    }

    #[doc(hidden)]
    pub fn mix_probe(&self, frames: usize, mask: u8) -> StudioResult<(BusOutputs, Vec<Vec<f32>>)> {
        let mut scene = lock(&self.scene);
        scene.require_idle()?;
        scene.mix_tracks(frames, mask)
    }
}
