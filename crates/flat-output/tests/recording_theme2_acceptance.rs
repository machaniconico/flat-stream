use flat_core::{AudioCodec, RateControlMode, RecordFormat, VideoCodec, VideoEncoderKind};
use flat_output::{
    ffmpeg::win_plan::record_finish_deadline, remux_to_mp4, FfmpegConfig, FfmpegOutput,
    OutputError, RecordingFileResult,
};
use flat_render::Frame;
use std::{
    ffi::OsString,
    fs,
    io::ErrorKind,
    path::Path,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

const MP4_CODEC_ERROR: &str = "MP4 で VP9 と PCM は使用できません。MKV を選択してください。";

fn config(format: RecordFormat) -> FfmpegConfig {
    FfmpegConfig {
        record_format: format,
        encoder: VideoEncoderKind::X264,
        keyframe_interval_secs: 1,
        ..FfmpegConfig::new(160, 90, 10)
    }
}

fn assert_argv(argv: &[String], expected: &[&str]) {
    assert!(
        argv.windows(expected.len()).any(|args| args == expected),
        "{expected:?} missing from {argv:?}"
    );
}

fn run(cmd: &mut Command) -> Vec<u8> {
    let out = cmd
        .output()
        .unwrap_or_else(|error| panic!("{cmd:?}: {error}"));
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn probe(path: &Path, args: &[&str]) -> Vec<u8> {
    run(Command::new("ffprobe")
        .args(["-v", "error"])
        .args(args)
        .arg(path))
}

// List fully written top-level ISO BMFF boxes, tolerating a partial tail.
fn boxes(mut bytes: &[u8]) -> Vec<[u8; 4]> {
    let mut types = Vec::new();
    while bytes.len() >= 8 {
        let kind = bytes[4..8].try_into().unwrap();
        let size = match u32::from_be_bytes(bytes[..4].try_into().unwrap()) {
            0 => bytes.len() as u64,
            1 if bytes.len() >= 16 => u64::from_be_bytes(bytes[8..16].try_into().unwrap()),
            1 => break,
            size => u64::from(size),
        };
        if size < 8 || size > bytes.len() as u64 {
            break;
        }
        types.push(kind);
        bytes = &bytes[size as usize..];
    }
    types
}

fn assert_faststart(path: &Path) {
    let kinds = boxes(&fs::read(path).unwrap());
    let moov = kinds
        .iter()
        .position(|kind| kind == b"moov")
        .expect("missing moov");
    let mdat = kinds
        .iter()
        .position(|kind| kind == b"mdat")
        .expect("missing mdat");
    assert!(moov < mdat, "{path:?}: {kinds:?}");
    assert!(
        !kinds.contains(b"moof"),
        "{path:?}: unexpectedly fragmented"
    );
}

#[test]
fn mp4_preserves_faststart_argv_and_record_mp4_export_behavior() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("highlight.mp4");
    let mp4 = config(RecordFormat::Mp4);
    let args = mp4
        .recording_command_args(&[(1, "audio-1".into())], &path)
        .unwrap();
    assert_argv(&args, &["-f", "mp4", "-movflags", "+faststart"]);

    for (bytes, mp4_secs) in [(0, 60), (16 << 30, 1084), (1 << 40, 1800)] {
        assert_eq!(
            record_finish_deadline(RecordFormat::Mp4, bytes),
            Duration::from_secs(mp4_secs)
        );
        assert_eq!(
            record_finish_deadline(RecordFormat::Fmp4, bytes),
            Duration::from_secs(60)
        );
    }

    let mut output = FfmpegOutput::record_mp4(config(RecordFormat::Fmp4), &path).unwrap();
    assert_eq!(output.config().record_format, RecordFormat::Mp4);
    output
        .write_frame_with_audio(&Frame::new(160, 90), &[0.125; 9600])
        .unwrap();
    output.finish().unwrap();
    assert_faststart(&path);
}

#[test]
fn fmp4_emits_crash_resilient_movflags_and_shares_mp4_codec_matrix_and_tags() {
    let path = Path::new("recording.MP4");
    let inputs = [(1, "audio-1".into()), (3, "audio-3".into())];
    let mut fmp4 = config(RecordFormat::Fmp4);
    fmp4.record_audio_tracks = 0b101;
    fmp4.rate_control = RateControlMode::Cbr;
    let argv = fmp4.recording_command_args(&inputs, path).unwrap();
    assert_argv(
        &argv,
        &[
            "-f",
            "mp4",
            "-movflags",
            "+frag_keyframe+empty_moov+default_base_moof",
        ],
    );
    assert_argv(&argv, &["-c:v", "libx264"]);
    assert_argv(&argv, &["-x264-params", "filler=1"]);
    assert_argv(&argv, &["-metadata:s:a:0", "handler_name=Track 1"]);
    assert_argv(&argv, &["-metadata:s:a:1", "handler_name=Track 3"]);
    assert!(fmp4
        .recording_command_args(&inputs, Path::new("recording.fmp4"))
        .is_err());

    for format in [RecordFormat::Mp4, RecordFormat::Fmp4] {
        for video in [
            VideoCodec::H264,
            VideoCodec::H265,
            VideoCodec::Av1,
            VideoCodec::Vp9,
        ] {
            for audio in [
                AudioCodec::Aac,
                AudioCodec::Opus,
                AudioCodec::Flac,
                AudioCodec::Alac,
                AudioCodec::Pcm,
            ] {
                let candidate = FfmpegConfig {
                    encoder: VideoEncoderKind::Auto,
                    record_format: format,
                    video_codec: video,
                    audio_codec: audio,
                    ..fmp4.clone()
                };
                let args = candidate.recording_command_args(&inputs, path);
                if video == VideoCodec::Vp9 || audio == AudioCodec::Pcm {
                    assert!(
                        matches!(&args, Err(OutputError::InvalidConfig(message)) if message == MP4_CODEC_ERROR),
                        "{format:?} / {video:?} / {audio:?}: {args:?}"
                    );
                } else {
                    let args = args
                        .unwrap_or_else(|err| panic!("{format:?} / {video:?} / {audio:?}: {err}"));
                    if video == VideoCodec::H265 {
                        assert_argv(&args, &["-tag:v", "hvc1"]);
                    }
                    if audio == AudioCodec::Flac {
                        assert_argv(&args, &["-strict", "-2"]);
                    }
                }
            }
        }
    }
}

fn committed_fragments(path: &Path) -> usize {
    boxes(&fs::read(path).unwrap())
        .windows(2)
        .filter(|pair| pair[0] == *b"moof" && pair[1] == *b"mdat")
        .count()
}

#[test]
fn fmp4_aborted_mid_recording_preserves_readable_committed_video_and_audio_packets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("aborted.mp4");
    let mut output =
        FfmpegOutput::record_file_exclusive(config(RecordFormat::Fmp4), &path).unwrap();
    let frame = Frame::new(160, 90);
    let audio = vec![0.125; 9600];
    let deadline = Instant::now() + Duration::from_secs(20);
    while committed_fragments(&path) < 2 {
        assert!(
            Instant::now() < deadline,
            "FFmpeg never flushed two complete fragments"
        );
        output.write_frame_with_audio(&frame, &audio).unwrap();
        sleep(Duration::from_millis(10));
    }

    drop(output);
    assert!(committed_fragments(&path) >= 2);
    for stream in ["v:0", "a:0"] {
        let count = probe(
            &path,
            &[
                "-select_streams",
                stream,
                "-count_packets",
                "-show_entries",
                "stream=nb_read_packets",
                "-of",
                "default=nw=1:nk=1",
            ],
        );
        let count = String::from_utf8(count).unwrap();
        assert!(
            count.trim().parse::<u64>().is_ok_and(|n| n > 0),
            "{stream}: {count:?}"
        );
    }
}

