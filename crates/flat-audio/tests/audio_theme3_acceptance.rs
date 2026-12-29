use flat_audio::{AudioBus, AudioMixer};
use flat_core::{AudioSourceConfig, AudioSourceKind, BusRouting, DspPreset};

const SOURCE: &str = "source";
const EPSILON: f32 = 2e-6;

fn source(id: &str) -> AudioSourceConfig {
    AudioSourceConfig {
        kind: AudioSourceKind::Virtual,
        dsp_preset: DspPreset::Off,
        limiter_enabled: false,
        buses: BusRouting::all(),
        ..AudioSourceConfig::new(id, id)
    }
}

fn mixer(rate: u32, channels: u16, config: AudioSourceConfig) -> AudioMixer {
    let mut mixer = AudioMixer::new(rate, channels);
    mixer.add_source(config).unwrap();
    mixer
}

fn assert_samples(actual: &[f32], expected: &[f32], context: &str) {
    assert_eq!(actual.len(), expected.len(), "{context}");
    for (index, (&actual, &expected)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (actual - expected).abs() <= EPSILON,
            "{context}, sample {index}: expected {expected}, got {actual}"
        );
    }
}

#[test]
fn impulse_delay_is_frame_exact_across_sample_rates_channels_and_uneven_blocks() {
    for rate in [8_000, 44_100, 48_000, 192_000] {
        for channels in [1, 2, 8] {
            for ms in [6, 2000] {
                let delay = ((u64::from(rate) * ms) / 1000) as usize;
                let mut mixer = mixer(
                    rate,
                    channels,
                    AudioSourceConfig {
                        sync_offset_ms: if ms == 6 { 6 } else { 2000 },
                        ..source(SOURCE)
                    },
                );
                let channels = usize::from(channels);
                let impulse: Vec<_> = (1..=channels).map(|ch| ch as f32 / 32.0).collect();
                let total = delay + 8;
                let mut frame = 0;
                for frames in [7, 63, 257].into_iter().cycle() {
                    let frames = frames.min(total - frame);
                    let mut input = vec![0.0; frames * channels];
                    if frame == 0 {
                        input[..channels].copy_from_slice(&impulse);
                    }
                    let output = mixer.process_source(SOURCE, &input).unwrap();
                    assert_eq!(output.len(), input.len());
                    let mut expected = vec![0.0; input.len()];
                    if (frame..frame + frames).contains(&delay) {
                        let sample = (delay - frame) * channels;
                        expected[sample..sample + channels].copy_from_slice(&impulse);
                    }
                    assert_eq!(output, expected, "{rate} Hz, {channels} channels, {ms} ms, block at frame {frame}, delay {delay}");
                    frame += frames;
                    if frame == total {
                        break;
                    }
                }
            }
        }
    }
}

