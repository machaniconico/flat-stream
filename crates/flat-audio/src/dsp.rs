pub use crate::denoise::*;
use flat_core::{finite_or, sanitize_cutoff, DspPreset};
use serde::Serialize;

pub const SILENCE_DB: f32 = -120.0;

pub fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() && !sample.is_subnormal() {
        sample.clamp(-8.0, 8.0)
    } else {
        0.0
    }
}

pub fn db_to_linear(db: f32) -> f32 {
    let db = if db.is_finite() { db } else { 0.0 };
    10f32.powf(db / 20.0)
}

pub fn linear_to_db(amplitude: f32) -> f32 {
    let a = if amplitude.is_finite() {
        amplitude.abs()
    } else {
        0.0
    };
    if a <= 1e-6 {
        SILENCE_DB
    } else {
        (20.0 * a.log10()).max(SILENCE_DB)
    }
}

pub fn rms_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return SILENCE_DB;
    }
    let mut sum = 0.0f64;
    for sample in samples {
        let s = sanitize_sample(*sample) as f64;
        sum += s * s;
    }
    let mean = sum / samples.len() as f64;
    if mean <= 1e-12 {
        SILENCE_DB
    } else {
        ((10.0 * mean.log10()) as f32).max(SILENCE_DB)
    }
}

pub fn peak_db(samples: &[f32]) -> f32 {
    let peak = samples
        .iter()
        .map(|s| sanitize_sample(*s).abs())
        .fold(0.0f32, f32::max);
    if peak <= 1e-6 {
        SILENCE_DB
    } else {
        (20.0 * peak.log10()).max(SILENCE_DB)
    }
}

