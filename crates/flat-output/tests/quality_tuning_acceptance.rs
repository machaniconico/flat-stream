use flat_core::{
    ColorMetadataMode::{Auto as AutoColor, Bt709},
    H264Profile::{Baseline, High, Main},
    NvencMultipass::{Disabled, Fullres, Qres},
    RateControlMode::{Cbr, Cqp, Vbr},
    RecordFormat,
    VideoCodec::{self, Av1, Vp9, H264, H265},
    VideoEncoderKind::{self, Amf, Auto, Nvenc, Qsv, Vaapi, VideoToolbox, X264},
};
use flat_output::{FfmpegConfig, FfmpegOutput, OutputError};

const LATENCY: [&str; 2] = ["realtime_ultra", "low_latency"];
const COLOR: [&str; 8] = [
    "-colorspace",
    "bt709",
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
    "-color_range",
    "tv",
];
const NATIVE_BT709: &str = "scale=iw:ih:out_color_matrix=bt709:out_range=tv,setsar=1,setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709";
const SCALED_BT709: &str = "scale=1920:1080:out_color_matrix=bt709:out_range=tv,setsar=1,setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709";
const VAAPI_BT709: &str = "scale=1920:1080:out_color_matrix=bt709:out_range=tv,setsar=1,setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709,format=nv12,hwupload";
const OWNED: [&str; 23] = [
    "-vf",
    "-filter",
    "-filter_script",
    "-filter_complex",
    "-filter_complex_script",
    "-lavfi",
    "-s",
    "-aspect",
    "-pix_fmt",
    "-profile",
    "-bf",
    "-coder",
    "-8x8dct",
    "-multipass",
    "-rc-lookahead",
    "-spatial-aq",
    "-spatial_aq",
    "-temporal-aq",
    "-temporal_aq",
    "-colorspace",
    "-color_primaries",
    "-color_trc",
    "-color_range",
];

#[derive(Clone, Copy)]
enum Reordering {
    Count,
    DisableOnly,
    Omit,
}

use Reordering::{Count, DisableOnly, Omit};

const ENCODERS: [(VideoCodec, VideoEncoderKind, &str, Reordering, Option<&str>); 18] = [
    (H264, X264, "libx264", Count, Some("yuv420p")),
    (H265, X264, "libx265", Count, Some("yuv420p")),
    (Av1, X264, "libsvtav1", Omit, Some("yuv420p")),
    (Vp9, X264, "libvpx-vp9", Omit, Some("yuv420p")),
    (H264, Nvenc, "h264_nvenc", Count, Some("yuv420p")),
    (H265, Nvenc, "hevc_nvenc", Count, Some("yuv420p")),
    (Av1, Nvenc, "av1_nvenc", Count, Some("yuv420p")),
    (H264, Amf, "h264_amf", Count, Some("nv12")),
    (H265, Amf, "hevc_amf", Omit, Some("nv12")),
    (Av1, Amf, "av1_amf", Count, Some("nv12")),
    (H264, Qsv, "h264_qsv", Count, Some("nv12")),
    (H265, Qsv, "hevc_qsv", Count, Some("nv12")),
    (Av1, Qsv, "av1_qsv", Count, Some("nv12")),
    (H264, Vaapi, "h264_vaapi", Count, None),
    (H265, Vaapi, "hevc_vaapi", Count, None),
    (Av1, Vaapi, "av1_vaapi", Count, None),
    (
        H264,
        VideoToolbox,
        "h264_videotoolbox",
        DisableOnly,
        Some("nv12"),
    ),
    (
        H265,
        VideoToolbox,
        "hevc_videotoolbox",
        DisableOnly,
        Some("nv12"),
    ),
];

fn base(codec: VideoCodec, encoder: VideoEncoderKind) -> FfmpegConfig {
    FfmpegConfig {
        video_codec: codec,
        encoder,
        preset: "veryfast".into(),
        ..FfmpegConfig::new(3840, 2160, 30)
    }
}

