use crate::{db_to_linear, AudioBus, AudioError, BusOutputs};
use flat_core::{BusRouting, SoundPad, SoundPadKind};
use std::{collections::VecDeque, f32::consts::TAU, fs::File, io::Read};

const MAX_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Default)]
pub struct SoundboardPlayer {
    voices: VecDeque<Voice>,
}

pub struct Voice {
    pcm: Vec<[f32; 2]>,
    position: f64,
    stride: f64,
    channels: usize,
    gain: f32,
    routing: BusRouting,
}

impl Voice {
    /// Transient cues can be quieter than the persisted pad floor.
    pub fn set_linear_gain(&mut self, gain: f32) {
        self.gain = gain;
    }
}

impl SoundboardPlayer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trigger(
        &mut self,
        pad: &SoundPad,
        sample_rate: u32,
        channels: u16,
    ) -> Result<(), AudioError> {
        self.enqueue(Self::prepare(pad, sample_rate, channels)?);
        Ok(())
    }

    pub fn prepare(pad: &SoundPad, sample_rate: u32, channels: u16) -> Result<Voice, AudioError> {
        if !(8000..=192000).contains(&sample_rate) || !(1..=8).contains(&channels) {
            return Err(AudioError::InvalidConfig(
                "invalid soundboard format".into(),
            ));
        }
        let (pcm, rate) = match &pad.kind {
            SoundPadKind::File { path } => {
                let mut bytes = Vec::new();
                if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES) {
                    return Err(AudioError::InvalidSource(
                        "expected WAV up to 10 MiB".into(),
                    ));
                }
                let file =
                    File::open(path).map_err(|e| AudioError::InvalidSource(e.to_string()))?;
                file.take(MAX_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| AudioError::InvalidSource(e.to_string()))?;
                wav(&bytes).ok_or_else(|| AudioError::InvalidSource("invalid PCM16 WAV".into()))?
            }
            kind => (synthesize(kind, sample_rate), sample_rate),
        };
        Ok(Voice {
            pcm,
            position: 0.,
            stride: rate as f64 / sample_rate as f64,
            channels: channels as usize,
            gain: db_to_linear(pad.gain_db.clamp(-60., 12.)),
            routing: pad.routing,
        })
    }

    pub fn enqueue(&mut self, voice: Voice) {
        if self.voices.len() == 8 {
            self.voices.pop_front();
        }
        self.voices.push_back(voice);
    }

    pub fn mix_into(&mut self, outputs: &mut BusOutputs, frames: usize) {
        self.sum_into(outputs, &mut [], frames);
        for bus in AudioBus::ALL {
            crate::mixer::finalize_bus(outputs.bus_mut(bus));
        }
    }

    // Mixer applies bus processing and limiting after summing the voices.
    pub(crate) fn sum_into(
        &mut self,
        outputs: &mut BusOutputs,
        tracks: &mut [Vec<f32>],
        frames: usize,
    ) {
        self.voices.retain_mut(|voice| {
            for frame in 0..frames {
                let Some([left, right]) = voice.pcm.get(voice.position as usize).copied() else {
                    return false;
                };
                let offset = frame * voice.channels;
                let add = |samples: &mut [f32]| {
                    if let Some(dst) = samples.get_mut(offset..offset + voice.channels) {
                        if voice.channels == 1 {
                            dst[0] += (left + right) * 0.5 * voice.gain;
                        } else {
                            dst[0] += left * voice.gain;
                            dst[1] += right * voice.gain;
                        }
                    }
                };
                for bus in AudioBus::ALL {
                    if bus.enabled_in(voice.routing) {
                        add(outputs.bus_mut(bus));
                    }
                }
                if voice.routing.record {
                    for track in tracks.iter_mut() {
                        add(track);
                    }
                }
                voice.position += voice.stride;
            }
            voice.position < voice.pcm.len() as f64
        });
        for track in tracks {
            crate::mixer::finalize_bus(track);
        }
    }
}

fn synthesize(kind: &SoundPadKind, rate: u32) -> Vec<[f32; 2]> {
    let duration = match kind {
        SoundPadKind::Chime => 0.8,
        SoundPadKind::Applause => 1.0,
        SoundPadKind::Drumroll => 0.9,
        SoundPadKind::Alert => 0.45,
        SoundPadKind::File { .. } => return vec![],
    };
    let mut seed = 12345u32;
    let mut clap = [0.0f32; 2];
    (0..(duration * rate as f32) as usize)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let fade = (t * 300.).min(1.) * ((duration - t) * 22.).min(1.);
            std::array::from_fn(|side| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = seed as f32 / u32::MAX as f32 * 2. - 1.;
                let tone = |hz: f32| (TAU * t * (hz + side as f32 * 0.6)).sin();
                fade * match kind {
                    SoundPadKind::Chime => {
                        (0.45 * tone(880.) + 0.22 * tone(1320.)) * (-4. * t).exp()
                    }
                    SoundPadKind::Applause => {
                        clap[side] *= 1. - 120. / rate as f32;
                        if noise > 1. - 140. / rate as f32 {
                            clap[side] = 0.72;
                        }
                        noise * (0.08 + clap[side]) * (1. - t * t)
                    }
                    SoundPadKind::Drumroll => {
                        (0.5 * noise + 0.35 * tone(165.))
                            * (-4. * (t * 18.).fract()).exp()
                            * (0.3 + 0.7 * t)
                    }
                    SoundPadKind::Alert => {
                        0.55 * tone(1040.) * ((t % 0.24) * TAU / 0.42).sin().max(0.)
                    }
                    SoundPadKind::File { .. } => unreachable!(),
                }
            })
        })
        .collect()
}

