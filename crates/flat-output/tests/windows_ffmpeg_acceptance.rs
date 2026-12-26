use std::time::Duration;

use flat_core::RecordFormat;
use flat_output::ffmpeg::win_plan::{
    accept_client, audio_input_args, audio_pipe_name, classify, encoder_allowed,
    may_delete_on_rollback, output_supported, record_finish_deadline, validate_record_path,
    Deadlines, FileIdentity, PipeOp, PipeOutcome,
};
use flat_output::OutputError;

#[test]
fn pipe_name_is_well_formed_and_unique() {
    let name = audio_pipe_name(1234, 7, 0xabc);
    assert_eq!(name, r"\\.\pipe\flat-stream-audio-1234-7-0000000000000abc");
    assert_ne!(name, audio_pipe_name(1234, 8, 0xabc));
    assert_ne!(name, audio_pipe_name(1234, 7, 0xabd));
    assert!(name.len() <= 256);
    assert!(audio_pipe_name(u32::MAX, u64::MAX, u64::MAX).len() <= 256);
}

#[test]
fn audio_input_args_use_file_protocol_and_seekable_zero() {
    for path in [r"\\.\pipe\flat-stream-audio", r"\\.\pipe\flat stream audio"] {
        let input = format!("file:{path}");
        assert_eq!(
            audio_input_args(path),
            ["-seekable", "0", "-i", input.as_str()],
            "{path:?}"
        );
    }
}

#[test]
fn output_supported_for_unix_and_windows_only() {
    for (family, expected) in [
        ("unix", true),
        ("windows", true),
        ("wasm", false),
        ("", false),
    ] {
        assert_eq!(output_supported(family), expected, "{family:?}");
    }
}

#[test]
fn record_path_rejects_device_reserved_and_stream_names() {
    for path in [
        r"\\.\pipe\x",
        r"\\.\PhysicalDrive0",
        r"\\?\GLOBALROOT\x",
        "NUL",
        r"C:\d\con",
        r"C:\d\COM1.mkv",
        r"C:\d\a.mkv.",
        "C:\\d\\a.mkv ",
        r"C:\d\a.mkv:s",
        "",
    ] {
        let result = validate_record_path(path);
        assert!(
            matches!(result, Err(OutputError::InvalidConfig(_))),
            "expected InvalidConfig for {path:?}, got {result:?}"
        );
    }
}

#[test]
fn record_path_accepts_ordinary_windows_paths() {
    for path in [
        r"C:\録画 フォルダ\6トラック.mkv",
        "C:/d/a.mkv",
        r"\\srv\share\a.mp4",
        r"\\?\C:\d\a.mkv",
        r"D:\CONSOLE\a.mkv",
        r"C:\d\com10.mkv",
    ] {
        let result = validate_record_path(path);
        assert!(result.is_ok(), "expected Ok for {path:?}, got {result:?}");
    }
}

#[test]
fn connect_error_classification() {
    assert!(matches!(
        classify(PipeOp::Connect, 535),
        PipeOutcome::Connected
    ));
    assert!(matches!(
        classify(PipeOp::Connect, 997),
        PipeOutcome::Pending
    ));
    assert!(matches!(
        classify(PipeOp::Connect, 232),
        PipeOutcome::PeerClosed
    ));
    assert!(matches!(
        classify(PipeOp::Connect, 995),
        PipeOutcome::Cancelled
    ));
    assert!(matches!(
        classify(PipeOp::Connect, 5),
        PipeOutcome::Fatal(5)
    ));
}

#[test]
fn write_and_cancel_error_classification() {
    for code in [109, 232, 233] {
        assert!(
            matches!(classify(PipeOp::Write, code), PipeOutcome::PeerClosed),
            "write error {code} should mean the peer closed"
        );
    }
    assert!(matches!(classify(PipeOp::Write, 997), PipeOutcome::Pending));
    assert!(matches!(
        classify(PipeOp::Write, 995),
        PipeOutcome::Cancelled
    ));
    assert!(matches!(
        classify(PipeOp::Cancel, 1168),
        PipeOutcome::NothingToCancel
    ));
    assert!(matches!(classify(PipeOp::Cancel, 6), PipeOutcome::Fatal(6)));
}

