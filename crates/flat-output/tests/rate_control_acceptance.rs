use flat_core::{OutputConfig, RateControlMode, RecordFormat, VideoCodec, VideoEncoderKind};
use flat_output::{FfmpegConfig, OutputError};

use RateControlMode::{Cbr, Cqp, Vbr};
use VideoCodec::{Av1, Vp9, H264, H265};
use VideoEncoderKind::{Amf, Auto, Nvenc, Qsv, Vaapi, VideoToolbox, X264};

struct EncoderCase {
    name: &'static str,
    codec: VideoCodec,
    encoder: VideoEncoderKind,
    cbr: &'static str,
    vbr: &'static str,
    // Explicit expected tokens at default quality, zero, and 51 respectively.
    quality: [&'static str; 3],
}

const ENCODERS: &[EncoderCase] = &[
    EncoderCase {
        name: "libx264",
        codec: H264,
        encoder: X264,
        cbr: "-nal-hrd cbr",
        vbr: "",
        quality: ["-crf 23", "-crf 1", "-crf 51"],
    },
    EncoderCase {
        name: "libx265",
        codec: H265,
        encoder: X264,
        cbr: "-x265-params strict-cbr=1:hrd=1",
        vbr: "",
        quality: ["-crf 23", "-crf 0", "-crf 51"],
    },
    EncoderCase {
        name: "h264_nvenc",
        codec: H264,
        encoder: Nvenc,
        cbr: "-rc cbr -cbr_padding 1",
        vbr: "-rc vbr",
        quality: [
            "-rc constqp -qp 23",
            "-rc constqp -qp 0",
            "-rc constqp -qp 51",
        ],
    },
    EncoderCase {
        name: "hevc_nvenc",
        codec: H265,
        encoder: Nvenc,
        cbr: "-rc cbr -cbr_padding 1",
        vbr: "-rc vbr",
        quality: [
            "-rc constqp -qp 23",
            "-rc constqp -qp 0",
            "-rc constqp -qp 51",
        ],
    },
    EncoderCase {
        name: "av1_nvenc",
        codec: Av1,
        encoder: Nvenc,
        cbr: "-rc cbr -cbr_padding 1",
        vbr: "-rc vbr",
        quality: [
            "-rc constqp -qp 115",
            "-rc constqp -qp 0",
            "-rc constqp -qp 255",
        ],
    },
    EncoderCase {
        name: "h264_amf",
        codec: H264,
        encoder: Amf,
        cbr: "-rc cbr -enforce_hrd 1 -filler_data 1",
        vbr: "-rc vbr_peak",
        quality: [
            "-rc cqp -qp_i 23 -qp_p 23 -qp_b 23",
            "-rc cqp -qp_i 0 -qp_p 0 -qp_b 0",
            "-rc cqp -qp_i 51 -qp_p 51 -qp_b 51",
        ],
    },
    EncoderCase {
        name: "hevc_amf",
        codec: H265,
        encoder: Amf,
        cbr: "-rc cbr -enforce_hrd 1 -filler_data 1",
        vbr: "-rc vbr_peak",
        quality: [
            "-rc cqp -qp_i 23 -qp_p 23",
            "-rc cqp -qp_i 0 -qp_p 0",
            "-rc cqp -qp_i 51 -qp_p 51",
        ],
    },
    EncoderCase {
        name: "av1_amf",
        codec: Av1,
        encoder: Amf,
        cbr: "-rc cbr -enforce_hrd 1 -filler_data 1",
        vbr: "-rc vbr_peak",
        quality: [
            "-rc cqp -qp_i 115 -qp_p 115 -qp_b 115",
            "-rc cqp -qp_i 0 -qp_p 0 -qp_b 0",
            "-rc cqp -qp_i 255 -qp_p 255 -qp_b 255",
        ],
    },
    EncoderCase {
        name: "h264_qsv",
        codec: H264,
        encoder: Qsv,
        cbr: "",
        vbr: "",
        quality: ["-q:v 23", "-q:v 1", "-q:v 51"],
    },
    EncoderCase {
        name: "hevc_qsv",
        codec: H265,
        encoder: Qsv,
        cbr: "",
        vbr: "",
        quality: ["-q:v 23", "-q:v 1", "-q:v 51"],
    },
    EncoderCase {
        name: "av1_qsv",
        codec: Av1,
        encoder: Qsv,
        cbr: "",
        vbr: "",
        quality: ["-q:v 115", "-q:v 1", "-q:v 255"],
    },
    EncoderCase {
        name: "h264_vaapi",
        codec: H264,
        encoder: Vaapi,
        cbr: "-rc_mode CBR",
        vbr: "-rc_mode VBR",
        quality: [
            "-rc_mode CQP -global_quality 23",
            "-rc_mode CQP -global_quality 1",
            "-rc_mode CQP -global_quality 51",
        ],
    },
    EncoderCase {
        name: "hevc_vaapi",
        codec: H265,
        encoder: Vaapi,
        cbr: "-rc_mode CBR",
        vbr: "-rc_mode VBR",
        quality: [
            "-rc_mode CQP -global_quality 23",
            "-rc_mode CQP -global_quality 1",
            "-rc_mode CQP -global_quality 51",
        ],
    },
    EncoderCase {
        name: "av1_vaapi",
        codec: Av1,
        encoder: Vaapi,
        cbr: "-rc_mode CBR",
        vbr: "-rc_mode VBR",
        quality: [
            "-rc_mode CQP -global_quality 115",
            "-rc_mode CQP -global_quality 1",
            "-rc_mode CQP -global_quality 255",
        ],
    },
    EncoderCase {
        name: "h264_videotoolbox",
        codec: H264,
        encoder: VideoToolbox,
        cbr: "-constant_bit_rate 1",
        vbr: "",
        quality: ["-q:v 56", "-q:v 100", "-q:v 1"],
    },
    EncoderCase {
        name: "hevc_videotoolbox",
        codec: H265,
        encoder: VideoToolbox,
        cbr: "-constant_bit_rate 1",
        vbr: "",
        quality: ["-q:v 56", "-q:v 100", "-q:v 1"],
    },
    EncoderCase {
        name: "libsvtav1",
        codec: Av1,
        encoder: X264,
        cbr: "-svtav1-params rc=2:pred-struct=1:mbr=0",
        vbr: "-svtav1-params rc=1",
        quality: ["-crf 23", "-crf 1", "-crf 51"],
    },
    EncoderCase {
        name: "libvpx-vp9",
        codec: Vp9,
        encoder: X264,
        cbr: "-minrate 6000k",
        vbr: "",
        quality: ["-crf 23", "-crf 0", "-crf 51"],
    },
];

fn assert_block(config: &FfmpegConfig, common: &str, tail: &str, context: &str) {
    let expected: Vec<_> = common
        .split_ascii_whitespace()
        .chain(tail.split_ascii_whitespace())
        .collect();
    assert_eq!(
        config.video_rate_control_args().unwrap(),
        expected,
        "{context}"
    );
}

#[test]
fn cbr_default_and_explicit_vbv_emit_exact_encoder_flags() {
    for (config, fps) in [
        (FfmpegConfig::default(), 30),
        (FfmpegConfig::new(320, 180, 30), 30),
        (
            FfmpegConfig::from_output_config(&OutputConfig::default(), "ffmpeg"),
            60,
        ),
    ] {
        assert_eq!((config.video_bitrate_kbps, config.fps), (6000, fps));
        assert_eq!(config.rate_control, Cbr);
        assert_eq!(
            (
                config.max_bitrate_kbps,
                config.bufsize_kbps,
                config.crf_or_qp
            ),
            (None, None, None)
        );
        assert!(config.legacy_webm_codec_fallback);
    }

    for case in ENCODERS {
        for (buffer, common) in [
            (None, "-b:v 6000k -maxrate 6000k -bufsize 12000k"),
            (Some(8000), "-b:v 6000k -maxrate 6000k -bufsize 8000k"),
        ] {
            let config = FfmpegConfig {
                video_codec: case.codec,
                encoder: case.encoder,
                record_format: RecordFormat::Flv,
                max_bitrate_kbps: Some(9000),
                bufsize_kbps: buffer,
                crf_or_qp: Some(32),
                ..FfmpegConfig::default()
            };
            let expected_common = if case.encoder == VideoToolbox {
                "-b:v 6000k -maxrate 6000k"
            } else {
                common
            };
            assert_block(&config, expected_common, case.cbr, case.name);
            if case.name == "libx264" {
                let mp4 = FfmpegConfig {
                    record_format: RecordFormat::Mp4,
                    ..config
                };
                assert_block(&mp4, common, "-x264-params filler=1", "libx264 MP4");
            }
        }
    }
}

#[test]
fn vbr_emits_exact_encoder_flags_and_derives_peak_and_buffer() {
    for case in ENCODERS {
        for (target, peak, buffer, expected_bitrate, expected_peak, expected_buffer) in [
            (
                6001,
                None,
                None,
                "-b:v 6001k",
                " -maxrate 9002k",
                " -bufsize 18004k",
            ),
            (
                6000,
                Some(8000),
                Some(7000),
                "-b:v 6000k",
                " -maxrate 8000k",
                " -bufsize 7000k",
            ),
        ] {
            let config = FfmpegConfig {
                video_codec: case.codec,
                encoder: case.encoder,
                rate_control: Vbr,
                video_bitrate_kbps: target,
                max_bitrate_kbps: peak,
                bufsize_kbps: buffer,
                crf_or_qp: Some(23),
                ..FfmpegConfig::default()
            };
            let common = match case.name {
                "libsvtav1" => expected_bitrate.to_owned(),
                "h264_videotoolbox" | "hevc_videotoolbox" => {
                    format!("{expected_bitrate}{expected_peak}")
                }
                _ => format!("{expected_bitrate}{expected_peak}{expected_buffer}"),
            };
            assert_block(&config, &common, case.vbr, case.name);
            assert_eq!(
                (
                    config.max_bitrate_kbps,
                    config.bufsize_kbps,
                    config.crf_or_qp
                ),
                (peak, buffer, Some(23))
            );
        }
    }
    let capped = FfmpegConfig {
        encoder: X264,
        rate_control: Vbr,
        video_bitrate_kbps: 199_999,
        ..FfmpegConfig::default()
    };
    assert_block(
        &capped,
        "-b:v 199999k -maxrate 200000k -bufsize 400000k",
        "",
        "VBR peak ceiling",
    );
    assert_eq!((capped.max_bitrate_kbps, capped.bufsize_kbps), (None, None));
}

#[test]
fn cqp_emits_exact_quality_flags_without_video_bitrate_or_vbv() {
    for case in ENCODERS {
        for (quality, expected) in [None, Some(0), Some(51)].into_iter().zip(case.quality) {
            let config = FfmpegConfig {
                video_codec: case.codec,
                encoder: case.encoder,
                rate_control: Cqp,
                crf_or_qp: quality,
                max_bitrate_kbps: Some(8000),
                bufsize_kbps: Some(7000),
                ..FfmpegConfig::default()
            };
            assert_block(&config, "", expected, case.name);
        }
    }
    for (encoder, codec, expected) in [(Nvenc, Vp9, "-crf 0"), (VideoToolbox, Av1, "-crf 1")] {
        let config = FfmpegConfig {
            encoder,
            video_codec: codec,
            rate_control: Cqp,
            crf_or_qp: Some(0),
            ..Default::default()
        };
        assert_block(&config, "", expected, "established codec mapping");
    }
}

fn assert_invalid<T>(result: Result<T, OutputError>, required: &[&str]) {
    match result {
        Err(OutputError::InvalidConfig(message)) => {
            for fragment in required {
                assert!(
                    message.contains(fragment),
                    "expected {fragment:?} in {message:?}"
                );
            }
        }
        Err(error) => panic!("expected InvalidConfig for {required:?}, got {error:?}"),
        Ok(_) => panic!("expected InvalidConfig for {required:?}"),
    }
}

#[test]
fn validate_rejects_unsanitized_rate_control_and_checks_svt_limits() {
    for (mode, target, peak, buffer, quality, field) in [
        (Cbr, 0, None, None, None, "video_bitrate_kbps"),
        (Cbr, 200_001, None, None, None, "video_bitrate_kbps"),
        (Vbr, 200_000, None, None, None, "video_bitrate_kbps"),
        (Cbr, 6000, Some(5999), None, None, "max_bitrate_kbps"),
        (Vbr, 6000, Some(6000), None, None, "max_bitrate_kbps"),
        (Cbr, 6000, Some(200_001), None, None, "max_bitrate_kbps"),
        (Cbr, 6000, None, Some(99), None, "bufsize_kbps"),
        (Cbr, 6000, None, Some(400_001), None, "bufsize_kbps"),
        (Cbr, 6000, None, None, Some(52), "crf_or_qp"),
        (Cqp, 6000, Some(5999), None, None, "max_bitrate_kbps"),
        (Cqp, 6000, None, Some(99), None, "bufsize_kbps"),
        (Cqp, 6000, None, None, Some(52), "crf_or_qp"),
        (
            Vbr,
            200_000,
            Some(0),
            Some(0),
            Some(52),
            "video_bitrate_kbps",
        ),
        (Vbr, 6000, Some(0), Some(0), Some(52), "max_bitrate_kbps"),
        (Vbr, 6000, Some(8000), Some(0), Some(52), "bufsize_kbps"),
    ] {
        let config = FfmpegConfig {
            encoder: X264,
            rate_control: mode,
            video_bitrate_kbps: target,
            max_bitrate_kbps: peak,
            bufsize_kbps: buffer,
            crf_or_qp: quality,
            ..Default::default()
        };
        assert_invalid(config.validate(), &[field]);
        assert_invalid(config.video_rate_control_args(), &[field]);
    }

    for (mode, target, peak, buffer, quality) in [
        (Cbr, 100, 100, 100, 0),
        (Cbr, 200_000, 200_000, 400_000, 51),
        (Vbr, 100, 101, 100, 0),
        (Vbr, 199_999, 200_000, 400_000, 51),
        (Cqp, 100, 100, 100, 0),
        (Cqp, 200_000, 200_000, 400_000, 51),
        (Cqp, 6000, 8000, 7000, 23),
    ] {
        let config = FfmpegConfig {
            encoder: X264,
            rate_control: mode,
            video_bitrate_kbps: target,
            max_bitrate_kbps: Some(peak),
            bufsize_kbps: Some(buffer),
            crf_or_qp: Some(quality),
            ..Default::default()
        };
        config.validate().unwrap();
        config.video_rate_control_args().unwrap();
    }

    let svt = FfmpegConfig {
        encoder: X264,
        video_codec: Av1,
        ..Default::default()
    };
    for mode in [Cbr, Vbr] {
        let at_limit = FfmpegConfig {
            rate_control: mode,
            video_bitrate_kbps: 100_000,
            ..svt.clone()
        };
        at_limit.validate().unwrap();
        at_limit.video_rate_control_args().unwrap();

        let too_high = FfmpegConfig {
            video_bitrate_kbps: 100_001,
            ..at_limit
        };
        let fields = ["video_bitrate_kbps", "libsvtav1"];
        assert_invalid(too_high.validate(), &fields);
        assert_invalid(too_high.video_rate_control_args(), &fields);
    }
    let quality = FfmpegConfig {
        rate_control: Cqp,
        video_bitrate_kbps: 200_000,
        ..svt.clone()
    };
    quality.validate().unwrap();
    assert_block(&quality, "", "-crf 23", "SVT quality mode");

    for (target, requested, common) in [
        (6000, 100, "-b:v 6000k -maxrate 6000k -bufsize 120k"),
        (6021, 100, "-b:v 6021k -maxrate 6021k -bufsize 121k"),
        (100, 400_000, "-b:v 100k -maxrate 100k -bufsize 1000k"),
    ] {
        let config = FfmpegConfig {
            video_bitrate_kbps: target,
            bufsize_kbps: Some(requested),
            ..svt.clone()
        };
        config.validate().unwrap();
        assert_block(
            &config,
            common,
            "-svtav1-params rc=2:pred-struct=1:mbr=0",
            "SVT effective buffer",
        );
        assert_eq!(config.bufsize_kbps, Some(requested));
    }

    let auto = FfmpegConfig {
        encoder: Auto,
        video_bitrate_kbps: 100_001,
        ..svt
    };
    auto.validate().unwrap();
    assert_invalid(auto.video_rate_control_args(), &["encoder"]);
}

#[cfg(unix)]
mod spawned {
    use super::*;
    use flat_core::{AudioCodec, RecordingEncoderConfig};
    use flat_output::{validate_stream_url, FfmpegOutput, OutputTarget};
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    fn fake_ffmpeg(dir: &Path, encoders: &str) -> String {
        fs::write(dir.join("encoders"), encoders).unwrap();
        let executable = dir.join("ffmpeg");
        fs::write(
            &executable,
            r#"#!/bin/sh
is_probe=no
is_nvenc=no
for token do
    case "$token" in
        -encoders) exec cat "${0%/*}/encoders" ;;
        -version) printf '%s\n' 'ffmpeg version 8.0.1'; exit 0 ;;
        null) is_probe=yes ;;
        h264_nvenc) is_nvenc=yes ;;
    esac
    last="$token"
