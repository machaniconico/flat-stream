//! A2 (URL Collab v2) 受け入れテスト: `GuestAudioSource`(SPEC §2 / §7.1)。
//!
//! SPEC のみから書いた独立テスト。実装の内部には依存せず、公開 API
//! (`flat_audio` のルートから re-export される項目)だけを使う。
//! 実行: `cargo test -p flat-audio --test guest_audio_acceptance`

use flat_audio::{
    AudioCapture, AudioError, AudioMixer, GuestAudioSource, GuestAudioStats,
    GUEST_AUDIO_MAX_CHUNK_FRAMES, GUEST_AUDIO_MAX_RATE, GUEST_AUDIO_MIN_RATE,
};
use flat_core::{AudioSourceConfig, BusRouting, DspPreset};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

// ---- helpers ---------------------------------------------------------------

fn mk(rate: u32, channels: u16) -> GuestAudioSource {
    match GuestAudioSource::new("guest", rate, channels) {
        Ok(source) => source,
        Err(error) => panic!("GuestAudioSource::new({rate}, {channels}) failed: {error}"),
    }
}

fn is_invalid_config<T>(result: Result<T, AudioError>) -> bool {
    matches!(result, Err(AudioError::InvalidConfig(_)))
}

fn push_ok(source: &GuestAudioSource, samples: &[f32], rate: u32, channels: u16) -> usize {
    match source.push_interleaved(samples, rate, channels) {
        Ok(frames) => frames,
        Err(error) => panic!("push_interleaved failed: {error}"),
    }
}

/// 同じリングを共有する clone 経由で読む(`read_samples` は `&mut self`)。
fn pull(source: &GuestAudioSource, frames: usize) -> Vec<f32> {
    let mut reader = source.clone();
    match reader.read_samples(frames) {
        Ok(samples) => samples,
        Err(error) => panic!("read_samples({frames}) failed: {error}"),
    }
}

/// 80ms 相当(48kHz)のフレーム数。
const PREBUFFER_48K: usize = 3840;

fn ramp_mono(start: usize, frames: usize, scale: f32) -> Vec<f32> {
    (start..start + frames).map(|i| i as f32 * scale).collect()
}

/// L = i*scale, R = -L のインターリーブ。
fn ramp_stereo(start: usize, frames: usize, scale: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    for i in start..start + frames {
        let value = i as f32 * scale;
        out.push(value);
        out.push(-value);
    }
    out
}

fn sine_stereo(frames: usize, rate: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / rate;
        out.push((t * 440.0 * std::f32::consts::TAU).sin() * 0.8);
        out.push((t * 660.0 * std::f32::consts::TAU).sin() * 0.6);
    }
    out
}

fn push_in_chunks(source: &GuestAudioSource, samples: &[f32], rate: u32, channels: u16, chunk_frames: usize) -> usize {
    let mut total = 0;
    for chunk in samples.chunks(chunk_frames * channels as usize) {
        total += push_ok(source, chunk, rate, channels);
    }
    total
}

fn assert_all_close(actual: &[f32], expected: f32, tolerance: f32, label: &str) {
    for (index, value) in actual.iter().enumerate() {
        assert!(
            (value - expected).abs() <= tolerance,
            "{label}: sample {index} = {value}, expected {expected} ± {tolerance}"
        );
    }
}

fn routed_config(id: &str, buses: BusRouting, gain_db: f32, record_tracks: u8) -> AudioSourceConfig {
    let mut config = AudioSourceConfig::new(id, id);
    config.dsp_preset = DspPreset::Off;
    config.limiter_enabled = true;
    config.noise_gate_db = -60.0;
    config.gain_db = gain_db;
    config.buses = buses;
    config.record_tracks = record_tracks;
    config
}

fn add_to_mixer(mixer: &mut AudioMixer, config: AudioSourceConfig) {
    if let Err(error) = mixer.add_source(config) {
        panic!("add_source failed: {error}");
    }
}

// ---- G-1 生成 ----------------------------------------------------------------

#[test]
fn new_rejects_zero_rate_or_channels() {
    assert!(is_invalid_config(GuestAudioSource::new("g", 0, 2)));
    assert!(is_invalid_config(GuestAudioSource::new("g", 48_000, 0)));
    assert!(is_invalid_config(GuestAudioSource::new("g", 0, 0)));
    assert!(GuestAudioSource::new("g", 48_000, 2).is_ok());
}

