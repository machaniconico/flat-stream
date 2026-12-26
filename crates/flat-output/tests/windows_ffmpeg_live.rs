#![cfg(windows)]

use flat_core::{AudioCodec, RecordFormat};
use flat_output::{FfmpegConfig, FfmpegOutput, OutputError};
use flat_render::Frame;
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn config() -> FfmpegConfig {
    let mut c = FfmpegConfig::new(160, 90, 10);
    c.record_format = RecordFormat::Mkv;
    c.audio_codec = AudioCodec::Pcm;
    c
}
fn frame() -> Frame {
    Frame::new(160, 90)
}
fn tool(bin: &str, args: &[&str], path: &Path, tail: &[&str]) -> Vec<u8> {
    let mut cmd = Command::new(bin);
    flat_core::probe::apply_no_window(&mut cmd);
    let out = cmd.args(args).arg(path).args(tail).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
fn labels(path: &Path, tag: &str) -> Vec<String> {
    String::from_utf8(tool(
        "ffprobe",
        &[
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            &format!("stream_tags={tag}"),
            "-of",
            "default=nw=1:nk=1",
        ],
        path,
        &[],
    ))
    .unwrap()
    .lines()
    .map(str::to_owned)
    .collect()
}
fn decode(path: &Path) {
    tool(
        "ffmpeg",
        &["-v", "error", "-xerror", "-i"],
        path,
        &["-map", "0", "-f", "null", "NUL"],
    );
}
fn pcm(path: &Path, index: usize) -> Vec<u8> {
    tool(
        "ffmpeg",
        &["-v", "error", "-xerror", "-i"],
        path,
        &["-map", &format!("0:a:{index}"), "-f", "s16le", "-"],
    )
}
fn one_frame(path: &Path) {
    let mut out = FfmpegOutput::record_file(config(), path).unwrap();
    out.write_frame_with_audio(&frame(), &[0.25; 9600]).unwrap();
    out.finish().unwrap();
    decode(path);
}
#[test]
fn win_record_mkv_six_tracks_ffprobe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("six.mkv");
    let mut c = config();
    c.record_audio_tracks = 63;
    let mut out = FfmpegOutput::record_file(c, &path).unwrap();
    let signals: Vec<_> = (1..=6).map(|i| vec![i as f32 / 8.; 9600]).collect();
    let tracks: Vec<_> = signals.iter().map(Vec::as_slice).collect();
    out.write_realtime_tracks(&frame(), &tracks).unwrap();
    out.finish().unwrap();
    assert_eq!(
        labels(&path, "title"),
        ["Track 1", "Track 2", "Track 3", "Track 4", "Track 5", "Track 6"]
    );
    for i in 0..6 {
        let samples = pcm(&path, i);
        assert_eq!(samples.len(), 19200);
        assert!(samples
            .chunks_exact(2)
            .all(|s| s == ((i as i16 + 1) * 4096).to_le_bytes()));
    }
    decode(&path);
}
#[test]
fn win_record_mp4_track_masks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mask.mp4");
    for mask in [0x21, 0, 0xc0] {
        let mut c = FfmpegConfig::new(160, 90, 10);
        c.record_audio_tracks = mask;
        let mut out = FfmpegOutput::record_mp4(c, &path).unwrap();
        let names = if mask == 0x21 {
            vec!["Track 1", "Track 6"]
        } else {
            vec!["Track 1"]
        };
        out.write_realtime_tracks(&frame(), &vec![&[0.2; 9600][..]; names.len()])
            .unwrap();
        out.finish().unwrap();
        assert_eq!(labels(&path, "handler_name"), names);
        decode(&path);
    }
}
#[test]
fn win_flv_multitrack_rejected_before_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.flv");
    let mut c = FfmpegConfig::new(160, 90, 10);
    c.ffmpeg_bin = "must-not-spawn".into();
    c.record_format = RecordFormat::Flv;
    c.record_audio_tracks = 3;
    assert!(
        matches!(FfmpegOutput::record_file(c,&path),Err(OutputError::InvalidConfig(s)) if s.contains("one audio track"))
    );
    assert!(!path.exists());
}
#[test]
fn win_one_frame_recording_is_readable() {
    let dir = tempfile::tempdir().unwrap();
    one_frame(&dir.path().join("one.mkv"));
}
#[test]
fn win_finish_and_drop_before_any_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.mkv");
    let out = FfmpegOutput::record_file(config(), &path).unwrap();
    let now = Instant::now();
    let stats = out.finish().unwrap();
    assert_eq!(stats.video_frames, 0);
    drop(FfmpegOutput::record_file(config(), &path).unwrap());
    assert!(now.elapsed() < Duration::from_secs(12));
    one_frame(&path);
}
#[test]
fn win_large_write_exceeds_pipe_buffer_no_loss() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.mkv");
    let mut out = FfmpegOutput::record_file(config(), &path).unwrap();
    out.write_frame_with_audio(&frame(), &vec![0.25; 1024 * 1024])
        .unwrap();
    out.finish().unwrap();
    assert_eq!(pcm(&path, 0).len(), 2 * 1024 * 1024);
}
#[test]
fn win_ffmpeg_missing_returns_existing_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing.mkv");
    let mut c = config();
    c.ffmpeg_bin = "missing-flat-ffmpeg".into();
    assert!(matches!(
        FfmpegOutput::record_file(c, &path),
        Err(OutputError::FfmpegNotFound(_))
    ));
    assert!(!path.exists());
}
#[test]
fn win_concurrent_outputs_finish_independently() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mkv");
    let b = dir.path().join("b.mkv");
    let mut first = FfmpegOutput::record_file(config(), &a).unwrap();
    let mut other = FfmpegOutput::record_file(config(), &b).unwrap();
    first.write_frame_with_audio(&frame(), &[0.; 9600]).unwrap();
    let now = Instant::now();
    first.finish().unwrap();
    assert!(now.elapsed() < Duration::from_secs(12));
    other.write_frame_with_audio(&frame(), &[0.; 9600]).unwrap();
    other.finish().unwrap();
    decode(&a);
    decode(&b);
}
#[test]
fn win_japanese_and_space_path_records() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("録画 テスト");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("6トラック.mkv");
    one_frame(&path);
    assert_eq!(labels(&path, "title"), ["Track 1"]);
}
#[test]
fn win_file_identity_survives_rename_and_hardlink() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original.mkv");
    let alias = dir.path().join("alias.mkv");
    let renamed = dir.path().join("renamed.mkv");
    let out = FfmpegOutput::record_file(config(), &path).unwrap();
    fs::hard_link(&path, &alias).unwrap();
    fs::rename(&path, &renamed).unwrap();
    assert!(out.targets_file(&renamed));
    assert!(out.targets_file(&alias));
    drop(out);
    one_frame(&path);
}