/// Smooth soft limiter. Signals below 0.9 pass through untouched; louder
/// signals are asymptotically bounded to +/-1.0 without hard clipping.
pub fn soft_limit_sample(sample: f32) -> f32 {
    let x = if sample.is_finite() { sample } else { 0.0 };
    let threshold = 0.9f32;
    let abs = x.abs();
    if abs <= threshold {
        x
    } else {
        let excess = (abs - threshold) / (1.0 - threshold);
        let shaped = threshold + (1.0 - threshold) * excess.tanh();
        shaped.min(1.0).copysign(x)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct MeterReading {
    pub rms_db: f32,
    pub peak_db: f32,
}

impl Default for MeterReading {
    fn default() -> Self {
        Self {
            rms_db: SILENCE_DB,
            peak_db: SILENCE_DB,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Meter {
    pub reading: MeterReading,
}

impl Meter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, samples: &[f32]) {
        self.reading = MeterReading {
            rms_db: rms_db(samples),
            peak_db: peak_db(samples),
        };
    }

    pub fn reset(&mut self) {
        self.reading = MeterReading::default();
    }
}

#[derive(Debug, Clone, Copy)]
struct PresetParams {
    gate_enabled: bool,
    comp_enabled: bool,
    comp_threshold_db: f32,
    comp_ratio: f32,
    makeup_db: f32,
}

impl PresetParams {
    fn for_preset(preset: DspPreset) -> Self {
        match preset {
            DspPreset::Off => Self {
                gate_enabled: false,
                comp_enabled: false,
                comp_threshold_db: 0.0,
                comp_ratio: 1.0,
                makeup_db: 0.0,
            },
            DspPreset::Talk => Self {
                gate_enabled: true,
                comp_enabled: true,
                comp_threshold_db: -20.0,
                comp_ratio: 3.0,
                makeup_db: 3.0,
            },
            DspPreset::Game => Self {
                gate_enabled: true,
                comp_enabled: true,
                comp_threshold_db: -16.0,
                comp_ratio: 2.5,
                makeup_db: 2.0,
            },
            DspPreset::Music => Self {
                gate_enabled: true,
                comp_enabled: true,
                comp_threshold_db: -10.0,
                comp_ratio: 1.8,
                makeup_db: 1.5,
            },
        }
    }
}

#[derive(Debug, Clone, Default)]
struct DelayLine {
    buffer: Vec<f32>,
    cursor: usize,
    active: Option<usize>,
    ramp: Option<DelayRamp>,
    pending: Option<usize>,
}

#[derive(Debug, Clone)]
struct DelayRamp {
    to: usize,
    step: usize,
}

impl DelayLine {
    fn reserve(&mut self, frames: usize, channels: usize) -> bool {
        let Some(len) = frames.checked_mul(channels) else {
            return false;
        };
        if self.buffer.try_reserve_exact(len).is_err() {
            return false;
        }
        self.buffer.resize(len, 0.0);
        true
    }

    fn apply(&mut self, samples: &mut [f32], rate: u32, channels: usize, ms: u32) {
        if samples.is_empty() {
            return;
        }
        let target = (u64::from(rate) * u64::from(ms.min(2000)) / 1000) as usize;
        let max_frames = 2 * rate as usize;
        if self.buffer.is_empty() && (target == 0 || !self.reserve(max_frames, channels)) {
            self.active = Some(0);
            for sample in samples {
                *sample = sanitize_sample(*sample);
            }
            return;
        }

        let mut active = *self.active.get_or_insert(target);
        if let Some(ramp) = &self.ramp {
            self.pending = (target != ramp.to).then_some(target);
        } else if active != target {
            self.ramp = Some(DelayRamp {
                to: target,
                step: 0,
            });
        }

        let ramp_frames = (u64::from(rate) * 10 / 1000).max(1) as usize;
        for frame in samples.chunks_exact_mut(channels) {
            let write = self.cursor * channels;
            let fade = self
                .ramp
                .as_ref()
                .map(|ramp| (ramp.to, (ramp.step + 1) as f32 / ramp_frames as f32));
            for (channel, sample) in frame.iter_mut().enumerate() {
                let dry = sanitize_sample(*sample);
                // The maximum delay reads the very slot we are about to overwrite.
                let tap = |delay| {
                    if delay == 0 {
                        dry
                    } else {
                        let pos = (self.cursor + max_frames - delay) % max_frames;
                        self.buffer[pos * channels + channel]
                    }
                };
                *sample = match fade {
                    Some((to, w)) => sanitize_sample(tap(active) * (1.0 - w) + tap(to) * w),
                    None => tap(active),
                };
                self.buffer[write + channel] = dry;
            }
            self.cursor = (self.cursor + 1) % max_frames;
            if let Some(ramp) = &mut self.ramp {
                ramp.step += 1;
                if ramp.step == ramp_frames {
                    active = ramp.to;
                    self.active = Some(active);
                    self.ramp = self.pending.take().map(|to| DelayRamp { to, step: 0 });
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Band {
    HighPass(f32),
    LowPass(f32),
    LowShelf,
    Peaking,
    HighShelf,
}

#[derive(Debug, Clone)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    state: [[f64; 2]; 8],
}

impl Biquad {
    // Audio EQ Cookbook, shelf slope S=1 and peaking Q=1.
    fn new(band: Band, db: f32, rate: u32) -> Self {
        let hz: f64 = match band {
            Band::HighPass(hz) | Band::LowPass(hz) => f64::from(hz),
            Band::LowShelf => 120.0,
            Band::Peaking => 1000.0,
            Band::HighShelf => 8000.0,
        };
        let rate = f64::from(rate.max(1));
        let (sin, cos) = (std::f64::consts::TAU * (hz / rate).min(0.45)).sin_cos();
        let gain = 10f64.powf(f64::from(db) / 40.0);
        let p = gain + 1.0;
        let m = gain - 1.0;
        let beta = (2.0 * gain).sqrt() * sin;
        let alpha = sin / 2.0;
        let [b0, b1, b2, a0, a1, a2] = match band {
            Band::HighPass(_) | Band::LowPass(_) => {
                // Second order Butterworth, Q = 1/sqrt(2).
                let sign = if matches!(band, Band::HighPass(_)) {
                    -1.0
                } else {
                    1.0
                };
                let b = (1.0 - sign * cos) / 2.0;
                let a = sin * std::f64::consts::FRAC_1_SQRT_2;
                [b, sign * 2.0 * b, b, 1.0 + a, -2.0 * cos, 1.0 - a]
            }
            Band::LowShelf => [
                gain * (p - m * cos + beta),
                2.0 * gain * (m - p * cos),
                gain * (p - m * cos - beta),
                p + m * cos + beta,
                -2.0 * (m + p * cos),
                p + m * cos - beta,
            ],
            Band::Peaking => [
                1.0 + alpha * gain,
                -2.0 * cos,
                1.0 - alpha * gain,
                1.0 + alpha / gain,
                -2.0 * cos,
                1.0 - alpha / gain,
            ],
            Band::HighShelf => [
                gain * (p + m * cos + beta),
                -2.0 * gain * (m + p * cos),
                gain * (p + m * cos - beta),
                p - m * cos + beta,
                2.0 * (m - p * cos),
                p - m * cos - beta,
            ],
        };
        Self {
            b: [b0 / a0, b1 / a0, b2 / a0],
            a: [a1 / a0, a2 / a0],
            state: [[0.0; 2]; 8],
        }
    }

    fn tick(&mut self, x: f64, channel: usize) -> f64 {
        let x = if x.is_finite() { x } else { 0.0 };
        let z = &mut self.state[channel];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        if !y.is_finite() || !z[0].is_finite() || !z[1].is_finite() {
            *z = [0.0; 2];
            return 0.0;
        }
        let flush = |v: f64| if v.abs() < 1e-20 { 0.0 } else { v };
        *z = z.map(flush);
        flush(y)
    }
}

#[derive(Debug, Clone, Default)]
struct Dynamics {
    threshold: f32,
    slope: f32,
    envelope: f32,
}

impl Dynamics {
    fn configure(&mut self, config: &flat_core::AudioSourceConfig) {
        let db = finite_or(config.expander_threshold_db, -80.0).clamp(-80.0, 0.0);
        self.slope = finite_or(config.expander_ratio, 1.0).clamp(1.0, 10.0) - 1.0;
        self.threshold = if db > -80.0 && self.slope > 0.0 {
            db_to_linear(db)
        } else {
            0.0
        };
        if self.threshold == 0.0 {
            self.envelope = 0.0;
        }
    }

    // Link all channels so a quiet side never shifts the stereo image.
    fn gain(&mut self, frame: &[f32], release: f32) -> f32 {
        if self.threshold == 0.0 {
            return 1.0;
        }
        let peak = frame
            .iter()
            .map(|&x| sanitize_sample(x).abs())
            .fold(0.0, f32::max);
        self.envelope = peak.max(self.envelope * release);
        if self.envelope < self.threshold {
            (self.envelope / self.threshold).powf(self.slope)
        } else {
            1.0
        }
    }
}

#[derive(Debug, Clone)]
pub struct DspChain {
    suppressor: AiNoiseSuppressor,
    delay: DelayLine,
    gains: [f32; 3],
    cutoffs: [f32; 2],
    channels: usize,
    dynamics: Dynamics,
    filters: Vec<Biquad>,
    sample_rate: u32,
    gate_env: f32,
    comp_env: f32,
    last_gain_reduction_db: f32,
}

impl Default for DspChain {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl DspChain {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            suppressor: AiNoiseSuppressor::new(sample_rate),
            delay: DelayLine::default(),
            gains: [0.0; 3],
            cutoffs: [0.0; 2],
            channels: 1,
            dynamics: Dynamics::default(),
            filters: Vec::new(),
            gate_env: 0.0,
            comp_env: 0.0,
            last_gain_reduction_db: 0.0,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Greatest compressor attenuation in the last processed block, in dB.
    /// Excludes makeup gain, the gate, and the limiter.
    pub fn last_gain_reduction_db(&self) -> f32 {
        self.last_gain_reduction_db
    }

    pub fn reset(&mut self) {
        let config = self.noise_suppression();
        *self = Self::new(self.sample_rate);
        self.set_noise_suppression(config);
    }

    pub fn set_noise_suppression(&mut self, config: NoiseSuppressionConfig) {
        self.suppressor.set_config(config);
    }

    pub fn noise_suppression(&self) -> NoiseSuppressionConfig {
        self.suppressor.config()
    }

    pub fn noise_suppression_latency_frames(&self) -> usize {
        self.suppressor.latency_frames()
    }

    pub(crate) fn prepare(
        &mut self,
        samples: &mut [f32],
        config: &flat_core::AudioSourceConfig,
        channels: u16,
    ) {
        let channels = usize::from(channels.clamp(1, 8));
        let (samples, tail) = samples.split_at_mut(samples.len() / channels * channels);
        for sample in tail {
            *sample = sanitize_sample(*sample);
        }
        if channels != self.channels {
            self.delay = DelayLine::default();
        }
        self.delay.apply(
            samples,
            self.sample_rate.clamp(1, 192_000),
            channels,
            config.sync_offset_ms,
        );
        let gains = [config.eq_low_db, config.eq_mid_db, config.eq_high_db].map(|db| {
            if db.is_finite() && db != 0.0 {
                db.clamp(-12.0, 12.0)
            } else {
                0.0
            }
        });
        let cutoffs = [
            sanitize_cutoff(config.high_pass_hz, 20.0, 500.0),
            sanitize_cutoff(config.low_pass_hz, 1000.0, 20000.0),
        ];
        let strength = finite_or(config.noise_suppression, 0.0).clamp(0.0, 1.0);
        self.suppressor.set_live_config(NoiseSuppressionConfig {
            mode: if strength > 0.0 {
                NoiseSuppressionMode::AiRnnoise
            } else {
                NoiseSuppressionMode::Off
            },
            strength,
        });
        self.dynamics.configure(config);
        if gains != self.gains || self.cutoffs != cutoffs || channels != self.channels {
            self.channels = channels;
            self.cutoffs = cutoffs;
            self.gains = gains;
            self.filters.clear();
            if cutoffs[0] > 0.0 {
                self.filters.push(Biquad::new(
                    Band::HighPass(cutoffs[0]),
                    0.0,
                    self.sample_rate,
                ));
            }
            if cutoffs[1] > 0.0 {
                self.filters.push(Biquad::new(
                    Band::LowPass(cutoffs[1]),
                    0.0,
                    self.sample_rate,
                ));
            }
            for (band, db) in [Band::LowShelf, Band::Peaking, Band::HighShelf]
                .into_iter()
                .zip(gains)
            {
                if db != 0.0 {
                    self.filters.push(Biquad::new(band, db, self.sample_rate));
                }
            }
        }
        let pre = db_to_linear(finite_or(config.pre_gain_db, 0.0).clamp(-30.0, 30.0))
            * if config.invert_polarity { -1.0 } else { 1.0 };
        if pre != 1.0 || !self.filters.is_empty() {
            for (index, sample) in samples.iter_mut().enumerate() {
                let mut x = f64::from(sanitize_sample(*sample) * pre);
                for filter in &mut self.filters {
                    x = filter.tick(x, index % channels);
                }
                *sample = sanitize_sample(x as f32);
            }
        }
    }

    pub fn process(
        &mut self,
        samples: &[f32],
        preset: DspPreset,
        noise_gate_db: f32,
        limiter_enabled: bool,
    ) -> Vec<f32> {
        self.last_gain_reduction_db = 0.0;
        let (samples, tail) = samples.split_at(samples.len() / self.channels * self.channels);
        if samples.is_empty() {
            return tail.iter().copied().map(sanitize_sample).collect();
        }
        let filtered;
        let samples = if self.suppressor.is_active() {
            filtered = self.suppressor.process(samples, self.channels as u16);
            filtered.as_slice()
        } else {
            samples
        };
        let params = PresetParams::for_preset(preset);
        let gate_db = if noise_gate_db.is_finite() {
            noise_gate_db.clamp(-120.0, -1.0)
        } else {
            -50.0
        };
        let gate_threshold = db_to_linear(gate_db);
        let gate_release = release_coeff(0.004, self.sample_rate);
        let comp_release = release_coeff(0.08, self.sample_rate);

        let mut out = Vec::with_capacity(samples.len() + tail.len());
        let release = release_coeff(0.05, self.sample_rate);
        for frame in samples.chunks(self.channels) {
            let gain = self.dynamics.gain(frame, release);
            for &sample in frame {
                let x = sanitize_sample(sample) * gain;
                let abs = x.abs();
                if abs > self.gate_env {
                    self.gate_env += (abs - self.gate_env) * 0.5;
                } else {
                    self.gate_env *= gate_release;
                }
                let gate_gain = if params.gate_enabled && self.gate_env < gate_threshold {
                    0.0
                } else {
                    1.0
                };
                let gated = x * gate_gain;

                let gated_abs = gated.abs();
                if gated_abs > self.comp_env {
                    self.comp_env += (gated_abs - self.comp_env) * 0.25;
                } else {
                    self.comp_env *= comp_release;
                }

                let mut y = gated;
                if params.comp_enabled {
                    let env_db = linear_to_db(self.comp_env);
                    if env_db > params.comp_threshold_db {
                        let reduction =
                            (env_db - params.comp_threshold_db) * (1.0 - 1.0 / params.comp_ratio);
                        if gated_abs > 0.0 {
                            self.last_gain_reduction_db =
                                self.last_gain_reduction_db.min(-reduction);
                        }
                        y *= db_to_linear(-reduction + params.makeup_db);
                    } else {
                        y *= db_to_linear(params.makeup_db);
                    }
                }
                if limiter_enabled {
                    y = soft_limit_sample(y);
                }
                out.push(sanitize_sample(y).clamp(-8.0, 8.0));
            }
        }
        out.extend(tail.iter().copied().map(sanitize_sample));
        out
    }
}

pub(crate) fn release_coeff(time_secs: f32, sample_rate: u32) -> f32 {
    let sr = sample_rate.max(1) as f32;
    (-1.0 / (time_secs.max(0.0001) * sr)).exp()
}

/// Approximate BS.1770 K weighting, with equal weights for the mixer's
/// unlabelled channels. Sum channel energy, never downmix before measuring.
#[derive(Debug, Clone)]
struct LoudnessMeter {
    shelf: Biquad,
    high_pass: Biquad,
    // Forty 10 ms energy blocks form a 400 ms moving window.
    energy: [f64; 40],
    cursor: usize,
    filled: usize,
    pending: f64,
    frames: usize,
    block: usize,
    lufs: Option<f32>,
}

impl LoudnessMeter {
    fn new(rate: u32) -> Self {
        // Bilinear transform of the K shelf and RLB high pass.
        let k = |hz: f64| (std::f64::consts::PI * hz / f64::from(rate)).tan();
        let filter = |k: f64, q: f64, high: f64, mid: f64| {
            let d = 1.0 + k / q + k * k;
            Biquad {
                b: [
                    (high + mid * k / q + k * k) / d,
                    2.0 * (k * k - high) / d,
                    (high - mid * k / q + k * k) / d,
                ],
                a: [2.0 * (k * k - 1.0) / d, (1.0 - k / q + k * k) / d],
                state: [[0.0; 2]; 8],
            }
        };
        let gain = 10f64.powf(3.99984 / 20.0);
        let shelf = filter(k(1681.974), 0.707175, gain, gain.sqrt());
        let mut high_pass = filter(k(38.1355), 0.500327, 1.0, 1.0);
        high_pass.b = [1.0, -2.0, 1.0];
        Self {
            shelf,
            high_pass,
            energy: [0.0; 40],
            cursor: 0,
            filled: 0,
            pending: 0.0,
            frames: 0,
            block: (rate / 100) as usize,
            lufs: None,
        }
    }

    fn push(&mut self, frame: &[f32]) {
        for (channel, &sample) in frame.iter().enumerate() {
            let x = self.shelf.tick(f64::from(sanitize_sample(sample)), channel);
            let y = self.high_pass.tick(x, channel);
            self.pending += y * y;
        }
        self.frames += 1;
        if self.frames == self.block {
            self.energy[self.cursor] = self.pending / self.block as f64;
            self.cursor = (self.cursor + 1) % self.energy.len();
            self.filled = (self.filled + 1).min(self.energy.len());
            let power = self.energy.iter().sum::<f64>() / self.filled as f64;
            self.lufs = (power > 1e-12).then(|| (-0.691 + 10.0 * power.log10()) as f32);
            self.pending = 0.0;
            self.frames = 0;
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StreamLoudness {
    input: LoudnessMeter,
    output: LoudnessMeter,
    target: Option<f32>,
    gain: f64,
    smoothing: f64,
}

impl StreamLoudness {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            input: LoudnessMeter::new(rate),
            output: LoudnessMeter::new(rate),
            target: None,
            gain: 1.0,
            smoothing: 1.0 - f64::from(release_coeff(0.15, rate)),
        }
    }

    pub(crate) fn set_target(&mut self, target: Option<f32>) {
        self.target = flat_core::sanitize_loudness_target(target);
    }

    pub(crate) fn lufs(&self) -> Option<f32> {
        self.output.lufs
    }

    pub(crate) fn process(&mut self, samples: &mut [f32], channels: usize) {
        let mut desired = self.desired_gain();
        for frame in samples.chunks_mut(channels) {
            self.input.push(frame);
            if self.input.frames == 0 {
                desired = self.desired_gain();
            }
            // Ramp back to unity on bypass, including mid-stream changes.
            self.gain += (desired - self.gain) * self.smoothing;
            for sample in frame.iter_mut() {
                *sample = soft_limit_sample(*sample * self.gain as f32);
            }
            self.output.push(frame);
        }
    }

    fn desired_gain(&self) -> f64 {
        match (self.target, self.input.lufs) {
            (Some(target), Some(level)) if level >= -70.0 => {
                f64::from(db_to_linear((target - level).clamp(-18.0, 12.0)))
            }
            _ => 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flat_core::AudioSourceConfig;

    #[test]
    fn delay_capacity_is_lazy_bounded_and_reused_across_edits() {
        let mut chain = DspChain::new(u32::MAX);
        let mut config = AudioSourceConfig::default();
        chain.prepare(&mut [0.0; 8], &config, 8);
        assert_eq!(chain.delay.buffer.capacity(), 0);
        config.sync_offset_ms = 1;
        chain.prepare(&mut [0.0; 8], &config, 8);
        let ptr = chain.delay.buffer.as_ptr();
        for ms in 0..=2000 {
            config.sync_offset_ms = ms;
            chain.prepare(&mut [0.0; 8], &config, 8);
            assert_eq!(chain.delay.buffer.len(), 384_000 * 8);
            assert_eq!(chain.delay.buffer.capacity(), 384_000 * 8);
            assert_eq!(chain.delay.buffer.as_ptr(), ptr);
        }
        chain.prepare(&mut [1.0; 2], &config, 2);
        assert_eq!(chain.delay.buffer.len(), 384_000 * 2);
        assert_eq!(chain.delay.cursor, 1);
        assert!(chain.delay.ramp.is_none());
    }

    #[test]
    fn delay_reservation_failure_keeps_ring_empty_and_retryable() {
        let mut delay = DelayLine::default();
        assert!(!delay.reserve(usize::MAX, 2));
        assert!(!delay.reserve(usize::MAX, 1));
        assert_eq!(delay.buffer.capacity(), 0);
        assert!(delay.reserve(16_000, 2));
        assert_eq!(delay.buffer.len(), 32_000);
        assert!(delay.buffer.iter().all(|&x| x == 0.0));
    }

    #[test]
    fn stream_gain_is_bounded_and_does_not_boost_silence() {
        let mut stream = StreamLoudness::new(48_000);
        stream.set_target(Some(-14.0));
        for (level, gain) in [(-75.0, 0.0), (-50.0, 12.0), (10.0, -18.0)] {
            stream.input.lufs = Some(level);
            assert_eq!(stream.desired_gain(), f64::from(db_to_linear(gain)));
        }
    }

    fn run(config: AudioSourceConfig, mut samples: Vec<f32>) -> Vec<f32> {
        let mut chain = DspChain::default();
        chain.prepare(&mut samples, &config, 1);
        chain.process(&samples, DspPreset::Off, -50., false)
    }

    #[test]
    fn pre_gain_and_invert_polarity() {
        let mut cfg = AudioSourceConfig::default();
        let input = vec![0.125, -0.25];
        assert_eq!(run(cfg.clone(), input.clone()), input);
        cfg.invert_polarity = true;
        assert_eq!(run(cfg.clone(), input.clone()), [-0.125, 0.25]);
        cfg.pre_gain_db = 6.;
        assert!((run(cfg, input)[1] - 0.498816).abs() < 1e-5);
    }

    fn tone(hz: f32) -> Vec<f32> {
        (0..4800)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / 48000.).cos())
            .collect()
    }

    #[test]
    fn high_pass_rejects_dc_and_bass() {
        let cfg = AudioSourceConfig {
            high_pass_hz: 200.,
            ..Default::default()
        };
        for hz in [0., 20.] {
            assert!(rms_db(&run(cfg.clone(), tone(hz))[2400..]) < -40.);
        }
        assert!(rms_db(&run(cfg, tone(1000.))) > -4.);
    }

    #[test]
    fn low_pass_rejects_high_frequencies() {
        let cfg = AudioSourceConfig {
            low_pass_hz: 1500.,
            ..Default::default()
        };
        assert!(rms_db(&run(cfg.clone(), tone(12000.))) < -35.);
        assert!(rms_db(&run(cfg, tone(500.))) > -4.);
    }

    #[test]
    fn expander_attenuates_only_below_threshold() {
        let cfg = AudioSourceConfig {
            expander_threshold_db: -20.,
            expander_ratio: 2.,
            ..Default::default()
        };
        let out = run(cfg, vec![0.01, 0.5]);
        assert!((out[0] - 0.001).abs() < 1e-6);
        assert_eq!(out[1], 0.5);
    }

    #[test]
    fn source_strength_updates_live_without_reset_or_double_attenuation() {
        let mut chain = DspChain::default();
        let mut cfg = AudioSourceConfig {
            noise_suppression: 2.,
            ..Default::default()
        };
        chain.prepare(&mut [], &cfg, 2);
        assert_eq!(
            chain.noise_suppression().mode,
            NoiseSuppressionMode::AiRnnoise
        );
        assert_eq!(chain.noise_suppression().strength, 1.);
        let out = chain.process(&[0.005; 9600], DspPreset::Off, -50., false);
        let floor = db_to_linear(-AI_DENOISE_MAX_ATTEN_DB);
        assert!((out[9599] / 0.005 - floor).abs() < 0.001);
        cfg.noise_suppression = 0.5;
        chain.prepare(&mut [], &cfg, 2);
        assert_eq!(chain.noise_suppression().strength, 0.5);
        let out = chain.process(&[0.005; 4800], DspPreset::Off, -50., false);
        assert!(out[0] < 0.001);
        assert!(out[4799] > out[0]);
        for strength in [0., -1., f32::NAN] {
            cfg.noise_suppression = strength;
            chain.prepare(&mut [], &cfg, 2);
            assert!(chain.noise_suppression().is_bypass());
            assert_eq!(
                chain.process(&[0.005; 2], DspPreset::Off, -50., false),
                [0.005; 2]
            );
        }
    }

    #[test]
    fn noise_suppression_learns_background_and_releases_for_voice() {
        let cfg = AudioSourceConfig {
            noise_suppression: 1.,
            ..Default::default()
        };
        let mut input = vec![0.005; 48000];
        input.push(0.3);
        let out = run(cfg, input);
        assert!(out[47999] < out[0] * 0.1);
        assert_eq!(out[48000], 0.3);
    }

    #[test]
    fn invalid_samples_and_extreme_cutoffs_remain_finite() {
        let cfg = AudioSourceConfig {
            high_pass_hz: 500.,
            low_pass_hz: 20000.,
            pre_gain_db: f32::INFINITY,
            expander_ratio: f32::NAN,
            noise_suppression: 1.,
            ..Default::default()
        };
        for rate in [0, 8000, 44100, 192000] {
            let mut chain = DspChain::new(rate);
            let mut input = [f32::NAN, f32::INFINITY, -f32::MAX, 0.1].repeat(2048);
            chain.prepare(&mut input, &cfg, 2);
            assert!(input.iter().all(|x| x.is_finite()));
            assert!(chain
                .process(&input, DspPreset::Talk, f32::NAN, true)
                .iter()
                .all(|x| x.abs() <= 1.));
        }
    }
}