fn invalid<T>(result: Result<T, OutputError>, fragments: &[&str]) -> String {
    match result {
        Err(OutputError::InvalidConfig(message)) => {
            for fragment in fragments {
                assert!(
                    message.contains(fragment),
                    "missing {fragment:?} in {message:?}"
                );
            }
            message
        }
        Err(other) => panic!("expected InvalidConfig, got {other:?}"),
        Ok(_) => panic!("expected InvalidConfig containing {fragments:?}"),
    }
}

#[test]
fn h264_profile_and_b_frames_follow_encoder_and_latency_precedence() {
    for (encoder, baseline, high, main) in [
        (
            X264,
            "baseline",
            &["-coder", "cabac", "-8x8dct", "1"][..],
            &["-coder", "cabac"][..],
        ),
        (Nvenc, "baseline", &[][..], &[][..]),
        (Amf, "constrained_baseline", &[][..], &[][..]),
        (Qsv, "baseline", &[][..], &[][..]),
        (Vaapi, "constrained_baseline", &[][..], &[][..]),
        (VideoToolbox, "baseline", &[][..], &[][..]),
    ] {
        for (profile, token, tools) in [
            (High, "high", high),
            (Main, "main", main),
            (Baseline, baseline, &[][..]),
        ] {
            let config = FfmpegConfig {
                h264_profile: Some(profile),
                b_frames: Some(3),
                ..base(H264, encoder)
            };
            let mut expected = vec!["-profile:v", token];
            expected.extend_from_slice(tools);
            if profile == Baseline {
                expected.extend(["-bf", "0"]);
            } else if encoder != VideoToolbox {
                expected.extend(["-bf", "3"]);
            }
            assert_eq!(
                config.video_quality_tuning_args().unwrap(),
                expected,
                "{encoder:?} / {profile:?}"
            );
            assert_eq!(config.b_frames, Some(3));
        }
    }

    for (codec, encoder, name, policy, _) in ENCODERS {
        let default = base(codec, encoder);
        for (preset, latency) in [("veryfast", false), (LATENCY[0], true), (LATENCY[1], true)] {
            let default = FfmpegConfig {
                preset: preset.into(),
                ..default.clone()
            };
            let forced = match policy {
                Count | DisableOnly if latency => &["-bf", "0"][..],
                _ => &[],
            };
            assert_eq!(
                default.video_quality_tuning_args().unwrap(),
                forced,
                "{name} / {preset} defaults"
            );
            for requested in [None, Some(0), Some(3)] {
                let config = FfmpegConfig {
                    h264_profile: (codec != H264).then_some(Baseline),
                    b_frames: requested,
                    ..default.clone()
                };
                let expected = match (policy, latency, requested) {
                    (Omit, _, _) => &[][..],
                    (_, true, _) | (_, false, Some(0)) => &["-bf", "0"][..],
                    (Count, false, Some(3)) => &["-bf", "3"][..],
                    _ => &[][..],
                };
                assert_eq!(
                    config.video_quality_tuning_args().unwrap(),
                    expected,
                    "{name} / {preset} / {requested:?}"
                );
                assert_eq!(config.b_frames, requested);
            }
        }
    }

    for codec in [H264, H265, Av1, Vp9] {
        invalid(base(codec, Auto).video_quality_tuning_args(), &["encoder"]);
    }
    let fallback = FfmpegConfig {
        h264_profile: Some(Main),
        b_frames: Some(3),
        ..base(Av1, VideoToolbox)
    };
    assert!(fallback.video_quality_tuning_args().unwrap().is_empty());
}

