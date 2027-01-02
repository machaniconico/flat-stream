use crate::AudioError;
use std::collections::VecDeque;

pub struct BrowserBusInput<'a> {
    pub routing: flat_core::BrowserAudioRouting,
    pub samples: &'a [f32],
}
pub fn sample(x: f32) -> f32 {
    if x.is_normal() {
        x.clamp(-1., 1.)
    } else {
        0.
    }
}

pub struct BrowserAudioConverter {
    rate: u64,
    channels: usize,
    queue: VecDeque<[f32; 2]>,
    // Input position relative to the queue head, in units of 1/rate.
    phase: u64,
}
impl BrowserAudioConverter {
    pub fn new(rate: u32, channels: u16) -> Result<Self, AudioError> {
        if rate == 0 || !(1..=8).contains(&channels) {
            return Err(AudioError::InvalidSource("browser format".into()));
        }
        Ok(Self {
            rate: rate.into(),
            channels: channels.into(),
            queue: VecDeque::new(),
            phase: 0,
        })
    }
    pub fn reset(&mut self) {
        self.queue.clear();
        self.phase = 0;
    }
    pub fn push(&mut self, stereo: &[f32]) {
        if !stereo.len().is_multiple_of(2) {
            return;
        }
        for pair in stereo.chunks_exact(2) {
            if self.queue.len() == 3840 {
                self.queue.pop_front();
                self.phase = 0;
            }
            self.queue.push_back([sample(pair[0]), sample(pair[1])]);
        }
    }
    pub fn available(&self) -> bool {
        self.phase < self.queue.len() as u64 * self.rate
            && (self.phase.is_multiple_of(self.rate)
                || self.phase / self.rate + 1 < self.queue.len() as u64)
    }
    pub fn pull(&mut self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.; frames * self.channels];
        for frame in out.chunks_exact_mut(self.channels) {
            if !self.available() {
                self.reset();
                break;
            }
            let i = (self.phase / self.rate) as usize;
            let mut pair = self.queue[i];
            let frac = (self.phase % self.rate) as f32 / self.rate as f32;
            if frac != 0. {
                for (v, next) in pair.iter_mut().zip(self.queue[i + 1]) {
                    *v += (next - *v) * frac;
                }
            }
            if self.channels == 1 {
                frame[0] = (pair[0] + pair[1]) * 0.5;
            } else {
                frame[..2].copy_from_slice(&pair);
            }
            self.phase += 48000;
            let consumed = ((self.phase / self.rate) as usize).min(self.queue.len());
            self.queue.drain(..consumed);
            self.phase -= consumed as u64 * self.rate;
        }
        out
    }
}