#[test]
fn capacity_is_one_second_of_target_format() {
    assert_eq!(mk(48_000, 2).capacity_frames(), 48_000);
    assert_eq!(mk(44_100, 1).capacity_frames(), 44_100);
}

// ---- G-2 push の検証 -----------------------------------------------------------

#[test]
fn push_rejects_empty_misaligned_oversized_or_unsupported_format() {
    let source = mk(48_000, 2);
    let before: GuestAudioStats = source.stats();
    assert_eq!(before, GuestAudioStats::default());

    // 空
    assert!(is_invalid_config(source.push_interleaved(&[], 48_000, 2)));
    // samples.len() % in_channels != 0
    assert!(is_invalid_config(source.push_interleaved(&[0.1, 0.2, 0.3], 48_000, 2)));
    // in_channels が 1 でも 2 でもない
    assert!(is_invalid_config(source.push_interleaved(&[0.1, 0.2, 0.3], 48_000, 3)));
    assert!(is_invalid_config(source.push_interleaved(&[0.1, 0.2], 48_000, 0)));
    // in_rate が範囲外
    assert!(is_invalid_config(source.push_interleaved(&[0.1, 0.2], GUEST_AUDIO_MIN_RATE - 1, 2)));
    assert!(is_invalid_config(source.push_interleaved(&[0.1, 0.2], GUEST_AUDIO_MAX_RATE + 1, 2)));
    assert!(is_invalid_config(source.push_interleaved(&[0.1, 0.2], 0, 2)));
    // フレーム数が MAX_CHUNK_FRAMES を超える
    let too_many_mono = vec![0.1f32; GUEST_AUDIO_MAX_CHUNK_FRAMES + 1];
    assert!(is_invalid_config(source.push_interleaved(&too_many_mono, 48_000, 1)));
    let too_many_stereo = vec![0.1f32; (GUEST_AUDIO_MAX_CHUNK_FRAMES + 1) * 2];
    assert!(is_invalid_config(source.push_interleaved(&too_many_stereo, 48_000, 2)));

    // 失敗した push はリングを一切変更しない。
    assert_eq!(source.stats(), before);

    // 境界値は受理される。
    let exactly_max = vec![0.1f32; GUEST_AUDIO_MAX_CHUNK_FRAMES];
    assert_eq!(push_ok(&source, &exactly_max, 48_000, 1), GUEST_AUDIO_MAX_CHUNK_FRAMES);
    let other = mk(48_000, 2);
    assert!(other.push_interleaved(&[0.1, 0.2], GUEST_AUDIO_MIN_RATE, 2).is_ok());
    assert!(other.push_interleaved(&[0.1, 0.2], GUEST_AUDIO_MAX_RATE, 2).is_ok());
}

// ---- G-3 サニタイズ ------------------------------------------------------------

#[test]
fn non_finite_and_out_of_range_samples_are_sanitized_on_push() {
    let source = mk(48_000, 1);
    let mut samples = vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.0, -3.0, 0.25];
    samples.extend(std::iter::repeat_n(0.0, PREBUFFER_48K));
    assert_eq!(push_ok(&source, &samples, 48_000, 1), samples.len());
    let out = pull(&source, 6);
    assert_eq!(out, vec![0.0, 0.0, 0.0, 1.0, -1.0, 0.25]);
}

// ---- G-5 同一レート ----------------------------------------------------------------

#[test]
fn same_rate_push_is_bit_exact_passthrough() {
    let frames = 4000;
    let input = sine_stereo(frames, 48_000.0);
    let source = mk(48_000, 2);
    assert_eq!(push_ok(&source, &input, 48_000, 2), frames);
    assert_eq!(source.stats().buffered_frames, frames);
    let out = pull(&source, frames);
    assert_eq!(out.len(), input.len());
    for (index, (a, b)) in out.iter().zip(input.iter()).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "sample {index} differs");
    }
}

// ---- G-4 チャンネル変換 -------------------------------------------------------------