#[test]
fn nvenc_tuning_uses_exact_options_and_respects_rate_mode_and_preset() {
    for codec in [H264, H265, Av1] {
        let default = base(codec, Nvenc);
        assert!(default.video_quality_tuning_args().unwrap().is_empty());
        for mode in [Cbr, Vbr] {
            let default = FfmpegConfig {
                rate_control: mode,
                ..default.clone()
            };
            for (multipass, token) in [(Disabled, "disabled"), (Qres, "qres"), (Fullres, "fullres")]
            {
                let config = FfmpegConfig {
                    nvenc_multipass: Some(multipass),
                    ..default.clone()
                };
                assert_eq!(
                    config.video_quality_tuning_args().unwrap(),
                    ["-multipass", token]
                );
            }
            for (spatial, temporal, expected) in [
                (false, false, &["-rc-lookahead", "0"][..]),
                (true, false, &["-rc-lookahead", "0", "-spatial-aq", "1"][..]),
                (
                    false,
                    true,
                    &["-rc-lookahead", "0", "-temporal-aq", "1"][..],
                ),
            ] {
                let config = FfmpegConfig {
                    nvenc_lookahead: Some(0),
                    nvenc_spatial_aq: spatial,
                    nvenc_temporal_aq: temporal,
                    ..default.clone()
                };
                assert_eq!(config.video_quality_tuning_args().unwrap(), expected);
            }
            let config = FfmpegConfig {
                h264_profile: (codec != H264).then_some(Main),
                nvenc_multipass: Some(Fullres),
                nvenc_lookahead: Some(16),
                nvenc_spatial_aq: true,
                nvenc_temporal_aq: true,
                ..default
            };
            assert_eq!(
                config.video_quality_tuning_args().unwrap(),
                [
                    "-multipass",
                    "fullres",
                    "-rc-lookahead",
                    "16",
                    "-spatial-aq",
                    "1",
                    "-temporal-aq",
                    "1"
                ]
            );
            for preset in LATENCY {
                let latency = FfmpegConfig {
                    preset: preset.into(),
                    ..config.clone()
                };
                assert_eq!(
                    latency.video_quality_tuning_args().unwrap(),
                    ["-bf", "0", "-spatial-aq", "1"]
                );
                let cqp = FfmpegConfig {
                    rate_control: Cqp,
                    ..latency
                };
                assert_eq!(cqp.video_quality_tuning_args().unwrap(), ["-bf", "0"]);
            }
            for kind in [X264, Qsv, Amf, Vaapi] {
                let other = FfmpegConfig {
                    encoder: kind,
                    ..config.clone()
                };
                assert!(
                    other.video_quality_tuning_args().unwrap().is_empty(),
                    "{codec:?} / {kind:?}"
                );
            }
            let cqp = FfmpegConfig {
                rate_control: Cqp,
                ..config
            };
            assert!(cqp.video_quality_tuning_args().unwrap().is_empty());
        }
    }

    let all = FfmpegConfig {
        h264_profile: Some(High),
        b_frames: Some(3),
        nvenc_multipass: Some(Fullres),
        nvenc_lookahead: Some(16),
        nvenc_spatial_aq: true,
        nvenc_temporal_aq: true,
        color_metadata: Bt709,
        rate_control: Vbr,
        ..base(H264, Nvenc)
    };
    assert_eq!(
        all.video_quality_tuning_args().unwrap(),
        [
            "-profile:v",
            "high",
            "-bf",
            "3",
            "-multipass",
            "fullres",
            "-rc-lookahead",
            "16",
            "-spatial-aq",
            "1",
            "-temporal-aq",
            "1",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ]
    );
}