#[test]
fn client_accepted_only_if_child_or_job_member() {
    assert!(accept_client(5, 5, false));
    assert!(accept_client(9, 5, true));
    assert!(!accept_client(9, 5, false));
    assert!(!accept_client(0, 5, false));
}

#[test]
fn default_deadlines_match_spec() {
    let deadlines = Deadlines::default();
    assert_eq!(deadlines.connect, Duration::from_secs(10));
    assert_eq!(deadlines.stall, Duration::from_secs(10));
    assert_eq!(deadlines.stream_finish, Duration::from_secs(8));
    assert_eq!(deadlines.probe, Duration::from_secs(10));
    assert_eq!(deadlines.reap, Duration::from_secs(5));
}

#[test]
fn record_finish_deadline_scales_for_mp4_only() {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;

    let sizes = [0, 1, 16 * MIB - 1, 16 * MIB, GIB, 16 * GIB, TIB, u64::MAX];
    for (format, name) in [(RecordFormat::Mkv, "MKV"), (RecordFormat::Flv, "FLV")] {
        for bytes in sizes {
            assert_eq!(
                record_finish_deadline(format, bytes),
                Duration::from_secs(60),
                "{name} with {bytes} bytes"
            );
        }
    }

    for (bytes, seconds) in [(0, 60), (16 * GIB, 1084), (TIB, 1800)] {
        assert_eq!(
            record_finish_deadline(RecordFormat::Mp4, bytes),
            Duration::from_secs(seconds),
            "MP4 with {bytes} bytes"
        );
    }
    for pair in sizes.windows(2) {
        let smaller = pair[0];
        let larger = pair[1];
        assert!(
            record_finish_deadline(RecordFormat::Mp4, smaller)
                <= record_finish_deadline(RecordFormat::Mp4, larger),
            "MP4 deadline decreased from {smaller} to {larger} bytes"
        );
    }
}

#[test]
fn vaapi_and_videotoolbox_excluded_on_windows_only() {
    for (encoder, windows_allowed) in [
        ("h264_vaapi", false),
        ("hevc_vaapi", false),
        ("h264_videotoolbox", false),
        ("libx264", true),
        ("h264_nvenc", true),
        ("h264_qsv", true),
        ("h264_amf", true),
    ] {
        assert_eq!(
            encoder_allowed(encoder, "windows"),
            windows_allowed,
            "{encoder}"
        );
        assert!(encoder_allowed(encoder, "unix"), "{encoder}");
    }
}

#[test]
fn file_identity_uses_volume_and_full_128_bits() {
    let identity = FileIdentity {
        volume: 7,
        id: (1_u128 << 64) | 42,
    };
    assert!(
        identity
            != FileIdentity {
                id: (2_u128 << 64) | 42,
                ..identity
            }
    );
    assert!(
        identity
            != FileIdentity {
                volume: 8,
                ..identity
            }
    );
}

#[test]
fn rollback_delete_requires_created_same_identity_and_empty() {
    let identity = FileIdentity {
        volume: 7,
        id: (1_u128 << 64) | 42,
    };
    let same = Some(identity);
    let different_volume = Some(FileIdentity {
        volume: 8,
        ..identity
    });
    let different_id = Some(FileIdentity {
        id: (2_u128 << 64) | 42,
        ..identity
    });

    assert!(may_delete_on_rollback(true, same, same, 0));
    assert!(!may_delete_on_rollback(false, same, same, 0));
    assert!(!may_delete_on_rollback(true, None, same, 0));
    assert!(!may_delete_on_rollback(true, same, None, 0));
    assert!(!may_delete_on_rollback(true, None, None, 0));
    assert!(!may_delete_on_rollback(true, same, different_volume, 0));
    assert!(!may_delete_on_rollback(true, same, different_id, 0));
    assert!(!may_delete_on_rollback(true, same, same, 1));
}
