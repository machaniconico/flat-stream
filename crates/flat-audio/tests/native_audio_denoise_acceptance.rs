//! v0.4.0 B3 (Per-App Audio Isolation & AI Noise Suppression) 受け入れテスト G1..G25。
//!
//! S6 SPEC (`/tmp/b3-s6-spec.md`) のみから書いた独立テスト。実装の内部には依存せず、
//! `flat_audio` のルートから再エクスポートされる公開 API だけを使う。
//! 実行: `cargo test -p flat-audio --test native_audio_denoise_acceptance`

use std::f64::consts::TAU;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use flat_audio::{
    convert_pcm_to_f32, detect_native_audio_capability_with, is_native_audio_spec,
    native_audio_capability_from_probe, remap_channels, rms_db, sanitize_sample, AiNoiseSuppressor,
    AudioCapture, AudioError, AudioFallbackFactory, AudioSink, DspChain, HybridAudioCaptureSource,
    HybridAudioState, LinearResampler, NativeAudioBackend, NativeAudioBackendImpl,
    NativeAudioCapability, NativeAudioConfig, NativeAudioError, NativeAudioPolicy,
    NativeAudioProbe, NativeAudioRing, NativeAudioSession, NativeAudioTarget, NativeSampleFormat,
    NoiseSuppressionConfig, NoiseSuppressionMode, RawAudioView, VirtualToneSource,
    AI_DENOISE_MAX_ATTEN_DB, DENOISE_FRAME_MS, DENOISE_MAX_CHANNELS, DENOISE_MAX_RATE,
    DENOISE_MIN_RATE, NATIVE_AUDIO_BUFFER_MS, NATIVE_AUDIO_MAX_CHANNELS, NATIVE_AUDIO_MAX_RATE,
    NATIVE_AUDIO_MIN_RATE, NATIVE_AUDIO_STOP_TIMEOUT, STANDARD_DENOISE_MAX_ATTEN_DB,
};
use flat_core::DspPreset;

// ---- 共通定義(SPEC §5) ------------------------------------------------------------

const SR: u32 = 48_000;
const SRU: usize = 48_000;
const BLOCK: usize = 480;

fn white(seed: u64, amp: f32, n: usize) -> Vec<f32> {
    match VirtualToneSource::noise(SR, 1)
        .with_seed(seed)
        .with_amplitude(amp)
        .read_samples(n)
    {
        Ok(samples) => samples,
        Err(error) => panic!("white({seed:#x}, {amp}, {n}) failed: {error}"),
    }
}

fn white_at(rate: u32, seed: u64, amp: f32, n: usize) -> Vec<f32> {
    match VirtualToneSource::noise(rate, 1)
        .with_seed(seed)
        .with_amplitude(amp)
        .read_samples(n)
    {
        Ok(samples) => samples,
        Err(error) => panic!("white_at({rate}, {seed:#x}) failed: {error}"),
    }
}

fn normalize_rms(samples: &mut [f32], target: f64) {
    let energy: f64 = samples
        .iter()
        .map(|&value| f64::from(value) * f64::from(value))
        .sum();
    let rms = (energy / samples.len() as f64).sqrt();
    let gain = (target / rms) as f32;
    for value in samples.iter_mut() {
        *value *= gain;
    }
}

fn pink(seed: u64, n: usize) -> Vec<f32> {
    let source = white(seed, 1.0, n);
    let (mut b0, mut b1, mut b2) = (0.0f64, 0.0f64, 0.0f64);
    let mut out: Vec<f32> = source
        .iter()
        .map(|&sample| {
            let w = f64::from(sample);
            b0 = 0.99765 * b0 + 0.0990460 * w;
            b1 = 0.96300 * b1 + 0.2965164 * w;
            b2 = 0.57000 * b2 + 1.0526913 * w;
            (b0 + b1 + b2 + 0.1848 * w) as f32
        })
        .collect();
    normalize_rms(&mut out, 0.05);
    out
}

fn tone_at(freq: f64, amp: f64, n: usize, rate: f64) -> Vec<f32> {
    (0..n)
        .map(|i| (amp * (TAU * freq * i as f64 / rate).sin()) as f32)
        .collect()
}

fn tone(freq: f64, amp: f64, n: usize) -> Vec<f32> {
    tone_at(freq, amp, n, f64::from(SR))
}

fn harm(n: usize) -> Vec<f32> {
    let mut out: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f64 / f64::from(SR);
            (1..=18)
                .map(|k| (1.0 / f64::from(k)) * (TAU * 200.0 * f64::from(k) * t).sin())
                .sum::<f64>() as f32
        })
        .collect();
    normalize_rms(&mut out, 0.158);
    out
}

const BURSTS: [(f64, f64); 4] = [(1.0, 1.4), (1.8, 2.2), (2.6, 3.0), (3.4, 3.8)];
const BURST_FADE_S: f64 = 0.005;

fn burst_envelope(t: f64) -> f32 {
    for &(start, end) in &BURSTS {
        if (start..end).contains(&t) {
            let fade = ((t - start) / BURST_FADE_S)
                .min((end - t) / BURST_FADE_S)
                .min(1.0);
            return fade as f32;
        }
    }
    0.0
}

fn bursts(n: usize) -> Vec<f32> {
    harm(n)
        .iter()
        .enumerate()
        .map(|(i, &sample)| sample * burst_envelope(i as f64 / f64::from(SR)))
        .collect()
}

fn span(t0: f64, t1: f64, rate: usize) -> (usize, usize) {
    (
        (t0 * rate as f64).round() as usize,
        (t1 * rate as f64).round() as usize,
    )
}

/// `rms_db(x[t0..t1]) - rms_db(y[t0+L..t1+L])`
fn atten(x: &[f32], y: &[f32], latency: usize, rate: usize, t0: f64, t1: f64) -> f32 {
    let (a, b) = span(t0, t1, rate);
    rms_db(&x[a..b]) - rms_db(&y[a + latency..b + latency])
}

fn ai_config(strength: f32) -> NoiseSuppressionConfig {
    NoiseSuppressionConfig {
        mode: NoiseSuppressionMode::AiRnnoise,
        strength,
    }
}

fn ai(rate: u32, strength: f32) -> AiNoiseSuppressor {
    AiNoiseSuppressor::with_config(rate, ai_config(strength))
}

/// `block` サンプルずつ流して連結する。
fn run(ns: &mut AiNoiseSuppressor, x: &[f32], block: usize, channels: u16) -> Vec<f32> {
    let mut out = Vec::with_capacity(x.len());
    for chunk in x.chunks(block) {
        out.extend(ns.process(chunk, channels));
    }
    out
}

fn all_finite(x: &[f32]) -> bool {
    x.iter().all(|value| value.is_finite())
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0f32, |acc, value| acc.max(value.abs()))
}

fn assert_bits_eq(actual: &[f32], expected: &[f32], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: length");
    for (index, (a, b)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "{label}: sample {index}: {a} vs {b}");
    }
}

fn speech_in_noise(n: usize) -> Vec<f32> {
    bursts(n)
        .iter()
        .zip(white(0xB5, 0.0866, n).iter())
        .map(|(speech, noise)| speech + noise)
        .collect()
}

fn dsp_chain_with(config: NoiseSuppressionConfig) -> DspChain {
    let mut chain = DspChain::new(SR);
    chain.set_noise_suppression(config);
    chain
}

// ---- フェイクバックエンド --------------------------------------------------------------

#[derive(Clone, Copy)]
enum Mode {
    /// start 内で I16 / 44.1k / mono の定数 0x4000 を 4410 フレーム submit する。
    Deliver,
    /// start は成功し、何も届けない。
    Idle,
    /// start が `Err(Backend)` を返す。
    Error,
    /// start が panic する。
    Panic,
    /// start が 10 秒ブロックする。
    Block,
}

