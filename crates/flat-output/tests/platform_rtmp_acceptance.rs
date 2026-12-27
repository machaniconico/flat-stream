use flat_core::{AudioCodec, OutputConfig, RecordFormat, VideoCodec, VideoEncoderKind};
use flat_output::{
    BitrateAction, BitrateAdapter, BitrateAdjustReason, BitratePolicy, FfmpegConfig, FfmpegOutput,
    OutputError, StreamUrl,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

const RTMP: &str = "rtmp://127.0.0.1/live/fake-stream-key";
const RTMPS: &str = "rtmps://127.0.0.1/live/fake-stream-key";
const SRT: &str = "srt://127.0.0.1:9000?mode=caller";
const ENHANCED_ERROR: &str =
    "Enhanced RTMP は H.264、H.265、AV1 のいずれかと AAC を選択してください。";

fn invalid<T>(result: Result<T, OutputError>) -> String {
    match result {
        Err(error @ OutputError::InvalidConfig(_)) => {
            let debug = format!("{error:?}");
            let OutputError::InvalidConfig(message) = error else {
                unreachable!()
            };
            for text in [&message, &debug] {
                assert!(!text.contains("fake-stream-key") && !text.contains("127.0.0.1"));
            }
            message
        }
        Err(other) => panic!("expected InvalidConfig, got {other:?}"),
        Ok(_) => panic!("expected InvalidConfig"),
    }
}

#[test]
fn enhanced_rtmp_transport_matrix_has_no_recording_or_srt_leakage() {
    use AudioCodec::{Aac, Alac, Flac, Opus};
    use VideoCodec::{Av1, Vp9, H264, H265};

    let fake = FakeFfmpeg::new();
    let file = fake.dir.path().join("recording.flv");
    let pcm = AudioCodec::Pcm;
    assert!(!FfmpegConfig::default().enhanced_rtmp);

    for enabled in [false, true] {
        for video in [H264, H265, Av1, Vp9] {
            for audio in [Aac, Opus, Flac, Alac, pcm] {
                let output = OutputConfig {
                    width: 320,
                    height: 180,
                    encoder: VideoEncoderKind::X264,
                    record_format: RecordFormat::Flv,
                    video_codec: video,
                    audio_codec: audio,
                    enhanced_rtmp: enabled,
                    ..Default::default()
                };
                let config = FfmpegConfig::from_output_config(&output, fake.bin());
                assert_eq!(config.enhanced_rtmp, enabled);
                let effective = output.effective_recording_config();
                assert!(!FfmpegConfig::from_output_config(&effective, fake.bin()).enhanced_rtmp);
                for url in [RTMP, RTMPS] {
                    let supported = audio == Aac && (video == H264 || (enabled && video != Vp9));
                    let result = config.validate_stream(&StreamUrl::parse(url).unwrap());
                    assert_eq!(
                        result.is_ok(),
                        supported,
                        "{video:?}/{audio:?}, opt-in={enabled}"
                    );
                    if !supported {
                        let message = invalid(result);
                        if enabled {
                            assert_eq!(message, ENHANCED_ERROR);
                        } else {
                            assert!(
                                message.contains("H.264") && message.contains("AAC"),
                                "{message}"
                            );
                        }
                        let modern = invalid(FfmpegOutput::stream_url(config.clone(), url));
                        assert_eq!(modern, message);
                        let legacy = invalid(FfmpegOutput::stream_rtmp(config.clone(), url));
                        assert_eq!(legacy, message);
                        fake.assert_not_called();
                    }
                }
                let srt = config.validate_stream(&StreamUrl::parse(SRT).unwrap());
                assert_eq!(
                    srt.is_ok(),
                    matches!(video, H264 | H265) && matches!(audio, Aac | Opus)
                );
                let result = FfmpegOutput::record_file(config, &file);
                if (video, audio) == (H264, Aac) {
                    result.unwrap().finish().unwrap();
                    assert!(file.is_file());
                    fs::remove_file(&file).unwrap();
                    fake.clear_capture();
                } else {
                    let message = invalid(result);
                    assert!(
                        message.contains("H.264") && message.contains("AAC"),
                        "{message}"
                    );
                    assert!(!file.exists());
                    fake.assert_not_called();
                }
            }
        }
    }
}

#[test]
fn enhanced_rtmp_public_targets_keep_flv_argv_without_extra_muxer_flags() {
    use VideoCodec::{Av1, H264, H265};

    let fake = FakeFfmpeg::new();
    let config = FfmpegConfig {
        ffmpeg_bin: fake.bin().to_owned(),
        encoder: VideoEncoderKind::X264,
        ..FfmpegConfig::new(320, 180, 30)
    };
    for url in [RTMP, RTMPS] {
        let mut classic = None;
        for (codec, encoder, enabled) in [
            (H264, "libx264", false),
            (H264, "libx264", true),
            (H265, "libx265", true),
            (Av1, "libsvtav1", true),
        ] {
            let configured = FfmpegConfig {
                video_codec: codec,
                enhanced_rtmp: enabled,
                ..config.clone()
            };
            let mut modern = None;
            for legacy in [false, true] {
                let output = if legacy {
                    FfmpegOutput::stream_rtmp(configured.clone(), url)
                } else {
                    FfmpegOutput::stream_url(configured.clone(), url)
                };
                output.unwrap().finish().unwrap();
                let argv = fake.argv();
                assert_eq!(&argv[argv.len() - 3..], ["-f", "flv", url]);
                assert!(argv.windows(2).any(|pair| pair == ["-c:v", encoder]));
                assert!(argv.windows(2).any(|pair| pair == ["-c:a", "aac"]));
                for arg in &argv {
                    let flag = arg.split(['=', ':']).next().unwrap();
                    assert!(!flag.starts_with("-rtmp") && !flag.starts_with("-flv"));
                    assert!(!matches!(flag, "-tag" | "-vtag" | "-atag" | "-codec_tag"));
                }
                if legacy {
                    assert_eq!(modern.as_ref(), Some(&argv));
                } else {
                    modern = Some(argv.clone());
                }
                if codec == H264 {
                    if let Some(classic) = &classic {
                        assert_eq!(&argv, classic);
                    } else {
                        classic = Some(argv);
                    }
                }
                fake.clear_capture();
            }
        }
        for video_codec in [H265, Av1] {
            let message = invalid(FfmpegOutput::stream_rtmp(
                FfmpegConfig {
                    video_codec,
                    ..config.clone()
                },
                url,
            ));
            assert!(message.contains("H.264") && message.contains("AAC"));
            fake.assert_not_called();
        }
    }
}

struct FakeFfmpeg {
    dir: tempfile::TempDir,
    executable: PathBuf,
}

impl FakeFfmpeg {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let executable = fake_executable(dir.path());
        Self { dir, executable }
    }

    fn bin(&self) -> &str {
        self.executable.to_str().unwrap()
    }

    fn argv(&self) -> Vec<String> {
        let capture = fs::read_to_string(self.dir.path().join("argv")).unwrap();
        assert!(capture.ends_with('\0'));
        capture
            .split_terminator('\0')
            .map(|word| {
                if word
                    .strip_prefix("pipe:")
                    .and_then(|fd| fd.parse::<u32>().ok())
                    .is_some_and(|fd| fd > 2)
                    || word.starts_with(r"\\.\pipe\")
                {
                    "<private-input-pipe>".into()
                } else {
                    word.to_owned()
                }
            })
            .collect()
    }

    fn assert_not_called(&self) {
        for name in ["called", "argv"] {
            assert!(
                !self.dir.path().join(name).exists(),
                "fake FFmpeg wrote {name}"
            );
        }
    }

    fn clear_capture(&self) {
        for name in ["called", "argv"] {
            fs::remove_file(self.dir.path().join(name)).unwrap();
        }
    }
}

#[cfg(unix)]
fn fake_executable(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let executable = dir.join("ffmpeg");
    fs::write(&executable, r#"#!/bin/bash
dir="${0%/*}"
: > "$dir/called" || exit 1
for token do
    case "$token" in
        -encoders) printf '%s\n' ' V..... libx264' ' V..... libx265' ' V..... libsvtav1' ' V..... libvpx-vp9' ' A..... aac'; exit 0 ;;
        -version) printf '%s\n' 'ffmpeg version 8.0.1'; exit 0 ;;
    esac
    last="$token"
done
if [[ " $* " == *" -f null "* ]]; then exit 0; fi
printf '%s\0' "$@" > "$dir/argv" || exit 1
case "$last" in
    /*.flv) : > "$last" || exit 1 ;;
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
"#).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    executable
}

#[cfg(windows)]
fn fake_executable(dir: &Path) -> PathBuf {
    use std::process::Command;

    let source = dir.join("fake_ffmpeg.rs");
    let executable = dir.join("ffmpeg.exe");
    fs::write(&source, r####"
use std::{env, fs, io, path::Path, thread, time::{Duration, Instant}};

fn main() {
    let exe = env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    let args: Vec<String> = env::args().skip(1).collect();
    fs::write(dir.join("called"), "").unwrap();
    if args.iter().any(|arg| arg == "-encoders") {
        println!(" V..... libx264\n V..... libx265\n V..... libsvtav1\n V..... libvpx-vp9\n A..... aac");
        return;
    }
    if args.iter().any(|arg| arg == "-version") {
        println!("ffmpeg version 8.0.1");
        return;
    }
    if args.windows(2).any(|pair| pair == ["-f", "null"]) { return; }
    fs::write(dir.join("argv"), format!("{}\0", args.join("\0"))).unwrap();
    let last = Path::new(args.last().unwrap());
    if last.is_absolute() && last.extension().is_some_and(|ext| ext == "flv") {
        fs::write(last, "").unwrap();
    }
    let mut readers = Vec::new();
    for name in args.iter().filter(|arg| arg.starts_with(r"\\.\pipe\")) {
        let name = name.clone();
        readers.push(thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut pipe = loop {
                match fs::File::open(&name) {
                    Ok(file) => break file,
                    Err(error) if Instant::now() >= deadline => panic!("{error}"),
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            };
            let _ = io::copy(&mut pipe, &mut io::sink());
        }));
    }
    if args.iter().any(|arg| matches!(arg.as_str(), "pipe:0" | "pipe:" | "-")) {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
    }
    for reader in readers { reader.join().unwrap(); }
}
"####).unwrap();
    let output = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg(&source)
        .arg("--edition=2021")
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    executable
}

fn adjust(rate: u32, reason: BitrateAdjustReason) -> BitrateAction {
    BitrateAction::Adjust {
        new_bitrate_kbps: rate,
        reason,
    }
}

use BitrateAction::Keep;
use BitrateAdjustReason::{Congestion, Recovery};

#[test]
fn bitrate_adapter_applies_window_threshold_cooldown_and_floor() {
    let policy = BitratePolicy::default();
    assert_eq!(
        policy,
        BitratePolicy {
            window_ms: 5000,
            min_attempts: 30,
            congestion_bps: 500,
            down_cooldown_ms: 10000,
            clean_windows_for_recovery: 3,
            down_percent: 25,
            up_percent: 20,
            recovery_holdoff_ms: 60000,
        }
    );
    let mut adapter = BitrateAdapter::new(6000, 3000, policy.clone()).unwrap();
    assert_eq!(
        (
            adapter.current_kbps(),
            adapter.target_kbps(),
            adapter.min_kbps()
        ),
        (6000, 6000, 3000)
    );
    for (time, written, dropped, expected) in [
        (0, 0, 0, Keep),
        (4999, 95, 5, Keep),
        (5000, 95, 5, adjust(4500, Congestion)),
        (10000, 190, 10, Keep),
        (15000, 285, 15, adjust(3375, Congestion)),
        (25000, 380, 20, adjust(3000, Congestion)),
        (35000, 475, 25, Keep),
    ] {
        assert_eq!(adapter.observe(time, written, dropped), expected, "{time}");
    }
    assert_eq!(adapter.current_kbps(), 3000);

    for (time, expected) in [(14999, Keep), (15000, adjust(3375, Congestion))] {
        let mut adapter = BitrateAdapter::new(6000, 100, policy.clone()).unwrap();
        assert_eq!(adapter.observe(0, 0, 0), Keep);
        assert_eq!(adapter.observe(5000, 95, 5), adjust(4500, Congestion));
        assert_eq!(adapter.observe(time, 190, 10), expected);
    }
    for (written, dropped, expected) in [
        (0, 29, Keep),
        (0, 30, adjust(4500, Congestion)),
        (96, 4, Keep),
        (9501, 499, Keep),
        (9500, 500, adjust(4500, Congestion)),
    ] {
        let mut adapter = BitrateAdapter::new(6000, 100, policy.clone()).unwrap();
        assert_eq!(adapter.observe(0, 0, 0), Keep);
        assert_eq!(adapter.observe(5000, written, dropped), expected);
    }
}

#[test]
fn bitrate_adapter_recovers_after_three_clean_windows_and_caps_at_target() {
    let policy = BitratePolicy {
        recovery_holdoff_ms: 0,
        ..BitratePolicy::default()
    };
    let mut adapter = BitrateAdapter::new(6000, 100, policy).unwrap();
    let mut written = 0;
    let mut dropped = 0;
    for (time, writes, drops, expected) in [
        (0, 0, 0, Keep),
        (5000, 95, 5, adjust(4500, Congestion)),
        (15000, 95, 5, adjust(3375, Congestion)),
        (25000, 95, 5, adjust(2531, Congestion)),
        (45000, 100, 0, Keep),
        (50000, 100, 0, Keep),
        (55000, 99, 1, Keep),
        (60000, 100, 0, Keep),
        (65000, 100, 0, Keep),
        (70000, 29, 0, Keep),
        (75000, 30, 0, Keep),
        (80000, 30, 0, Keep),
        (85000, 30, 0, adjust(3038, Recovery)),
    ] {
        written += writes;
        dropped += drops;
        assert_eq!(adapter.observe(time, written, dropped), expected, "{time}");
    }
    for (last_window, expected) in [(64999, Keep), (65000, adjust(5400, Recovery))] {
        let mut adapter = BitrateAdapter::new(6000, 100, BitratePolicy::default()).unwrap();
        assert_eq!(adapter.observe(0, 0, 0), Keep);
        assert_eq!(adapter.observe(5000, 95, 5), adjust(4500, Congestion));
        for (i, time) in (10000..=55000).step_by(5000).enumerate() {
            assert_eq!(adapter.observe(time, 195 + i as u64 * 100, 5), Keep);
        }
        assert_eq!(adapter.observe(last_window, 1195, 5), expected);
        if last_window == 64999 {
            assert_eq!(adapter.observe(69999, 1295, 5), adjust(5400, Recovery));
        }
    }

    let mut adapter = BitrateAdapter::new(6000, 3000, BitratePolicy::default()).unwrap();
    for (time, written, dropped, expected) in [
        (0, 0, 0, Keep),
        (5000, 95, 5, adjust(4500, Congestion)),
        (10000, 190, 10, Keep),
        (15000, 285, 15, adjust(3375, Congestion)),
    ] {
        assert_eq!(adapter.observe(time, written, dropped), expected);
    }
    for time in (20000..=135000).step_by(5000) {
        let expected = match time {
            75000 => adjust(4050, Recovery),
            90000 => adjust(4860, Recovery),
            105000 => adjust(5832, Recovery),
            120000 => adjust(6000, Recovery),
            _ => Keep,
        };
        assert_eq!(
            adapter.observe(time, 285 + (time - 15000) / 50, 15),
            expected,
            "{time}"
        );
    }
    assert_eq!(adapter.current_kbps(), 6000);
}

#[test]
fn bitrate_adapter_rebases_on_counter_and_time_regression() {
    for (new_time, new_written, new_dropped) in [(1999, 100, 10), (2000, 99, 10), (2000, 100, 9)] {
        let mut adapter = BitrateAdapter::new(6000, 100, BitratePolicy::default()).unwrap();
        assert_eq!(adapter.observe(1000, 90, 9), Keep);
        assert_eq!(adapter.observe(2000, 100, 10), Keep);
        assert_eq!(adapter.observe(new_time, new_written, new_dropped), Keep);
        assert_eq!(adapter.observe(new_time, new_written, new_dropped), Keep);
        assert_eq!(
            adapter.observe(new_time + 4999, new_written + 95, new_dropped + 5),
            Keep
        );
        assert_eq!(
            adapter.observe(new_time + 5000, new_written + 95, new_dropped + 5),
            adjust(4500, Congestion)
        );
    }
    let mut adapter = BitrateAdapter::new(6000, 100, BitratePolicy::default()).unwrap();
    assert_eq!(adapter.observe(0, 0, 0), Keep);
    assert_eq!(
        adapter.observe(5000, u64::MAX - 100, u64::MAX - 100),
        adjust(4500, Congestion)
    );
    adapter.rebase(6000, 0, 0, 4500);
    assert_eq!(adapter.observe(11000, 95, 5), Keep);
    assert_eq!(adapter.observe(16000, 190, 10), adjust(3375, Congestion));
    assert_eq!(adapter.observe(21000, 290, 10), Keep);
    assert_eq!(adapter.observe(26000, 390, 10), Keep);
    adapter.rebase(70000, 0, 0, 3375);
    assert_eq!(adapter.observe(75000, 100, 0), Keep);
    assert_eq!(adapter.observe(80000, 200, 0), Keep);
    assert_eq!(adapter.observe(85000, 300, 0), adjust(4050, Recovery));
    assert_eq!(adapter.observe(1, 1, 1), Keep);
    assert_eq!(adapter.observe(5001, 96, 6), adjust(3037, Congestion));
    assert_eq!(adapter.observe(2, 1, 1), Keep);
    assert_eq!(adapter.observe(5002, 96, 6), adjust(2277, Congestion));
    adapter.rebase(6000, 0, 0, 0);
    assert_eq!(adapter.current_kbps(), 100);
    adapter.rebase(6000, 0, 0, u32::MAX);
    assert_eq!(adapter.current_kbps(), 6000);
}

#[test]
fn bitrate_adapter_accepts_valid_custom_policy_and_rejects_invalid_bounds() {
    let defaults = BitratePolicy::default();
    for policy in [
        BitratePolicy {
            window_ms: 0,
            ..defaults.clone()
        },
        BitratePolicy {
            min_attempts: 0,
            ..defaults.clone()
        },
        BitratePolicy {
            congestion_bps: 0,
            ..defaults.clone()
        },
        BitratePolicy {
            congestion_bps: 10001,
            ..defaults.clone()
        },
        BitratePolicy {
            clean_windows_for_recovery: 0,
            ..defaults.clone()
        },
        BitratePolicy {
            down_percent: 0,
            ..defaults.clone()
        },
        BitratePolicy {
            down_percent: 100,
            ..defaults.clone()
        },
        BitratePolicy {
            up_percent: 0,
            ..defaults.clone()
        },
        BitratePolicy {
            up_percent: 101,
            ..defaults.clone()
        },
    ] {
        invalid(BitrateAdapter::new(6000, 100, policy));
    }
    for (target, floor) in [(99, 99), (6000, 99), (6000, 6001), (200001, 100)] {
        invalid(BitrateAdapter::new(target, floor, defaults.clone()));
    }
    assert!(BitrateAdapter::new(100, 100, defaults.clone()).is_ok());
    assert!(BitrateAdapter::new(200000, 100, defaults).is_ok());

    let mut adapter = BitrateAdapter::new(
        5003,
        100,
        BitratePolicy {
            window_ms: 7,
            min_attempts: 4,
            congestion_bps: 2500,
            down_cooldown_ms: 0,
            clean_windows_for_recovery: 2,
            down_percent: 30,
            up_percent: 10,
            recovery_holdoff_ms: 0,
        },
    )
    .unwrap();
    for (time, written, dropped, expected) in [
        (0, 0, 0, Keep),
        (6, 3, 1, Keep),
        (7, 3, 1, adjust(3502, Congestion)),
        (14, 6, 2, adjust(2451, Congestion)),
        (21, 10, 3, Keep),
        (28, 14, 3, Keep),
        (35, 18, 3, adjust(2697, Recovery)),
    ] {
        assert_eq!(adapter.observe(time, written, dropped), expected, "{time}");
    }
}
