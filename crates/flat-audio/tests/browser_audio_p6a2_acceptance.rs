use flat_audio::{
    AudioError, AudioMixer, BrowserAudioConverter, BrowserBusInput, BusOutputs, SoundboardPlayer,
};
use flat_core::BrowserAudioRouting::{self, Disabled, Monitor, Record, Stream};

type MixResult = Result<(BusOutputs, Vec<Vec<f32>>), AudioError>;
type BrowserMix = fn(
    &mut AudioMixer,
    &[(&str, &[f32])],
    u8,
    &mut SoundboardPlayer,
    usize,
    &[BrowserBusInput<'_>],
) -> MixResult;

fn bits(samples: &[f32]) -> Vec<u32> {
    samples.iter().map(|value| value.to_bits()).collect()
}

fn assert_bus(output: &BusOutputs, routing: BrowserAudioRouting, expected: &[f32]) {
    for (target, samples) in [
        (Monitor, &output.monitor),
        (Stream, &output.stream),
        (Record, &output.record),
    ] {
        if routing == target {
            assert_eq!(bits(samples), bits(expected), "{target:?}");
        } else {
            assert_eq!(bits(samples), vec![0; expected.len()], "{target:?}");
        }
    }
}

#[test]
fn browser_pcm_routes_exclusively_and_sums_before_bus_finish() {
    let mix: BrowserMix = AudioMixer::mix_with_browser_audio;
    let pcm = [0.25, -0.125, -0.25, 0.125];
    for routing in [Disabled, Monitor, Stream, Record] {
        for mask in [0, 0b10100] {
            let mut mixer = AudioMixer::new(48_000, 2);
            let mut player = SoundboardPlayer::default();
            let (output, tracks) = mix(
                &mut mixer,
                &[],
                mask,
                &mut player,
                2,
                &[BrowserBusInput {
                    routing,
                    samples: &pcm,
                }],
            )
            .expect("route browser PCM");
            assert_bus(&output, routing, &pcm);
            let (_, empty_tracks) =
                mix(&mut mixer, &[], mask, &mut player, 2, &[]).expect("existing track layout");
            assert_eq!(tracks.len(), empty_tracks.len());
            let nonzero: Vec<_> = tracks
                .iter()
                .filter(|track| bits(track).iter().any(|&value| value != 0))
                .collect();
            if routing == Record && mask != 0 {
                assert_eq!(nonzero.len(), 1);
                assert_eq!(bits(nonzero[0]), bits(&pcm));
            } else {
                assert!(nonzero.is_empty());
            }
        }
    }

    let mut mixer = AudioMixer::new(48_000, 2);
    let mut player = SoundboardPlayer::default();
    let (output, _) = mix(
        &mut mixer,
        &[],
        0,
        &mut player,
        2,
        &[
            BrowserBusInput {
                routing: Monitor,
                samples: &[0.75, -0.75],
            },
            BrowserBusInput {
                routing: Monitor,
                samples: &[0.75, -0.75, f32::NAN, f32::INFINITY],
            },
            BrowserBusInput {
                routing: Monitor,
                samples: &[0.5],
            },
            BrowserBusInput {
                routing: Monitor,
                samples: &[0.5; 6],
            },
        ],
    )
    .expect("malformed input must not fail the mix");
    assert_bus(&output, Monitor, &[1.0, -1.0, 0.0, 0.0]);

    let ordinary = [0.125, -0.25, 0.25, -0.125];
    let inputs = [("ordinary", ordinary.as_slice())];
    let mut legacy = AudioMixer::new(48_000, 2);
    let mut extended = AudioMixer::new(48_000, 2);
    // Use the same ordinary input on both mixers and preserve their track layout.
    let (old, old_tracks) = legacy
        .mix_with_soundboard(&inputs, 0b10100, &mut SoundboardPlayer::default(), 2)
        .expect("legacy mix");
    let (new, new_tracks) = mix(
        &mut extended,
        &inputs,
        0b10100,
        &mut SoundboardPlayer::default(),
        2,
        &[],
    )
    .expect("empty browser list");
    for (left, right) in [
        (&old.monitor, &new.monitor),
        (&old.stream, &new.stream),
        (&old.record, &new.record),
    ] {
        assert_eq!(bits(left), bits(right));
    }
    assert_eq!(
        old_tracks
            .iter()
            .map(|track| bits(track))
            .collect::<Vec<_>>(),
        new_tracks
            .iter()
            .map(|track| bits(track))
            .collect::<Vec<_>>()
    );
}

#[test]
fn browser_audio_conversion_preserves_channels_and_resets_history() {
    for (rate, channels) in [(0, 2), (48_000, 0), (48_000, 9)] {
        assert!(BrowserAudioConverter::new(rate, channels).is_err());
    }
    let pcm = [0.0, 0.5, 0.5, -0.5, -0.5, -0.5, 0.75, 0.25, 0.25, -0.5];
    let mut stereo = BrowserAudioConverter::new(48_000, 2).expect("48 kHz stereo");
    stereo.push(&[1.0, 1.0, 1.0]); // Discard the whole odd-length block.
    stereo.push(&pcm);
    assert_eq!(bits(&stereo.pull(5)), bits(&pcm));

    let mut mono = BrowserAudioConverter::new(24_000, 1).expect("24 kHz mono");
    mono.push(&pcm);
    assert_eq!(bits(&mono.pull(4)), bits(&[0.25, -0.5, -0.125, 0.0]));

    let mut continuous = BrowserAudioConverter::new(96_000, 4).expect("96 kHz, four channels");
    let mut split = BrowserAudioConverter::new(96_000, 4).expect("split conversion");
    continuous.push(&pcm);
    let entire = continuous.pull(9);
    assert_eq!(
        bits(&entire[..12]),
        bits(&[0.0, 0.5, 0.0, 0.0, 0.25, 0.0, 0.0, 0.0, 0.5, -0.5, 0.0, 0.0,])
    );
    split.push(&pcm[..2]);
    let mut pieces = split.pull(1);
    split.push(&pcm[2..6]);
    pieces.extend(split.pull(4));
    split.push(&pcm[6..]);
    pieces.extend(split.pull(4));
    assert_eq!(bits(&pieces), bits(&entire));

    continuous.reset();
    continuous.push(&[-0.75, 0.25]);
    assert_eq!(
        bits(&continuous.pull(2)),
        bits(&[-0.75, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0])
    );
    continuous.push(&[0.75, -0.25]);
    assert_eq!(bits(&continuous.pull(1)), bits(&[0.75, -0.25, 0.0, 0.0]));

    let mut bounded = BrowserAudioConverter::new(48_000, 8).expect("eight channels");
    bounded.push(&[0.5, -0.5]);
    bounded.push(&vec![0.25; 3_840 * 2]);
    let samples = bounded.pull(3_841);
    assert_eq!(samples.len(), 3_841 * 8);
    for frame in samples[..3_840 * 8].chunks_exact(8) {
        assert_eq!(
            bits(frame),
            bits(&[0.25, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0])
        );
    }
    assert_eq!(bits(&samples[3_840 * 8..]), vec![0; 8]);
}