#[derive(Clone, Copy)]
enum FactoryKind {
    Tone,
    Fail,
    WrongFormat,
}

struct FakeSession {
    stops: Arc<AtomicUsize>,
    stop_sleep: Duration,
}

impl NativeAudioSession for FakeSession {
    fn stop(&mut self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
        if !self.stop_sleep.is_zero() {
            thread::sleep(self.stop_sleep);
        }
    }
}

struct FakeBackend {
    mode: Mode,
    stop_sleep: Duration,
    starts: Arc<AtomicUsize>,
    stops: Arc<AtomicUsize>,
    slot: Arc<Mutex<Option<AudioSink>>>,
}

impl NativeAudioBackendImpl for FakeBackend {
    fn start(
        &mut self,
        _config: &NativeAudioConfig,
        sink: AudioSink,
    ) -> Result<Box<dyn NativeAudioSession>, NativeAudioError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        match self.mode {
            Mode::Panic => panic!("fake backend panic"),
            Mode::Error => {
                return Err(NativeAudioError::Backend("fake start failure".to_string()))
            }
            Mode::Block => thread::sleep(Duration::from_secs(10)),
            Mode::Deliver => {
                let data: Vec<u8> = (0..4410).flat_map(|_| 0x4000i16.to_le_bytes()).collect();
                let view = RawAudioView {
                    format: NativeSampleFormat::I16,
                    sample_rate: 44_100,
                    channels: 1,
                    data: &data,
                };
                if let Err(error) = sink.submit(&view) {
                    panic!("fake submit failed: {error}");
                }
            }
            Mode::Idle => {}
        }
        *self.slot.lock().expect("sink slot lock") = Some(sink);
        Ok(Box::new(FakeSession {
            stops: Arc::clone(&self.stops),
            stop_sleep: self.stop_sleep,
        }))
    }
}

struct Rig {
    starts: Arc<AtomicUsize>,
    stops: Arc<AtomicUsize>,
    factory_calls: Arc<AtomicUsize>,
    slot: Arc<Mutex<Option<AudioSink>>>,
}

impl Rig {
    fn new() -> Self {
        Self {
            starts: Arc::new(AtomicUsize::new(0)),
            stops: Arc::new(AtomicUsize::new(0)),
            factory_calls: Arc::new(AtomicUsize::new(0)),
            slot: Arc::new(Mutex::new(None)),
        }
    }

    fn backend(&self, mode: Mode, stop_sleep: Duration) -> Box<dyn NativeAudioBackendImpl> {
        Box::new(FakeBackend {
            mode,
            stop_sleep,
            starts: Arc::clone(&self.starts),
            stops: Arc::clone(&self.stops),
            slot: Arc::clone(&self.slot),
        })
    }

    fn factory(&self, kind: FactoryKind) -> AudioFallbackFactory {
        let calls = Arc::clone(&self.factory_calls);
        Box::new(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            match kind {
                FactoryKind::Tone => Ok(Box::new(
                    VirtualToneSource::noise(48_000, 2).with_amplitude(0.8),
                ) as Box<dyn AudioCapture + Send>),
                FactoryKind::Fail => Err(AudioError::CaptureRead(
                    "fake factory failure".to_string(),
                )),
                FactoryKind::WrongFormat => {
                    Ok(Box::new(VirtualToneSource::noise(44_100, 1))
                        as Box<dyn AudioCapture + Send>)
                }
            }
        })
    }

    fn open(
        &self,
        config: NativeAudioConfig,
        policy: NativeAudioPolicy,
        mode: Mode,
        kind: FactoryKind,
    ) -> Result<HybridAudioCaptureSource, AudioError> {
        HybridAudioCaptureSource::new(
            config,
            policy,
            self.backend(mode, Duration::ZERO),
            self.factory(kind),
        )
    }

    fn started(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    fn stopped(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }

    fn factory_called(&self) -> usize {
        self.factory_calls.load(Ordering::SeqCst)
    }

    fn sink(&self) -> AudioSink {
        match self.slot.lock().expect("sink slot lock").clone() {
            Some(sink) => sink,
            None => panic!("backend never stored a sink"),
        }
    }
}

fn config_for(spec: &str) -> NativeAudioConfig {
    match NativeAudioTarget::parse(spec) {
        Ok(target) => NativeAudioConfig::new(target, 48_000, 2),
        Err(error) => panic!("parse({spec:?}) failed: {error}"),
    }
}

fn open_ok(
    rig: &Rig,
    config: NativeAudioConfig,
    policy: NativeAudioPolicy,
    mode: Mode,
    kind: FactoryKind,
) -> HybridAudioCaptureSource {
    match rig.open(config, policy, mode, kind) {
        Ok(source) => source,
        Err(error) => panic!("HybridAudioCaptureSource::new failed: {error}"),
    }
}

fn read_ok(source: &mut HybridAudioCaptureSource, frames: usize) -> Vec<f32> {
    match source.read_samples(frames) {
        Ok(samples) => samples,
        Err(error) => panic!("read_samples({frames}) failed: {error}"),
    }
}

fn wait_until(limit: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    condition()
}

fn invalid_target(spec: &str) -> bool {
    matches!(
        NativeAudioTarget::parse(spec),
        Err(NativeAudioError::InvalidTarget(_))
    )
}

fn parse_ok(spec: &str) -> NativeAudioTarget {
    match NativeAudioTarget::parse(spec) {
        Ok(target) => target,
        Err(error) => panic!("parse({spec:?}) failed: {error}"),
    }
}

fn assert_honest(cap: &NativeAudioCapability) {
    if cap.available {
        assert!(cap.backend.is_some(), "available needs a backend: {cap:?}");
        assert!(cap.reason.is_none(), "available must have no reason: {cap:?}");
        assert!(
            cap.per_app || cap.exclude || cap.system,
            "available needs a capability flag: {cap:?}"
        );
    } else {
        let reason = cap.reason.as_deref().unwrap_or("");
        assert!(!reason.is_empty(), "unavailable needs a reason: {cap:?}");
        assert!(
            !cap.per_app && !cap.exclude && !cap.system,
            "unavailable has no capabilities: {cap:?}"
        );
    }
}

// ---- G1 / G2 spec 文法 ----------------------------------------------------------------

#[test]
fn g01_target_spec_parse_and_roundtrip() {
    let cases = [
        (
            "wasapi:pid:42",
            NativeAudioTarget::WasapiProcess { pid: 42 },
            NativeAudioBackend::WasapiProcessLoopback,
            true,
        ),
        (
            "wasapi:exclude-pid:42",
            NativeAudioTarget::WasapiExcludeProcess { pid: 42 },
            NativeAudioBackend::WasapiProcessLoopback,
            true,
        ),
        (
            "wasapi:default",
            NativeAudioTarget::WasapiDefault,
            NativeAudioBackend::WasapiProcessLoopback,
            false,
        ),
        (
            "pipewire:node:7",
            NativeAudioTarget::PipeWireNode { id: 7 },
            NativeAudioBackend::PipeWire,
            true,
        ),
        (
            "pipewire:app:Firefox",
            NativeAudioTarget::PipeWireApp {
                name: "Firefox".to_string(),
            },
            NativeAudioBackend::PipeWire,
            true,
        ),
        (
            "pipewire:default",
            NativeAudioTarget::PipeWireDefault,
            NativeAudioBackend::PipeWire,
            false,
        ),
    ];
    for (spec, expected, backend, per_app) in cases {
        let parsed = parse_ok(spec);
        assert_eq!(parsed, expected, "{spec}");
        assert_eq!(parsed.backend(), backend, "{spec}");
        assert_eq!(parsed.is_per_app(), per_app, "{spec}");
        assert_eq!(parsed.to_spec(), spec, "{spec}");
        assert_eq!(parse_ok(&parsed.to_spec()), parsed, "{spec}");
    }

    // 先頭ゼロは落ちて正規形になる。
    let padded = parse_ok("wasapi:pid:007");
    assert_eq!(padded, NativeAudioTarget::WasapiProcess { pid: 7 });
    assert_eq!(padded.to_spec(), "wasapi:pid:7");

    // app 名は 3 つ目の ':' 以降すべて。
    let colon = parse_ok("pipewire:app:a:b");
    assert_eq!(
        colon,
        NativeAudioTarget::PipeWireApp {
            name: "a:b".to_string()
        }
    );
    assert_eq!(parse_ok(&colon.to_spec()), colon);

    // 数値の境界。
    assert_eq!(
        parse_ok("wasapi:pid:4294967295"),
        NativeAudioTarget::WasapiProcess { pid: u32::MAX }
    );
    assert_eq!(
        parse_ok("pipewire:node:0"),
        NativeAudioTarget::PipeWireNode { id: 0 }
    );
    assert_eq!(
        parse_ok("pipewire:node:4294967294"),
        NativeAudioTarget::PipeWireNode { id: u32::MAX - 1 }
    );
}