#[test]
fn delay_and_eq_run_once_before_bus_and_record_track_fanout_with_source_isolation() {
    let mut mixer = mixer(
        44_100,
        2,
        AudioSourceConfig {
            sync_offset_ms: 6,
            eq_mid_db: 6.0,
            record_tracks: 0b101,
            ..source("corrected")
        },
    );
    mixer
        .add_source(AudioSourceConfig {
            record_tracks: 0b011,
            ..source("dry")
        })
        .unwrap();
    let mut eq_only = AudioMixer::new(44_100, 2);
    eq_only
        .add_source(AudioSourceConfig {
            eq_mid_db: 6.0,
            ..source(SOURCE)
        })
        .unwrap();

    let mut corrected_input = [0.0; 2 * 330];
    corrected_input[..2].copy_from_slice(&[0.25, -0.125]);
    let mut dry_input = [0.0; 2 * 330];
    dry_input[4..6].copy_from_slice(&[-0.125, 0.25]);
    dry_input[120..122].copy_from_slice(&[0.125, 0.0]);
    let eq_impulse = eq_only.process_source(SOURCE, &corrected_input).unwrap();
    assert!(
        (eq_impulse[0] - corrected_input[0]).abs() > EPSILON,
        "EQ must affect the corrected source"
    );

    let mut corrected = [0.0; 2 * 330];
    corrected[528..].copy_from_slice(&eq_impulse[..132]);
    let combined: Vec<_> = corrected
        .iter()
        .zip(dry_input)
        .map(|(a, b)| a + b)
        .collect();

    let mut start = 0;
    for end in [14, 140, 514, 660] {
        let (buses, tracks) = mixer
            .mix_with_record_tracks(
                &[
                    ("corrected", &corrected_input[start..end]),
                    ("dry", &dry_input[start..end]),
                ],
                0b111,
            )
            .unwrap();
        for bus in [AudioBus::Monitor, AudioBus::Stream, AudioBus::Record] {
            assert_samples(
                buses.bus(bus),
                &combined[start..end],
                &format!("{bus:?} at sample {start}"),
            );
        }
        assert_eq!(tracks.len(), 3);
        assert_samples(&tracks[0], &combined[start..end], "shared record track");
        assert_eq!(tracks[1], dry_input[start..end], "dry-only record track");
        assert_samples(
            &tracks[2],
            &corrected[start..end],
            "corrected-only record track",
        );
        start = end;
    }
}

fn stereo_signal(frame: usize, channel: usize) -> f32 {
    if frame < 97 {
        return 0.0;
    }
    let sample = ((frame * (37 + channel * 16) + channel * 19) % 127) as f32;
    (sample - 63.0) / 256.0
}

fn run_delay_block(
    mixer: &mut AudioMixer,
    frame: &mut usize,
    frames: usize,
    mut expected_taps: impl FnMut(usize) -> (usize, usize, f32),
) {
    let mut input = Vec::with_capacity(frames * 2);
    let mut expected = Vec::with_capacity(input.capacity());
    for index in *frame..*frame + frames {
        let (from, to, weight) = expected_taps(index);
        for channel in 0..2 {
            input.push(stereo_signal(index, channel));
            let tap = |delay| {
                index
                    .checked_sub(delay)
                    .map_or(0.0, |i| stereo_signal(i, channel))
            };
            expected.push(tap(from) * (1.0 - weight) + tap(to) * weight);
        }
    }

    let actual = mixer.process_source(SOURCE, &input).unwrap();
    assert_samples(
        &actual,
        &expected,
        &format!("live delay at frame {}", *frame),
    );
    *frame += frames;
}

#[test]
fn live_delay_edits_crossfade_over_10ms_and_coalesce_rapid_updates() {
    const RAMP: usize = 80;
    let mut cold = mixer(
        8_000,
        2,
        AudioSourceConfig {
            sync_offset_ms: 6,
            ..source(SOURCE)
        },
    );
    let cold_output = cold.process_source(SOURCE, &[0.25; 100]).unwrap();
    assert_eq!(
        &cold_output[..96],
        &[0.0; 96],
        "cold-start dry signal leaked"
    );
    assert_eq!(&cold_output[96..], &[0.25; 4]);

    let mut live = mixer(8_000, 2, source(SOURCE));
    let mut frame = 0;
    run_delay_block(&mut live, &mut frame, 97, |_| (0, 0, 1.0));
    for (ms, from, to) in [(3, 0, 24), (7, 24, 56), (0, 56, 0)] {
        live.source_mut(SOURCE).unwrap().config.sync_offset_ms = ms;
        let start = frame;
        for frames in [7, 63, 17] {
            run_delay_block(&mut live, &mut frame, frames, |index| {
                let weight = ((index - start + 1) as f32 / RAMP as f32).min(1.0);
                (from, to, weight)
            });
        }
    }

    // The first ramp must finish before the last of the pending edits starts.
    let start = frame;
    live.source_mut(SOURCE).unwrap().config.sync_offset_ms = 6;
    run_delay_block(&mut live, &mut frame, 4, |i| {
        (0, 48, (i - start + 1) as f32 / RAMP as f32)
    });
    for ms in [1, 3, 6, 4, 9, 7] {
        live.source_mut(SOURCE).unwrap().config.sync_offset_ms = ms;
        run_delay_block(&mut live, &mut frame, 5, |i| {
            (0, 48, (i - start + 1) as f32 / RAMP as f32)
        });
    }
    let elapsed = frame - start;
    run_delay_block(&mut live, &mut frame, 2 * RAMP - elapsed + 17, |index| {
        let step = index - start;
        if step < RAMP {
            (0, 48, (step + 1) as f32 / RAMP as f32)
        } else {
            (48, 56, (((step - RAMP) + 1) as f32 / RAMP as f32).min(1.0))
        }
    });
}

