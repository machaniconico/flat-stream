#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use flat_core::{RecordFormat, VideoEncoderKind};
use flat_output::{FfmpegConfig, FfmpegOutput, OutputTarget};

const STREAM_URL: &str = "rtmp://localhost/live/test-key";

// Step 2 CBR update to 374cffe, with process-assigned audio descriptor numbers replaced.
#[rustfmt::skip]
const RECORDING_ARGV_BEFORE_PATH: &[&str] = &[
    "-vaapi_device", "/dev/dri/renderD128",
    "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
    "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "320x180", "-r", "30", "-i", "pipe:0",
    "-probesize", "32", "-analyzeduration", "1",
    "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:<audio-fd-1>",
    "-probesize", "32", "-analyzeduration", "1",
    "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:<audio-fd-2>",
    "-map", "0:v:0",
    "-map", "1:a:0", "-metadata:s:a:0", "title=Track 1",
    "-map", "2:a:0", "-metadata:s:a:1", "title=Track 6",
    "-c:v", "h264_vaapi", "-g", "60",
    "-b:v", "6000k", "-maxrate", "6000k", "-bufsize", "12000k", "-rc_mode", "CBR",
    "-r", "30",
    "-c:a", "aac", "-b:a", "160k", "-ar", "48000", "-ac", "2",
    "-vf", "format=nv12,hwupload", "-quality", "6",
    "-f", "matroska",
];

#[rustfmt::skip]
const STREAMING_ARGV: &[&str] = &[
    "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
    "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "320x180", "-r", "30", "-i", "pipe:0",
    "-probesize", "32", "-analyzeduration", "1",
    "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:<audio-fd-1>",
    "-map", "0:v:0", "-map", "1:a:0",
    "-c:v", "libx264", "-g", "60",
    "-b:v", "6000k", "-maxrate", "6000k", "-bufsize", "12000k", "-nal-hrd", "cbr",
    "-r", "30",
    "-c:a", "aac", "-b:a", "160k", "-ar", "48000", "-ac", "2",
    "-preset", "veryfast", "-pix_fmt", "yuv420p",
    "-f", "flv", STREAM_URL,
];

fn capture_argv(mut config: FfmpegConfig, target: OutputTarget) -> Vec<String> {
    let temp = tempfile::tempdir().expect("create FFmpeg fixture directory");
    let ffmpeg = temp.path().join("fake-ffmpeg");
    fs::write(
        &ffmpeg,
        r#"#!/bin/sh
for arg do
    if [ "$arg" = -encoders ]; then
        printf '%s\n' ' V..... libx264' ' V..... h264_vaapi'
        exit 0
    fi
done
printf '%s\0' "$@" > "$0.argv" || exit 1
exec cat >/dev/null
"#,
    )
    .expect("write fake FFmpeg");
    fs::set_permissions(&ffmpeg, fs::Permissions::from_mode(0o700))
        .expect("make fixture executable");
    config.ffmpeg_bin = ffmpeg.to_str().expect("UTF-8 fixture path").to_owned();

    FfmpegOutput::new(config, target)
        .expect("start fake FFmpeg via the public API")
        .finish()
        .expect("finish fake FFmpeg");

    let captured = fs::read_to_string(ffmpeg.with_extension("argv")).expect("read captured argv");
    assert!(
        captured.ends_with('\0'),
        "capture must contain NUL-terminated arguments"
    );

    let mut audio_fds = Vec::new();
    let mut argv: Vec<_> = captured.split_terminator('\0').map(str::to_owned).collect();
    for arg in &mut argv {
        let Some(descriptor) = arg.strip_prefix("pipe:") else {
            continue;
        };
        if descriptor == "0" {
            continue;
        }
        let fd: i32 = descriptor.parse().expect("numeric Unix pipe descriptor");
        assert_eq!(descriptor, fd.to_string(), "decimal pipe descriptor");
        assert!(fd >= 3, "audio must use a descriptor above stderr");
        assert!(
            !audio_fds.contains(&fd),
            "audio inputs share descriptor {fd}"
        );
        audio_fds.push(fd);
        *arg = format!("pipe:<audio-fd-{}>", audio_fds.len());
    }
    argv
}

#[test]
fn unix_argv_snapshot_unchanged() {
    let recordings = tempfile::tempdir().expect("create recording fixture directory");
    let path = recordings.path().join("recording with spaces.mkv");
    let record_config = FfmpegConfig {
        encoder: VideoEncoderKind::Vaapi,
        record_format: RecordFormat::Mkv,
        record_audio_tracks: 0x21,
        ..FfmpegConfig::new(320, 180, 30)
    };
    let recording = capture_argv(record_config, OutputTarget::File(path.clone()));
    let (output_path, options) = recording.split_last().expect("recording argv");
    assert_eq!(output_path, path.to_str().expect("UTF-8 recording path"));
    assert_eq!(options, RECORDING_ARGV_BEFORE_PATH, "VAAPI MKV argv");

    let stream_config = FfmpegConfig {
        encoder: VideoEncoderKind::X264,
        ..FfmpegConfig::new(320, 180, 30)
    };
    let url = flat_output::validate_stream_url(STREAM_URL).expect("valid stream URL");
    let streaming = capture_argv(stream_config, OutputTarget::Stream(url));
    assert_eq!(streaming, STREAMING_ARGV, "RTMP argv");
}
