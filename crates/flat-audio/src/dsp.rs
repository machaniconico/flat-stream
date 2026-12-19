use flat_core::DspPreset;
use serde::Serialize;

pub const SILENCE_DB: f32 = -120.0;

pub fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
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
}

impl DelayLine {
    fn apply(&mut self, samples: &mut [f32], len: usize) {
        if self.buffer.len() != len {
            self.buffer = vec![0.0; len];
            self.cursor = 0;
        }
        if len == 0 {
            return;
        }
        for sample in samples {
            std::mem::swap(sample, &mut self.buffer[self.cursor]);
            self.cursor = (self.cursor + 1) % len;
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Band {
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
            Band::LowShelf => 120.0,
            Band::Peaking => 1000.0,
            Band::HighShelf => 6000.0,
        };
        let rate = f64::from(rate);
        let (sin, cos) = (std::f64::consts::TAU * (hz / rate).min(0.45)).sin_cos();
        let gain = 10f64.powf(f64::from(db) / 40.0);
        let p = gain + 1.0;
        let m = gain - 1.0;
        let beta = (2.0 * gain).sqrt() * sin;
        let alpha = sin / 2.0;
        let [b0, b1, b2, a0, a1, a2] = match band {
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
        let z = &mut self.state[channel];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

#[derive(Debug, Clone)]
pub struct DspChain {
    delay: DelayLine,
    gains: [f32; 3],
    filters: Vec<Biquad>,
    sample_rate: u32,
    gate_env: f32,
    comp_env: f32,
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
            delay: DelayLine::default(),
            gains: [0.0; 3],
            filters: Vec::new(),
            gate_env: 0.0,
            comp_env: 0.0,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn reset(&mut self) {
        self.delay = DelayLine::default();
        self.filters.clear();
        self.gains = [0.0; 3];
        self.gate_env = 0.0;
        self.comp_env = 0.0;
    }

    pub(crate) fn prepare(
        &mut self,
        samples: &mut [f32],
        config: &flat_core::AudioSourceConfig,
        channels: u16,
    ) {
        let channels = usize::from(channels.clamp(1, 8));
        let ms = config.sync_offset_ms.clamp(0, 2000) as usize;
        let frames = (ms * self.sample_rate.min(192_000) as usize + 500) / 1000;
        self.delay.apply(samples, frames * channels);
        let gains = [config.eq_low_db, config.eq_mid_db, config.eq_high_db].map(|db| {
            if db.is_finite() && db.abs() > 0.05 {
                db.clamp(-12.0, 12.0)
            } else {
                0.0
            }
        });
        if gains != self.gains {
            self.gains = gains;
            self.filters.clear();
            for (band, db) in [Band::LowShelf, Band::Peaking, Band::HighShelf].into_iter().zip(gains) {
                if db != 0.0 {
                    self.filters.push(Biquad::new(band, db, self.sample_rate));
                }
            }
        }
        if !self.filters.is_empty() {
            for (index, sample) in samples.iter_mut().enumerate() {
                let mut x = f64::from(sanitize_sample(*sample));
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
        let params = PresetParams::for_preset(preset);
        let gate_db = if noise_gate_db.is_finite() {
            noise_gate_db.clamp(-120.0, -1.0)
        } else {
            -50.0
        };
        let gate_threshold = db_to_linear(gate_db);
        let gate_release = release_coeff(0.004, self.sample_rate);
        let comp_release = release_coeff(0.08, self.sample_rate);

        let mut out = Vec::with_capacity(samples.len());
        for sample in samples {
            let x = if sample.is_finite() {
                sample.clamp(-8.0, 8.0)
            } else {
                0.0
            };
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
        out
    }
}

fn release_coeff(time_secs: f32, sample_rate: u32) -> f32 {
    let sr = sample_rate.max(1) as f32;
    (-1.0 / (time_secs.max(0.0001) * sr)).exp()
}