done
if [ "$is_probe" = yes ]; then
    if [ "$is_nvenc" = yes ]; then
        printf '%s\0' "$@" > "$0.nvenc-probe"
        exit 1
    fi
    exit 0
fi
printf '%s\0' "$@" > "$0.argv" || exit 1
case "$last" in
    /*.mp4|/*.webm|/*.mkv) : > "$last" || exit 1 ;;
esac
exec cat >/dev/null
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        executable.to_str().unwrap().to_owned()
    }

    fn read_argv(dir: &Path, name: &str) -> Vec<String> {
        let capture = fs::read_to_string(dir.join(name)).unwrap();
        assert!(capture.ends_with('\0'));
        capture.split_terminator('\0').map(str::to_owned).collect()
    }

    fn token_position(argv: &[String], token: &str) -> usize {
        let mut matches = argv
            .iter()
            .enumerate()
            .filter(|(_, actual)| *actual == token);
        let (index, _) = matches
            .next()
            .unwrap_or_else(|| panic!("missing {token} in {argv:?}"));
        assert!(matches.next().is_none(), "duplicate {token} in {argv:?}");
        index
    }

    fn assert_output_args(
        argv: &[String],
        encoder: &str,
        rate_block: &[&str],
        audio: &str,
        muxer: &str,
        destination: &str,
    ) {
        let video = token_position(argv, "-c:v");
        assert_eq!(&argv[video..video + 4], ["-c:v", encoder, "-g", "60"]);
        let end_of_rate = video + 4 + rate_block.len();
        assert_eq!(&argv[video + 4..end_of_rate], rate_block);
        assert_eq!(&argv[end_of_rate..end_of_rate + 2], ["-r", "30"]);
        for flag in [
            "-b:v",
            "-minrate",
            "-maxrate",
            "-bufsize",
            "-rc",
            "-rc_mode",
            "-cbr_padding",
            "-nal-hrd",
            "-x264-params",
            "-x265-params",
            "-crf",
            "-svtav1-params",
        ] {
            assert_eq!(
                argv.iter().filter(|token| *token == flag).count(),
                usize::from(rate_block.contains(&flag)),
                "{flag}: {argv:?}",
            );
        }
        let audio_start = token_position(argv, "-c:a");
        assert!(audio_start > end_of_rate);
        assert_eq!(
            &argv[audio_start..audio_start + 8],
            ["-c:a", audio, "-b:a", "160k", "-ar", "48000", "-ac", "2"],
        );
        token_position(argv, "-b:a");
        assert!(argv[audio_start + 8..]
            .windows(2)
            .any(|pair| pair == ["-f", muxer]));
        assert_eq!(argv.last().map(String::as_str), Some(destination));
    }

    #[test]
    fn public_output_argv_applies_rate_control_without_duplicate_or_audio_flag_loss() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(
            dir.path(),
            concat!(
                " V..... libx264\n V..... libx265\n V..... libvpx-vp9\n",
                " V..... h264_vaapi\n V..... hevc_vaapi\n V..... av1_vaapi\n",
            ),
        );
        let base = FfmpegConfig {
            ffmpeg_bin: ffmpeg,
            encoder: X264,
            ..FfmpegConfig::new(320, 180, 30)
        };

        let mp4 = dir.path().join("with spaces.mp4");
        let config = FfmpegConfig {
            record_format: RecordFormat::Mp4,
            ..base.clone()
        };
        FfmpegOutput::record_file(config, &mp4)
            .unwrap()
            .finish()
            .unwrap();
        assert_output_args(
            &read_argv(dir.path(), "ffmpeg.argv"),
            "libx264",
            &[
                "-b:v",
                "6000k",
                "-maxrate",
                "6000k",
                "-bufsize",
                "12000k",
                "-x264-params",
                "filler=1",
            ],
            "aac",
            "mp4",
            mp4.to_str().unwrap(),
        );

        let srt = "srt://127.0.0.1:9000";
        let config = FfmpegConfig {
            video_codec: H265,
            audio_codec: AudioCodec::Opus,
            rate_control: Vbr,
            max_bitrate_kbps: Some(8000),
            bufsize_kbps: Some(7000),
            ..base.clone()
        };
        FfmpegOutput::new(
            config,
            OutputTarget::Stream(validate_stream_url(srt).unwrap()),
        )
        .unwrap()
        .finish()
        .unwrap();
        assert_output_args(
            &read_argv(dir.path(), "ffmpeg.argv"),
            "libx265",
            &["-b:v", "6000k", "-maxrate", "8000k", "-bufsize", "7000k"],
            "libopus",
            "mpegts",
            "srt://127.0.0.1:9000?mode=caller&transtype=live&pkt_size=1316&latency=120000",
        );

        let webm = dir.path().join("legacy.webm");
        let bare = FfmpegConfig {
            record_format: RecordFormat::Webm,
            rate_control: Cqp,
            crf_or_qp: Some(19),
            ..base.clone()
        };
        assert!(bare.legacy_webm_codec_fallback);
        FfmpegOutput::record_file(bare.clone(), &webm)
            .unwrap()
            .finish()
            .unwrap();
        assert_output_args(
            &read_argv(dir.path(), "ffmpeg.argv"),
            "libvpx-vp9",
            &["-crf", "19"],
            "libopus",
            "webm",
            webm.to_str().unwrap(),
        );

        let blocked = dir.path().join("explicit.webm");
        fs::remove_file(dir.path().join("ffmpeg.argv")).unwrap();
        assert_invalid(
            FfmpegOutput::record_file(
                FfmpegConfig {
                    legacy_webm_codec_fallback: false,
                    ..bare
                },
                &blocked,
            ),
            &["WebM"],
        );
        assert!(!blocked.exists());
        assert!(!dir.path().join("ffmpeg.argv").exists());

        for (codec, encoder, effort) in [
            (H264, "h264_vaapi", "-quality"),
            (H265, "hevc_vaapi", "-compression_level"),
            (Av1, "av1_vaapi", "-compression_level"),
        ] {
            let path = dir.path().join(format!("{encoder}.mkv"));
            let config = FfmpegConfig {
                encoder: Vaapi,
                video_codec: codec,
                record_format: RecordFormat::Mkv,
                ..base.clone()
            };
            FfmpegOutput::record_file(config, &path)
                .unwrap()
                .finish()
                .unwrap();
            let argv = read_argv(dir.path(), "ffmpeg.argv");
            assert_output_args(
                &argv,
                encoder,
                &[
                    "-b:v", "6000k", "-maxrate", "6000k", "-bufsize", "12000k", "-rc_mode", "CBR",
                ],
                "aac",
                "matroska",
                path.to_str().unwrap(),
            );
            let upload = token_position(&argv, "-vf");
            assert_eq!(
                &argv[upload..upload + 4],
                ["-vf", "format=nv12,hwupload", effort, "6"]
            );
            token_position(&argv, effort);
            let unused = if effort == "-quality" {
                "-compression_level"
            } else {
                "-quality"
            };
            assert!(!argv.iter().any(|token| token == unused));
        }

        let svt_dir = tempfile::tempdir().unwrap();
        let config = FfmpegConfig {
            ffmpeg_bin: fake_ffmpeg(svt_dir.path(), " V..... libsvtav1\n"),
            width: 1920,
            height: 1080,
            encoder: Auto,
            video_codec: Av1,
            video_bitrate_kbps: 100_001,
            record_format: RecordFormat::Mkv,
            ..base.clone()
        };
        let path = svt_dir.path().join("too-high.mkv");
        assert_invalid(
            FfmpegOutput::record_file(config, &path),
            &["video_bitrate_kbps", "libsvtav1"],
        );
        assert!(!path.exists());
        assert!(!svt_dir.path().join("ffmpeg.argv").exists());

        let fallback_dir = tempfile::tempdir().unwrap();
        let stream_settings = OutputConfig {
            video_bitrate_kbps: 6000,
            rate_control: Vbr,
            max_bitrate_kbps: Some(8000),
            bufsize_kbps: Some(7000),
            crf_or_qp: Some(29),
            recording_encoder: Some(RecordingEncoderConfig {
                video_codec: Vp9,
                rate_control: Cqp,
                ..Default::default()
            }),
            ..Default::default()
        };
        let executable = fake_ffmpeg(fallback_dir.path(), " V..... h264_nvenc\n V..... libx264\n");
        let converted = FfmpegConfig::from_output_config(&stream_settings, &executable);
        assert_eq!(
            (
                converted.video_codec,
                converted.rate_control,
                converted.max_bitrate_kbps,
                converted.bufsize_kbps,
                converted.crf_or_qp
            ),
            (H264, Vbr, Some(8000), Some(7000), Some(29))
        );
        let config = FfmpegConfig {
            width: 1920,
            height: 1080,
            fps: 30,
            encoder: Auto,
            record_format: RecordFormat::Flv,
            ..converted
        };
        let rtmp = "rtmp://127.0.0.1/live/test";
        FfmpegOutput::new(
            config,
            OutputTarget::Stream(validate_stream_url(rtmp).unwrap()),
        )
        .unwrap()
        .finish()
        .unwrap();
        let probe = read_argv(fallback_dir.path(), "ffmpeg.nvenc-probe");
        let block = ["-b:v", "6000k", "-maxrate", "8000k", "-bufsize", "7000k"];
        let probe_start = token_position(&probe, "-b:v");
        assert_eq!(
            &probe[probe_start..probe_start + 8],
            [block.as_slice(), &["-rc", "vbr"]].concat()
        );
        token_position(&probe, "-rc");
        assert!(!probe.iter().any(|token| token == "-cbr_padding"));
        assert_eq!(probe[token_position(&probe, "-c:v") + 1], "h264_nvenc");
        assert_output_args(
            &read_argv(fallback_dir.path(), "ffmpeg.argv"),
            "libx264",
            &block,
            "aac",
            "flv",
            rtmp,
        );
    }
}