#[test]
fn g02_target_spec_rejects_malformed() {
    let long_name = format!("pipewire:app:{}", "a".repeat(129));
    let malformed = [
        "",
        "wasapi",
        "wasapi:",
        "wasapi:pid:",
        "wasapi:pid:0",
        "wasapi:pid:-1",
        "wasapi:pid:+1",
        "wasapi:pid: 1",
        "wasapi:pid:4294967296",
        "wasapi:pid:1x",
        "WASAPI:default",
        "wasapi:default:x",
        "pipewire:node:4294967295",
        "pipewire:node:abc",
        "pipewire:app:",
        "pipewire:app: x",
        "pipewire:app:-x",
        "pipewire:app:a\nb",
        long_name.as_str(),
        "pulse:default",
    ];
    for spec in malformed {
        assert!(invalid_target(spec), "{spec:?} must be InvalidTarget");
    }
    assert!(!is_native_audio_spec("pulse:default"));
    assert!(is_native_audio_spec("wasapi:zzz"));
}

// ---- G3 PCM 変換 ---------------------------------------------------------------------

fn view(
    format: NativeSampleFormat,
    rate: u32,
    channels: u16,
    data: &[u8],
) -> Result<Vec<f32>, NativeAudioError> {
    convert_pcm_to_f32(&RawAudioView {
        format,
        sample_rate: rate,
        channels,
        data,
    })
}

fn convert_ok(format: NativeSampleFormat, data: &[u8]) -> Vec<f32> {
    match view(format, 48_000, 1, data) {
        Ok(samples) => samples,
        Err(error) => panic!("convert_pcm_to_f32 failed: {error}"),
    }
}

#[test]
fn g03_pcm_conversion_exact_and_rejects_bad_layout() {
    // I16
    let i16_bytes: Vec<u8> = [0x4000i16, i16::MIN, 0x7FFF]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    assert_eq!(
        convert_ok(NativeSampleFormat::I16, &i16_bytes),
        vec![0.5, -1.0, 32767.0 / 32768.0]
    );

    // I24 (packed 3 byte, LE)
    let i24_bytes = [0x00, 0x00, 0x40, 0x00, 0x00, 0x80, 0xFF, 0xFF, 0xFF];
    assert_eq!(
        convert_ok(NativeSampleFormat::I24, &i24_bytes),
        vec![0.5, -1.0, -1.0 / 8_388_608.0]
    );

    // I32
    let i32_bytes: Vec<u8> = [0x4000_0000i32, i32::MIN]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    assert_eq!(
        convert_ok(NativeSampleFormat::I32, &i32_bytes),
        vec![0.5, -1.0]
    );

    // F32: 非有限は 0、±8 でクランプ。
    let f32_bytes: Vec<u8> = [
        0.25f32,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        9.0,
        -9.0,
    ]
    .iter()
    .flat_map(|value| value.to_le_bytes())
    .collect();
    assert_eq!(
        convert_ok(NativeSampleFormat::F32, &f32_bytes),
        vec![0.25, 0.0, 0.0, 0.0, 8.0, -8.0]
    );

    // 空データは Ok(empty)。
    assert_eq!(convert_ok(NativeSampleFormat::I16, &[]), Vec::<f32>::new());

    // 不正なレイアウト。
    let invalid = |result: Result<Vec<f32>, NativeAudioError>| {
        matches!(result, Err(NativeAudioError::InvalidLayout(_)))
    };
    // 端数長(サンプル幅の倍数でない / フレーム幅の倍数でない)。
    assert!(invalid(view(NativeSampleFormat::I16, 48_000, 1, &[0, 0, 0])));
    assert!(invalid(view(NativeSampleFormat::I16, 48_000, 2, &[0, 0, 0, 0, 0, 0])));
    assert!(invalid(view(NativeSampleFormat::I24, 48_000, 1, &[0, 0, 0, 0])));
    assert!(invalid(view(NativeSampleFormat::I32, 48_000, 1, &[0, 0, 0])));
    assert!(invalid(view(NativeSampleFormat::F32, 48_000, 1, &[0, 0, 0, 0, 0])));
    // チャンネル数。
    assert!(invalid(view(NativeSampleFormat::I16, 48_000, 0, &[0, 0])));
    assert!(invalid(view(
        NativeSampleFormat::I16,
        48_000,
        NATIVE_AUDIO_MAX_CHANNELS + 1,
        &[0; 18]
    )));
    // レート。
    assert!(invalid(view(
        NativeSampleFormat::I16,
        NATIVE_AUDIO_MIN_RATE - 1,
        1,
        &[0, 0]
    )));
    assert!(invalid(view(
        NativeSampleFormat::I16,
        NATIVE_AUDIO_MAX_RATE + 1,
        1,
        &[0, 0]
    )));
    // 境界値は受理される。
    assert!(view(NativeSampleFormat::I16, NATIVE_AUDIO_MIN_RATE, 1, &[0, 0]).is_ok());
    assert!(view(NativeSampleFormat::I16, NATIVE_AUDIO_MAX_RATE, 1, &[0, 0]).is_ok());
    assert!(view(
        NativeSampleFormat::I16,
        48_000,
        NATIVE_AUDIO_MAX_CHANNELS,
        &[0; 16]
    )
    .is_ok());
}

// ---- G4 unsafe 禁止 ------------------------------------------------------------------