#[test]
fn mono_duplicates_to_stereo_and_stereo_folds_to_mono() {
    // in 1 → out 2: 複製
    let to_stereo = mk(48_000, 2);
    let mono: Vec<f32> = ramp_mono(0, 4000, 1e-4);
    assert_eq!(push_ok(&to_stereo, &mono, 48_000, 1), 4000);
    let out = pull(&to_stereo, 4000);
    assert_eq!(out.len(), 8000);
    for (frame, value) in mono.iter().enumerate() {
        assert_eq!(out.get(frame * 2).copied(), Some(*value), "L of frame {frame}");
        assert_eq!(out.get(frame * 2 + 1).copied(), Some(*value), "R of frame {frame}");
    }

    // in 2 → out 1: (L+R)/2
    let to_mono = mk(48_000, 1);
    let mut stereo = Vec::new();
    for _ in 0..4000 {
        stereo.push(0.2f32);
        stereo.push(0.6f32);
    }
    assert_eq!(push_ok(&to_mono, &stereo, 48_000, 2), 4000);
    let folded = pull(&to_mono, 4000);
    assert_eq!(folded.len(), 4000);
    assert_all_close(&folded, 0.4, 1e-6, "stereo→mono");

    // in 2 → out 2: そのまま
    let same = mk(48_000, 2);
    assert_eq!(push_ok(&same, &stereo, 48_000, 2), 4000);
    let passthrough = pull(&same, 4000);
    assert_eq!(passthrough, stereo);

    // in 2 → out 3: 先頭 2ch に L/R、残りは 0
    let wide = mk(48_000, 3);
    assert_eq!(push_ok(&wide, &stereo, 48_000, 2), 4000);
    let wide_out = pull(&wide, 4000);
    assert_eq!(wide_out.len(), 12_000);
    for frame in wide_out.chunks_exact(3) {
        assert_eq!(frame, [0.2, 0.6, 0.0]);
    }

    // in 1 → out 3: 全出力チャンネルへ複製
    let wide_mono = mk(48_000, 3);
    assert_eq!(push_ok(&wide_mono, &vec![0.3f32; 4000], 48_000, 1), 4000);
    let wide_mono_out = pull(&wide_mono, 4000);
    assert_all_close(&wide_mono_out, 0.3, 0.0, "mono→3ch");
}

// ---- G-5 レート変換 -------------------------------------------------------------------

#[test]
fn resampling_24k_to_48k_doubles_frames_and_stays_bounded() {
    let n = 2400usize;
    let source = mk(48_000, 1);
    let accepted = push_ok(&source, &vec![0.5f32; n], 24_000, 1);
    assert!(
        (accepted as i64 - 2 * n as i64).abs() <= 1,
        "accepted {accepted} frames for {n} input frames"
    );
    let buffered = source.stats().buffered_frames;
    assert!(
        (buffered as i64 - 2 * n as i64).abs() <= 1,
        "buffered {buffered} frames for {n} input frames"
    );
    let out = pull(&source, buffered);
    assert_eq!(out.len(), buffered);
    for value in &out {
        assert!(value.abs() <= 1.0, "sample out of range: {value}");
    }
    assert_all_close(&out, 0.5, 1e-6, "DC");

    // フルスケールの交互信号でも補間結果は範囲内に収まる。
    let alternating = mk(48_000, 1);
    let square: Vec<f32> = (0..n).map(|i| if i % 2 == 0 { 1.0 } else { -1.0 }).collect();
    push_ok(&alternating, &square, 24_000, 1);
    let held = alternating.stats().buffered_frames;
    assert!((held as i64 - 2 * n as i64).abs() <= 1);
    for value in pull(&alternating, held) {
        assert!(value.abs() <= 1.0, "interpolated sample out of range: {value}");
    }
}

