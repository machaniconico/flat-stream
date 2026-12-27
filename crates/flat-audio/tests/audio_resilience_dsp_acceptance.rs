use std::f32::consts::TAU;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use flat_audio::{
    db_to_linear, AudioBus, AudioCapture, AudioMixer, AudioSink, DspChain,
    HybridAudioCaptureSource, HybridAudioState, NativeAudioBackendImpl, NativeAudioConfig,
    NativeAudioError, NativeAudioPolicy, NativeAudioSession, NativeAudioTarget, NativeSampleFormat,
    RawAudioView, VirtualToneSource,
};
use flat_core::{AudioSourceConfig, DspPreset};

const RATE: u32 = 48_000;
const FRAMES: usize = 480;
const TIMEOUT: Duration = Duration::from_secs(2);

struct Backend {
    starts: u32,
    reconnect: Reconnect,
    sinks: mpsc::Sender<AudioSink>,
    stopped: mpsc::Sender<()>,
}

#[derive(Clone, Copy)]
enum Reconnect {
    WithAudio,
    WithoutAudio,
    StartError,
}

struct Session(mpsc::Sender<()>);

impl NativeAudioSession for Session {
    fn stop(&mut self) {}
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

impl NativeAudioBackendImpl for Backend {
    fn start(
        &mut self,
        _: &NativeAudioConfig,
        sink: AudioSink,
    ) -> Result<Box<dyn NativeAudioSession>, NativeAudioError> {
        self.starts += 1;
        let sample = match (self.starts, self.reconnect) {
            (1, _) => Some(0.25_f32),
            (_, Reconnect::WithAudio) => Some(0.5),
            (_, Reconnect::WithoutAudio) => None,
            (_, Reconnect::StartError) => {
                return Err(NativeAudioError::Backend("device unavailable".into()));
            }
        };
        if let Some(sample) = sample {
            sink.submit(&RawAudioView {
                format: NativeSampleFormat::F32,
                sample_rate: RATE,
                channels: 1,
                data: &sample.to_le_bytes().repeat(FRAMES),
            })?;
        }
        self.sinks.send(sink).unwrap();
        Ok(Box::new(Session(self.stopped.clone())))
    }
}

fn open(
    reconnect: Reconnect,
    attempts: u32,
    backoff: Duration,
) -> (
    HybridAudioCaptureSource,
    mpsc::Receiver<AudioSink>,
    mpsc::Receiver<()>,
) {
    let (sinks, output) = mpsc::channel();
    let (stopped, sessions) = mpsc::channel();
    let config = NativeAudioConfig {
        target: NativeAudioTarget::WasapiProcess { pid: 1 },
        sample_rate: RATE,
        channels: 1,
        start_timeout: TIMEOUT,
        stop_timeout: TIMEOUT,
        read_timeout: match reconnect {
            Reconnect::WithoutAudio => Duration::ZERO,
            _ => TIMEOUT,
        },
    };
    let source = HybridAudioCaptureSource::new(
        config,
        NativeAudioPolicy::PreferNative,
        Box::new(Backend {
            starts: 0,
            reconnect,
            sinks,
            stopped,
        }),
        Box::new(|| Ok(Box::new(VirtualToneSource::noise(RATE, 1)))),
    )
    .unwrap()
    .with_reconnect(attempts, backoff);
    (source, output, sessions)
}

fn disconnect(
    source: &mut HybridAudioCaptureSource,
    output: &mpsc::Receiver<AudioSink>,
) -> AudioSink {
    assert_eq!(source.state(), HybridAudioState::Native);
    assert_eq!(source.read_samples(FRAMES).unwrap(), vec![0.25; FRAMES]);
    let sink = output.recv_timeout(TIMEOUT).unwrap();
    sink.fail(NativeAudioError::Backend("device disconnected".into()));
    sink
}

#[test]
fn native_capture_resumes_on_the_same_backend() {
    let (mut source, output, sessions) = open(Reconnect::WithAudio, 3, Duration::from_millis(1));
    let old_sink = disconnect(&mut source, &output);
    assert_eq!(source.read_samples(FRAMES).unwrap(), vec![0.5; FRAMES]);
    assert!(old_sink.is_stopped());
    sessions.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(source.state(), HybridAudioState::Native);
    let stats = source.stats();
    assert!(stats.reconnect_attempts >= 1);
    assert_eq!(stats.reconnect_successes, 1);
    assert_eq!(stats.native_frames, (2 * FRAMES) as u64);
    assert_eq!(stats.fallback_frames, 0);
}

#[test]
fn exhausted_reconnects_switch_to_fallback() {
    let max_attempts = 3;
    let (mut source, output, _) = open(Reconnect::StartError, max_attempts, Duration::ZERO);
    disconnect(&mut source, &output);
    let samples = source.read_samples(FRAMES).unwrap();
    assert_eq!(samples.len(), FRAMES);
    assert!(samples.iter().any(|sample| *sample != 0.0));
    assert_eq!(source.state(), HybridAudioState::Fallback);
    let stats = source.stats();
    assert_eq!(stats.reconnect_attempts, u64::from(max_attempts));
    assert_eq!(stats.reconnect_successes, 0);
    assert_eq!(stats.fallback_frames, FRAMES as u64);
}

#[test]
fn reconnects_without_native_frames_exhaust_the_budget_across_reads() {
    let max_attempts = 3;
    let (mut source, output, _) = open(Reconnect::WithoutAudio, max_attempts, Duration::ZERO);
    disconnect(&mut source, &output);

    for attempt in 1..=max_attempts {
        assert_eq!(source.read_samples(FRAMES).unwrap(), vec![0.0; FRAMES]);
        assert_eq!(source.state(), HybridAudioState::Native);
        assert_eq!(source.stats().reconnect_attempts, u64::from(attempt));
        output
            .recv_timeout(TIMEOUT)
            .unwrap()
            .fail(NativeAudioError::Backend("device disconnected".into()));
    }

    let samples = source.read_samples(FRAMES).unwrap();
    assert_eq!(samples.len(), FRAMES);
    assert!(samples.iter().any(|sample| *sample != 0.0));
    assert_eq!(source.state(), HybridAudioState::Fallback);
    let stats = source.stats();
    assert_eq!(stats.reconnect_attempts, u64::from(max_attempts));
    assert_eq!(stats.reconnect_successes, u64::from(max_attempts));
    assert_eq!(stats.native_frames, FRAMES as u64);
    assert_eq!(stats.fallback_frames, FRAMES as u64);
}

#[test]
fn native_frames_restore_the_reconnect_budget() {
    let (mut source, output, _) = open(Reconnect::WithAudio, 1, Duration::ZERO);
    disconnect(&mut source, &output);

    assert_eq!(source.read_samples(FRAMES).unwrap(), vec![0.5; FRAMES]);
    output
        .recv_timeout(TIMEOUT)
        .unwrap()
        .fail(NativeAudioError::Backend("device disconnected".into()));

    assert_eq!(source.read_samples(FRAMES).unwrap(), vec![0.5; FRAMES]);
    assert_eq!(source.state(), HybridAudioState::Native);
    assert_eq!(source.stats().reconnect_attempts, 2);
    assert_eq!(source.stats().reconnect_successes, 2);
}

#[test]
fn stop_interrupts_reconnect_backoff() {
    let (mut source, output, sessions) = open(Reconnect::WithAudio, 3, Duration::from_secs(30));
    disconnect(&mut source, &output);
    let stop = source.stop_handle();
    let (done, finished) = mpsc::channel();
    let reader = thread::spawn(move || {
        let result = source.read_samples(FRAMES);
        let report = (result, source.state(), source.stats());
        drop(source);
        done.send(report).unwrap();
    });
    sessions.recv_timeout(TIMEOUT).unwrap();
    assert!(finished.recv_timeout(Duration::from_millis(25)).is_err());

    let start = Instant::now();
    stop.stop();
    let (result, state, stats) = finished.recv_timeout(TIMEOUT).unwrap();
    reader.join().unwrap();
    assert!(start.elapsed() < TIMEOUT);
    assert!(result.unwrap_err().to_string().contains("stopped"));
    assert_eq!(state, HybridAudioState::Stopped);
    assert_eq!(stats.reconnect_attempts, 0);
    assert_eq!(stats.reconnect_successes, 0);
    assert!(matches!(
        output.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert_eq!(sessions.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}

fn tone(amplitude: f32) -> Vec<f32> {
    (0..FRAMES)
        .map(|i| amplitude * (TAU * i as f32 / 48.0).sin())
        .collect()
}

#[test]
fn one_knob_presets_measure_compression_on_a_minus_6_dbfs_tone() {
    let input = tone(db_to_linear(-6.0));
    for preset in [DspPreset::Talk, DspPreset::Game, DspPreset::Music] {
        let mut chain = DspChain::new(RATE);
        for _ in 0..20 {
            let output = chain.process(&input, preset, -50.0, true);
            assert!(output.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
            assert!(output.iter().any(|x| *x != 0.0));
        }
        let reduction = chain.last_gain_reduction_db();
        assert!(
            reduction.is_finite() && reduction < 0.0,
            "{preset:?}: {reduction}"
        );

        // Previous compression can still be in the envelope when silence starts.
        chain.process(&[0.0; FRAMES], preset, -50.0, true);
        assert_eq!(chain.last_gain_reduction_db(), 0.0);
        chain.process(&input, preset, -50.0, true);
        assert!(chain.last_gain_reduction_db() < 0.0);
        chain.reset();
        assert_eq!(chain.last_gain_reduction_db(), 0.0);
        chain.process(&tone(db_to_linear(-40.0)), preset, -50.0, true);
        assert_eq!(chain.last_gain_reduction_db(), 0.0);

        chain.process(&input, preset, -50.0, true);
        chain.process(&input, DspPreset::Off, -50.0, true);
        assert_eq!(chain.last_gain_reduction_db(), 0.0);
    }
}

#[test]
fn stream_loudness_settles_at_minus_14_lufs_after_level_changes() {
    let mut mixer = AudioMixer::new(RATE, 1);
    mixer
        .add_source(AudioSourceConfig {
            id: "tone".into(),
            ..Default::default()
        })
        .unwrap();
    mixer.set_loudness_target(Some(-14.0));

    for amplitude in [0.1, 0.75] {
        let tone = tone(amplitude);
        for block in 0..200 {
            let output = mixer.mix_bus(AudioBus::Stream, &[("tone", &tone)]).unwrap();
            assert!(output.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
            if block >= 150 {
                let level = mixer.stream_lufs().unwrap();
                assert!((level + 14.0).abs() < 0.2, "block {block}: {level} LUFS");
            }
        }
    }
}
