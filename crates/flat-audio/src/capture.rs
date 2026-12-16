use crate::dsp::sanitize_sample;
use crate::mixer::AudioError;
use std::f32::consts::TAU;
use std::io::Read;
use std::process::{Child, ChildStdout, Command, Stdio};

pub trait AudioCapture {
    fn name(&self) -> &str;
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;
    fn read_samples(&mut self, frames: usize) -> Result<Vec<f32>, AudioError>;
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
        let args = build_audio_capture_args(input_args, sample_rate, channels);
        let mut command = Command::new(ffmpeg_bin);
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