#[test]
fn g04_native_and_denoise_sources_forbid_unsafe() {
    let sources = [
        ("native.rs", include_str!("../src/native.rs")),
        ("denoise.rs", include_str!("../src/denoise.rs")),
    ];
    for (name, source) in sources {
        assert!(
            source.contains("#![forbid(unsafe_code)]"),
            "{name} must contain #![forbid(unsafe_code)]"
        );
        let rest: String = source
            .lines()
            .filter(|line| !line.contains("#![forbid(unsafe_code)]"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rest.contains("unsafe"), "{name} must not contain `unsafe`");
    }
}

// ---- G5 チャンネルリマップ ---------------------------------------------------------------

#[test]
fn g05_channel_remap_rules() {
    // 2→2 は恒等。
    assert_eq!(remap_channels(&[0.1, 0.2, 0.3, 0.4], 2, 2), vec![0.1, 0.2, 0.3, 0.4]);
    // 1→2 は複製。
    assert_eq!(remap_channels(&[0.25, -0.5], 1, 2), vec![0.25, 0.25, -0.5, -0.5]);
    // 1→4 は [x, x, 0, 0]。
    assert_eq!(
        remap_channels(&[0.25, -0.5], 1, 4),
        vec![0.25, 0.25, 0.0, 0.0, -0.5, -0.5, 0.0, 0.0]
    );
    // 1→1 は恒等。
    assert_eq!(remap_channels(&[0.25, -0.5], 1, 1), vec![0.25, -0.5]);
    // 2→1 は平均。
    assert_eq!(remap_channels(&[0.25, 0.75, -0.5, 0.5], 2, 1), vec![0.5, 0.0]);
    // 6→2 は先頭 2ch。
    let surround = [
        0.1, 0.2, 0.3, 0.4, 0.5, 0.6, // frame 0
        -0.1, -0.2, -0.3, -0.4, -0.5, -0.6, // frame 1
    ];
    assert_eq!(remap_channels(&surround, 6, 2), vec![0.1, 0.2, -0.1, -0.2]);
    // 2→4 は [l, r, 0, 0]。
    assert_eq!(
        remap_channels(&[0.25, 0.75], 2, 4),
        vec![0.25, 0.75, 0.0, 0.0]
    );
    // 端数サンプルは切り捨てる。
    assert_eq!(remap_channels(&[0.25, 0.75, 0.5], 2, 2), vec![0.25, 0.75]);
    assert_eq!(remap_channels(&[0.25, 0.75, 0.5], 2, 1), vec![0.5]);
    assert_eq!(remap_channels(&[0.25, 0.75, 0.5], 1, 2).len(), 6);
}

// ---- G6 リサンプラ -----------------------------------------------------------------------

fn resampler(in_rate: u32, out_rate: u32, channels: u16) -> LinearResampler {
    match LinearResampler::new(in_rate, out_rate, channels) {
        Ok(resampler) => resampler,
        Err(error) => panic!("LinearResampler::new({in_rate}, {out_rate}, {channels}): {error}"),
    }
}

fn count_positive_crossings(x: &[f32]) -> usize {
    x.windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count()
}

#[test]
fn g06_linear_resampler_identity_count_and_chunk_invariance() {
    // 同一レートはビット一致の恒等。
    let input = tone(440.0, 0.5, 4800);
    let identity = resampler(48_000, 48_000, 1).process(&input);
    assert_bits_eq(&identity, &input, "48k->48k identity");

    // 累積出力は厳密に floor(N * out / in)。
    let tone_441 = tone_at(1000.0, 0.5, 44_100, 44_100.0);
    let up = resampler(44_100, 48_000, 1).process(&tone_441);
    assert_eq!(up.len(), 48_000);
    let down = resampler(48_000, 16_000, 1).process(&tone(440.0, 0.5, 48_000));
    assert_eq!(down.len(), 16_000);

    // 分割に依存せずビット一致。
    let whole = resampler(44_100, 48_000, 1).process(&tone_441);
    for chunk_size in [1usize, 7, 441, 4410] {
        let mut chunked_resampler = resampler(44_100, 48_000, 1);
        let mut chunked = Vec::new();
        for chunk in tone_441.chunks(chunk_size) {
            chunked.extend(chunked_resampler.process(chunk));
        }
        assert_bits_eq(&chunked, &whole, &format!("chunk size {chunk_size}"));
    }

    // 定数入力は定数出力(厳密)。
    let constant = resampler(44_100, 48_000, 1).process(&vec![0.25f32; 44_100]);
    assert_eq!(constant.len(), 48_000);
    assert!(constant.iter().all(|&value| value == 0.25));

    // 1 kHz トーンは RMS を保ち、周波数も保つ。
    let rms_diff = (rms_db(&tone_441) - rms_db(&up)).abs();
    assert!(rms_diff <= 0.5, "RMS differs by {rms_diff} dB");
    let crossings = count_positive_crossings(&up);
    assert!(
        (998..=1002).contains(&crossings),
        "positive zero crossings: {crossings}"
    );

    // 不正な引数は Err。
    assert!(LinearResampler::new(0, 48_000, 1).is_err());
    assert!(LinearResampler::new(48_000, 0, 1).is_err());
    assert!(LinearResampler::new(48_000, 48_000, 0).is_err());
}

// ---- G7 リング -----------------------------------------------------------------------------

fn ring(rate: u32, channels: u16) -> NativeAudioRing {
    match NativeAudioRing::new(rate, channels) {
        Ok(ring) => ring,
        Err(error) => panic!("NativeAudioRing::new({rate}, {channels}): {error}"),
    }
}

/// frame i = [i, -i]
fn ramp_stereo(start: usize, frames: usize) -> Vec<f32> {
    (start..start + frames)
        .flat_map(|i| [i as f32, -(i as f32)])
        .collect()
}

#[test]
fn g07_ring_is_bounded_and_counts_drops_and_underruns() {
    let capacity = 48_000 * NATIVE_AUDIO_BUFFER_MS as usize / 1000;
    assert_eq!(capacity, 9600);

    // 3×容量を push すると最古を捨てて有界のまま。
    let full = ring(48_000, 2);
    assert_eq!(full.capacity_frames(), capacity);
    full.push(&ramp_stereo(0, capacity * 3));
    let stats = full.stats();
    assert_eq!(stats.buffered_frames, capacity);
    assert_eq!(stats.dropped_frames, (capacity * 2) as u64);
    let (latest, real) = full.pop(capacity, Duration::from_secs(1));
    assert_eq!(real, capacity);
    assert_eq!(latest, ramp_stereo(capacity * 2, capacity));

    // 空の状態では待たずに(タイムアウトで)ゼロを返し、underrun を数える。
    let empty = ring(48_000, 2);
    let start = Instant::now();
    let (silence, real) = empty.pop(480, Duration::from_millis(1));
    assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
    assert_eq!(silence.len(), 960);
    assert!(silence.iter().all(|&value| value == 0.0));
    assert_eq!(real, 0);
    assert_eq!(empty.stats().underruns, 1);

    // 100 フレームだけある状態で 480 要求すると、残りは 0 で埋める。
    let partial = ring(48_000, 2);
    partial.push(&ramp_stereo(1, 100));
    let (samples, real) = partial.pop(480, Duration::from_millis(1));
    assert_eq!(real, 100);
    assert_eq!(samples.len(), 960);
    assert_eq!(&samples[..200], ramp_stereo(1, 100).as_slice());
    assert!(samples[200..].iter().all(|&value| value == 0.0));
}

// ---- G8..G11 Hybrid -------------------------------------------------------------------------

#[test]
fn g08_hybrid_native_path_delivers_converted_audio() {
    let rig = Rig::new();
    let mut source = open_ok(
        &rig,
        config_for("wasapi:pid:42"),
        NativeAudioPolicy::Auto,
        Mode::Deliver,
        FactoryKind::Tone,
    );
    assert_eq!(source.state(), HybridAudioState::Native);
    let samples = read_ok(&mut source, 480);
    assert_eq!(samples.len(), 960);
    assert!(samples.iter().all(|&value| value == 0.5), "{:?}", &samples[..4]);
    assert_eq!(source.sample_rate(), 48_000);
    assert_eq!(source.channels(), 2);
    assert_eq!(source.name(), "hybrid-audio:wasapi:pid:42");
    let stats = source.stats();
    assert_eq!(stats.native_frames, 480);
    assert!(stats.isolated);
    assert_eq!(stats.fallback_reason, None);
    assert_eq!(rig.factory_called(), 0);
    assert_eq!(rig.started(), 1);
}

#[test]
fn g09_hybrid_falls_back_on_off_error_and_panic() {
    let cases = [
        ("policy Off", NativeAudioPolicy::Off, Mode::Idle, 0usize),
        ("start Err", NativeAudioPolicy::Auto, Mode::Error, 1),
        ("start panic", NativeAudioPolicy::Auto, Mode::Panic, 1),
    ];
    for (label, policy, mode, expected_starts) in cases {
        let rig = Rig::new();
        let mut source = open_ok(
            &rig,
            config_for("wasapi:pid:42"),
            policy,
            mode,
            FactoryKind::Tone,
        );
        assert_eq!(source.state(), HybridAudioState::Fallback, "{label}");
        let samples = read_ok(&mut source, 480);
        assert_eq!(samples.len(), 960, "{label}");
        assert!(peak(&samples) > 0.3, "{label}: peak {}", peak(&samples));
        let stats = source.stats();
        assert!(!stats.isolated, "{label}");
        assert!(
            stats.fallback_reason.as_deref().is_some_and(|r| !r.is_empty()),
            "{label}: {:?}",
            stats.fallback_reason
        );
        assert!(stats.fallback_frames > 0, "{label}");
        assert_eq!(rig.started(), expected_starts, "{label}: start count");
        assert_eq!(rig.factory_called(), 1, "{label}: factory count");
    }
}

#[test]
fn g10_runtime_failure_switches_once_and_factory_failure_is_failed() {
    // 稼働中の sink.fail(Backend) は次の read でフォールバックに切り替わる。
    let rig = Rig::new();
    let mut source = open_ok(
        &rig,
        config_for("wasapi:pid:42"),
        NativeAudioPolicy::Auto,
        Mode::Idle,
        FactoryKind::Tone,
    );
    assert_eq!(source.state(), HybridAudioState::Native);
    rig.sink()
        .fail(NativeAudioError::Backend("runtime failure".to_string()));
    let samples = read_ok(&mut source, 480);
    assert_eq!(samples.len(), 960);
    assert_eq!(source.state(), HybridAudioState::Fallback);
    assert_eq!(rig.factory_called(), 1);
    assert!(
        wait_until(Duration::from_secs(2), || rig.stopped() >= 1),
        "session.stop was never called"
    );
    let _ = read_ok(&mut source, 480);
    assert_eq!(source.state(), HybridAudioState::Fallback);
    assert_eq!(rig.factory_called(), 1, "factory must be called at most once");
    thread::sleep(Duration::from_millis(50));
    assert_eq!(rig.stopped(), 1, "session.stop must be called exactly once");

    // factory が Err → Failed。
    let rig = Rig::new();
    let mut failed = open_ok(
        &rig,
        config_for("wasapi:pid:42"),
        NativeAudioPolicy::Off,
        Mode::Idle,
        FactoryKind::Fail,
    );
    assert_eq!(failed.state(), HybridAudioState::Failed);
    assert!(matches!(
        failed.read_samples(480),
        Err(AudioError::CaptureRead(_))
    ));

    // フォールバックが 44.1k/1ch でフォーマット不一致 → Failed。
    let rig = Rig::new();
    let mut mismatched = open_ok(
        &rig,
        config_for("wasapi:pid:42"),
        NativeAudioPolicy::Off,
        Mode::Idle,
        FactoryKind::WrongFormat,
    );
    assert_eq!(mismatched.state(), HybridAudioState::Failed);
    assert!(matches!(
        mismatched.read_samples(480),
        Err(AudioError::CaptureRead(_))
    ));

    // rate 0 の config は new が InvalidConfig。
    let rig = Rig::new();
    let bad = NativeAudioConfig::new(parse_ok("wasapi:pid:42"), 0, 2);
    assert!(matches!(bad.validate(), Err(AudioError::InvalidConfig(_))));
    assert!(matches!(
        rig.open(bad, NativeAudioPolicy::Auto, Mode::Idle, FactoryKind::Tone),
        Err(AudioError::InvalidConfig(_))
    ));
    assert_eq!(rig.started(), 0);
}

#[test]
fn g11_stop_drop_and_start_are_bounded() {
    // stop() は冪等で、以後は読み出しも submit も失敗する。
    let rig = Rig::new();
    let mut source = open_ok(
        &rig,
        config_for("wasapi:pid:42"),
        NativeAudioPolicy::Auto,
        Mode::Idle,
        FactoryKind::Tone,
    );
    let handle = source.stop_handle();
    handle.stop();
    handle.stop();
    assert!(handle.is_stopped());
    assert_eq!(source.state(), HybridAudioState::Stopped);
    assert!(matches!(
        source.read_samples(480),
        Err(AudioError::CaptureRead(_))
    ));
    let data = [0u8, 0u8];
    let packet = RawAudioView {
        format: NativeSampleFormat::I16,
        sample_rate: 48_000,
        channels: 1,
        data: &data,
    };
    assert!(matches!(
        rig.sink().submit(&packet),
        Err(NativeAudioError::Stopped)
    ));
    drop(source);

    // 既定の期限。
    let defaults = config_for("wasapi:pid:42");
    assert_eq!(defaults.stop_timeout, NATIVE_AUDIO_STOP_TIMEOUT);
    assert_eq!(defaults.start_timeout, Duration::from_secs(2));
    assert_eq!(defaults.read_timeout, Duration::from_millis(100));

    // session.stop が 10 秒眠っても Drop は有界。
    let rig = Rig::new();
    let mut config = config_for("wasapi:pid:42");
    config.stop_timeout = Duration::from_millis(100);
    let slow_stop = HybridAudioCaptureSource::new(
        config,
        NativeAudioPolicy::Auto,
        rig.backend(Mode::Idle, Duration::from_secs(10)),
        rig.factory(FactoryKind::Tone),
    );
    let slow_stop = match slow_stop {
        Ok(source) => source,
        Err(error) => panic!("new failed: {error}"),
    };
    let start = Instant::now();
    drop(slow_stop);
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    assert!(rig.stopped() <= 1);

    // start が 10 秒ブロックしても new は有界で、Fallback になる。
    let rig = Rig::new();
    let mut config = config_for("wasapi:pid:42");
    config.start_timeout = Duration::from_millis(100);
    let start = Instant::now();
    let source = open_ok(
        &rig,
        config,
        NativeAudioPolicy::Auto,
        Mode::Block,
        FactoryKind::Tone,
    );
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    assert_eq!(source.state(), HybridAudioState::Fallback);
}

// ---- G12 ポリシー ----------------------------------------------------------------------------

#[test]
fn g12_policy_env_parsing_and_routing() {
    assert_eq!(NativeAudioPolicy::ENV_VAR, "FLAT_STREAM_NATIVE_AUDIO");
    for value in [None, Some(""), Some("auto"), Some("1"), Some("zzz")] {
        assert_eq!(
            NativeAudioPolicy::from_env_value(value),
            NativeAudioPolicy::Auto,
            "{value:?}"
        );
    }
    for value in [Some(" OFF "), Some("0"), Some("false"), Some("ffmpeg")] {
        assert_eq!(
            NativeAudioPolicy::from_env_value(value),
            NativeAudioPolicy::Off,
            "{value:?}"
        );
    }
    for value in [Some("prefer"), Some("Prefer-Native"), Some("native")] {
        assert_eq!(
            NativeAudioPolicy::from_env_value(value),
            NativeAudioPolicy::PreferNative,
            "{value:?}"
        );
    }

    // Auto: *:default は start を呼ばずにフォールバック。
    let rig = Rig::new();
    let source = open_ok(
        &rig,
        config_for("pipewire:default"),
        NativeAudioPolicy::Auto,
        Mode::Idle,
        FactoryKind::Tone,
    );
    assert_eq!(rig.started(), 0);
    assert_eq!(source.state(), HybridAudioState::Fallback);

    // PreferNative: *:default もネイティブ。ただし isolated ではない。
    let rig = Rig::new();
    let source = open_ok(
        &rig,
        config_for("pipewire:default"),
        NativeAudioPolicy::PreferNative,
        Mode::Idle,
        FactoryKind::Tone,
    );
    assert_eq!(rig.started(), 1);
    assert_eq!(source.state(), HybridAudioState::Native);
    assert!(!source.stats().isolated);

    // Auto: per-app はネイティブで isolated。
    let rig = Rig::new();
    let source = open_ok(
        &rig,
        config_for("pipewire:app:Firefox"),
        NativeAudioPolicy::Auto,
        Mode::Idle,
        FactoryKind::Tone,
    );
    assert_eq!(rig.started(), 1);
    assert_eq!(source.state(), HybridAudioState::Native);
    assert!(source.stats().isolated);
}

// ---- G13 capability --------------------------------------------------------------------------

fn probe(
    api: bool,
    service: bool,
    flags: (bool, bool, bool),
    detail: Option<&str>,
) -> NativeAudioProbe {
    NativeAudioProbe {
        backend: Some(NativeAudioBackend::PipeWire),
        api_present: api,
        service_present: service,
        per_app: flags.0,
        exclude: flags.1,
        system: flags.2,
        detail: detail.map(str::to_string),
    }
}

#[test]
fn g13_capability_probe_mapping_and_detection_is_bounded() {
    // 1. backend なし(他の条件が何であっても最優先)。
    let none = NativeAudioProbe {
        backend: None,
        api_present: true,
        service_present: true,
        per_app: true,
        exclude: true,
        system: true,
        detail: Some("ignored".to_string()),
    };
    let cap = native_audio_capability_from_probe(&none);
    assert!(!cap.available);
    assert_eq!(cap.backend, None);
    assert_eq!(cap.reason.as_deref(), Some("unsupported platform"));
    assert!(!cap.per_app && !cap.exclude && !cap.system);

    // 2. api が無い(detail 優先、空白だけの detail は無視)。
    let cap = native_audio_capability_from_probe(&probe(false, false, (true, true, true), None));
    assert_eq!(cap.reason.as_deref(), Some("missing runtime library"));
    let cap = native_audio_capability_from_probe(&probe(
        false,
        true,
        (true, true, true),
        Some("libpipewire-0.3.so.0 not found"),
    ));
    assert_eq!(cap.reason.as_deref(), Some("libpipewire-0.3.so.0 not found"));
    let cap =
        native_audio_capability_from_probe(&probe(false, true, (true, true, true), Some("   ")));
    assert_eq!(cap.reason.as_deref(), Some("missing runtime library"));
    assert!(!cap.available);
    assert!(!cap.per_app && !cap.exclude && !cap.system);
    assert_eq!(cap.backend, Some(NativeAudioBackend::PipeWire));

    // 3. サービスが無い。
    let cap = native_audio_capability_from_probe(&probe(true, false, (true, true, true), None));
    assert_eq!(cap.reason.as_deref(), Some("missing audio service"));
    let cap = native_audio_capability_from_probe(&probe(
        true,
        false,
        (true, true, true),
        Some("core connection refused"),
    ));
    assert_eq!(cap.reason.as_deref(), Some("core connection refused"));
    assert!(!cap.available);
    assert!(!cap.per_app && !cap.exclude && !cap.system);

    // 4. 3 フラグすべて false。
    let cap = native_audio_capability_from_probe(&probe(true, true, (false, false, false), None));
    assert_eq!(cap.reason.as_deref(), Some("no capturable source"));
    assert!(!cap.available);

    // 5. 利用可能。3 フラグは probe と一致する。
    let cap = native_audio_capability_from_probe(&probe(true, true, (true, false, true), None));
    assert!(cap.available);
    assert_eq!(cap.reason, None);
    assert_eq!(cap.backend, Some(NativeAudioBackend::PipeWire));
    assert!(cap.per_app);
    assert!(!cap.exclude);
    assert!(cap.system);
    assert_honest(&cap);

    // detect(Off) は環境を見ずに無効化を報告する。
    let off = detect_native_audio_capability_with(NativeAudioPolicy::Off);
    assert!(!off.available);
    assert_eq!(
        off.reason.as_deref(),
        Some("disabled by FLAT_STREAM_NATIVE_AUDIO")
    );
    assert_eq!(off.backend, NativeAudioBackend::for_current_os());
    assert!(!off.per_app && !off.exclude && !off.system);

    // detect(Auto) は有界で、正直な報告を返す。
    let start = Instant::now();
    let auto = detect_native_audio_capability_with(NativeAudioPolicy::Auto);
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert_honest(&auto);
}

// ---- G14 DspChain 既定 ------------------------------------------------------------------------

#[test]
fn g14_dsp_chain_default_is_off_and_bit_exact() {
    let default = NoiseSuppressionConfig::default();
    assert_eq!(default.mode, NoiseSuppressionMode::Off);
    assert_eq!(default.strength, 1.0);
    assert_eq!(NoiseSuppressionMode::default(), NoiseSuppressionMode::Off);

    let fresh = DspChain::new(SR);
    assert_eq!(fresh.noise_suppression(), default);
    assert_eq!(fresh.noise_suppression_latency_frames(), 0);

    let x: Vec<f32> = white(1, 0.2, SRU)
        .iter()
        .zip(tone(440.0, 0.3, SRU).iter())
        .map(|(a, b)| a + b)
        .collect();

    // (A) 未設定、(B) Off、(C) AiRnnoise だが strength 0。いずれもビット一致。
    let a = DspChain::new(SR).process(&x, DspPreset::Talk, -45.0, true);
    let b = dsp_chain_with(NoiseSuppressionConfig {
        mode: NoiseSuppressionMode::Off,
        strength: 1.0,
    })
    .process(&x, DspPreset::Talk, -45.0, true);
    let c = dsp_chain_with(ai_config(0.0)).process(&x, DspPreset::Talk, -45.0, true);
    assert_bits_eq(&b, &a, "Off vs unset");
    assert_bits_eq(&c, &a, "AiRnnoise strength 0 vs unset");

    // プリセット Off・ゲート無効・リミッタ無効は入力そのもの。
    let passthrough = DspChain::new(SR).process(&x, DspPreset::Off, -120.0, false);
    assert_bits_eq(&passthrough, &x, "bypass");
}

// ---- G15 フレーム長・遅延・長さ ------------------------------------------------------------------

#[test]
fn g15_frame_size_latency_and_length_contract() {
    assert_eq!(DENOISE_FRAME_MS, 10);
    let ns = ai(SR, 1.0);
    assert_eq!(ns.sample_rate(), SR);
    assert_eq!(ns.frame_size(), 480);
    assert_eq!(ns.latency_frames(), 960);
    assert_eq!(ns.frame_size(), SRU * DENOISE_FRAME_MS as usize / 1000);
    assert!(ns.is_active());

    let x = white(0xB1, 0.1, 9600);
    for block in [1usize, 7, 479, 480, 481, 4800] {
        let mut ns = ai(SR, 1.0);
        let y = run(&mut ns, &x, block, 1);
        assert_eq!(y.len(), x.len(), "block {block}");
        assert!(y[..960].iter().all(|&value| value == 0.0), "block {block}");
        assert!(all_finite(&y), "block {block}");
    }

    // 1 回の呼び出しでも出力長は入力長と等しい。
    for len in [1usize, 7, 479, 480, 481, 4800] {
        let mut ns = ai(SR, 1.0);
        assert_eq!(ns.process(&x[..len], 1).len(), len, "single call {len}");
    }

    // トーンの出力は 960 サンプル遅れて現れる。
    let steady = tone(1000.0, 0.5, 4800);
    let mut ns = ai(SR, 1.0);
    let delayed = run(&mut ns, &steady, BLOCK, 1);
    assert_eq!(delayed.len(), steady.len());
    assert!(delayed[..960].iter().all(|&value| value == 0.0));
    assert!(
        delayed[960..1440].iter().any(|&value| value != 0.0),
        "no output after the latency"
    );

    // DspChain 経由でも遅延が報告される。
    let mut chain = DspChain::new(SR);
    chain.set_noise_suppression(ai_config(1.0));
    assert_eq!(chain.noise_suppression_latency_frames(), 960);
    chain.set_noise_suppression(NoiseSuppressionConfig::default());
    assert_eq!(chain.noise_suppression_latency_frames(), 0);
}

// ---- G16..G20 音質 -------------------------------------------------------------------------------

#[test]
fn g16_white_noise_attenuated_12db_within_500ms() {
    let x = white(0xB3, 0.1, 2 * SRU);
    let mut ns = ai(SR, 1.0);
    let y = run(&mut ns, &x, BLOCK, 1);
    assert!(all_finite(&y));
    let latency = ns.latency_frames();
    let drop_db = atten(&x, &y, latency, SRU, 0.5, 1.5);
    assert!(drop_db >= 12.0, "white noise attenuated by only {drop_db} dB");

    let mut chain = dsp_chain_with(ai_config(1.0));
    let through = chain.process(&x, DspPreset::Off, -120.0, false);
    assert!(all_finite(&through));
    let chain_drop = atten(&x, &through, chain.noise_suppression_latency_frames(), SRU, 0.5, 1.5);
    assert!(
        chain_drop >= 12.0,
        "DspChain attenuated white noise by only {chain_drop} dB"
    );
}

#[test]
fn g17_pink_noise_attenuated_12db_within_500ms() {
    let x = pink(0xB4, 2 * SRU);
    let mut ns = ai(SR, 1.0);
    let y = run(&mut ns, &x, BLOCK, 1);
    assert!(all_finite(&y));
    let drop_db = atten(&x, &y, ns.latency_frames(), SRU, 0.5, 1.5);
    assert!(drop_db >= 12.0, "pink noise attenuated by only {drop_db} dB");
}

#[test]
fn g18_clean_1khz_tone_preserved_within_3db() {
    let x = tone(1000.0, 0.5, 3 * SRU);
    let mut ns = ai(SR, 1.0);
    let y = run(&mut ns, &x, BLOCK, 1);
    assert!(all_finite(&y));
    let latency = ns.latency_frames();
    let early = atten(&x, &y, latency, SRU, 0.5, 1.5);
    let late = atten(&x, &y, latency, SRU, 2.5, 2.9);
    assert!(early <= 3.0, "tone lost {early} dB in 0.5..1.5 s");
    assert!(late <= 3.0, "tone lost {late} dB in 2.5..2.9 s");
    assert!(peak(&y) <= 0.5 * 1.06, "peak {}", peak(&y));
}

#[test]
fn g19_harmonic_speech_band_signal_preserved_within_3db() {
    let x = harm(3 * SRU);
    let mut ns = ai(SR, 1.0);
    let y = run(&mut ns, &x, BLOCK, 1);
    assert!(all_finite(&y));
    let latency = ns.latency_frames();
    let early = atten(&x, &y, latency, SRU, 0.5, 1.5);
    let late = atten(&x, &y, latency, SRU, 2.5, 2.9);
    assert!(early <= 3.0, "harmonics lost {early} dB in 0.5..1.5 s");
    assert!(late <= 3.0, "harmonics lost {late} dB in 2.5..2.9 s");
    assert!(peak(&y) <= 1.0, "peak {}", peak(&y));
}

const ON_WINDOWS: [(f64, f64); 4] = [(1.05, 1.35), (1.85, 2.15), (2.65, 2.95), (3.45, 3.75)];
const OFF_WINDOWS: [(f64, f64); 3] = [(1.5, 1.75), (2.3, 2.55), (3.1, 3.35)];

fn gather(signal: &[f32], windows: &[(f64, f64)], offset: usize) -> Vec<f32> {
    let mut out = Vec::new();
    for &(t0, t1) in windows {
        let (a, b) = span(t0, t1, SRU);
        out.extend_from_slice(&signal[a + offset..b + offset]);
    }
    out
}

#[test]
fn g20_speech_plus_noise_improves_snr_by_6db() {
    let x = speech_in_noise(4 * SRU);
    let mut ns = ai(SR, 1.0);
    let y = run(&mut ns, &x, BLOCK, 1);
    assert!(all_finite(&y));
    let latency = ns.latency_frames();

    let x_on = gather(&x, &ON_WINDOWS, 0);
    let x_off = gather(&x, &OFF_WINDOWS, 0);
    let y_on = gather(&y, &ON_WINDOWS, latency);
    let y_off = gather(&y, &OFF_WINDOWS, latency);

    let snr_in = rms_db(&x_on) - rms_db(&x_off);
    let snr_out = rms_db(&y_on) - rms_db(&y_off);
    assert!(
        snr_out - snr_in >= 6.0,
        "SNR improved by only {} dB (in {snr_in}, out {snr_out})",
        snr_out - snr_in
    );
    let speech_loss = rms_db(&x_on) - rms_db(&y_on);
    assert!(speech_loss <= 3.0, "speech lost {speech_loss} dB");
    let noise_drop = rms_db(&x_off) - rms_db(&y_off);
    assert!(noise_drop >= 12.0, "noise dropped only {noise_drop} dB");
}

// ---- G21 VAD -------------------------------------------------------------------------------------

#[test]
fn g21_vad_probability_separates_noise_and_speech() {
    let mut ns = ai(SR, 1.0);
    assert_eq!(ns.speech_probability(), 0.0);

    let noise = white(0xB6, 0.1, SRU);
    for chunk in noise.chunks(BLOCK) {
        ns.process(chunk, 1);
        let probability = ns.speech_probability();
        assert!((0.0..=1.0).contains(&probability), "{probability}");
    }
    let noise_probability = ns.speech_probability();
    assert!(noise_probability < 0.3, "noise probability {noise_probability}");

    let speech: Vec<f32> = harm(19_200)
        .iter()
        .zip(white(0xB6, 0.0866, 19_200).iter())
        .map(|(a, b)| a + b)
        .collect();
    for chunk in speech.chunks(BLOCK) {
        ns.process(chunk, 1);
        let probability = ns.speech_probability();
        assert!((0.0..=1.0).contains(&probability), "{probability}");
    }
    let speech_probability = ns.speech_probability();
    assert!(speech_probability > 0.7, "speech probability {speech_probability}");

    // 非 active のインスタンスは常に 0.0。
    let mut off = AiNoiseSuppressor::new(SR);
    assert!(!off.is_active());
    off.process(&speech, 1);
    assert_eq!(off.speech_probability(), 0.0);
    let mut zero = ai(SR, 0.0);
    assert!(!zero.is_active());
    zero.process(&speech, 1);
    assert_eq!(zero.speech_probability(), 0.0);
}

// ---- G22 入力衛生 ----------------------------------------------------------------------------------

#[test]
fn g22_non_finite_input_is_sanitized_without_state_poisoning() {
    let mut x = white(0xB7, 0.1, SRU);
    let specials = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -1e30];
    for (offset, value) in specials.iter().enumerate() {
        x[1000 + offset] = *value;
    }
    for value in &mut x[20_000..20_010] {
        *value = f32::NAN;
    }
    let sanitized: Vec<f32> = x.iter().map(|&value| sanitize_sample(value)).collect();

    let from_raw = ai(SR, 1.0).process(&x, 1);
    let from_clean = ai(SR, 1.0).process(&sanitized, 1);
    assert_bits_eq(&from_raw, &from_clean, "raw vs sanitized input");
    assert!(all_finite(&from_raw));
    assert!(peak(&from_raw) <= 8.0, "peak {}", peak(&from_raw));

    let mut chain = dsp_chain_with(ai_config(1.0));
    let through = chain.process(&x, DspPreset::Off, -120.0, false);
    assert!(all_finite(&through));
}

