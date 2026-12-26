use crate::dsp::sanitize_sample;
use crate::mixer::AudioError;
use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::io::Read;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

pub trait AudioCapture {
    fn name(&self) -> &str;
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;
    fn read_samples(&mut self, frames: usize) -> Result<Vec<f32>, AudioError>;
}

pub const GUEST_AUDIO_BUFFER_MS: u32 = 1000;
pub const GUEST_AUDIO_PREBUFFER_MS: u32 = 80;
pub const GUEST_AUDIO_MAX_LATENCY_MS: u32 = 250;
pub const GUEST_AUDIO_MAX_CHUNK_FRAMES: usize = 9600;
pub const GUEST_AUDIO_MIN_RATE: u32 = 8000;
pub const GUEST_AUDIO_MAX_RATE: u32 = 96000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GuestAudioStats {
    pub buffered_frames: usize,
    pub dropped_frames: u64,
    pub underruns: u64,
}

#[derive(Default)]
struct GuestRing {
    samples: VecDeque<f32>,
    primed: bool,
    dropped_frames: u64,
    underruns: u64,
    format: (u32, u16),
    phase: u64,
    previous: [f32; 2],
}

impl GuestRing {
    fn discard(&mut self, frames: usize, channels: usize) {
        self.samples.drain(..frames * channels);
        self.dropped_frames += frames as u64;
    }
}

#[derive(Clone)]
pub struct GuestAudioSource {
    name: String,
    sample_rate: u32,
    channels: u16,
    ring: Arc<Mutex<GuestRing>>,
}