#[test]
fn rescale_bt709_and_vaapi_compose_one_filter_and_validate_strictly() {
    for (encoder, pair, color, graph) in [
        (Vaapi, None, AutoColor, Some("format=nv12,hwupload")),
        (
            Vaapi,
            Some((1920, 1080)),
            AutoColor,
            Some("scale=1920:1080,setsar=1,format=nv12,hwupload"),
        ),
        (Vaapi, Some((1920, 1080)), Bt709, Some(VAAPI_BT709)),
        (Nvenc, None, Bt709, Some(NATIVE_BT709)),
        (X264, Some((3840, 2160)), Bt709, Some(NATIVE_BT709)),
        (X264, Some((3840, 2160)), AutoColor, None),
        (X264, Some((1920, 1080)), Bt709, Some(SCALED_BT709)),
        (
            X264,
            Some((1920, 1440)),
            AutoColor,
            Some("scale=1920:1440,setsar=1"),
        ),
    ] {
        let config = FfmpegConfig {
            output_width: pair.map(|size| size.0),
            output_height: pair.map(|size| size.1),
            color_metadata: color,
            ..base(H264, encoder)
        };
        assert_eq!(
            config.encoded_dimensions().unwrap(),
            pair.unwrap_or((3840, 2160))
        );
        assert_eq!((config.width, config.height), (3840, 2160));
        for prefilter in [None, Some(""), Some(" \t ")] {
            assert_eq!(
                config.video_filter_arg(prefilter).unwrap().as_deref(),
                graph
            );
        }
        let prefixed = graph.map_or_else(|| "null".into(), |graph| format!("null,{graph}"));
        assert_eq!(
            config.video_filter_arg(Some("null")).unwrap(),
            Some(prefixed)
        );
        let expected = if color == Bt709 { &COLOR[..] } else { &[] };
        assert_eq!(config.video_quality_tuning_args().unwrap(), expected);
    }

    let base = base(H264, X264);
    for (w, h) in [(2, 2), (4320, 7680), (3840, 2160)] {
        let config = FfmpegConfig {
            output_width: Some(w),
            output_height: Some(h),
            ..base.clone()
        };
        config.validate().unwrap();
        assert_eq!(config.encoded_dimensions().unwrap(), (w, h));
    }
    for (w, h) in [
        (Some(1920), None),
        (None, Some(1080)),
        (Some(0), Some(1080)),
        (Some(1921), Some(1080)),
        (Some(7682), Some(4320)),
        (Some(4322), Some(4322)),
    ] {
        let config = FfmpegConfig {
            output_width: w,
            output_height: h,
            ..base.clone()
        };
        for result in [
            config.encoded_dimensions().map(|_| ()),
            config.video_filter_arg(None).map(|_| ()),
            config.validate(),
        ] {
            let message = invalid(result, &["output_width", "output_height"]);
            if let (Some(w), Some(h)) = (w, h) {
                let numbers: Vec<_> = message
                    .split(|c: char| !c.is_ascii_digit())
                    .filter_map(|part| part.parse::<u32>().ok())
                    .collect();
                assert!(
                    numbers.windows(2).any(|pair| pair == [w, h]),
                    "offending dimensions absent from {message:?}"
                );
            }
        }
    }
    for (w, h) in [(0, 1080), (7681, 4320), (1921, 1080)] {
        let source = FfmpegConfig {
            width: w,
            height: h,
            ..base.clone()
        };
        let first = invalid(source.encoded_dimensions(), &[]);
        let half_pair = FfmpegConfig {
            output_width: Some(0),
            ..source
        };
        assert_eq!(invalid(half_pair.encoded_dimensions(), &[]), first);
    }

    let dormant = FfmpegConfig {
        video_codec: Vp9,
        b_frames: Some(3),
        nvenc_lookahead: Some(32),
        ..base.clone()
    };
    dormant.validate().unwrap();
    assert!(dormant.video_quality_tuning_args().unwrap().is_empty());
    for (config, field) in [
        (
            FfmpegConfig {
                b_frames: Some(4),
                ..dormant.clone()
            },
            "b_frames",
        ),
        (
            FfmpegConfig {
                nvenc_lookahead: Some(33),
                ..dormant
            },
            "nvenc_lookahead",
        ),
    ] {
        invalid(config.validate(), &[field]);
        invalid(config.video_quality_tuning_args(), &[field]);
        assert_eq!(
            config.video_rate_control_args().unwrap(),
            FfmpegConfig {
                video_codec: Vp9,
                ..base.clone()
            }
            .video_rate_control_args()
            .unwrap()
        );
    }

    let auto = FfmpegConfig {
        encoder: Auto,
        ..base.clone()
    };
    auto.validate().unwrap();
    invalid(auto.encoded_dimensions(), &["encoder"]);
    invalid(auto.video_filter_arg(None), &["encoder"]);

    let dir = tempfile::tempdir().unwrap();
    let ffmpeg_bin = dir
        .path()
        .join("ffmpeg-must-not-run")
        .to_string_lossy()
        .into_owned();
    let secret = "private-argument-value";
    for owned in OWNED {
        for option in [
            owned.to_owned(),
            format!("{owned}:v:0"),
            format!("{owned}:v={secret}"),
            format!("{owned}={secret}"),
        ] {
            let config = FfmpegConfig {
                ffmpeg_bin: ffmpeg_bin.clone(),
                extra_output_args: vec![
                    "-rw_timeout".into(),
                    "5000000".into(),
                    option,
                    secret.into(),
                ],
                ..base.clone()
            };
            let message = invalid(
                FfmpegOutput::record_file(config, dir.path().join("unopened.mp4")),
                &["extra_output_args"],
            );
            assert!(!message.contains(secret), "{message}");
        }
    }
    assert!(!dir.path().join("unopened.mp4").exists());
    let message = invalid(
        FfmpegOutput::stream_url(
            FfmpegConfig {
                ffmpeg_bin,
                extra_output_args: vec![format!("-color_range:v={secret}")],
                ..base
            },
            "rtmps://example.test/live/private-stream-key",
        ),
        &["extra_output_args"],
    );
    assert!(
        !message.contains(secret) && !message.contains("private-stream-key"),
        "{message}"
    );
}