fn sha256(path: &Path) -> Vec<u8> {
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-f", "data", "-i"])
        .arg(path)
        .args([
            "-map", "0:0", "-c", "copy", "-f", "hash", "-hash", "sha256", "-",
        ]))
}

fn video_codecs(path: &Path) -> Vec<u8> {
    probe(
        path,
        &[
            "-select_streams",
            "v",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ],
    )
}

fn audio_streams(path: &Path, title_tag: &str) -> Vec<u8> {
    probe(
        path,
        &[
            "-select_streams",
            "a",
            "-show_entries",
            &format!("stream=codec_name:stream_tags={title_tag}"),
            "-of",
            "csv=p=0",
        ],
    )
}

#[test]
fn remux_to_mp4_copies_all_streams_places_moov_before_mdat_and_preserves_mkv_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("multitrack.mkv");
    let destination = source.with_extension("mp4");
    // Give each track a distinct codec/name pair so dropping or reordering a stream is visible.
    run(Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=160x90:rate=10:duration=1",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:size=80x48:rate=10:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=1",
            "-map",
            "0:v",
            "-map",
            "1:v",
            "-map",
            "2:a",
            "-map",
            "3:a",
            "-c:v:0",
            "libx264",
            "-c:v:1",
            "mpeg4",
            "-c:a:0",
            "aac",
            "-c:a:1",
            "alac",
            "-metadata:s:a:0",
            "title=Track 1",
            "-metadata:s:a:1",
            "title=Track 2",
        ])
        .arg(&source));
    let before = sha256(&source);
    assert!(before.starts_with(b"SHA256="));
    let video = video_codecs(&source);
    let audio = audio_streams(&source, "title");
    assert_eq!(
        String::from_utf8_lossy(&video).lines().collect::<Vec<_>>(),
        ["h264", "mpeg4"]
    );
    assert_eq!(
        String::from_utf8_lossy(&audio).lines().collect::<Vec<_>>(),
        ["aac,Track 1", "alac,Track 2"]
    );

    let result = remux_to_mp4(&source, "ffmpeg");
    assert_eq!(Path::new(&result.path), source);
    assert_eq!(
        result.remux_path.as_deref().map(Path::new),
        Some(destination.as_path())
    );
    assert_eq!(result.warning, None);
    assert_eq!(video_codecs(&destination), video);
    let mp4_titles = audio_streams(&destination, "title");
    assert!(
        mp4_titles == audio || audio_streams(&destination, "handler_name") == audio,
        "MP4 audio tracks: {:?}",
        String::from_utf8_lossy(&audio_streams(&destination, "handler_name"))
    );
    assert_faststart(&destination);
    assert_eq!(sha256(&source), before);
}