#[test]
fn resampler_state_is_continuous_across_chunks() {
    let frames = 4410usize;
    let input = sine_stereo(frames, 44_100.0);

    let whole = mk(48_000, 2);
    push_ok(&whole, &input, 44_100, 2);
    let whole_frames = whole.stats().buffered_frames;
    let whole_out = pull(&whole, whole_frames);

    let split = mk(48_000, 2);
    let mut offset = 0usize;
    for chunk_frames in [1000usize, 1333, 1, 2, 777, 5, 1292] {
        let take = chunk_frames.min(frames - offset);
        push_ok(&split, &input[offset * 2..(offset + take) * 2], 44_100, 2);
        offset += take;
    }
    assert_eq!(offset, frames);
    let split_frames = split.stats().buffered_frames;
    let split_out = pull(&split, split_frames);

    assert!(
        (whole_frames as i64 - split_frames as i64).abs() <= 1,
        "frame counts differ: whole {whole_frames}, split {split_frames}"
    );
    let common = whole_out.len().min(split_out.len());
    assert!(common > 0);
    for index in 0..common {
        let a = whole_out.get(index).copied().unwrap_or(f32::NAN);
        let b = split_out.get(index).copied().unwrap_or(f32::NAN);
        assert!((a - b).abs() <= 1e-6, "sample {index}: whole {a}, split {b}");
    }
}

// ---- G-7 プライミング ---------------------------------------------------------------------

#[test]
fn read_before_prebuffer_returns_silence_and_keeps_samples() {
    let source = mk(48_000, 1);
    let ramp = ramp_mono(0, 3792, 1e-4); // 79ms
    push_ok(&source, &ramp, 48_000, 1);
    assert_eq!(source.stats().buffered_frames, 3792);

    let silent = pull(&source, 100);
    assert_eq!(silent, vec![0.0f32; 100]);
    assert_eq!(source.stats().buffered_frames, 3792, "an unprimed read must not consume");

    // 80ms ちょうどに到達すると先頭から出る。
    push_ok(&source, &ramp_mono(3792, 48, 1e-4), 48_000, 1);
    assert_eq!(source.stats().buffered_frames, PREBUFFER_48K);
    let out = pull(&source, 100);
    assert_eq!(out, ramp_mono(0, 100, 1e-4));
}

#[test]
fn read_after_prebuffer_returns_fifo_samples_in_order() {
    let source = mk(48_000, 2);
    push_ok(&source, &ramp_stereo(0, 8000, 1e-4), 48_000, 2);
    let first = pull(&source, 1000);
    let second = pull(&source, 1000);
    assert_eq!(first, ramp_stereo(0, 1000, 1e-4));
    assert_eq!(second, ramp_stereo(1000, 1000, 1e-4));
    assert_eq!(source.stats().buffered_frames, 6000);
}

// ---- G-8 アンダーラン -------------------------------------------------------------------------

#[test]
fn underrun_pads_silence_counts_once_and_requires_reprime() {
    let source = mk(48_000, 1);
    let data = ramp_mono(0, 4000, 1e-4);
    push_ok(&source, &data, 48_000, 1);

    let out = pull(&source, 5000);
    assert_eq!(out.len(), 5000);
    assert_eq!(out.get(..4000), Some(data.as_slice()), "stock must be delivered first");
    assert_eq!(out.get(4000..), Some(vec![0.0f32; 1000].as_slice()), "remainder is zero padded");
    assert_eq!(source.stats().underruns, 1);
    assert_eq!(source.stats().buffered_frames, 0);

    // 未プライムへ戻る: 80ms 未満の蓄積では無音で、消費もしない。
    push_ok(&source, &ramp_mono(0, 100, 1e-4), 48_000, 1);
    assert_eq!(pull(&source, 50), vec![0.0f32; 50]);
    assert_eq!(source.stats().buffered_frames, 100);
    assert_eq!(source.stats().underruns, 1, "silence while re-priming is not another underrun");

    // 再プライム後は先頭から出る。
    push_ok(&source, &ramp_mono(100, 3800, 1e-4), 48_000, 1);
    assert_eq!(pull(&source, 100), ramp_mono(0, 100, 1e-4));
    assert_eq!(source.stats().underruns, 1);
}

#[test]
fn exact_drain_keeps_primed_state() {
    let source = mk(48_000, 1);
    push_ok(&source, &ramp_mono(0, 4000, 1e-4), 48_000, 1);
    assert_eq!(pull(&source, 4000), ramp_mono(0, 4000, 1e-4));
    assert_eq!(source.stats().underruns, 0);
    assert_eq!(source.stats().buffered_frames, 0);

    // プライム維持: 80ms 未満の少量でもそのまま出る。
    push_ok(&source, &ramp_mono(0, 10, 1e-3), 48_000, 1);
    assert_eq!(pull(&source, 10), ramp_mono(0, 10, 1e-3));
    assert_eq!(source.stats().underruns, 0);
}