impl GuestAudioSource {
    pub fn new(
        name: impl Into<String>,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self, AudioError> {
        if sample_rate == 0 || channels == 0 {
            return Err(AudioError::InvalidConfig(
                "Invalid guest output format".into(),
            ));
        }
        Ok(Self {
            name: name.into(),
            sample_rate,
            channels,
            ring: Default::default(),
        })
    }

    fn lock_ring(&self) -> MutexGuard<'_, GuestRing> {
        self.ring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn capacity_frames(&self) -> usize {
        self.sample_rate as usize
    }

    pub fn stats(&self) -> GuestAudioStats {
        let ring = self.lock_ring();
        GuestAudioStats {
            buffered_frames: ring.samples.len() / self.channels as usize,
            dropped_frames: ring.dropped_frames,
            underruns: ring.underruns,
        }
    }

    pub fn clear(&self) {
        let mut ring = self.lock_ring();
        ring.samples.clear();
        ring.primed = false;
        ring.format = (0, 0);
        ring.phase = 0;
        ring.previous = [0.; 2];
    }

    pub fn push_interleaved(
        &self,
        samples: &[f32],
        in_rate: u32,
        in_channels: u16,
    ) -> Result<usize, AudioError> {
        let input = in_channels as usize;
        if !(1..=2).contains(&input)
            || !(GUEST_AUDIO_MIN_RATE..=GUEST_AUDIO_MAX_RATE).contains(&in_rate)
            || samples.is_empty()
            || !samples.chunks_exact(input).remainder().is_empty()
            || samples.len() / input > GUEST_AUDIO_MAX_CHUNK_FRAMES
        {
            return Err(AudioError::InvalidConfig("Invalid guest input".into()));
        }
        let channels = self.channels as usize;
        let mut ring = self.lock_ring();
        let mut written = 0;
        let clean = |x: f32| sanitize_sample(x).clamp(-1., 1.);
        for frame in samples.chunks_exact(input) {
            let left = clean(frame[0]);
            let current = if input == 1 {
                [left; 2]
            } else {
                [left, clean(frame[1])]
            };
            if ring.format != (in_rate, in_channels) {
                ring.format = (in_rate, in_channels);
                ring.phase = 0;
                ring.previous = current;
            }
            // Count output ticks with integer arithmetic. Each crossing lies between
            // the previous input frame and this one, including across push boundaries.
            ring.phase += self.sample_rate as u64;
            while ring.phase >= in_rate as u64 {
                ring.phase -= in_rate as u64;
                let t = ring.phase as f32 / self.sample_rate as f32;
                let [l, r] = if ring.phase == 0 {
                    current
                } else {
                    std::array::from_fn(|i| current[i] + (ring.previous[i] - current[i]) * t)
                };
                if ring.samples.len() == self.capacity_frames() * channels {
                    ring.discard(1, channels);
                }
                if input == 1 {
                    ring.samples.extend(std::iter::repeat_n(l, channels));
                } else if channels == 1 {
                    ring.samples.push_back((l + r) * 0.5);
                } else {
                    ring.samples.extend([l, r]);
                    ring.samples.extend(std::iter::repeat_n(0., channels - 2));
                }
                written += 1;
            }
            ring.previous = current;
        }
        Ok(written)
    }
}

impl AudioCapture for GuestAudioSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read_samples(&mut self, frames: usize) -> Result<Vec<f32>, AudioError> {
        let channels = self.channels as usize;
        let mut out = vec![0.; frames * channels];
        if frames == 0 {
            return Ok(out);
        }
        let mut ring = self.lock_ring();
        let buffered = ring.samples.len() / channels;
        let ms = |duration: u32| self.capacity_frames() * duration as usize / 1000;
        let pre = ms(GUEST_AUDIO_PREBUFFER_MS);
        if !ring.primed && buffered < pre {
            return Ok(out);
        }
        ring.primed = true;
        if buffered > frames + ms(GUEST_AUDIO_MAX_LATENCY_MS) {
            ring.discard(buffered - frames - pre, channels);
        }
        let len = out.len().min(ring.samples.len());
        if len < out.len() {
            ring.underruns += 1;
            ring.primed = false;
        }
        for (dst, sample) in out.iter_mut().zip(ring.samples.drain(..len)) {
            *dst = sample;
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualAudioKind {
    Sine,
    Silence,
    Noise,
}

#[derive(Debug, Clone)]
pub struct VirtualToneSource {
    name: String,
    kind: VirtualAudioKind,
    frequency_hz: f32,
    amplitude: f32,
    sample_rate: u32,
    channels: u16,
    phase: f32,
    rng_state: u64,
    frames_generated: u64,
}

impl VirtualToneSource {
    pub fn new(kind: VirtualAudioKind, sample_rate: u32, channels: u16) -> Self {
        Self {
            name: match kind {
                VirtualAudioKind::Sine => "virtual-sine".to_string(),
                VirtualAudioKind::Silence => "virtual-silence".to_string(),
                VirtualAudioKind::Noise => "virtual-noise".to_string(),
            },
            kind,
            frequency_hz: 440.0,
            amplitude: 0.5,
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
            phase: 0.0,
            rng_state: 0x9E3779B97F4A7C15,
            frames_generated: 0,
        }
    }

    pub fn sine(frequency_hz: f32, sample_rate: u32, channels: u16) -> Self {
        let mut source = Self::new(VirtualAudioKind::Sine, sample_rate, channels);
        let nyquist = source.sample_rate as f32 * 0.5;
        let frequency_hz = if frequency_hz.is_finite() {
            frequency_hz
        } else {
            440.0
        };
        source.frequency_hz = frequency_hz.clamp(1.0_f32.min(nyquist), nyquist);
        source
    }

    pub fn silence(sample_rate: u32, channels: u16) -> Self {
        Self::new(VirtualAudioKind::Silence, sample_rate, channels)
    }

    pub fn noise(sample_rate: u32, channels: u16) -> Self {
        Self::new(VirtualAudioKind::Noise, sample_rate, channels)
    }

    pub fn with_amplitude(mut self, amplitude: f32) -> Self {
        self.amplitude = if amplitude.is_finite() {
            amplitude.abs().clamp(0.0, 4.0)
        } else {
            0.0
        };
        self
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_seed(mut self, seed: u64) -> Self {
        self.rng_state = if seed == 0 { 1 } else { seed };
        self
    }

    pub fn kind(&self) -> VirtualAudioKind {
        self.kind
    }

    pub fn frames_generated(&self) -> u64 {
        self.frames_generated
    }

    fn next_noise(&mut self) -> f32 {
        self.rng_state = self
            .rng_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let bits = (self.rng_state >> 32) as u32;
        (bits as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

impl AudioCapture for VirtualToneSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read_samples(&mut self, frames: usize) -> Result<Vec<f32>, AudioError> {
        let channels = self.channels as usize;
        if frames == 0 {
            return Ok(Vec::new());
        }
        if self.sample_rate == 0 || channels == 0 {
            return Err(AudioError::InvalidConfig(
                "virtual source sample rate and channels must be non-zero".to_string(),
            ));
        }
        let mut out = Vec::with_capacity(frames * channels);
        for _ in 0..frames {
            let value = match self.kind {
                VirtualAudioKind::Sine => {
                    let v = self.phase.sin() * self.amplitude;
                    self.phase += TAU * self.frequency_hz / self.sample_rate as f32;
                    if self.phase > TAU {
                        self.phase -= TAU;
                    }
                    v
                }
                VirtualAudioKind::Silence => 0.0,
                VirtualAudioKind::Noise => self.next_noise() * self.amplitude,
            };
            for _ in 0..channels {
                out.push(sanitize_sample(value));
            }
            self.frames_generated = self.frames_generated.wrapping_add(1);
        }
        Ok(out)
    }
}

pub fn build_audio_capture_args(
    input_args: &[String],
    sample_rate: u32,
    channels: u16,
) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-nostdin".to_string(),
    ];
    args.extend(input_args.iter().cloned());
    args.extend([
        "-vn".to_string(),
        "-f".to_string(),
        "f32le".to_string(),
        "-acodec".to_string(),
        "pcm_f32le".to_string(),
        "-ar".to_string(),
        sample_rate.to_string(),
        "-ac".to_string(),
        channels.to_string(),
        "pipe:1".to_string(),
    ]);
    args
}

pub struct FfmpegAudioSource {
    name: String,
    sample_rate: u32,
    channels: u16,
    child: Child,
    stdout: Option<ChildStdout>,
    frames_generated: u64,
}

impl FfmpegAudioSource {
    pub fn new(
        ffmpeg_bin: &str,
        input_args: &[String],
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self, AudioError> {
        if sample_rate == 0 || channels == 0 {
            return Err(AudioError::InvalidConfig(format!(
                "invalid audio capture format {sample_rate}Hz/{channels}ch"
            )));
        }
        if input_args.windows(2).any(|pair| pair == ["-f", "dshow"])
            && !matches!(input_args, [flag, driver, input, spec]
                if flag == "-f" && driver == "dshow" && input == "-i"
                && spec.strip_prefix("audio=").is_some_and(flat_core::probe::valid_dshow_selector))
        {
            return Err(AudioError::InvalidConfig("invalid DirectShow input".into()));
        }
        let args = build_audio_capture_args(input_args, sample_rate, channels);
        let mut command = Command::new(ffmpeg_bin);
        flat_core::probe::apply_no_window(&mut command);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().map_err(|source| {
            if source.kind() == std::io::ErrorKind::NotFound {
                AudioError::FfmpegNotFound(ffmpeg_bin.to_string())
            } else {
                AudioError::FfmpegSpawn {
                    bin: ffmpeg_bin.to_string(),
                    source,
                }
            }
        })?;
        let stdout = child.stdout.take().ok_or_else(|| AudioError::FfmpegSpawn {
            bin: ffmpeg_bin.to_string(),
            source: std::io::Error::other("ffmpeg audio stdout pipe was not created"),
        })?;
        Ok(Self {
            name: "ffmpeg-audio".to_string(),
            sample_rate,
            channels,
            child,
            stdout: Some(stdout),
            frames_generated: 0,
        })
    }

    pub fn from_lavfi(
        ffmpeg_bin: &str,
        filter: &str,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self, AudioError> {
        let input_args = vec![
            "-f".to_string(),
            "lavfi".to_string(),
            "-i".to_string(),
            filter.to_string(),
        ];
        let mut source = Self::new(ffmpeg_bin, &input_args, sample_rate, channels)?;
        source.name = format!("ffmpeg-audio-lavfi:{filter}");
        Ok(source)
    }

    pub fn frames_generated(&self) -> u64 {
        self.frames_generated
    }

    /// Moves pipe reads to a worker while this source retains ownership of the child process.
    pub fn take_reader(
        &mut self,
        frames: usize,
    ) -> Option<impl FnMut() -> Result<Vec<f32>, AudioError> + Send> {
        let mut stdout = self.stdout.take()?;
        let channels = self.channels;
        Some(move || read_pcm(&mut stdout, frames, channels))
    }
}

impl AudioCapture for FfmpegAudioSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read_samples(&mut self, frames: usize) -> Result<Vec<f32>, AudioError> {
        let stdout = self.stdout.as_mut().ok_or_else(|| {
            AudioError::CaptureRead("ffmpeg audio reader was moved to a worker".into())
        })?;
        let samples = read_pcm(stdout, frames, self.channels)?;
        self.frames_generated = self.frames_generated.wrapping_add(frames as u64);
        Ok(samples)
    }
}

fn read_pcm(reader: &mut ChildStdout, frames: usize, channels: u16) -> Result<Vec<f32>, AudioError> {
    let mut bytes = vec![0; frames * usize::from(channels) * 4];
    reader.read_exact(&mut bytes).map_err(|err| {
        AudioError::CaptureRead(format!("failed to read {frames} audio frames: {err}"))
    })?;
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| sanitize_sample(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])))
        .collect())
}

impl Drop for FfmpegAudioSource {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_catch_up_across_legal_chunks() {
        let mut source = GuestAudioSource::new("guest", 48_000, 1).unwrap();
        let samples: Vec<_> = (0..24_000).map(|n| n as f32 / 24_000.0).collect();
        for chunk in samples.chunks(GUEST_AUDIO_MAX_CHUNK_FRAMES) {
            source.push_interleaved(chunk, 48_000, 1).unwrap();
        }
        let first = 24_000 - 480 - 3840;
        assert_eq!(source.read_samples(480).unwrap(), samples[first..first + 480]);
        assert_eq!(source.stats().buffered_frames, 3840);
        assert_eq!(source.stats().dropped_frames, first as u64);
    }