#[test]
fn zero_delay_and_zero_eq_preserve_clean_pcm_and_ignore_empty_or_partial_frames() {
    let mut dry = mixer(48_000, 2, source(SOURCE));
    let pcm = [0.25_f32, -0.5, -0.125, 0.375, 0.0, 0.75, 0.0625, -0.25];
    let actual = dry.process_source(SOURCE, &pcm).unwrap();
    assert_eq!(
        actual.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
        pcm.map(f32::to_bits)
    );
    dry.source_mut(SOURCE).unwrap().config.eq_mid_db = 0.04;
    let eq_pcm = dry.process_source(SOURCE, &pcm).unwrap();
    assert!(
        eq_pcm
            .iter()
            .zip(pcm)
            .any(|(wet, dry)| (wet - dry).abs() > EPSILON),
        "0.04 dB EQ was bypassed"
    );

    let config = AudioSourceConfig {
        sync_offset_ms: 1,
        eq_high_db: 6.0,
        ..source(SOURCE)
    };
    let mut reference = mixer(8_000, 2, config.clone());
    let mut interrupted = mixer(8_000, 2, config);
    let input = [0.25, -0.125].repeat(32);
    let expected = reference.process_source(SOURCE, &input).unwrap();
    assert!(interrupted.process_source(SOURCE, &[]).unwrap().is_empty());
    let partial = interrupted.process_source(SOURCE, &[f32::NAN]).unwrap();
    assert_eq!(partial, [0.0]);
    let first = interrupted.process_source(SOURCE, &input[..26]).unwrap();
    assert_eq!(first, expected[..26]);

    let mut uneven = input[26..40].to_vec();
    uneven.push(f32::from_bits(1));
    let output = interrupted.process_source(SOURCE, &uneven).unwrap();
    assert_eq!(output.len(), uneven.len());
    assert_eq!(output[..14], expected[26..40]);
    assert_eq!(output[14], 0.0, "incomplete sample must still be sanitized");
    assert!(interrupted.process_source(SOURCE, &[]).unwrap().is_empty());
    assert_eq!(
        interrupted.process_source(SOURCE, &input[40..]).unwrap(),
        expected[40..]
    );
}

fn energy(samples: &[f32]) -> f64 {
    samples
        .iter()
        .map(|&sample| f64::from(sample).powi(2))
        .sum()
}

#[test]
fn rbj_eq_frequency_response_matches_120hz_1khz_and_8khz_targets() {
    const RATE: u32 = 48_000;
    const MEASURE_FROM: usize = 24_000;
    for (hz, boost, target_db) in [
        (120.0, [6.0, 0.0, 0.0], 3.0),
        (1000.0, [0.0, 6.0, 0.0], 6.0),
        (8000.0, [0.0, 0.0, 6.0], 3.0),
    ] {
        let mut mixer = mixer(
            RATE,
            1,
            AudioSourceConfig {
                eq_low_db: boost[0],
                eq_mid_db: boost[1],
                eq_high_db: boost[2],
                ..source(SOURCE)
            },
        );
        let input: Vec<_> = (0..RATE)
            .map(|i| {
                let phase = std::f64::consts::TAU * hz * f64::from(i) / f64::from(RATE);
                (0.1 * phase.sin()) as f32
            })
            .collect();
        let wet = mixer.process_source(SOURCE, &input).unwrap();
        let measured_db =
            10.0 * (energy(&wet[MEASURE_FROM..]) / energy(&input[MEASURE_FROM..])).log10();
        assert!(
            (measured_db - target_db).abs() <= 0.2,
            "{hz} Hz: expected {target_db} ± 0.2 dB, got {measured_db} dB"
        );
    }
}