// ---- G23 分割不変・決定性・reset -----------------------------------------------------------------------

#[test]
fn g23_chunking_invariance_determinism_and_reset() {
    let x = speech_in_noise(4 * SRU)[..SRU].to_vec();
    let config = ai_config(1.0);

    let whole = ai(SR, 1.0).process(&x, 1);
    for block in [1usize, 7, 160, 480, 481, 4096] {
        let mut ns = ai(SR, 1.0);
        let chunked = run(&mut ns, &x, block, 1);
        assert_bits_eq(&chunked, &whole, &format!("block {block}"));
    }

    // 同じ手順の 2 回実行はビット一致。
    let again = ai(SR, 1.0).process(&x, 1);
    assert_bits_eq(&again, &whole, "second run");

    // reset() 後は新規インスタンスとビット一致し、config は保持される。
    let mut ns = ai(SR, 1.0);
    let _ = ns.process(&x, 1);
    ns.reset();
    assert_eq!(ns.config(), config);
    let after_reset = ns.process(&x, 1);
    assert_bits_eq(&after_reset, &whole, "after reset");

    // DspChain::reset() も NS の config を保持する。
    let mut chain = dsp_chain_with(config);
    let _ = chain.process(&x, DspPreset::Off, -120.0, false);
    chain.reset();
    assert_eq!(chain.noise_suppression(), config);
}

