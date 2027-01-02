#![forbid(unsafe_code)]
use crate::dsp::{
    db_to_linear, linear_to_db, release_coeff, soft_limit_sample, DspChain, Meter, MeterReading,
    StreamLoudness, SILENCE_DB,
};
use flat_core::{AudioSourceConfig, AudioSourceKind, BusRouting, DspPreset};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("Audio plugin slot not found")]
    SlotMissing,
    #[error("Audio plugin host restart unavailable")]
    RestartUnavailable,
    #[error("audio source not found: {0}")]
    SourceNotFound(String),
    #[error("duplicate audio source id: {0}")]
    DuplicateSource(String),
    #[error("invalid audio source: {0}")]
    InvalidSource(String),
    #[error("audio capture failed: {0}")]
    CaptureRead(String),
    #[error("ffmpeg binary not found: {0}")]
    FfmpegNotFound(String),
    #[error("failed to spawn ffmpeg `{bin}`: {source}")]
    FfmpegSpawn {
        bin: String,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid audio capture configuration: {0}")]
    InvalidConfig(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioBus {
    Monitor,
    Stream,
    Record,
}

impl AudioBus {
    pub const ALL: [AudioBus; 3] = [AudioBus::Monitor, AudioBus::Stream, AudioBus::Record];

    pub fn index(self) -> usize {
        match self {
            AudioBus::Monitor => 0,
            AudioBus::Stream => 1,
            AudioBus::Record => 2,
        }
    }

    pub fn enabled_in(self, routing: BusRouting) -> bool {
        match self {
            AudioBus::Monitor => routing.monitor,
            AudioBus::Stream => routing.stream,
            AudioBus::Record => routing.record,
        }
    }

    pub fn set_enabled(self, routing: &mut BusRouting, enabled: bool) {
        match self {
            AudioBus::Monitor => routing.monitor = enabled,
            AudioBus::Stream => routing.stream = enabled,
            AudioBus::Record => routing.record = enabled,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BusOutputs {
    pub monitor: Vec<f32>,
    pub stream: Vec<f32>,
    pub record: Vec<f32>,
}

impl BusOutputs {
    pub fn bus(&self, bus: AudioBus) -> &[f32] {
        match bus {
            AudioBus::Monitor => &self.monitor,
            AudioBus::Stream => &self.stream,
            AudioBus::Record => &self.record,
        }
    }

    pub fn bus_mut(&mut self, bus: AudioBus) -> &mut Vec<f32> {
        match bus {
            AudioBus::Monitor => &mut self.monitor,
            AudioBus::Stream => &mut self.stream,
            AudioBus::Record => &mut self.record,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MixerSource {
    pub config: AudioSourceConfig,
    pub bus_mutes: [bool; 3],
    pub dsp: DspChain,
    duck_db: f64,
    pub meter: Meter,
}

impl MixerSource {
    fn new(config: AudioSourceConfig, sample_rate: u32) -> Self {
        Self {
            config,
            bus_mutes: [false; 3],
            dsp: DspChain::new(sample_rate),
            duck_db: 0.0,
            meter: Meter::new(),
        }
    }

    pub fn reset_processing(&mut self) {
        self.dsp.reset();
        self.meter.reset();
    }

    fn is_active_on(&self, bus: AudioBus) -> bool {
        !self.config.muted
            && !self.bus_mutes[bus.index()]
            && bus.enabled_in(self.config.buses)
            && (bus != AudioBus::Record || self.config.record_tracks != 0)
    }
}

#[derive(Debug, Clone)]
pub struct AudioMixer {
    host: crate::vst_host::Host,
    sample_rate: u32,
    channels: u16,
    sources: Vec<MixerSource>,
    loudness: StreamLoudness,
    bus_meters: [Meter; 3],
}

impl AudioMixer {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        let sample_rate = if sample_rate == 0 {
            48_000
        } else {
            sample_rate.clamp(8_000, 192_000)
        };
        let channels = if channels == 0 { 2 } else { channels.min(8) };
        Self {
            host: crate::vst_host::Host::new(Default::default(), sample_rate, channels),
            sample_rate,
            channels,
            sources: Vec::new(),
            loudness: StreamLoudness::new(sample_rate),
            bus_meters: [Meter::new(); 3],
        }
    }

    pub fn with_plugin_host(
        sample_rate: u32, channels: u16, options: crate::AudioPluginHostOptions,
    ) -> Result<Self, AudioError> {
        options.validate()?;
        let mut mixer = Self::new(sample_rate, channels);
        mixer.host = crate::vst_host::Host::new(options, mixer.sample_rate, mixer.channels);
        Ok(mixer)
    }

    pub fn host_probe(&self) -> std::sync::Arc<crate::vst_host::HostProbe> {
        self.host.probe.clone()
    }

    pub fn shutdown_plugins(&mut self) -> std::sync::Arc<crate::vst_host::HostProbe> {
        self.host.shutdown();
        self.host_probe()
    }

    pub fn audio_plugin_status(&self) -> crate::AudioPluginHostStatus {
        self.host.status()
    }

    pub fn restart_audio_plugin_host(&self, source_id: &str, slot_id: &str)
        -> Result<crate::AudioPluginHostStatus, AudioError> {
        self.host.restart(source_id, slot_id)
    }

    pub fn audio_plugin_controls(&self, source_id: &str, slot_id: &str)
        -> Result<crate::AudioPluginControls, crate::AudioPluginControlError> {
        self.host.controls(source_id, slot_id)
    }

    pub fn audio_plugin_controls_are_current(&self, controls: &crate::AudioPluginControls) -> bool {
        self.host.current(controls)
    }

    pub fn commit_audio_plugin_param(&mut self, edit: crate::AudioPluginParamEdit)
        -> Result<crate::AudioPluginParamSnapshot, crate::AudioPluginControlError> {
        self.host.commit(&mut self.sources, edit)
    }

    pub fn reconcile_plugins(&mut self) {
        self.host.reconcile(&self.sources);
    }

    pub fn adopt_plugin_host(&mut self, previous: &mut Self, preserve: bool) {
        if preserve && self.sample_rate == previous.sample_rate && self.channels == previous.channels {
            std::mem::swap(&mut self.host, &mut previous.host);
        } else {
            self.host.probe = previous.host_probe();
        }
        self.reconcile_plugins();
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn add_source(&mut self, config: AudioSourceConfig) -> Result<(), AudioError> {
        self.stage_source(config)?;
        self.reconcile_plugins();
        Ok(())
    }

    /// Stage a configuration transaction before adopting the existing host.
    pub fn stage_source(&mut self, mut config: AudioSourceConfig) -> Result<(), AudioError> {
        if config.id.trim().is_empty() {
            return Err(AudioError::InvalidSource(
                "audio source id must not be empty".to_string(),
            ));
        }
        if self.sources.iter().any(|s| s.config.id == config.id) {
            return Err(AudioError::DuplicateSource(config.id));
        }
        config.sanitize();
        self.sources
            .push(MixerSource::new(config, self.sample_rate));
        Ok(())
    }

    pub fn remove_source(&mut self, id: &str) -> bool {
        let before = self.sources.len();
        self.sources.retain(|s| s.config.id != id);
        self.reconcile_plugins();
        self.sources.len() != before
    }

    pub fn source(&self, id: &str) -> Option<&MixerSource> {
        self.sources.iter().find(|s| s.config.id == id)
    }

    pub fn source_mut(&mut self, id: &str) -> Option<&mut MixerSource> {
        self.sources.iter_mut().find(|s| s.config.id == id)
    }

    pub fn source_ids(&self) -> Vec<String> {
        self.sources.iter().map(|s| s.config.id.clone()).collect()
    }

    fn find_source_mut(&mut self, id: &str) -> Result<&mut MixerSource, AudioError> {
        self.sources
            .iter_mut()
            .find(|s| s.config.id == id)
            .ok_or_else(|| AudioError::SourceNotFound(id.to_string()))
    }

    pub fn set_gain_db(&mut self, id: &str, gain_db: f32) -> Result<(), AudioError> {
        let source = self.find_source_mut(id)?;
        source.config.gain_db = if gain_db.is_finite() {
            gain_db.clamp(-96.0, 24.0)
        } else {
            0.0
        };
        Ok(())
    }

    pub fn set_muted(&mut self, id: &str, muted: bool) -> Result<(), AudioError> {
        let source = self.find_source_mut(id)?;
        source.config.muted = muted;
        if muted {
            source.reset_processing();
        }
        Ok(())
    }

    pub fn set_routing(&mut self, id: &str, routing: BusRouting) -> Result<(), AudioError> {
        self.find_source_mut(id)?.config.buses = routing;
        Ok(())
    }

    pub fn set_bus_enabled(
        &mut self,
        id: &str,
        bus: AudioBus,
        enabled: bool,
    ) -> Result<(), AudioError> {
        let source = self.find_source_mut(id)?;
        bus.set_enabled(&mut source.config.buses, enabled);
        Ok(())
    }

    pub fn set_bus_mute(&mut self, id: &str, bus: AudioBus, muted: bool) -> Result<(), AudioError> {
        let source = self.find_source_mut(id)?;
        source.bus_mutes[bus.index()] = muted;
        Ok(())
    }

    pub fn set_dsp_preset(&mut self, id: &str, preset: DspPreset) -> Result<(), AudioError> {
        self.find_source_mut(id)?.config.dsp_preset = preset;
        Ok(())
    }

    pub fn set_noise_gate_db(&mut self, id: &str, db: f32) -> Result<(), AudioError> {
        let source = self.find_source_mut(id)?;
        source.config.noise_gate_db = if db.is_finite() {
            db.clamp(-120.0, -1.0)
        } else {
            -50.0
        };
        Ok(())
    }

    pub fn set_limiter_enabled(&mut self, id: &str, enabled: bool) -> Result<(), AudioError> {
        self.find_source_mut(id)?.config.limiter_enabled = enabled;
        Ok(())
    }

    fn process_source_internal(
        &mut self,
        id: &str,
        input: &[f32],
        budget: &mut Option<std::time::Instant>,
    ) -> Result<(usize, Vec<f32>), AudioError> {
        let sample_rate = self.sample_rate;
        let (index, source) = self
            .sources
            .iter_mut()
            .enumerate()
            .find(|(_, s)| s.config.id == id)
            .ok_or_else(|| AudioError::SourceNotFound(id.to_string()))?;
        if source.dsp.sample_rate() != sample_rate {
            let suppression = source.dsp.noise_suppression();
            source.dsp = DspChain::new(sample_rate);
            source.dsp.set_noise_suppression(suppression);
        }
        // Never queue muted microphone samples for playback after unmuting.
        if source.config.muted {
            source.reset_processing();
            return Ok((index, vec![0.0; input.len()]));
        }
        let gain = db_to_linear(source.config.gain_db);
        let mut gained: Vec<f32> = input
            .iter()
            .map(|s| {
                if s.is_finite() {
                    (*s * gain).clamp(-8.0, 8.0)
                } else {
                    0.0
                }
            })
            .collect();
        source
            .dsp
            .prepare(&mut gained, &source.config, self.channels);
        let mut processed = source.dsp.process(
            &gained,
            source.config.dsp_preset,
            source.config.noise_gate_db,
            source.config.limiter_enabled,
        );
        if self.channels == 2 && (source.config.mono_downmix || source.config.balance != 0.0) {
            let pan = source.config.balance.clamp(-1.0, 1.0);
            for pair in processed.chunks_exact_mut(2) {
                if source.config.mono_downmix {
                    let mono = (pair[0] + pair[1]) * 0.5;
                    pair.fill(mono);
                }
                pair[0] *= 1.0 - pan.max(0.0);
                pair[1] *= 1.0 + pan.min(0.0);
            }
        }
        if !source.config.plugin_chain.is_empty() {
            self.host.process(id, &mut processed, budget);
        }
        source.meter.update(&processed);
        Ok((index, processed))
    }

    /// Processes one source through gain, DSP and mute. Bus routing is applied by `mix`.
    pub fn process_source(&mut self, id: &str, input: &[f32]) -> Result<Vec<f32>, AudioError> {
        self.process_source_internal(id, input, &mut None)
            .map(|(_, samples)| samples)
    }

    pub fn set_loudness_target(&mut self, target: Option<f32>) {
        self.loudness.set_target(target);
    }

    /// Post-limiter momentary Stream loudness, absent during silence or startup.
    pub fn stream_lufs(&self) -> Option<f32> {
        self.loudness.lufs()
    }

    fn finish_bus(&mut self, bus: AudioBus, samples: &mut [f32], browser: bool) {
        if bus == AudioBus::Stream {
            self.loudness.process(samples, self.channels as usize);
        } else {
            finalize_bus(samples);
        }
        if browser {
            // Canonicalize saturated peaks within half a 16-bit PCM step of full scale.
            for x in samples.iter_mut() {
                if x.abs() >= 1.0 - 1.0 / 65536.0 { *x = x.signum(); }
            }
        }
        self.bus_meters[bus.index()].update(samples);
    }

    // Measure after source DSP and mute, before routing. Preserve input order
    // when summing, even if the sidechain microphone arrives last.
    fn process_inputs(
        &mut self,
        inputs: &[(&str, &[f32])],
        len: usize,
    ) -> Result<Vec<(usize, Vec<f32>)>, AudioError> {
        let channels = self.channels as usize;
        let mut blocks = Vec::with_capacity(inputs.len());
        let ducking = self
            .sources
            .iter()
            .any(|s| s.config.ducking_enabled || s.duck_db != 0.0);
        let mut peaks = if ducking {
            vec![0.0_f32; len.div_ceil(channels)]
        } else {
            Vec::new()
        };
        let mut budget = None;
        for &(id, samples) in inputs {
            let (index, processed) = self.process_source_internal(id, samples, &mut budget)?;
            let config = &self.sources[index].config;
            if ducking && !config.muted && config.kind == AudioSourceKind::Microphone {
                for (peak, frame) in peaks.iter_mut().zip(processed.chunks(channels)) {
                    for sample in frame {
                        *peak = peak.max(sample.abs());
                    }
                }
            }
            blocks.push((index, processed));
        }
        if !ducking {
            return Ok(blocks);
        }
        for peak in &mut peaks {
            *peak = linear_to_db(*peak);
        }
        let attack = 1.0 - f64::from(release_coeff(0.015, self.sample_rate));
        let release = 1.0 - f64::from(release_coeff(0.250, self.sample_rate));
        for (index, samples) in &mut blocks {
            let source = &mut self.sources[*index];
            let cfg = &source.config;
            if cfg.kind == AudioSourceKind::Microphone
                || (!cfg.ducking_enabled && source.duck_db == 0.0)
            {
                continue;
            }
            for (&peak, frame) in peaks.iter().zip(samples.chunks_mut(channels)) {
                // Reach full attenuation 12 dB above threshold. Smooth the
                // control signal in dB and link all channels of the frame.
                let depth = ((peak - cfg.ducking_threshold_db) / 12.0).clamp(0.0, 1.0);
                let target = if cfg.ducking_enabled {
                    f64::from(depth * cfg.ducking_amount_db)
                } else {
                    0.0
                };
                let coeff = if target < source.duck_db {
                    attack
                } else {
                    release
                };
                source.duck_db += coeff * (target - source.duck_db);
                if source.duck_db.abs() < 0.00001 {
                    source.duck_db = 0.0;
                }
                let gain = db_to_linear(source.duck_db as f32);
                for sample in frame {
                    *sample *= gain;
                }
            }
        }
        Ok(blocks)
    }

    pub fn mix_bus(
        &mut self,
        bus: AudioBus,
        inputs: &[(&str, &[f32])],
    ) -> Result<Vec<f32>, AudioError> {
        let max_len = inputs.iter().map(|(_, samples)| samples.len()).max().unwrap_or(0);
        let mut out = vec![0.0f32; max_len];
        for (index, processed) in self.process_inputs(inputs, max_len)? {
            if !self.sources[index].is_active_on(bus) {
                continue;
            }
            for (dst, src) in out.iter_mut().zip(processed.iter()) {
                *dst += *src;
            }
        }
        self.finish_bus(bus, &mut out, false);
        Ok(out)
    }

    pub fn active_record_tracks(mask: u8) -> Vec<u8> {
        (1..=6)
            .filter(|track| mask & (1 << (track - 1)) != 0)
            .collect()
    }

    /// PCM blocks in ascending track order, using the mixer's channel count.
    pub fn mix_record_tracks(
        &mut self,
        inputs: &[(&str, &[f32])],
        track_mask: u8,
    ) -> Result<Vec<Vec<f32>>, AudioError> {
        self.mix_with_record_tracks(inputs, track_mask)
            .map(|(_, tracks)| tracks)
    }

    pub fn mix(&mut self, inputs: &[(&str, &[f32])]) -> Result<BusOutputs, AudioError> {
        self.mix_with_record_tracks(inputs, 0)
            .map(|(buses, _)| buses)
    }

    /// Fan out after DSP so delays and meters advance only once per block.
    pub fn mix_with_record_tracks(
        &mut self,
        inputs: &[(&str, &[f32])],
        track_mask: u8,
    ) -> Result<(BusOutputs, Vec<Vec<f32>>), AudioError> {
        self.mix_with_soundboard(inputs, track_mask, &mut crate::SoundboardPlayer::default(), 0)
    }

    pub fn mix_with_soundboard(
        &mut self,
        inputs: &[(&str, &[f32])],
        track_mask: u8,
        player: &mut crate::SoundboardPlayer,
        frames: usize,
    ) -> Result<(BusOutputs, Vec<Vec<f32>>), AudioError> {
        self.mix_with_browser_audio(inputs, track_mask, player, frames, &[])
    }

    pub fn mix_with_browser_audio(
        &mut self,
        inputs: &[(&str, &[f32])],
        track_mask: u8,
        player: &mut crate::SoundboardPlayer,
        frames: usize,
        browser: &[crate::BrowserBusInput<'_>],
    ) -> Result<(BusOutputs, Vec<Vec<f32>>), AudioError> {
        let max_len = inputs.iter().map(|(_, samples)| samples.len()).max().unwrap_or(0);
        let max_len = max_len.max(frames * self.channels as usize);
        let selected = Self::active_record_tracks(track_mask);
        let mut tracks = vec![vec![0.0; max_len]; selected.len()];
        let mut outputs = BusOutputs {
            monitor: vec![0.0; max_len],
            stream: vec![0.0; max_len],
            record: vec![0.0; max_len],
        };
        let inputs = if self.sources.is_empty() { &[] } else { inputs };
        for (index, processed) in self.process_inputs(inputs, max_len)? {
            let source = &self.sources[index];
            let add = |target: &mut [f32]| {
                for (dst, src) in target.iter_mut().zip(&processed) {
                    *dst += *src;
                }
            };
            for bus in AudioBus::ALL {
                if !source.is_active_on(bus) {
                    continue;
                }
                if bus == AudioBus::Record && !selected.is_empty() {
                    let assigned = source.config.record_tracks & track_mask;
                    if assigned == 0 {
                        continue;
                    }
                    for (number, target) in selected.iter().zip(&mut tracks) {
                        if assigned & (1 << (number - 1)) != 0 {
                            add(target);
                        }
                    }
                }
                // The highlight mix contains each selected source only once.
                add(outputs.bus_mut(bus));
            }
        }
        player.sum_into(&mut outputs, &mut tracks, frames);
        let mut contributed = [false; 3];
        for input in browser {
            use flat_core::BrowserAudioRouting::*;
            if input.samples.len() > max_len || !input.samples.len().is_multiple_of(self.channels as usize) {
                continue;
            }
            let add = |bus: &mut [f32]| {
                for (dst, &src) in bus.iter_mut().zip(input.samples) {
                    *dst += crate::browser::sample(src);
                }
            };
            let bus = match input.routing {
                Disabled => continue,
                Monitor => AudioBus::Monitor,
                Stream => AudioBus::Stream,
                Record => {
                    if let Some(track) = tracks.first_mut() {
                        add(track);
                    }
                    AudioBus::Record
                }
            };
            add(outputs.bus_mut(bus));
            contributed[bus.index()] |= !input.samples.is_empty();
        }
        for bus in AudioBus::ALL {
            let samples = outputs.bus_mut(bus);
            self.finish_bus(bus, samples, contributed[bus.index()]);
        }
        Ok((outputs, tracks))
    }

    /// Convenience wrapper around `mix` using owned sample buffers keyed by source id.
    pub fn mix_named(
        &mut self,
        inputs: &HashMap<String, Vec<f32>>,
    ) -> Result<BusOutputs, AudioError> {
        let entries: Vec<(&str, &[f32])> = inputs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .collect();
        self.mix(&entries)
    }

    pub fn source_meter(&self, id: &str) -> Option<MeterReading> {
        self.source(id).map(|s| s.meter.reading)
    }

    pub fn bus_meter(&self, bus: AudioBus) -> MeterReading {
        self.bus_meters[bus.index()].reading
    }

    pub fn reset_meters(&mut self) {
        for source in &mut self.sources {
            source.meter.reset();
        }
        for meter in &mut self.bus_meters {
            meter.reset();
        }
    }
}

pub(crate) fn finalize_bus(samples: &mut [f32]) {
    for sample in samples.iter_mut() {
        let sanitized = if sample.is_finite() {
            *sample
        } else {
            0.0
        };
        let limited = soft_limit_sample(sanitized).clamp(-1.0, 1.0);
        *sample = limited;
    }
}

pub fn silence_meter() -> MeterReading {
    MeterReading {
        rms_db: SILENCE_DB,
        peak_db: SILENCE_DB,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(id: &str, dsp: DspPreset) -> AudioSourceConfig {
        AudioSourceConfig {
            id: id.to_string(),
            name: id.to_string(),
            dsp_preset: dsp,
            limiter_enabled: true,
            noise_gate_db: -60.0,
            ..AudioSourceConfig::default()
        }
    }

    fn ducking_mixer() -> AudioMixer {
        let mut mixer = AudioMixer::new(8000, 1);
        let mut game = config("game", DspPreset::Off);
        game.kind = AudioSourceKind::Application;
        game.ducking_enabled = true;
        mixer.add_source(game).unwrap();
        let mut mic = config("mic", DspPreset::Off);
        mic.kind = AudioSourceKind::Microphone;
        mic.buses.stream = false;
        mixer.add_source(mic).unwrap();
        mixer
    }

    #[test]
    fn ducking_attacks_and_recovers_across_blocks() {
        let mut mixer = ducking_mixer();
        let game = [0.4; 1600];
        let out = mixer
            .mix(&[("game", &game), ("mic", &[0.3; 1600])])
            .unwrap();
        assert!(out.stream[0] > 0.39);
        assert!((linear_to_db(out.stream[1599] / 0.4) + 12.0).abs() < 0.1);
        assert!((out.monitor[1599] - out.stream[1599] - 0.3).abs() < 0.001);
        let out = mixer
            .mix_bus(
                AudioBus::Stream,
                &[("mic", &[0.0; 16000]), ("game", &[0.4; 16000])],
            )
            .unwrap();
        assert!(out[0] < 0.11);
        assert!((out[15999] - 0.4).abs() < 0.001);
    }

    #[test]
    fn strongest_processed_mic_drives_partial_ducking() {
        let mut mixer = ducking_mixer();
        let mut second = mixer.source("mic").unwrap().config.clone();
        second.id = "second".into();
        second.gain_db = -10.0;
        mixer.add_source(second).unwrap();
        mixer
            .source_mut("game")
            .unwrap()
            .config
            .ducking_threshold_db = -26.0;
        let out = mixer
            .mix(&[
                ("second", &[db_to_linear(-10.0); 1600]),
                ("game", &[0.4; 1600]),
                ("mic", &[0.001; 1600]),
            ])
            .unwrap();
        // -20 dB after gain is 6 dB over threshold, half the configured depth.
        assert!((linear_to_db(out.stream[1599] / 0.4) + 6.0).abs() < 0.1);
    }

    #[test]
    fn muted_or_missing_mic_does_not_duck() {
        let mut mixer = ducking_mixer();
        mixer.set_muted("mic", true).unwrap();
        let game = [0.4; 800];
        assert_eq!(
            mixer
                .mix(&[("mic", &[0.8; 800]), ("game", &game)])
                .unwrap()
                .stream,
            game
        );
        mixer.remove_source("mic");
        assert_eq!(mixer.mix(&[("game", &game)]).unwrap().stream, game);
    }

    #[test]
    fn stream_loudness_converges_and_bypasses_smoothly() {
        for amplitude in [0.06, 0.85] {
            let mut mixer = AudioMixer::new(48000, 2);
            mixer.add_source(config("tone", DspPreset::Off)).unwrap();
            mixer.set_loudness_target(Some(-14.0));
            let tone: Vec<_> = (0..480)
                .flat_map(|i| [amplitude * (std::f32::consts::TAU * i as f32 / 48.0).sin(); 2])
                .collect();
            for _ in 0..160 {
                let out = mixer.mix(&[("tone", &tone)]).unwrap();
                assert_eq!(out.record, tone);
                assert_eq!(out.monitor, tone);
                assert!(out.stream.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            }
            let level = mixer.stream_lufs().unwrap();
            assert!((level + 14.0).abs() < 0.2, "{level}");
            let out = mixer
                .mix_bus(
                    AudioBus::Stream,
                    &[("tone", &[f32::NAN, f32::INFINITY, 8.0, -8.0])],
                )
                .unwrap();
            assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            mixer.set_loudness_target(None);
            let out = mixer
                .mix_bus(AudioBus::Stream, &[("tone", &[0.1; 96000])])
                .unwrap();
            assert!((out[0] - 0.1).abs() > 0.02);
            assert!((out[95999] - 0.1).abs() < 0.001);
        }
    }

    #[test]
    fn delay_spans_blocks_and_fades_to_zero_offset() {
        let mut mixer = AudioMixer::new(8000, 2);
        let mut mic = config("mic", DspPreset::Off);
        mic.sync_offset_ms = 1;
        mixer.add_source(mic).unwrap();
        assert_eq!(mixer.process_source("mic", &[0.5; 10]).unwrap(), [0.0; 10]);
        let next = mixer.process_source("mic", &[0.0; 10]).unwrap();
        assert_eq!(next, [0., 0., 0., 0., 0., 0., 0.5, 0.5, 0.5, 0.5]);
        mixer.source_mut("mic").unwrap().config.sync_offset_ms = 0;
        let fade = mixer.process_source("mic", &[0.25; 160]).unwrap();
        assert_eq!(fade[..2], [0.5 * (1.0 - 1.0 / 80.0) + 0.25 / 80.0; 2]);
        assert_eq!(fade[158..], [0.25; 2]);
        assert_eq!(mixer.process_source("mic", &[0.25; 2]).unwrap(), [0.25; 2]);
    }

    #[test]
    fn mute_discards_buffered_and_muted_audio() {
        let mut mixer = AudioMixer::new(8000, 1);
        let mut mic = config("mic", DspPreset::Off);
        mic.sync_offset_ms = 1;
        mixer.add_source(mic).unwrap();
        mixer.process_source("mic", &[0.5; 8]).unwrap();
        mixer.set_muted("mic", true).unwrap();
        mixer.process_source("mic", &[0.5; 4]).unwrap();
        mixer.set_muted("mic", false).unwrap();
        assert_eq!(mixer.process_source("mic", &[0.0; 8]).unwrap(), [0.0; 8]);
    }

    #[test]
    fn stereo_downmix_and_balance() {
        let mut mixer = AudioMixer::new(48000, 2);
        mixer.add_source(config("mic", DspPreset::Off)).unwrap();
        for (mono, pan, expected) in [
            (false, -1., [0.5, 0.]), (false, 1., [0., 0.25]),
            (true, 0., [0.375; 2]), (true, 1., [0., 0.375]),
        ] {
            let source = mixer.source_mut("mic").unwrap();
            source.config.mono_downmix = mono;
            source.config.balance = pan;
            assert_eq!(mixer.mix(&[("mic", &[0.5, 0.25])]).unwrap().stream, expected);
        }
    }

    #[test]
    fn eq_response_is_channel_independent_and_finite() {
        for (hz, gains) in [
            (30., [6., 0., 0.]),
            (1000., [0., 6., 0.]),
            (16000., [0., 0., 6.]),
        ] {
            let mut mixer = AudioMixer::new(48000, 2);
            let mut mic = config("mic", DspPreset::Off);
            [mic.eq_low_db, mic.eq_mid_db, mic.eq_high_db] = gains;
            mixer.add_source(mic).unwrap();
            let input: Vec<_> = (0..9600).flat_map(|i| [
                0.1 * (std::f32::consts::TAU * hz * i as f32 / 48000.).sin(), 0.
            ]).collect();
            mixer.process_source("mic", &[f32::NAN, f32::INFINITY]).unwrap();
            let out = mixer.process_source("mic", &input).unwrap();
            assert!(out.iter().all(|x| x.is_finite()));
            assert!(out.iter().skip(1).step_by(2).all(|x| *x == 0.));
            let boost = crate::dsp::rms_db(&out[9600..]) - crate::dsp::rms_db(&input[9600..]);
            assert!((boost - 6.).abs() < 0.3, "{hz}: {boost}");
        }
    }

    #[test]
    fn three_bus_independent_routing_and_mute() {
        let mut mixer = AudioMixer::new(48_000, 2);
        let mut source = config("mic", DspPreset::Off);
        source.gain_db = 0.0;
        source.buses = BusRouting {
            monitor: false,
            stream: true,
            record: true,
        };
        mixer.add_source(source).unwrap();
        let input = [0.5f32; 8];
        let out = mixer.mix(&[("mic", &input[..])]).unwrap();
        assert!(out.monitor.iter().all(|&s| s == 0.0));
        assert!(out.stream.iter().all(|&s| (s - 0.5).abs() < 1e-4));
        assert!(out.record.iter().all(|&s| (s - 0.5).abs() < 1e-4));

        // Mute only the stream bus.
        mixer.set_bus_mute("mic", AudioBus::Stream, true).unwrap();
        let out = mixer.mix(&[("mic", &input[..])]).unwrap();
        assert!(out.stream.iter().all(|&s| s == 0.0));
        assert!(out.record.iter().all(|&s| (s - 0.5).abs() < 1e-4));
        mixer.set_bus_mute("mic", AudioBus::Stream, false).unwrap();

        // Disable record routing, keep stream active.
        mixer.set_bus_enabled("mic", AudioBus::Record, false).unwrap();
        let out = mixer.mix(&[("mic", &input[..])]).unwrap();
        assert!(out.record.iter().all(|&s| s == 0.0));
        assert!(out.stream.iter().all(|&s| (s - 0.5).abs() < 1e-4));

        // Enable monitor and global mute.
        mixer.set_bus_enabled("mic", AudioBus::Monitor, true).unwrap();
        mixer.set_muted("mic", true).unwrap();
        let out = mixer.mix(&[("mic", &input[..])]).unwrap();
        assert!(out.monitor.iter().all(|&s| s == 0.0));
        assert!(out.stream.iter().all(|&s| s == 0.0));
        assert!(source_meter_is_silent(&mixer, "mic"));
    }

    fn source_meter_is_silent(mixer: &AudioMixer, id: &str) -> bool {
        let reading = mixer.source_meter(id).unwrap();
        reading.rms_db <= SILENCE_DB + 1.0 && reading.peak_db <= SILENCE_DB + 1.0
    }

    #[test]
    fn multiple_sources_mix_and_clipping_protected() {
        let mut mixer = AudioMixer::new(48_000, 2);
        let mut a = config("a", DspPreset::Off);
        let mut b = config("b", DspPreset::Off);
        a.limiter_enabled = false;
        b.limiter_enabled = false;
        mixer.add_source(a).unwrap();
        mixer.add_source(b).unwrap();
        let loud = [0.9f32; 16];
        let out = mixer.mix(&[("a", &loud[..]), ("b", &loud[..])]).unwrap();
        for bus in AudioBus::ALL {
            for &sample in out.bus(bus) {
                assert!(sample.is_finite());
                assert!(sample.abs() <= 1.0 + 1e-6);
            }
        }
        assert!(out.stream.iter().any(|&s| s > 0.9));

        // NaN/Inf inputs are sanitized.
        let dirty = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25];
        let out = mixer.mix(&[("a", &dirty[..])]).unwrap();
        assert!(out.stream.iter().all(|s| s.is_finite()));
        assert!((out.stream[3] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn gain_db_and_meters_work() {
        let mut mixer = AudioMixer::new(48_000, 2);
        mixer.add_source(config("mic", DspPreset::Off)).unwrap();
        mixer.set_gain_db("mic", -6.0206).unwrap();
        let input = vec![0.5f32; 100];
        let out = mixer.process_source("mic", &input).unwrap();
        assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-3));
        let reading = mixer.source_meter("mic").unwrap();
        assert!((reading.peak_db - (-12.04)).abs() < 0.1, "{reading:?}");
        assert!((reading.rms_db - (-12.04)).abs() < 0.1, "{reading:?}");

        let out = mixer.mix(&[("mic", &input[..])]).unwrap();
        let bus_meter = mixer.bus_meter(AudioBus::Stream);
        assert!((bus_meter.peak_db - (-12.04)).abs() < 0.1);
        assert!((out.stream[0] - 0.25).abs() < 1e-3);

        mixer.set_gain_db("mic", f32::NAN).unwrap();
        assert_eq!(mixer.source("mic").unwrap().config.gain_db, 0.0);
    }

    #[test]
    fn dsp_presets_gate_and_compress() {
        let mut off = DspChain::new(48_000);
        let quiet = vec![0.0005f32; 512];
        let out = off.process(&quiet, DspPreset::Off, -45.0, true);
        assert!(out.iter().all(|&s| (s - 0.0005).abs() < 1e-6));

        let mut talk = DspChain::new(48_000);
        let out = talk.process(&quiet, DspPreset::Talk, -45.0, true);
        assert!(out.iter().skip(4).all(|&s| s.abs() < 1e-6));

        let mut loud_chain = DspChain::new(48_000);
        let loud: Vec<f32> = (0..4800)
            .map(|i| 0.6 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let out = loud_chain.process(&loud, DspPreset::Talk, -45.0, true);
        let peak_in = loud.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        let peak_out = out.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak_out < peak_in, "{peak_out} should be compressed below {peak_in}");
        assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));

        let mut dirty_chain = DspChain::new(48_000);
        let dirty = vec![f32::NAN, f32::INFINITY, -1e9, 1e9];
        let out = dirty_chain.process(&dirty, DspPreset::Game, -45.0, true);
        assert!(out.iter().all(|s| s.is_finite()));
        assert!(out.iter().all(|s| s.abs() <= 1.0));
    }

    #[test]
    fn soft_limiter_bounds_extremes() {
        assert_eq!(soft_limit_sample(0.5), 0.5);
        assert_eq!(soft_limit_sample(f32::NAN), 0.0);
        for x in [-100.0, -2.0, -0.95, 0.95, 2.0, 100.0, f32::INFINITY] {
            let y = soft_limit_sample(x);
            assert!(y.is_finite());
            assert!(y.abs() <= 1.0);
        }
    }

    #[test]
    fn meter_helpers() {
        assert_eq!(crate::dsp::rms_db(&[]), SILENCE_DB);
        assert_eq!(crate::dsp::peak_db(&[0.0, 0.0]), SILENCE_DB);
        let reading = crate::dsp::MeterReading {
            rms_db: crate::dsp::rms_db(&[0.5, 0.5]),
            peak_db: crate::dsp::peak_db(&[0.5, 0.5]),
        };
        assert!((reading.rms_db - (-6.0206)).abs() < 0.01);
        assert!((reading.peak_db - (-6.0206)).abs() < 0.01);
    }

    #[test]
    fn source_registration_errors_and_removal() {
        let mut mixer = AudioMixer::new(48_000, 2);
        assert!(matches!(
            mixer.add_source(config("", DspPreset::Off)),
            Err(AudioError::InvalidSource(_))
        ));
        mixer.add_source(config("mic", DspPreset::Off)).unwrap();
        assert!(matches!(
            mixer.add_source(config("mic", DspPreset::Off)),
            Err(AudioError::DuplicateSource(_))
        ));
        assert!(matches!(
            mixer.set_muted("missing", true),
            Err(AudioError::SourceNotFound(_))
        ));
        assert!(mixer.remove_source("mic"));
        assert!(!mixer.remove_source("mic"));
    }
}

#[test]
fn sparse_tracks_follow_routing_and_share_dsp() {
    assert_eq!(AudioMixer::active_record_tracks(255), [1, 2, 3, 4, 5, 6]);
    assert!(AudioMixer::active_record_tracks(192).is_empty());
    let mut mixer = AudioMixer::new(8000, 2);
    mixer.add_source(AudioSourceConfig::new("a", "A")).unwrap();
    let inputs = [("a", &[0.25, -0.25][..])];
    let (buses, tracks) = mixer.mix_with_record_tracks(&inputs, 1).unwrap();
    assert_eq!(tracks[0], buses.record);
    mixer.source_mut("a").unwrap().config.record_tracks = 33;
    let mut b = AudioSourceConfig::new("b", "B");
    b.record_tracks = 4;
    mixer.add_source(b).unwrap();
    let inputs = [inputs[0], ("b", &[0.5, 0.5][..])];
    let tracks = mixer.mix_record_tracks(&inputs, 37).unwrap();
    assert_eq!(
        tracks,
        [vec![0.25, -0.25], vec![0.5, 0.5], vec![0.25, -0.25]]
    );
    let (buses, tracks) = mixer.mix_with_record_tracks(&inputs, 33).unwrap();
    assert_eq!(buses.record, tracks[0]);
    assert_eq!(tracks[0], tracks[1]);
    mixer.source_mut("a").unwrap().config.record_tracks = 0;
    mixer.set_bus_mute("b", AudioBus::Record, true).unwrap();
    let (buses, tracks) = mixer.mix_with_record_tracks(&inputs, 37).unwrap();
    assert_eq!(tracks, vec![vec![0.0; 2]; 3]);
    assert_eq!(buses.record, [0.0; 2]);
    assert_ne!(buses.stream, [0.0; 2]);
}
