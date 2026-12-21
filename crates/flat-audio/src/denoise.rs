#![forbid(unsafe_code)]
use crate::sanitize_sample;
use serde::{Deserialize, Serialize};

pub const DENOISE_FRAME_MS: u32 = 10;
pub const DENOISE_MIN_RATE: u32 = 8_000;
pub const DENOISE_MAX_RATE: u32 = 192_000;
pub const DENOISE_MAX_CHANNELS: u16 = 8;
pub const AI_DENOISE_MAX_ATTEN_DB: f32 = 30.0;
pub const STANDARD_DENOISE_MAX_ATTEN_DB: f32 = 18.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NoiseSuppressionMode {
    #[default]
    Off,
    Standard,
    AiRnnoise,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NoiseSuppressionConfig {
    pub mode: NoiseSuppressionMode,
    pub strength: f32,
}

use std::f32::consts::{PI, TAU};

impl Default for NoiseSuppressionConfig {
    fn default() -> Self {
        Self {
            mode: NoiseSuppressionMode::Off,
            strength: 1.,
        }
    }
}
impl NoiseSuppressionConfig {
    pub fn sanitized(self) -> Self {
        Self {
            strength: if self.strength.is_finite() {
                self.strength.clamp(0., 1.)
            } else {
                0.
            },
            ..self
        }
    }
    pub fn is_bypass(&self) -> bool {
        self.mode == NoiseSuppressionMode::Off || self.sanitized().strength == 0.
    }
}

/// RNNoise-inspired spectral suppression. Voice detection uses signal
/// statistics and harmonic structure, with no external model or runtime.
#[derive(Debug, Clone)]
pub struct AiNoiseSuppressor {
    rate: u32,
    config: NoiseSuppressionConfig,
    state: Option<Box<Analysis>>,
    live: bool,
}
impl AiNoiseSuppressor {
    pub fn new(rate: u32) -> Self {
        Self::with_config(rate, Default::default())
    }
    pub fn with_config(rate: u32, config: NoiseSuppressionConfig) -> Self {
        Self {
            rate,
            config: config.sanitized(),
            state: None,
            live: false,
        }
    }
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }
    pub fn config(&self) -> NoiseSuppressionConfig {
        self.config
    }
    pub fn set_config(&mut self, config: NoiseSuppressionConfig) {
        self.configure(config, false);
    }
    pub(crate) fn set_live_config(&mut self, config: NoiseSuppressionConfig) {
        self.configure(config, true);
    }
    fn configure(&mut self, config: NoiseSuppressionConfig, live: bool) {
        let config = config.sanitized();
        if self.live != live
            || self.config.mode != config.mode
            || self.config.is_bypass() != config.is_bypass()
        {
            self.reset()
        }
        self.live = live;
        self.config = config;
    }
    pub fn is_active(&self) -> bool {
        self.frame_size() != 0 && !self.config.is_bypass()
    }
    pub fn frame_size(&self) -> usize {
        if (DENOISE_MIN_RATE..=DENOISE_MAX_RATE).contains(&self.rate) {
            ((self.rate + 50) / 100) as usize
        } else {
            0
        }
    }
    pub fn latency_frames(&self) -> usize {
        if self.is_active() && !self.live {
            2 * self.frame_size()
        } else {
            0
        }
    }
    pub fn speech_probability(&self) -> f32 {
        self.state.as_ref().map_or(0., |s| s.voice)
    }
    pub fn reset(&mut self) {
        self.state = None
    }
    pub fn process(&mut self, samples: &[f32], channels: u16) -> Vec<f32> {
        let mut out: Vec<_> = samples.iter().copied().map(sanitize_sample).collect();
        if !self.is_active() || !(1..=DENOISE_MAX_CHANNELS).contains(&channels) {
            return out;
        }
        let ch = channels as usize;
        let hop = self.frame_size();
        if self.state.as_ref().is_some_and(|s| s.ch != ch) {
            self.reset()
        }
        let state = self
            .state
            .get_or_insert_with(|| Box::new(Analysis::new(hop, ch, self.rate)));
        let len = out.len() / ch * ch;
        if self.live {
            state.process_live(&mut out[..len], self.config);
            return out;
        }
        for x in &mut out[..len] {
            let pos = state.pos;
            state.input[hop * ch + pos] = *x;
            *x = state.output[pos];
            state.pos += 1;
            if state.pos == hop * ch {
                state.step(self.config);
                state.pos = 0
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Complex {
    re: f32,
    im: f32,
}

// Iterative radix-2 transform. Inverse normalization is folded into synthesis.
fn fft(data: &mut [Complex], roots: &[Complex], inverse: bool) {
    let n = data.len();
    for i in 1..n {
        let j = i.reverse_bits() >> (usize::BITS - n.trailing_zeros());
        if j > i {
            data.swap(i, j)
        }
    }
    let mut size = 2;
    while size <= n {
        for block in data.chunks_exact_mut(size) {
            let (left, right) = block.split_at_mut(size / 2);
            for (i, (a, b)) in left.iter_mut().zip(right).enumerate() {
                let w = roots[i * (n / size)];
                let im = if inverse { -w.im } else { w.im };
                let re = b.re * w.re - b.im * im;
                let imag = b.im * w.re + b.re * im;
                *b = Complex {
                    re: a.re - re,
                    im: a.im - imag,
                };
                a.re += re;
                a.im += imag;
            }
        }
        size *= 2;
    }
}

#[derive(Clone, Debug, Default)]
struct Band {
    power: f32,
    peak: f32,
    peak_bin: usize,
    noise: f32,
    smoothed: f32,
    gain: f32,
}
#[derive(Clone, Debug)]
struct Analysis {
    ch: usize,
    pos: usize,
    primed: bool,
    live_gain: f32,
    target_gain: f32,
    previous_peak: f32,
    voice: f32,
    input: Vec<f32>,
    output: Vec<f32>,
    tail: Vec<f32>,
    window: Vec<f32>,
    roots: Vec<Complex>,
    spectra: Vec<Complex>,
    power: Vec<f32>,
    band_index: Vec<usize>,
    bands: Vec<Band>,
    bin_hz: f32,
}
impl Analysis {
    fn new(hop: usize, ch: usize, rate: u32) -> Self {
        let len = 2 * hop;
        let n = len.next_power_of_two();
        let bin_hz = rate as f32 / n as f32;
        // Pool pairs of equivalent rectangular bandwidths for stable estimates.
        let band_index: Vec<_> = (0..=n / 2)
            .map(|k| (10.7 * (1. + 0.00437 * k as f32 * bin_hz).log10()) as usize)
            .collect();
        let bands = vec![Band::default(); band_index[n / 2] + 1];
        let roots = (0..n / 2)
            .map(|i| {
                let (im, re) = (-TAU * i as f32 / n as f32).sin_cos();
                Complex { re, im }
            })
            .collect();
        let window = (0..len)
            .map(|i| (PI * (i as f32 + 0.5) / len as f32).sin())
            .collect();
        Self {
            ch,
            pos: 0,
            primed: false,
            live_gain: 1.,
            target_gain: 1.,
            previous_peak: 0.,
            voice: 0.,
            input: vec![0.; ch * len],
            output: vec![0.; ch * hop],
            tail: vec![0.; ch * hop],
            window,
            roots,
            spectra: vec![Complex::default(); ch * n],
            power: vec![0.; n / 2 + 1],
            band_index,
            bands,
            bin_hz,
        }
    }
    // Live sources cannot wait for overlap-add synthesis. Use the previous
    // spectrum's power-weighted gain across all channels, opening immediately
    // on a new attack. Slew over a hop to avoid clicks at block boundaries.
    fn process_live(&mut self, samples: &mut [f32], config: NoiseSuppressionConfig) {
        let half = self.input.len() / 2;
        for frame in samples.chunks_exact_mut(self.ch) {
            let start = half + self.pos;
            self.input[start..start + self.ch].copy_from_slice(frame);
            let peak = frame.iter().fold(0f32, |p, x| p.max(x.abs()));
            if peak > 4. * self.previous_peak.max(1e-6) {
                self.live_gain = 1.;
                self.target_gain = 1.;
            }
            self.live_gain +=
                (self.target_gain - self.live_gain) / ((half - self.pos) / self.ch) as f32;
            for x in frame {
                *x *= self.live_gain;
            }
            self.pos += self.ch;
            if self.pos == half {
                self.analyze(config);
                let power: f32 = self.bands.iter().map(|b| b.power).sum();
                if power > 1e-18 {
                    self.target_gain =
                        self.bands.iter().map(|b| b.power * b.gain).sum::<f32>() / power;
                }
                self.previous_peak = self.input[half..].iter().fold(0f32, |p, x| p.max(x.abs()));
                self.input.copy_within(half.., 0);
                self.pos = 0;
            }
        }
    }
    fn analyze(&mut self, config: NoiseSuppressionConfig) {
        let n = self.roots.len() * 2;
        self.power.fill(0.);
        for (channel, bins) in self.spectra.chunks_exact_mut(n).enumerate() {
            bins.fill(Complex::default());
            for (i, &w) in self.window.iter().enumerate() {
                bins[i].re = self.input[i * self.ch + channel] * w
            }
            fft(bins, &self.roots, false);
            for (p, z) in self.power.iter_mut().zip(bins) {
                *p += (z.re * z.re + z.im * z.im) / self.ch as f32
            }
        }
        self.gains(config);
    }
    fn step(&mut self, config: NoiseSuppressionConfig) {
        self.analyze(config);
        let n = self.roots.len() * 2;
        let hop = self.window.len() / 2;
        for (channel, bins) in self.spectra.chunks_exact_mut(n).enumerate() {
            for (k, z) in bins.iter_mut().enumerate() {
                let g = self.bands[self.band_index[k.min(n - k)]].gain;
                z.re *= g;
                z.im *= g;
            }
            fft(bins, &self.roots, true);
            // Sine windows at half overlap have complementary squared weights.
            // Discard the first, zero-padded half even if filtering leaked into it.
            for i in 0..hop {
                let j = i * self.ch + channel;
                if self.primed {
                    self.output[j] =
                        sanitize_sample(self.tail[j] + bins[i].re * self.window[i] / n as f32)
                }
                self.tail[j] = bins[i + hop].re * self.window[i + hop] / n as f32;
            }
        }
        self.input.copy_within(hop * self.ch.., 0);
        self.primed = true;
    }
    fn gains(&mut self, config: NoiseSuppressionConfig) {
        let ai = config.mode == NoiseSuppressionMode::AiRnnoise;
        let limit = if ai {
            AI_DENOISE_MAX_ATTEN_DB
        } else {
            STANDARD_DENOISE_MAX_ATTEN_DB
        };
        let floor = crate::db_to_linear(-limit * config.strength);
        for b in &mut self.bands {
            b.power = 0.;
            b.peak = 0.
        }
        let mut total = 0.;
        let mut log_sum = 0.;
        let mut peak = 0f32;
        let mut dominant = 0;
        let mut tonal = 0.;
        let mut noise = 0.;
        const EPS: f32 = 1e-18;
        for (i, (&p, &band)) in self.power.iter().zip(&self.band_index).enumerate() {
            let b = &mut self.bands[band];
            b.power += p;
            if p > b.peak {
                b.peak = p;
                b.peak_bin = i;
            }
            total += p;
            log_sum += (p + EPS).ln();
            if i as f32 * self.bin_hz >= 70. && p > peak {
                peak = p;
                dominant = i;
            }
        }
        for b in &self.bands {
            noise += b.noise;
            tonal += b.peak * b.peak / (b.power + EPS);
        }
        let count = self.power.len() as f32;
        let flatness = (log_sum / count).exp() / (total / count + EPS);
        let concentration = peak / (total + EPS);
        let posterior = total / (noise + EPS);
        // Require narrow peaks as well as low flatness. Pink noise can have
        // substantial DC power, even in the absence of any voiced component.
        let periodic = ((concentration - 0.10) * 6.).clamp(0., 1.);
        let contrast = ((0.23 - flatness) * 7.).clamp(0., 1.);
        let confidence =
            (0.55 + 0.25 * tonal / (total + EPS) + 0.2 * (posterior / 3.).min(1.)).min(1.);
        self.voice = if total > EPS {
            (periodic * contrast * confidence * 1.4).min(1.)
        } else {
            0.
        };
        // Refine the dominant frequency between FFT bins so upper
        // harmonics stay aligned even when the pitch falls between bins.
        let pitch = if dominant > 0 && dominant + 1 < self.power.len() {
            let left = self.power[dominant - 1];
            let right = self.power[dominant + 1];
            dominant as f32
                + (0.5 * (right - left) / (2. * peak - left - right).max(EPS)).clamp(-0.5, 0.5)
        } else {
            dominant as f32
        };
        for b in &mut self.bands {
            // Freeze the noise estimate during voiced hops. Estimate excess
            // power over several hops to avoid tracking individual noise peaks.
            if self.voice < 0.35 {
                if b.noise == 0. {
                    b.noise = b.power
                } else {
                    b.noise += 0.12 * (b.power - b.noise)
                }
                b.smoothed += 0.22 * (b.power - b.smoothed);
            } else {
                b.smoothed = b.noise
            }
            let power = if self.voice > 0.35 {
                b.power
            } else {
                b.smoothed
            };
            let wiener = (1. - 1.25 * b.noise / (power + EPS)).clamp(0., 1.);
            let protection = if ai {
                let bin = b.peak_bin as f32;
                let multiple = (bin / pitch.max(1.)).round();
                let harmonic = multiple >= 1. && (bin - multiple * pitch).abs() <= 1.5;
                let tonality = b.peak / (b.power + EPS);
                if harmonic {
                    self.voice
                } else {
                    self.voice * tonality
                }
            } else {
                self.voice * 0.9
            };
            b.gain = wiener.max(protection).clamp(floor, 1.);
        }
    }
}

#[test]
fn live_strength_change_keeps_audio_but_mode_change_flushes_it() {
    let mut c = NoiseSuppressionConfig {
        mode: NoiseSuppressionMode::AiRnnoise,
        strength: 1.,
    };
    let mut ns = AiNoiseSuppressor::with_config(48000, c);
    let block = [0.2; 960];
    ns.process(&block, 1);
    c.strength = 0.5;
    ns.set_config(c);
    assert!(ns.process(&block, 1).iter().any(|x| *x != 0.));
    c.mode = NoiseSuppressionMode::Standard;
    ns.set_config(c);
    assert_eq!(ns.process(&block, 1), vec![0.; 960]);
}