#[cfg(feature = "test-helpers")]
mod helper {
    use super::*;
    use flat_output::ffmpeg::{test_support::*, win_plan::Deadlines};
    use std::{io::Read, thread};
    const SHORT: Duration = Duration::from_millis(700);
    const LIMIT: Duration = Duration::from_millis(2700);
    fn fake(dir: &Path, mode: &str) -> FfmpegConfig {
        set_deadlines(Deadlines {
            connect: SHORT,
            stall: SHORT,
            stream_finish: SHORT,
            probe: SHORT,
            reap: SHORT,
        });
        let exe = dir.join(format!("{mode}.exe"));
        fs::copy(env!("CARGO_BIN_EXE_fake-ffmpeg"), &exe).unwrap();
        let mut c = config();
        c.ffmpeg_bin = exe.to_str().unwrap().to_string();
        c
    }
    fn wait_file(path: &Path) -> String {
        let now = Instant::now();
        loop {
            if let Ok(s) = fs::read_to_string(path) {
                if !s.is_empty() {
                    return s;
                }
            }
            assert!(now.elapsed() < LIMIT, "missing {}", path.display());
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn exercise(mode: &str, test: impl FnOnce(FfmpegOutput, &Path)) {
        let dir = tempfile::tempdir().unwrap();
        let mut c = fake(dir.path(), mode);
        if mode == "partial" {
            c.record_audio_tracks = 3;
        }
        let path = dir.path().join("file.mkv");
        let out = FfmpegOutput::record_file(c, &path).unwrap();
        let now = Instant::now();
        test(out, dir.path());
        assert!(now.elapsed() < LIMIT);
        assert!(path.exists());
        fs::remove_file(dir.path().join(format!("{mode}.running"))).unwrap();
        set_deadlines(Deadlines::default());
        one_frame(&path);
    }
    #[test]
    fn win_child_exits_immediately_reports_ffmpeg_failed() {
        exercise("exit", |out, _| {
            assert!(matches!(
                out.finish(),
                Err(OutputError::FfmpegFailed { .. })
            ))
        });
    }
    #[test]
    fn win_never_connects_times_out_after_first_data() {
        exercise("never", |mut out, _| {
            thread::sleep(SHORT + Duration::from_millis(100));
            let now = Instant::now();
            out.write_audio(&[0.1; 256]).unwrap();
            assert!(matches!(out.finish(), Err(OutputError::TimedOut)));
            assert!(now.elapsed() >= SHORT - Duration::from_millis(20));
        });
    }
    #[test]
    fn win_partial_connect_then_finish() {
        exercise("partial", |mut out, dir| {
            out.write_realtime_tracks(&frame(), &[&[0.; 256][..]; 2])
                .unwrap();
            wait_file(&dir.join("partial.ready"));
            assert!(matches!(out.finish(), Err(OutputError::TimedOut)));
        });
    }
    #[test]
    fn win_reader_stalls_after_connect_times_out() {
        exercise("stall", |mut out, dir| {
            wait_file(&dir.join("stall.ready"));
            out.write_audio(&vec![0.25; 1024 * 1024]).unwrap();
            assert!(matches!(out.finish(), Err(OutputError::TimedOut)));
        });
    }
    #[test]
    fn win_stderr_flood_does_not_deadlock() {
        exercise("flood", |mut out, _| {
            out.write_frame_with_audio(&frame(), &[0.; 9600]).unwrap();
            out.finish().unwrap();
        });
    }
    #[test]
    fn win_foreign_client_gets_no_audio() {
        exercise("foreign", |mut out, dir| {
            let name = wait_file(&dir.join("foreign.pipe"));
            let mut foreign = fs::File::open(&name).unwrap();
            out.write_audio(&[0.5; 256]).unwrap();
            assert!(matches!(
                out.finish(),
                Err(OutputError::FfmpegFailed { .. })
            ));
            let mut audio = Vec::new();
            let _ = foreign.read_to_end(&mut audio);
            assert!(audio.is_empty());
            drop(foreign);
            assert!(fs::File::open(name).is_err());
        });
    }
    #[test]
    fn win_shim_grandchild_accepted_and_job_killed() {
        exercise("shim", |mut out, dir| {
            out.write_frame_with_audio(&frame(), &[0.25; 9600]).unwrap();
            out.finish().unwrap();
            decode(&dir.join("file.mkv"));
        });
        exercise("shim", |out, dir| {
            let pid = wait_file(&dir.join("shim.pid")).trim().parse().unwrap();
            assert!(!exited(pid));
            drop(out);
            assert!(exited(pid));
        });
    }
    #[test]
    fn win_probe_times_out_and_is_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let c = fake(dir.path(), "probe");
        let path = dir.path().join("probe.mkv");
        let now = Instant::now();
        assert!(matches!(
            FfmpegOutput::record_file(c, &path),
            Err(OutputError::TimedOut)
        ));
        assert!(now.elapsed() < LIMIT);
        fs::remove_file(dir.path().join("probe.running")).unwrap();
        assert!(!path.exists());
        one_frame(&path);
    }
    #[test]
    fn win_cancel_races_with_connect_100_iterations() {
        // Isolate process-wide handle counts from parallel tests.
        if std::env::var_os("FLAT_PIPE_RACE_CHILD").is_none() {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            flat_core::probe::apply_no_window(&mut cmd);
            assert!(cmd
                .env("FLAT_PIPE_RACE_CHILD", "1")
                .args([
                    "--exact",
                    "helper::win_cancel_races_with_connect_100_iterations"
                ])
                .status()
                .unwrap()
                .success());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let c = fake(dir.path(), "race");
        let path = dir.path().join("race.mkv");
        drop(FfmpegOutput::record_file(c.clone(), &path).unwrap());
        let before = handle_count();
        for i in 0..100 {
            let now = Instant::now();
            let mut out = FfmpegOutput::record_file(c.clone(), &path).unwrap();
            out.write_audio(&[0.; 256]).unwrap();
            thread::sleep(Duration::from_millis(i % 16));
            drop(out);
            assert!(now.elapsed() < LIMIT);
        }
        assert!(handle_count().abs_diff(before) <= 8);
        one_frame(&path);
    }
}