// Walk padded RIFF chunks without allocating based on untrusted chunk lengths.
fn wav(bytes: &[u8]) -> Option<(Vec<[f32; 2]>, u32)> {
    let word = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]);
    let size = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    if bytes.len() < 12
        || bytes.len() as u64 > MAX_BYTES
        || &bytes[..4] != b"RIFF"
        || size(&bytes[4..]) as usize != bytes.len() - 8
        || &bytes[8..12] != b"WAVE"
    {
        return None;
    }
    let mut rest = &bytes[12..];
    let mut format = None;
    while rest.len() >= 8 {
        let n = size(&rest[4..]) as usize;
        let body = rest[8..].get(..n)?;
        match &rest[..4] {
            b"fmt " if n >= 16 => {
                let channels = word(&body[2..]);
                let rate = size(&body[4..]);
                if word(body) != 1
                    || !matches!(channels, 1 | 2)
                    || !(8000..=192000).contains(&rate)
                    || word(&body[14..]) != 16
                    || word(&body[12..]) != channels * 2
                    || size(&body[8..]) != rate * channels as u32 * 2
                {
                    return None;
                }
                format = Some((channels as usize * 2, rate));
            }
            b"data" => {
                let (width, rate) = format?;
                if n == 0 || !body.chunks_exact(width).remainder().is_empty() {
                    return None;
                }
                let sample = |b: &[u8]| word(b) as i16 as f32 / 32768.;
                return Some((
                    body.chunks_exact(width)
                        .map(|f| [sample(f), sample(&f[width - 2..])])
                        .collect(),
                    rate,
                ));
            }
            _ => {}
        }
        rest = rest.get(8 + n + n % 2..)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pad() -> SoundPad {
        SoundPad {
            id: "p".into(),
            name: "p".into(),
            kind: SoundPadKind::Chime,
            gain_db: 0.,
            routing: BusRouting::all(),
        }
    }
    #[test]
    fn deterministic_stereo() {
        for kind in [
            SoundPadKind::Chime,
            SoundPadKind::Applause,
            SoundPadKind::Drumroll,
            SoundPadKind::Alert,
        ] {
            let pcm = synthesize(&kind, 48000);
            assert!((16800..=48000).contains(&pcm.len()));
            assert_eq!(pcm, synthesize(&kind, 48000));
            assert!(pcm.iter().flatten().all(|x| x.abs() <= 1.));
            assert!(pcm
                .iter()
                .any(|[l, r]| l.abs() > 0.1 && r.abs() > 0.1 && l != r));
        }
    }
    #[test]
    fn routes_gain_and_finishes() {
        let mut player = SoundboardPlayer::default();
        let mut pad = pad();
        pad.routing.stream = false;
        pad.gain_db = -6.0206;
        player.trigger(&pad, 8000, 2).unwrap();
        let mut out = BusOutputs {
            monitor: vec![0.; 16000],
            stream: vec![0.; 16000],
            record: vec![0.; 16000],
        };
        let expected = player.voices[0].pcm[123][0] * 0.5;
        player.mix_into(&mut out, 120);
        out.monitor.fill(0.);
        out.record.fill(0.);
        player.mix_into(&mut out, 7880);
        assert!((out.monitor[6] - expected).abs() < 1e-5);
        assert_eq!(out.monitor, out.record);
        assert!(out.stream.iter().all(|x| *x == 0.));
        assert!(player.voices.is_empty());
    }
    #[test]
    fn drops_oldest_and_limits() {
        let mut player = SoundboardPlayer::default();
        for i in 0..9 {
            let mut pad = pad();
            pad.routing.monitor = i == 0;
            player.trigger(&pad, 8000, 2).unwrap();
        }
        assert_eq!(player.voices.len(), 8);
        let mut mixer = crate::AudioMixer::new(8000, 2);
        let (out, tracks) = mixer.mix_with_soundboard(&[], 3, &mut player, 480).unwrap();
        assert!(out.monitor.iter().all(|x| *x == 0.));
        assert!(out.stream.iter().all(|x| x.abs() <= 1.));
        assert!(out.stream.iter().any(|x| x.abs() > 0.95));
        assert_eq!(tracks, vec![out.stream.clone(), out.record]);
    }
    #[test]
    fn validates_pcm_chunks() {
        let mut bytes = *b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\x40";
        assert_eq!(wav(&bytes), Some((vec![[0.5; 2]], 8000)));
        for n in 0..bytes.len() {
            assert!(wav(&bytes[..n]).is_none());
        }
        for index in [0, 16, 20, 22, 32, 34, 40, 43] {
            bytes[index] ^= 255;
            assert!(wav(&bytes).is_none());
            bytes[index] ^= 255;
        }
        assert!(wav(&vec![0; MAX_BYTES as usize + 1]).is_none());
    }
}