fn directory_entries(dir: &Path) -> Vec<OsString> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

fn assert_remux_warning(result: RecordingFileResult, source: &Path) {
    assert_eq!(Path::new(&result.path), source);
    assert_eq!(result.remux_path, None);
    assert!(result
        .warning
        .is_some_and(|warning| !warning.trim().is_empty()));
}

fn fake_remux(dir: &Path, collision: bool) -> String {
    #[cfg(unix)]
    let (name, script) = {
        let action = if collision {
            "printf rival > \"$dir/take.mp4\"\nexit 0"
        } else {
            "exit 23"
        };
        ("remux-tool", format!(
            "#!/bin/sh\nset -eu\ndir=$(dirname \"$0\")\nprintf ran > \"$dir/invoked\"\nfor arg do last=$arg; done\nprintf staged > \"$last\"\n{action}\n"
        ))
    };
    #[cfg(windows)]
    let (name, script) = {
        let action = if collision {
            "> \"%~dp0take.mp4\" <nul set /p \"=rival\"\r\nexit /b 0"
        } else {
            "exit /b 23"
        };
        ("remux-tool.cmd", format!(
            "@echo off\r\n> \"%~dp0invoked\" <nul set /p \"=ran\"\r\n:next\r\nif \"%~1\"==\"\" goto write\r\nset \"last=%~1\"\r\nshift\r\ngoto next\r\n:write\r\n> \"%last%\" <nul set /p \"=staged\"\r\n{action}\r\n"
        ))
    };
    let executable = dir.join(name);
    fs::write(&executable, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    }
    executable.to_str().unwrap().to_owned()
}