#[cfg(unix)]
mod capture {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    pub(super) fn fake_ffmpeg(dir: &Path, encoders: &str) -> String {
        fs::write(dir.join("encoders"), encoders).unwrap();
        let executable = dir.join("ffmpeg");
        fs::write(
            &executable,
            r#"#!/bin/bash
for token do
    case "$token" in
        -encoders) exec /bin/cat "${0%/*}/encoders" ;;
        -version) printf '%s\n' 'ffmpeg version 8.0.1'; exit 0 ;;
    esac
    last="$token"
done
if [[ " $* " == *" -f null "* ]]; then
    if [[ " $* " == *" h264_nvenc "* && -f "$0.reject-nvenc" ]]; then
        printf '%s\0' "$@" > "$0.probe"
        exit 1
    fi
    exit 0
fi
printf '%s\0' "$@" > "$0.argv" || exit 1
case "$last" in
    /*.mp4|/*.mkv) : > "$last" || exit 1 ;;
esac
for token do
    case "$token" in
        pipe:[3-9]|pipe:[1-9][0-9]*)
            fd="${token#pipe:}"
            /bin/cat <&"$fd" >/dev/null &
            ;;
    esac
done
/bin/cat >/dev/null
wait
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        executable.to_str().unwrap().to_owned()
    }

    pub(super) fn argv(dir: &Path, name: &str) -> Vec<String> {
        let raw = fs::read_to_string(dir.join(name)).unwrap();
        assert!(raw.ends_with('\0'));
        raw.split_terminator('\0')
            .map(|token| {
                if token
                    .strip_prefix("pipe:")
                    .and_then(|fd| fd.parse::<u32>().ok())
                    .is_some_and(|fd| fd > 2)
                {
                    "pipe:<audio-fd>".to_owned()
                } else {
                    token.to_owned()
                }
            })
            .collect()
    }

    pub(super) fn position(argv: &[String], token: &str) -> usize {
        let mut indices = argv
            .iter()
            .enumerate()
            .filter(|(_, word)| *word == token)
            .map(|(index, _)| index);
        let index = indices
            .next()
            .unwrap_or_else(|| panic!("missing {token}: {argv:?}"));
        assert_eq!(indices.next(), None, "duplicate {token}: {argv:?}");
        index
    }

    pub(super) fn assert_no_step3(argv: &[String], exceptions: &[&str]) {
        for word in argv {
            let name = word.split([':', '=']).next().unwrap();
            if OWNED.contains(&name) {
                assert!(exceptions.contains(&name), "unexpected {word}: {argv:?}");
            }
        }
        for word in argv {
            for stage in ["scale=", "setsar=", "setparams="] {
                assert!(!word.contains(stage), "{argv:?}");
            }
        }
    }

    pub(super) fn assert_rate(args: &[String], codec: &str, rate: &[&str]) {
        let video = position(args, "-c:v");
        assert_eq!(&args[video..video + 4], ["-c:v", codec, "-g", "60"]);
        let end = video + 4 + rate.len();
        assert_eq!(&args[video + 4..end], rate);
        assert_eq!(&args[end..end + 2], ["-r", "30"]);
        for flag in rate.iter().step_by(2) {
            position(args, flag);
        }
    }
}

#[cfg(unix)]
#[test]
fn public_argv_keeps_canvas_input_and_step2_rate_block_with_opt_in_quality() {
    use capture::{argv, assert_no_step3, assert_rate, fake_ffmpeg, position};
    use flat_core::OutputConfig;
    use flat_output::{ClipOrientation, HighlightRingBuffer, SubtitleCue};
    use flat_render::Frame;
    use std::{env, fs, process::Command};

    const CHILD: &str = "FLAT_STREAM_QUALITY_HIGHLIGHT_CHILD";
    const TEST: &str = "public_argv_keeps_canvas_input_and_step2_rate_block_with_opt_in_quality";
    if env::var_os(CHILD).is_some() {
        let dir = env::current_dir().unwrap();
        let settings = OutputConfig {
            width: 320,
            height: 180,
            fps: 30,
            encoder: Nvenc,
            video_codec: H264,
            h264_profile: Some(High),
            b_frames: Some(3),
            nvenc_multipass: Some(Fullres),
            nvenc_lookahead: Some(16),
            nvenc_spatial_aq: true,
            nvenc_temporal_aq: true,
            color_metadata: Bt709,
            output_width: Some(256),
            output_height: Some(144),
            ..Default::default()
        };
        let clip_size = (160, 90);
        let mut ring = HighlightRingBuffer::new(1.0, 30, 48000, 2);
        ring.push_frame(Frame {
            width: clip_size.0,
            height: clip_size.1,
            data: vec![0; (clip_size.0 * clip_size.1 * 4) as usize],
        })
        .unwrap();

        for subtitles in [false, true] {
            let file = dir.join(format!("highlight {subtitles}.mp4"));
            let info = if subtitles {
                ring.export_mp4_with_subtitles(
                    &file,
                    ClipOrientation::Landscape,
                    &settings,
                    &[SubtitleCue {
                        start_ms: 0,
                        end_ms: 30,
                        text: "Independent clip".into(),
                    }],
                )
                .unwrap()
            } else {
                let config = FfmpegConfig::from_output_config(
                    &settings,
                    dir.join("ffmpeg").to_str().unwrap(),
                );
                ring.export_mp4(&file, ClipOrientation::Landscape, &config)
                    .unwrap()
            };
            assert_eq!((info.width, info.height), clip_size);
            let args = argv(&dir, "ffmpeg.argv");
            assert_eq!(args[position(&args, "-s") + 1], "160x90");
            assert_eq!(args.last().unwrap(), file.to_str().unwrap());
            assert_no_step3(&args, &["-s", "-pix_fmt", "-vf"]);
            let filters: Vec<_> = args.windows(2).filter(|pair| pair[0] == "-vf").collect();
            assert_eq!(filters.len(), usize::from(subtitles), "{args:?}");
            if subtitles {
                assert!(filters[0][1].starts_with("subtitles="), "{args:?}");
            }
            fs::remove_file(dir.join("ffmpeg.argv")).unwrap();
        }
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let ffmpeg_bin = fake_ffmpeg(
        dir.path(),
        " V..... h264_vaapi\n V..... h264_nvenc\n V..... libx264\n",
    );
    let config = FfmpegConfig {
        ffmpeg_bin,
        h264_profile: Some(Baseline),
        color_metadata: Bt709,
        b_frames: Some(3),
        output_width: Some(1920),
        output_height: Some(1080),
        video_bitrate_kbps: 6000,
        record_format: RecordFormat::Mkv,
        rate_control: Cbr,
        ..base(H264, Vaapi)
    };
    let file = dir.path().join("quality recording.mkv");
    FfmpegOutput::record_file(config.clone(), &file)
        .unwrap()
        .finish()
        .unwrap();
    let args = argv(dir.path(), "ffmpeg.argv");
    assert_eq!(&args[position(&args, "-s")..][..2], ["-s", "3840x2160"]);
    assert!(position(&args, "-vaapi_device") < position(&args, "-s"));
    assert!(
        args.iter().any(|token| token == "pipe:<audio-fd>"),
        "{args:?}"
    );
    assert_rate(
        &args,
        "h264_vaapi",
        &[
            "-b:v", "6000k", "-maxrate", "6000k", "-bufsize", "12000k", "-rc_mode", "CBR",
        ],
    );
    let filter = position(&args, "-vf");
    assert_eq!(&args[filter - 2..filter], ["-ac", "2"]);
    let mut suffix = vec![
        "-vf",
        VAAPI_BT709,
        "-quality",
        "6",
        "-profile:v",
        "constrained_baseline",
        "-bf",
        "0",
    ];
    suffix.extend(COLOR);
    suffix.extend(["-f", "matroska", file.to_str().unwrap()]);
    assert_eq!(&args[filter..], suffix);
    for key in [
        "-profile:v",
        "-bf",
        "-colorspace",
        "-color_primaries",
        "-color_trc",
        "-color_range",
    ] {
        position(&args, key);
    }

    let url = "rtmps://example.test/live/quality";
    fs::write(
        dir.path().join("encoders"),
        " V..... h264_nvenc\n V..... libx264\n",
    )
    .unwrap();
    let reject_nvenc = dir.path().join("ffmpeg.reject-nvenc");
    fs::write(&reject_nvenc, "").unwrap();
    for (w, should_probe) in [(320, true), (254, false)] {
        let auto = FfmpegConfig {
            encoder: Auto,
            output_width: Some(w),
            output_height: Some(256),
            h264_profile: Some(Main),
            record_format: RecordFormat::Flv,
            rate_control: Vbr,
            max_bitrate_kbps: Some(8000),
            bufsize_kbps: Some(7000),
            nvenc_multipass: Some(Fullres),
            nvenc_lookahead: Some(16),
            nvenc_spatial_aq: true,
            nvenc_temporal_aq: true,
            extra_output_args: vec![
                "-rw_timeout".into(),
                "5000000".into(),
                "-filter:a:0".into(),
                "anull".into(),
            ],
            ..config.clone()
        };
        FfmpegOutput::stream_url(auto, url)
            .unwrap()
            .finish()
            .unwrap();
        let probe_path = dir.path().join("ffmpeg.probe");
        assert_eq!(probe_path.exists(), should_probe);
        let rate = ["-b:v", "6000k", "-maxrate", "8000k", "-bufsize", "7000k"];
        if should_probe {
            let probe = argv(dir.path(), "ffmpeg.probe");
            assert_eq!(probe[position(&probe, "-c:v") + 1], "h264_nvenc");
            assert!(
                probe[position(&probe, "-i") + 1].contains("256x256"),
                "{probe:?}"
            );
            assert_eq!(probe[position(&probe, "-frames:v") + 1], "1");
            assert_eq!(
                &probe[position(&probe, "-b:v")..][..8],
                [rate.as_slice(), &["-rc", "vbr"]].concat()
            );
            assert_no_step3(&probe, &[]);
            fs::remove_file(probe_path).unwrap();
        }
        let args = argv(dir.path(), "ffmpeg.argv");
        assert_eq!(args[position(&args, "-s") + 1], "3840x2160");
        assert_rate(&args, "libx264", &rate);
        let graph = format!(
            "scale={w}:256{}",
            SCALED_BT709.strip_prefix("scale=1920:1080").unwrap()
        );
        let mut tail = vec![
            "-vf",
            &graph,
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-profile:v",
            "main",
            "-coder",
            "cabac",
            "-bf",
            "3",
        ];
        tail.extend(COLOR);
        tail.extend(["-rw_timeout", "5000000", "-filter:a:0", "anull"]);
        let filter = position(&args, "-vf");
        assert_eq!(&args[filter..filter + tail.len()], tail);
        assert_eq!(args.last().unwrap(), url);
        assert!(args[filter + tail.len()..]
            .windows(2)
            .any(|pair| pair == ["-f", "flv"]));
        for key in [
            "-profile:v",
            "-bf",
            "-colorspace",
            "-color_primaries",
            "-color_trc",
            "-color_range",
        ] {
            position(&args, key);
        }
        for flag in ["-multipass", "-rc-lookahead", "-spatial-aq", "-temporal-aq"] {
            assert!(!args.iter().any(|word| word == flag), "{args:?}");
        }
    }

    fs::remove_file(reject_nvenc).unwrap();
    let encoders = ENCODERS
        .iter()
        .map(|(_, _, name, _, _)| format!(" V..... {name}\n"))
        .collect::<String>();
    fs::write(dir.path().join("encoders"), encoders).unwrap();
    for (codec, encoder, name, policy, pix_fmt) in ENCODERS {
        let concrete = FfmpegConfig {
            video_codec: codec,
            encoder,
            color_metadata: Bt709,
            h264_profile: None,
            b_frames: None,
            output_width: None,
            output_height: None,
            ..config.clone()
        };
        FfmpegOutput::record_file(concrete, &file)
            .unwrap()
            .finish()
            .unwrap();
        let args = argv(dir.path(), "ffmpeg.argv");
        assert_eq!(args[position(&args, "-c:v") + 1], name);
        let graph = position(&args, "-vf");
        let color = position(&args, "-colorspace");
        assert_eq!(&args[color..color + COLOR.len()], COLOR);
        if let Some(expected) = pix_fmt {
            let output_fmt = args[graph..color]
                .windows(2)
                .filter(|pair| pair[0] == "-pix_fmt")
                .collect::<Vec<_>>();
            assert_eq!(output_fmt.len(), 1, "{args:?}");
            assert_eq!(output_fmt[0][1], expected);
            assert_eq!(args[graph + 1], NATIVE_BT709);
        } else {
            assert_eq!(
                args[graph + 1],
                format!("{NATIVE_BT709},format=nv12,hwupload")
            );
        }
        for preset in LATENCY {
            let default_latency = FfmpegConfig {
                video_codec: codec,
                encoder,
                preset: preset.into(),
                ffmpeg_bin: config.ffmpeg_bin.clone(),
                record_format: RecordFormat::Mkv,
                ..FfmpegConfig::new(320, 180, 30)
            };
            FfmpegOutput::record_file(default_latency, &file)
                .unwrap()
                .finish()
                .unwrap();
            let argv = argv(dir.path(), "ffmpeg.argv");
            assert_eq!(argv[position(&argv, "-c:v") + 1], name);
            let filter = argv.iter().position(|token| token == "-vf");
            if encoder == Vaapi {
                assert_eq!(argv[filter.unwrap() + 1], "format=nv12,hwupload");
            } else {
                assert_eq!(filter, None, "{argv:?}");
            }
            assert_no_step3(&argv, &["-s", "-pix_fmt", "-vf", "-bf"]);
            match policy {
                Count | DisableOnly => {
                    let index = position(&argv, "-bf");
                    assert_eq!(&argv[index..index + 4], ["-bf", "0", "-f", "matroska"]);
                    if let Some(expected) = pix_fmt {
                        assert_eq!(&argv[index - 2..index], ["-pix_fmt", expected]);
                    } else {
                        assert_eq!(index, filter.unwrap() + 4);
                    }
                }
                Omit => assert!(!argv.iter().any(|token| token == "-bf"), "{argv:?}"),
            }
        }
    }

    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .current_dir(dir.path())
        .env("PATH", dir.path())
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