// ---- G-6 あふれ ----------------------------------------------------------------------------------

#[test]
fn overflow_drops_oldest_whole_frames_and_never_exceeds_capacity() {
    let source = mk(48_000, 2);
    let total = 72_000usize; // 1.5 秒
    let input = ramp_stereo(0, total, 1e-5);
    let mut offset = 0usize;
    while offset < total {
        let take = GUEST_AUDIO_MAX_CHUNK_FRAMES.min(total - offset);
        push_ok(&source, &input[offset * 2..(offset + take) * 2], 48_000, 2);
        offset += take;
        assert!(source.stats().buffered_frames <= source.capacity_frames());
    }
    let stats = source.stats();
    assert_eq!(stats.buffered_frames, 48_000);
    assert_eq!(stats.dropped_frames, 24_000);

    let out = pull(&source, 48_000);
    assert_eq!(out.len(), 96_000);
    for (frame, pair) in out.chunks_exact(2).enumerate() {
        let expected = (24_000 + frame) as f32 * 1e-5;
        assert!((pair[0] - expected).abs() <= 1e-6, "L of frame {frame}: {}", pair[0]);
        assert!((pair[1] + expected).abs() <= 1e-6, "R of frame {frame}: {}", pair[1]);
    }
}

// ---- G-9 追いつき ------------------------------------------------------------------------------------

#[test]
fn catch_up_drops_stale_audio_when_latency_exceeds_limit() {
    let source = mk(48_000, 1);
    let total = 24_000usize; // 500ms
    push_in_chunks(&source, &ramp_mono(0, total, 1e-5), 48_000, 1, GUEST_AUDIO_MAX_CHUNK_FRAMES);
    assert_eq!(source.stats().dropped_frames, 0);

    let out = pull(&source, 480); // 10ms
    assert_eq!(out.len(), 480);

    // requested(480) + 80ms(3840) = 4320 まで詰め、最古側を捨てる。
    let kept = 480 + PREBUFFER_48K;
    let dropped = total - kept;
    let stats = source.stats();
    assert_eq!(stats.dropped_frames, dropped as u64);
    assert_eq!(stats.buffered_frames, PREBUFFER_48K);
    assert_eq!(out, ramp_mono(dropped, 480, 1e-5));
}

#[test]
fn large_read_request_is_not_trimmed_by_catch_up() {
    let source = mk(48_000, 1);
    let total = 48_000usize;
    push_in_chunks(&source, &ramp_mono(0, total, 1e-5), 48_000, 1, GUEST_AUDIO_MAX_CHUNK_FRAMES);
    assert_eq!(source.stats().buffered_frames, total);

    let out = pull(&source, total);
    assert_eq!(out, ramp_mono(0, total, 1e-5));
    let stats = source.stats();
    assert_eq!(stats.dropped_frames, 0);
    assert_eq!(stats.underruns, 0);
}

// ---- clear ---------------------------------------------------------------------------------------------

#[test]
fn clear_empties_ring_and_resets_priming_and_resampler() {
    // プライミング
    let source = mk(48_000, 1);
    push_ok(&source, &vec![0.4f32; 4000], 48_000, 1);
    assert_eq!(pull(&source, 100).len(), 100);
    source.clear();
    assert_eq!(source.stats().buffered_frames, 0);
    push_ok(&source, &vec![0.4f32; 100], 48_000, 1);
    assert_eq!(pull(&source, 50), vec![0.0f32; 50], "must re-prime after clear");
    assert_eq!(source.stats().buffered_frames, 100);

    // リサンプラ状態: clear 後の出力は、新品のソースと一致する。
    let signal = sine_stereo(4410, 44_100.0);
    let reused = mk(48_000, 2);
    push_ok(&reused, &sine_stereo(441, 44_100.0).iter().map(|v| v * -1.0).collect::<Vec<_>>(), 44_100, 2);
    reused.clear();
    assert_eq!(reused.stats().buffered_frames, 0);
    push_ok(&reused, &signal, 44_100, 2);

    let fresh = mk(48_000, 2);
    push_ok(&fresh, &signal, 44_100, 2);

    let reused_frames = reused.stats().buffered_frames;
    let fresh_frames = fresh.stats().buffered_frames;
    assert_eq!(reused_frames, fresh_frames);
    let reused_out = pull(&reused, reused_frames);
    let fresh_out = pull(&fresh, fresh_frames);
    for (index, (a, b)) in reused_out.iter().zip(fresh_out.iter()).enumerate() {
        assert!((a - b).abs() <= 1e-6, "sample {index}: reused {a}, fresh {b}");
    }
}