#[test]
fn mute_and_format_reset_clear_history_and_malformed_inputs_produce_no_subnormals_or_leakage() {
    let config = AudioSourceConfig {
        sync_offset_ms: 6,
        eq_low_db: 6.0,
        ..source(SOURCE)
    };
    for process_while_muted in [false, true] {
        let mut mixer = mixer(8_000, 2, config.clone());
        mixer.process_source(SOURCE, &[0.25; 256]).unwrap();
        assert!(mixer.source_meter(SOURCE).unwrap().rms_db > -40.0);
        mixer.set_muted(SOURCE, true).unwrap();
        let muted_meter = mixer.source_meter(SOURCE).unwrap();
        assert!(
            muted_meter.rms_db <= -119.0 && muted_meter.peak_db <= -119.0,
            "mute must reset the meter immediately"
        );
        if process_while_muted {
            assert_eq!(
                mixer.process_source(SOURCE, &[0.5; 128]).unwrap(),
                [0.0; 128]
            );
        }
        mixer.set_muted(SOURCE, false).unwrap();
        assert_eq!(
            mixer.process_source(SOURCE, &[0.0; 256]).unwrap(),
            [0.0; 256],
            "pre-mute audio leaked"
        );
    }

    // Move the same public DSP state into a mixer with a different input format.
    for (rate, channels) in [(8_000, 1), (48_000, 2)] {
        let mut previous = mixer(8_000, 2, config.clone());
        previous.process_source(SOURCE, &[0.25; 256]).unwrap();
        let mut next = mixer(rate, channels, config.clone());
        std::mem::swap(
            &mut previous.source_mut(SOURCE).unwrap().dsp,
            &mut next.source_mut(SOURCE).unwrap().dsp,
        );
        let delay = (rate * 6 / 1000) as usize * usize::from(channels);
        let mut input = vec![0.0; delay + usize::from(channels)];
        input[0] = 0.25;
        let wet = next.process_source(SOURCE, &input).unwrap();
        assert!(
            wet[..delay].iter().all(|&sample| sample == 0.0),
            "history survived {rate} Hz / {channels} channels"
        );
        assert!(
            wet[delay].abs() > EPSILON,
            "format change altered the cold-start delay"
        );
    }

    let mut eq = mixer(
        48_000,
        2,
        AudioSourceConfig {
            eq_low_db: 12.0,
            eq_mid_db: -12.0,
            eq_high_db: 12.0,
            ..source(SOURCE)
        },
    );
    let mut malformed = [0.0; 14];
    for (frame, value) in [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::MAX,
        f32::MIN,
        0.25,
        f32::from_bits(1),
    ]
    .into_iter()
    .enumerate()
    {
        malformed[frame * 2] = value;
    }
    let initial = eq.process_source(SOURCE, &malformed).unwrap();
    let tail = eq.process_source(SOURCE, &vec![0.0; 48_000 * 2]).unwrap();
    assert!(
        initial[10].abs() > EPSILON,
        "left-channel signal disappeared"
    );
    assert!(
        tail.iter().step_by(2).any(|sample| sample.abs() > EPSILON),
        "missing EQ decay to check"
    );
    for (index, sample) in initial.into_iter().chain(tail).enumerate() {
        assert!(
            sample.is_finite() && !sample.is_subnormal(),
            "unsafe output at sample {index}: {sample}"
        );
        if index % 2 == 1 {
            assert_eq!(
                sample, 0.0,
                "left-channel excitation leaked to right at sample {index}"
            );
        }
    }
}