// ---- G24 strength とモード ----------------------------------------------------------------------------

fn white_attenuation(mode: NoiseSuppressionMode, strength: f32) -> f32 {
    let x = white(0xB8, 0.1, 2 * SRU);
    let mut ns = AiNoiseSuppressor::with_config(SR, NoiseSuppressionConfig { mode, strength });
    let y = run(&mut ns, &x, BLOCK, 1);
    atten(&x, &y, ns.latency_frames(), SRU, 0.5, 1.5)
}

#[test]
fn g24_strength_and_mode_semantics() {
    let ai_mode = NoiseSuppressionMode::AiRnnoise;
    let quarter = white_attenuation(ai_mode, 0.25);
    assert!(quarter <= 8.5, "strength 0.25 attenuated {quarter} dB");
    let half = white_attenuation(ai_mode, 0.5);
    assert!((6.0..=16.0).contains(&half), "strength 0.5 attenuated {half} dB");
    let full = white_attenuation(ai_mode, 1.0);
    assert!(
        (12.0..=AI_DENOISE_MAX_ATTEN_DB + 1.0).contains(&full),
        "strength 1.0 attenuated {full} dB"
    );

    let standard = white_attenuation(NoiseSuppressionMode::Standard, 1.0);
    assert!(
        (6.0..=STANDARD_DENOISE_MAX_ATTEN_DB + 1.0).contains(&standard),
        "standard attenuated {standard} dB"
    );
    let x = tone(1000.0, 0.5, 2 * SRU);
    let mut ns = AiNoiseSuppressor::with_config(
        SR,
        NoiseSuppressionConfig {
            mode: NoiseSuppressionMode::Standard,
            strength: 1.0,
        },
    );
    let y = run(&mut ns, &x, BLOCK, 1);
    let tone_loss = atten(&x, &y, ns.latency_frames(), SRU, 0.5, 1.5);
    assert!(tone_loss <= 3.0, "standard mode removed {tone_loss} dB of tone");

    // sanitized()
    let strength_of = |strength: f32| {
        NoiseSuppressionConfig {
            mode: ai_mode,
            strength,
        }
        .sanitized()
        .strength
    };
    assert_eq!(strength_of(f32::NAN), 0.0);
    assert_eq!(strength_of(-1.0), 0.0);
    assert_eq!(strength_of(2.0), 1.0);
    assert_eq!(strength_of(0.5), 0.5);

    // 同値の set_config を途中で挟んでも出力は変わらない。
    let noise = white(0xB8, 0.1, 2 * SRU);
    let baseline = run(&mut ai(SR, 1.0), &noise, BLOCK, 1);
    let mut interrupted = ai(SR, 1.0);
    let mut out = run(&mut interrupted, &noise[..24_000], BLOCK, 1);
    interrupted.set_config(ai_config(1.0));
    out.extend(run(&mut interrupted, &noise[24_000..], BLOCK, 1));
    assert_bits_eq(&out, &baseline, "same-value set_config");
}