// ---- G-10 read 契約 ---------------------------------------------------------------------------------------

#[test]
fn audio_capture_trait_reports_format_and_exact_length() {
    let mut stereo = match GuestAudioSource::new("Remote Guest", 48_000, 2) {
        Ok(source) => source,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(stereo.name(), "Remote Guest");
    assert_eq!(stereo.sample_rate(), 48_000);
    assert_eq!(stereo.channels(), 2);
    // 空・未プライムでも長さはちょうど frames * channels。
    for frames in [0usize, 1, 7, 480, 5000] {
        match stereo.read_samples(frames) {
            Ok(samples) => assert_eq!(samples.len(), frames * 2, "frames={frames}"),
            Err(error) => panic!("read_samples({frames}) failed: {error}"),
        }
    }
    match stereo.read_samples(0) {
        Ok(samples) => assert!(samples.is_empty()),
        Err(error) => panic!("{error}"),
    }

    let mut mono = match GuestAudioSource::new("mono", 44_100, 1) {
        Ok(source) => source,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(mono.sample_rate(), 44_100);
    assert_eq!(mono.channels(), 1);
    let _ = mono.push_interleaved(&vec![0.1f32; 5000], 44_100, 1);
    for frames in [0usize, 3, 4000, 9000] {
        match mono.read_samples(frames) {
            Ok(samples) => assert_eq!(samples.len(), frames, "frames={frames}"),
            Err(error) => panic!("read_samples({frames}) failed: {error}"),
        }
    }
}

// ---- G-11 並行性 -------------------------------------------------------------------------------------------

#[test]
fn clones_share_one_ring_across_threads_without_loss() {
    let source = mk(48_000, 2);
    let producer_source = source.clone();
    let consumer_source = source.clone();
    let producer_done = Arc::new(AtomicBool::new(false));
    let consumer_flag = Arc::clone(&producer_done);
    let (tx, rx) = mpsc::channel::<(&'static str, u64)>();
    let producer_tx = tx.clone();
    let consumer_tx = tx;

    // 全ての push フレームは非ゼロ。無音パディングと実データを区別できる。
    let producer = std::thread::spawn(move || {
        let chunk = vec![0.5f32; 480 * 2];
        let mut pushed = 0u64;
        for _ in 0..2000 {
            match producer_source.push_interleaved(&chunk, 48_000, 2) {
                Ok(frames) => pushed += frames as u64,
                Err(error) => panic!("push failed: {error}"),
            }
        }
        producer_done.store(true, Ordering::SeqCst);
        let _ = producer_tx.send(("producer", pushed));
    });
    let consumer = std::thread::spawn(move || {
        let mut reader = consumer_source;
        let mut real_frames = 0u64;
        while !consumer_flag.load(Ordering::SeqCst) {
            match reader.read_samples(256) {
                Ok(samples) => {
                    assert_eq!(samples.len(), 512);
                    real_frames += samples.chunks_exact(2).filter(|f| f[0] != 0.0).count() as u64;
                }
                Err(error) => panic!("read failed: {error}"),
            }
        }
        let _ = consumer_tx.send(("consumer", real_frames));
    });

    let mut pushed = None;
    let mut read = None;
    for _ in 0..2 {
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(("producer", value)) => pushed = Some(value),
            Ok(("consumer", value)) => read = Some(value),
            Ok(_) => unreachable!(),
            Err(_) => panic!("deadlock or panic: worker did not finish within 30s"),
        }
    }
    assert!(producer.join().is_ok(), "producer panicked");
    assert!(consumer.join().is_ok(), "consumer panicked");

    let (pushed, read) = match (pushed, read) {
        (Some(p), Some(r)) => (p, r),
        _ => panic!("missing worker result"),
    };
    let stats = source.stats();
    assert_eq!(pushed, 2000 * 480);
    assert_eq!(
        read + stats.buffered_frames as u64 + stats.dropped_frames,
        pushed,
        "read {read} + buffered {} + dropped {} must equal pushed {pushed}",
        stats.buffered_frames,
        stats.dropped_frames
    );
}

#[test]
fn slow_consumer_stays_bounded_after_many_pushes() {
    let source = mk(48_000, 1);
    let chunk = vec![0.1f32; 480];
    for round in 0..10_000u32 {
        push_ok(&source, &chunk, 48_000, 1);
        if round % 997 == 0 {
            assert!(source.stats().buffered_frames <= source.capacity_frames());
        }
    }
    let stats = source.stats();
    assert!(stats.buffered_frames <= source.capacity_frames());
    assert_eq!(stats.buffered_frames, source.capacity_frames());
    assert_eq!(stats.dropped_frames, 10_000 * 480 - source.capacity_frames() as u64);
}

// ---- AudioMixer 統合 ---------------------------------------------------------------------------------------------

#[test]
fn guest_source_feeds_three_buses_and_selected_record_tracks() {
    let mut mixer = AudioMixer::new(48_000, 2);
    add_to_mixer(&mut mixer, routed_config("g", BusRouting::all(), 0.0, 0b100010));

    let source = mk(48_000, 2);
    push_ok(&source, &vec![0.5f32; 4800 * 2], 48_000, 2); // 100ms
    let pcm = pull(&source, 480);
    assert_eq!(pcm.len(), 960);

    let (outputs, tracks) = match mixer.mix_with_record_tracks(&[("g", pcm.as_slice())], 63) {
        Ok(result) => result,
        Err(error) => panic!("mix failed: {error}"),
    };
    assert_all_close(&outputs.monitor, 0.5, 1e-3, "monitor");
    assert_all_close(&outputs.stream, 0.5, 1e-3, "stream");
    assert_all_close(&outputs.record, 0.5, 1e-3, "record");

    assert_eq!(tracks.len(), 6);
    for (index, track) in tracks.iter().enumerate() {
        let number = index + 1;
        if number == 2 || number == 6 {
            assert_all_close(track, 0.5, 1e-3, &format!("track {number}"));
        } else {
            assert_all_close(track, 0.0, 0.0, &format!("track {number}"));
        }
    }
}

#[test]
fn two_guest_sources_route_mute_and_gain_independently() {
    let mut mixer = AudioMixer::new(48_000, 2);
    add_to_mixer(
        &mut mixer,
        routed_config(
            "a",
            BusRouting { monitor: false, stream: true, record: false },
            0.0,
            1,
        ),
    );
    add_to_mixer(&mut mixer, routed_config("b", BusRouting::all(), -6.0206, 1));

    let a = mk(48_000, 2);
    let b = mk(48_000, 2);
    push_ok(&a, &vec![0.2f32; 4800 * 2], 48_000, 2);
    push_ok(&b, &vec![0.4f32; 4800 * 2], 48_000, 2);

    let pcm_a = pull(&a, 480);
    let pcm_b = pull(&b, 480);
    let outputs = match mixer.mix(&[("a", pcm_a.as_slice()), ("b", pcm_b.as_slice())]) {
        Ok(outputs) => outputs,
        Err(error) => panic!("mix failed: {error}"),
    };
    // B は -6.02dB で 0.4 → 0.2。A は stream のみ。
    assert_all_close(&outputs.monitor, 0.2, 1e-3, "monitor = B only");
    assert_all_close(&outputs.stream, 0.4, 1e-3, "stream = A + B");
    assert_all_close(&outputs.record, 0.2, 1e-3, "record = B only");

    // A をミュートしても B のルーティングとゲインは変わらない。
    if let Err(error) = mixer.set_muted("a", true) {
        panic!("set_muted failed: {error}");
    }
    let pcm_a = pull(&a, 480);
    let pcm_b = pull(&b, 480);
    let outputs = match mixer.mix(&[("a", pcm_a.as_slice()), ("b", pcm_b.as_slice())]) {
        Ok(outputs) => outputs,
        Err(error) => panic!("mix failed: {error}"),
    };
    assert_all_close(&outputs.monitor, 0.2, 1e-3, "monitor after muting A");
    assert_all_close(&outputs.stream, 0.2, 1e-3, "stream after muting A");
    assert_all_close(&outputs.record, 0.2, 1e-3, "record after muting A");
}