    #[test]
    fn virtual_sine_respects_nyquist_at_one_hertz() {
        for sample_rate in [0, 1] {
            let mut source = VirtualToneSource::sine(440.0, sample_rate, 2);
            assert_eq!(source.sample_rate(), 1);
            assert_eq!(source.frequency_hz, 0.5);
            let samples = source.read_samples(4).unwrap();
            assert_eq!(samples.len(), 8);
            assert!(samples.iter().all(|sample| sample.is_finite()));
        }
    }

    #[test]
    fn virtual_sine_generates_bounded_samples() {
        let mut source =
            VirtualToneSource::sine(440.0, 48_000, 2).with_amplitude(0.8);
        assert_eq!(source.name(), "virtual-sine");
        assert_eq!(source.sample_rate(), 48_000);
        assert_eq!(source.channels(), 2);
        let samples = source.read_samples(480).unwrap();
        assert_eq!(samples.len(), 960);
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 0.8 + 1e-5));
        let peak = samples.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak > 0.7, "sine peak too low: {peak}");
        assert_eq!(source.frames_generated(), 480);
        assert!(source.read_samples(0).unwrap().is_empty());
    }

    #[test]
    fn virtual_silence_and_noise_are_deterministic() {
        let mut silence = VirtualToneSource::silence(48_000, 1);
        assert!(silence.read_samples(100).unwrap().iter().all(|&s| s == 0.0));

        let mut n1 = VirtualToneSource::noise(48_000, 2).with_seed(12345);
        let mut n2 = VirtualToneSource::noise(48_000, 2).with_seed(12345);
        let a = n1.read_samples(200).unwrap();
        let b = n2.read_samples(200).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 400);
        assert!(a.iter().any(|&s| s != 0.0));
    }

    #[test]
    fn ffmpeg_audio_args_include_raw_f32_format() {
        let input = vec![
            "-f".to_string(),
            "lavfi".to_string(),
            "-i".to_string(),
            "sine=frequency=440".to_string(),
        ];
        let args = build_audio_capture_args(&input, 48_000, 2);
        let joined = args.join(" ");
        assert!(joined.contains("-f f32le"));
        assert!(joined.contains("-acodec pcm_f32le"));
        assert!(joined.contains("-ar 48000"));
        assert!(joined.contains("-ac 2"));
        assert!(joined.contains("pipe:1"));
    }

    #[test]
    fn missing_ffmpeg_audio_returns_error() {
        let result = FfmpegAudioSource::new(
            "definitely-missing-ffmpeg-audio",
            &["-f".to_string(), "lavfi".to_string(), "-i".to_string(), "sine".to_string()],
            48_000,
            2,
        );
        assert!(matches!(result, Err(AudioError::FfmpegNotFound(_))));
    }

    #[test]
    fn invalid_audio_capture_config_rejected() {
        let result = FfmpegAudioSource::new("ffmpeg", &[], 0, 2);
        assert!(matches!(result, Err(AudioError::InvalidConfig(_))));
    }

    #[test]
    fn real_ffmpeg_lavfi_sine_capture() {
        let result = FfmpegAudioSource::from_lavfi(
            "ffmpeg",
            "sine=frequency=440:sample_rate=48000",
            48_000,
            2,
        );
        let mut source = match result {
            Ok(source) => source,
            Err(AudioError::FfmpegNotFound(_)) => return,
            Err(err) => panic!("unexpected ffmpeg spawn error: {err}"),
        };
        let samples = source.read_samples(480).unwrap();
        assert_eq!(samples.len(), 960);
        assert!(samples.iter().all(|s| s.is_finite()));
        let peak = samples.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak > 0.05, "ffmpeg sine peak too low: {peak}");
    }
}