// ---- G25 他のレート・チャンネル ---------------------------------------------------------------------------

#[test]
fn g25_other_rates_and_channels_are_graceful() {
    for (rate, frame) in [(44_100u32, 441usize), (16_000, 160), (8_000, 80), (22_050, 221)] {
        assert_eq!(ai(rate, 1.0).frame_size(), frame, "{rate} Hz");
    }
    assert!(ai(DENOISE_MIN_RATE, 1.0).is_active());
    assert!(ai(DENOISE_MAX_RATE, 1.0).is_active());

    // 44.1 kHz でもホワイトノイズを 6 dB 以上下げる。
    let x = white_at(44_100, 0xB9, 0.1, 2 * 44_100);
    let mut ns = ai(44_100, 1.0);
    let y = run(&mut ns, &x, 441, 1);
    assert!(all_finite(&y));
    let drop_db = atten(&x, &y, ns.latency_frames(), 44_100, 0.5, 1.5);
    assert!(drop_db >= 6.0, "44.1 kHz attenuated {drop_db} dB");

    // 範囲外のレートはパススルー(sanitize のみ)。
    let probe_input = [0.1, f32::NAN, 2.0, -3.0, f32::INFINITY, 0.25, -0.25, 1e30];
    let expected: Vec<f32> = probe_input.iter().map(|&v| sanitize_sample(v)).collect();
    for rate in [0, DENOISE_MIN_RATE - 1, DENOISE_MAX_RATE + 1] {
        let mut ns = ai(rate, 1.0);
        assert!(!ns.is_active(), "{rate} Hz");
        assert_eq!(ns.frame_size(), 0, "{rate} Hz");
        assert_eq!(ns.latency_frames(), 0, "{rate} Hz");
        assert_bits_eq(&ns.process(&probe_input, 1), &expected, &format!("{rate} Hz"));
    }

    // L と R が同じ入力なら、出力も L と R がビット一致。
    let mono = white(0xBA, 0.1, SRU);
    let stereo: Vec<f32> = mono.iter().flat_map(|&v| [v, v]).collect();
    let mut ns = ai(SR, 1.0);
    let y = run(&mut ns, &stereo, 2 * BLOCK, 2);
    assert_eq!(y.len(), stereo.len());
    assert!(all_finite(&y));
    for (frame, pair) in y.chunks_exact(2).enumerate() {
        assert_eq!(pair[0].to_bits(), pair[1].to_bits(), "frame {frame}");
    }

    // 対応外のチャンネル数はパススルー。
    for channels in [0u16, DENOISE_MAX_CHANNELS + 1] {
        let mut ns = ai(SR, 1.0);
        assert_bits_eq(
            &ns.process(&probe_input, channels),
            &expected,
            &format!("{channels} channels"),
        );
    }

    // チャンネル数を 1→2→1 と切り替えても panic せず、長さが保たれ有限。
    let mut ns = ai(SR, 1.0);
    let mono_block = white(0xBB, 0.1, 480);
    let stereo_block: Vec<f32> = mono_block.iter().flat_map(|&v| [v, v]).collect();
    for (block, channels) in [
        (&mono_block, 1u16),
        (&stereo_block, 2),
        (&mono_block, 1),
        (&stereo_block, 2),
    ] {
        let out = ns.process(block, channels);
        assert_eq!(out.len(), block.len(), "{channels} channels");
        assert!(all_finite(&out), "{channels} channels");
    }
}