#[test]
fn remux_to_mp4_preexisting_destination_publish_collision_and_ffmpeg_failure_are_nondestructive() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("take.mkv");
    let destination = source.with_extension("mp4");
    let invoked = dir.path().join("invoked");
    fs::write(&source, b"original MKV").unwrap();
    let colliding_bin = fake_remux(dir.path(), true);

    fs::write(&destination, b"existing MP4").unwrap();
    let before = directory_entries(dir.path());
    assert_remux_warning(remux_to_mp4(&source, &colliding_bin), &source);
    assert_eq!(fs::read(&destination).unwrap(), b"existing MP4");
    assert_eq!(fs::read(&source).unwrap(), b"original MKV");
    assert_eq!(directory_entries(dir.path()), before);
    assert!(!invoked.exists(), "FFmpeg ran despite occupied destination");
    fs::remove_file(&destination).unwrap();

    #[cfg(unix)]
    {
        let target = dir.path().join("missing-link-target");
        std::os::unix::fs::symlink(&target, &destination).unwrap();
        let before = directory_entries(dir.path());
        assert_remux_warning(remux_to_mp4(&source, &colliding_bin), &source);
        assert_eq!(fs::read_link(&destination).unwrap(), target);
        assert_eq!(fs::read(&source).unwrap(), b"original MKV");
        assert!(!target.exists());
        assert!(!invoked.exists());
        assert_eq!(directory_entries(dir.path()), before);
        fs::remove_file(&destination).unwrap();
    }

    let mut expected = directory_entries(dir.path());
    expected.extend([
        invoked.file_name().unwrap().into(),
        destination.file_name().unwrap().into(),
    ]);
    expected.sort();
    assert_remux_warning(remux_to_mp4(&source, &colliding_bin), &source);
    assert_eq!(fs::read(&invoked).unwrap(), b"ran");
    assert_eq!(fs::read(&destination).unwrap(), b"rival");
    assert_eq!(fs::read(&source).unwrap(), b"original MKV");
    assert_eq!(directory_entries(dir.path()), expected);
    fs::remove_file(&destination).unwrap();
    fs::remove_file(&invoked).unwrap();

    let failing_bin = fake_remux(dir.path(), false);
    let mut expected = directory_entries(dir.path());
    expected.push(invoked.file_name().unwrap().into());
    expected.sort();
    assert_remux_warning(remux_to_mp4(&source, &failing_bin), &source);
    assert_eq!(fs::read(&invoked).unwrap(), b"ran");
    assert_eq!(fs::read(&source).unwrap(), b"original MKV");
    assert_eq!(directory_entries(dir.path()), expected);
    fs::remove_file(&invoked).unwrap();

    let before = directory_entries(dir.path());
    let missing_bin = dir.path().join("missing-ffmpeg");
    assert_remux_warning(
        remux_to_mp4(&source, missing_bin.to_str().unwrap()),
        &source,
    );
    assert_eq!(fs::read(&source).unwrap(), b"original MKV");
    assert_eq!(directory_entries(dir.path()), before);
}

#[test]
fn record_file_exclusive_rejects_existing_file_and_rolls_back_on_spawn_failure() {
    let dir = tempfile::tempdir().unwrap();
    let occupied = dir.path().join("occupied.mp4");
    fs::write(&occupied, b"untouched recording").unwrap();
    let cfg = config(RecordFormat::Fmp4);
    let error = FfmpegOutput::record_file_exclusive(cfg.clone(), &occupied)
        .err()
        .expect("existing file was opened");
    assert!(
        matches!(error, OutputError::Io { source, .. } if source.kind() == ErrorKind::AlreadyExists)
    );
    assert_eq!(fs::read(&occupied).unwrap(), b"untouched recording");

    let path = dir.path().join("new.mp4");
    let bad = FfmpegConfig {
        ffmpeg_bin: dir
            .path()
            .join("missing-ffmpeg")
            .to_str()
            .unwrap()
            .to_owned(),
        ..cfg
    };
    assert!(FfmpegOutput::record_file_exclusive(bad, &path).is_err());
    assert_eq!(
        fs::symlink_metadata(&path).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        directory_entries(dir.path()),
        [occupied.file_name().unwrap()]
    );
}
