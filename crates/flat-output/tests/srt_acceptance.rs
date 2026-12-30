use flat_core::redact_sensitive_text;
use flat_output::{
    ffmpeg::{detect_srt_support, parse_srt_protocol_support},
    validate_rtmp_url, validate_stream_url, OutputError, OutputTarget, StreamUrl,
};

const BASE: &str = "srt://relay.example:9000";
const RAW_PASS: &str = "S7pass+quoted%22slash%5cé";
const PASS: &str = "S7pass quoted\"slash\\é";
const RAW_ID: &str = "%23%21%3a%3ar%3dS7%26m%3dpublish";
const ID: &str = "#!::r=S7&m=publish";

fn credentials() -> String {
    format!("passphrase={RAW_PASS}&streamid={RAW_ID}")
}

fn no_leaks(text: &str, additional: &[&str]) {
    for secret in [RAW_PASS, PASS, RAW_ID, ID]
        .into_iter()
        .chain(additional.iter().copied())
    {
        if secret.is_empty() {
            continue;
        }
        let mut encoded = String::new();
        let mut lower = String::new();
        for byte in secret.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                encoded.push(char::from(byte));
                lower.push(char::from(byte));
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
                lower.push_str(&format!("%{byte:02x}"));
            }
        }
        let escaped = format!("{secret:?}");
        for form in [secret, &encoded, &lower, &escaped[1..escaped.len() - 1]] {
            assert!(!text.contains(form), "synthetic SRT credential leaked");
        }
    }
}

fn assert_parse_error(url: &str, expected: &str, additional: &[&str]) {
    let Err(error) = StreamUrl::parse(url) else {
        panic!("expected SRT rejection: {expected}")
    };
    let OutputError::InvalidRtmpUrl(reason) = &error else {
        panic!("expected InvalidRtmpUrl")
    };
    for text in [
        reason.clone(),
        error.to_string(),
        format!("{error:?}"),
        format!("{error:#?}"),
    ] {
        no_leaks(&text, additional);
        assert!(!text.contains(url) && !text.contains("relay.example"));
    }
    assert_eq!(reason, expected);
    let legacy = OutputError::InvalidRtmpUrl("legacy reason".into()).to_string();
    let prefix = legacy
        .strip_suffix("legacy reason")
        .expect("legacy display reason");
    assert_eq!(error.to_string(), format!("{prefix}{expected}"));
}

#[test]
fn srt_protocol_parser_requires_exact_output_token() {
    for listing in [
        "Supported file protocols:\nInput:\n  file\nOutput:\n  file\n  srt\n",
        "Input:\r\n srtp\r\n  Output: \r\n\r\n\t srt \t\r\n",
    ] {
        assert!(parse_srt_protocol_support(listing), "{listing:?}");
    }
    for listing in [
        "Input:\n srt\nOutput:\n tcp",
        "Output:\n srtp",
        "Output:\n xsrt\n srt-extra",
        "Output:\n SRT",
        "Output:\n tcp srt udp",
        "  srt\n",
        "",
        "output:\n srt",
        "Output:\n tcp\nInput:\n srt",
        "Output:\n tcp\nOther protocols_2-test:\n srt",
    ] {
        assert!(!parse_srt_protocol_support(listing), "{listing:?}");
    }
}

#[test]
fn srt_probe_uses_protocol_listing_and_fails_closed() {
    #[cfg(any(unix, all(windows, feature = "test-helpers")))]
    {
        use process_fixture::FakeFfmpeg;
        for (mode, support) in [
            ("output", true),
            ("input", false),
            ("stderr", false),
            ("nonzero", false),
            ("empty", false),
        ] {
            let fake = FakeFfmpeg::new(mode);
            assert_eq!(detect_srt_support(fake.bin()), support, "probe mode {mode}");
            assert_eq!(fake.argv("probe"), ["-hide_banner", "-protocols"]);
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(!detect_srt_support(
            dir.path().join("missing-ffmpeg").to_str().unwrap()
        ));
        #[cfg(unix)]
        {
            let nonexecutable = dir.path().join("not-executable");
            std::fs::write(&nonexecutable, "#!/bin/sh\nprintf 'Output:\\n  srt\\n'\n").unwrap();
            assert!(!detect_srt_support(nonexecutable.to_str().unwrap()));
        }
    }
    #[cfg(all(windows, feature = "test-helpers"))]
    {
        use flat_output::ffmpeg::{test_support::set_deadlines, win_plan::Deadlines};
        use std::time::{Duration, Instant};

        struct RestoreDeadlines;
        impl Drop for RestoreDeadlines {
            fn drop(&mut self) {
                set_deadlines(Deadlines::default());
            }
        }
        let _restore = RestoreDeadlines;
        set_deadlines(Deadlines {
            probe: Duration::from_millis(700),
            ..Deadlines::default()
        });
        let fake = process_fixture::FakeFfmpeg::new("timeout");
        let started = Instant::now();
        assert!(!detect_srt_support(fake.bin()));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(fake.argv("probe"), ["-hide_banner", "-protocols"]);
    }
    #[cfg(not(any(unix, windows)))]
    assert!(!detect_srt_support("ffmpeg"));
}

#[test]
fn srt_transport_validates_enums_and_integer_boundaries() {
    for query in [
        "mode=caller",
        "mode=listener",
        "mode=rendezvous",
        "transtype=live",
        "transtype=file",
        "latency=20000",
        "latency=8000000",
        "pkt_size=188",
        "pkt_size=1456",
        "payload_size=189",
        "pbkeylen=0",
    ] {
        assert!(
            validate_stream_url(&format!("{BASE}?{query}")).is_ok(),
            "{query}"
        );
    }
    for keylen in [16, 24, 32] {
        assert!(StreamUrl::parse(&format!("{BASE}?pbkeylen={keylen}&{}", credentials())).is_ok());
    }
    for (key, bad) in [
        ("mode", "Caller"),
        ("mode", "sender"),
        ("mode", "%63aller"),
        ("transtype", "Live"),
        ("transtype", "realtime"),
        ("transtype", "%66ile"),
        ("latency", "19999"),
        ("latency", "8000001"),
        ("latency", "２００００"),
        ("latency", "+20000"),
        ("latency", "-20000"),
        ("latency", "20000.0"),
        ("latency", "2e4"),
        ("latency", "%320000"),
        ("latency", "20000ms"),
        ("latency", "20,000"),
        ("latency", "184467440737095516160000"),
        ("pkt_size", "187"),
        ("pkt_size", "1457"),
        ("payload_size", "187"),
        ("payload_size", "1457"),
        ("pbkeylen", "15"),
        ("pbkeylen", "17"),
    ] {
        let canonical = if key == "payload_size" {
            "pkt_size"
        } else {
            key
        };
        assert_parse_error(
            &format!("{BASE}?{key}={bad}&{}", credentials()),
            &format!("invalid SRT option: {canonical}"),
            &[],
        );
    }
    assert_parse_error(
        &format!("{BASE}?pbkeylen=16&streamid={RAW_ID}&latency=bad"),
        "invalid SRT option: latency",
        &[],
    );
    for key in [
        "mode",
        "transtype",
        "latency",
        "pkt_size",
        "payload_size",
        "pbkeylen",
        "passphrase",
        "streamid",
    ] {
        let canonical = if key == "payload_size" {
            "pkt_size"
        } else {
            key
        };
        for suffix in ["", "="] {
            assert_parse_error(
                &format!("{BASE}?{key}{suffix}&{}", credentials()),
                &format!("invalid SRT option: {canonical}"),
                &[],
            );
        }
    }
    for raw in [
        "srt://relay.example",
        "SRT://[::1]:65535",
        "srt://relay.example:1",
    ] {
        assert!(StreamUrl::parse(raw).is_ok());
    }
    for authority in [
        "",
        "relay.example:0",
        "relay.example:65536",
        "relay.example:+1",
        "::1",
        "privateUser@relay.example",
    ] {
        let url = format!("srt://{authority}?{}", credentials());
        let error = StreamUrl::parse(&url).unwrap_err();
        for text in [error.to_string(), format!("{error:#?}")] {
            no_leaks(&text, &[&url, "privateUser"]);
        }
    }
    let error = validate_rtmp_url(&format!("{BASE}?{}", credentials())).unwrap_err();
    no_leaks(&error.to_string(), &[]);
    no_leaks(&format!("{error:#?}"), &[]);
}

#[test]
fn srt_passphrase_checks_decoded_utf8_and_required_key_lengths() {
    for pass in [
        "s7tenbytes".into(),
        "é".repeat(5),
        "x".repeat(79),
        format!("{}a", "界".repeat(26)),
        "%C3%a9%c3%A9%C3%A9%c3%a9%C3%a9".into(),
        "s7+with+spaces".into(),
        "s7%2Bwith%2bplus".into(),
        "s7%2500literal".into(),
        "%20s7spaces%20".into(),
    ] {
        for keylen in ["", "&pbkeylen=0"] {
            let url = format!("{BASE}?passphrase={pass}&streamid={RAW_ID}{keylen}");
            assert!(
                StreamUrl::parse(&url).is_ok(),
                "valid decoded passphrase rejected"
            );
        }
    }
    let invalid = [
        ("s7ninebyt".into(), "s7ninebyt".into()),
        ("界".repeat(3), "界".repeat(3)),
        ("z".repeat(80), "z".repeat(80)),
        ("s7badEscape%Q1".into(), "s7badEscape%Q1".into()),
        ("s7brokenEscape%".into(), "s7brokenEscape%".into()),
        ("s7invalidUtf8%ff".into(), "s7invalidUtf8".into()),
        ("s7control%00tail".into(), "s7control\0tail".into()),
        ("s7control%0Dtail".into(), "s7control\rtail".into()),
        ("s7control%0atail".into(), "s7control\ntail".into()),
        ("s7control%C2%85tail".into(), "s7control\u{85}tail".into()),
    ];
    for (raw, decoded) in invalid {
        assert_parse_error(
            &format!("{BASE}?passphrase={raw}&streamid={RAW_ID}"),
            "invalid SRT option: passphrase",
            &[&raw, &decoded],
        );
    }
    for (raw, decoded) in [
        ("s7stream%FF", "s7stream"),
        ("s7stream%", "s7stream%"),
        ("s7stream%00end", "s7stream\0end"),
    ] {
        assert_parse_error(
            &format!("{BASE}?streamid={raw}&passphrase={RAW_PASS}"),
            "invalid SRT option: streamid",
            &[raw, decoded],
        );
    }
    for keylen in [16, 24, 32] {
        assert_parse_error(
            &format!("{BASE}?pbkeylen={keylen}&streamid={RAW_ID}"),
            "SRT pbkeylen requires a passphrase",
            &[],
        );
    }
}

#[test]
fn srt_query_rejects_conflicts_and_preserves_equivalent_repetitions() {
    for (query, reason) in [
        ("mode=caller&mode=listener", "conflicting SRT query options"),
        (
            "passphrase=S7pass%2bquoted%22slash%5Cé",
            "conflicting SRT query options",
        ),
        (
            "streamid=S7other%26identifier",
            "conflicting SRT query options",
        ),
        ("opaque=alpha&opaque=beta", "conflicting SRT query options"),
        ("opaque=%2f&opaque=%2F", "conflicting SRT query options"),
        (
            "pkt_size=1316&payload_size=1456",
            "conflicting SRT query options",
        ),
        ("=private", "invalid SRT option name"),
        ("MODE=caller", "invalid SRT option name"),
        ("%6Dode=caller", "invalid SRT option name"),
        ("PASSphrase=private", "invalid SRT option name"),
        ("mode=caller&mode=S7unexpected", "invalid SRT option: mode"),
        (
            "pbkeylen=16&latency=bad&MODE=caller",
            "invalid SRT option: latency",
        ),
    ] {
        let url = format!("{BASE}?{}&{query}", credentials());
        assert_parse_error(
            &url,
            reason,
            &[
                "S7unexpected",
                "S7pass%2bquoted%22slash%5Cé",
                "S7pass+quoted\"slash\\é",
                "S7other%26identifier",
                "S7other&identifier",
            ],
        );
    }
    let raw = format!("{BASE}?mode=caller&mode=caller&latency=020000&latency=20000&pkt_size=0188&payload_size=188&{}&passphrase=S7pass%20quoted%22slash%5C%C3%A9&streamid=%23%21%3A%3Ar%3DS7%26m%3Dpublish&opaque&opaque=&Opaque=x=y&%ZZ=%%&", credentials());
    let parsed = StreamUrl::parse(&raw).unwrap();
    assert_eq!(parsed.as_str(), raw);
    assert_eq!(parsed.ffmpeg_srt_url(), format!("{raw}transtype=live"));
}

#[test]
fn srt_ffmpeg_url_fills_only_omitted_defaults() {
    for (raw, expected) in [
        ("srt://relay:9000", "srt://relay:9000?mode=caller&transtype=live&pkt_size=1316&latency=120000"),
        ("srt://relay:9000?", "srt://relay:9000?mode=caller&transtype=live&pkt_size=1316&latency=120000"),
        ("SRT://[::1]:9000?mode=listener&latency=20001&x=%2f&", "srt://[::1]:9000?mode=listener&latency=20001&x=%2f&transtype=live&pkt_size=1316"),
        ("SrT://Relay:9000/live/Route?transtype=file&peerlatency=12&rcvlatency=55&x=%2f", "srt://Relay:9000/live/Route?transtype=file&peerlatency=12&rcvlatency=55&x=%2f&mode=caller&pkt_size=1316&latency=120000"),
        ("srt://relay:9000?payload_size=600&transtype=file", "srt://relay:9000?payload_size=600&transtype=file&mode=caller&latency=120000"),
        ("srt://relay:9000?latency=500001&payload_size=189&mode=rendezvous&transtype=file&", "srt://relay:9000?latency=500001&payload_size=189&mode=rendezvous&transtype=file&"),
        ("RTMP://Relay/live/key?x=%2f", "RTMP://Relay/live/key?x=%2f"),
        ("rtmps://Relay/live/key?x=%2F", "rtmps://Relay/live/key?x=%2F"),
    ] {
        let url = StreamUrl::parse(raw).unwrap();
        let path = url.path().to_owned();
        assert_eq!(url.ffmpeg_srt_url(), expected);
        assert_eq!(url.as_str(), raw);
        assert_eq!(url.path(), path);
        assert_eq!(StreamUrl::parse(expected).unwrap().ffmpeg_srt_url(), expected);
    }
}

#[test]
fn srt_output_uses_one_normalized_mpegts_url_argument() {
    #[cfg(any(unix, all(windows, feature = "test-helpers")))]
    {
        use flat_core::{AudioCodec, VideoCodec};
        use flat_output::FfmpegOutput;
        use process_fixture::FakeFfmpeg;

        let query = credentials();
        let input = format!("SRT://relay.example:9000/publish?x=%2f&{query}&");
        let expected = format!(
            "{BASE}/publish?x=%2f&{query}&mode=caller&transtype=live&pkt_size=1316&latency=120000"
        );
        for (video, audio) in [
            (VideoCodec::H264, AudioCodec::Aac),
            (VideoCodec::H264, AudioCodec::Opus),
            (VideoCodec::H265, AudioCodec::Aac),
            (VideoCodec::H265, AudioCodec::Opus),
        ] {
            let fake = FakeFfmpeg::new("capture");
            let mut config = fake.config();
            config.video_codec = video;
            config.audio_codec = audio;
            FfmpegOutput::new(
                config,
                OutputTarget::Stream(StreamUrl::parse(&input).unwrap()),
            )
            .unwrap()
            .finish()
            .unwrap();
            let argv = fake.argv("publish");
            assert_eq!(&argv[argv.len() - 3..], ["-f", "mpegts", expected.as_str()]);
            for arg in &argv[..argv.len() - 1] {
                no_leaks(
                    arg,
                    &[
                        BASE,
                        "x=%2f",
                        "mode=caller",
                        "transtype=live",
                        "pkt_size=1316",
                        "latency=120000",
                    ],
                );
            }
        }
        let fake = FakeFfmpeg::new("capture");
        let control = "rtmps://relay.example/live/control-key";
        FfmpegOutput::new(
            fake.config(),
            OutputTarget::Stream(StreamUrl::parse(control).unwrap()),
        )
        .unwrap()
        .finish()
        .unwrap();
        let argv = fake.argv("publish");
        assert_eq!(&argv[argv.len() - 3..], ["-f", "flv", control]);
    }
}

#[test]
fn srt_process_errors_and_debug_do_not_expose_credentials() {
    let raw = format!("{BASE}?{}", credentials());
    assert_parse_error(
        &format!("{raw}&latency=1"),
        "invalid SRT option: latency",
        &[],
    );
    let url = StreamUrl::parse(&raw).unwrap();
    let target = OutputTarget::Stream(url.clone());
    for debug in [
        format!("{url:?}"),
        format!("{url:#?}"),
        format!("{target:?}"),
        format!("{target:#?}"),
    ] {
        no_leaks(&debug, &[BASE, "relay.example"]);
    }
    let different = StreamUrl::parse("SRT://other.example?passphrase=other-S7-secret").unwrap();
    assert_eq!(format!("{url:?}"), format!("{different:?}"));
    assert_eq!(
        format!("{target:#?}"),
        format!("{:#?}", OutputTarget::Stream(different))
    );

    #[cfg(any(unix, all(windows, feature = "test-helpers")))]
    process_fixture::process_errors(target);
}

#[test]
fn srt_detached_credentials_are_redacted_at_token_boundaries() {
    let cases = [
        (r#"PASSphrase = "ab cd" STREAMID: '#!::r=private,m=publish'"#, r#"PASSphrase = "[REDACTED]" STREAMID: '[REDACTED]'"#),
        ("passphrase=sample streamid: aux", "passphrase=[REDACTED] streamid: [REDACTED]"),
        (r#"{"PassPhrase" : "語\"quoted\\private", 'streamid'= '語\'private'}"#, r#"{"PassPhrase" : "[REDACTED]", 'streamid'= '[REDACTED]'}"#),
        ("passphrase= streamid_hint=x", "passphrase= [REDACTED]"),
        ("streamid=#!::r=私密,m=publish passphrase=go\"inside\"token", "streamid=[REDACTED] passphrase=[REDACTED]"),
        ("passphrase=\"open 私密\r\nnext\nstreamid:\t'unclosed", "passphrase=\"[REDACTED]\r\nnext\nstreamid:\t'[REDACTED]"),
        ("passphrase=\r\nplain-value\nstreamid\n: plain-value", "passphrase=\r\nplain-value\nstreamid\n: plain-value"),
        ("passphrase=\"\" streamid=''\npassphrase=", "passphrase=\"\" streamid=''\npassphrase="),
        ("mypassphrase=ordinary streamid_hint=ordinary passphraseStatus: ordinary 'passphrase extra': ordinary", "mypassphrase=ordinary streamid_hint=ordinary passphraseStatus: ordinary 'passphrase extra': ordinary"),
        ("sRt://?passphrase=opaque%20秘密&latency=20&streamid=#fragment", "sRt://?passphrase=[REDACTED]&latency=20&streamid=#fragment"),
        ("SRT://relay?streamid=secret%23id#keep", "SRT://relay?streamid=[REDACTED]#keep"),
    ];
    for (input, expected) in cases {
        let redacted = redact_sensitive_text(input);
        assert_eq!(redacted, expected);
        assert_eq!(redact_sensitive_text(&redacted), redacted);
    }
    let mixed = "rtmps://relay.example/live/S7rtmp-private Bearer S7bearer-private api_key=S7api-private passphrase=S7srt-private";
    let redacted = redact_sensitive_text(mixed);
    no_leaks(
        &redacted,
        &[
            "S7rtmp-private",
            "S7bearer-private",
            "S7api-private",
            "S7srt-private",
        ],
    );
    assert!(redacted.ends_with("passphrase=[REDACTED]"));
    assert_eq!(redact_sensitive_text(&redacted), redacted);
}

#[cfg(any(unix, all(windows, feature = "test-helpers")))]
mod process_fixture {
    use super::*;
    use flat_core::VideoEncoderKind;
    use flat_output::{FfmpegConfig, FfmpegOutput};
    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
    };

    pub(super) struct FakeFfmpeg {
        dir: tempfile::TempDir,
        executable: PathBuf,
    }

    impl FakeFfmpeg {
        pub(super) fn new(mode: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let executable = install(dir.path(), mode);
            fs::write(
                dir.path().join("sensitive"),
                format!("{BASE}?{}\n{PASS}\n{ID}\n", credentials()),
            )
            .unwrap();
            Self { dir, executable }
        }

        pub(super) fn bin(&self) -> &str {
            self.executable.to_str().unwrap()
        }

        pub(super) fn config(&self) -> FfmpegConfig {
            FfmpegConfig {
                ffmpeg_bin: self.bin().into(),
                encoder: VideoEncoderKind::X264,
                ..FfmpegConfig::new(320, 180, 30)
            }
        }

        pub(super) fn argv(&self, kind: &str) -> Vec<String> {
            let captured = fs::read_to_string(self.dir.path().join(kind)).unwrap();
            assert!(captured.ends_with('\0'));
            captured.split_terminator('\0').map(str::to_owned).collect()
        }
    }

    pub(super) fn process_errors(target: OutputTarget) {
        const CHILD: &str = "FLAT_SRT_OUTPUT_ERROR_FIXTURE";
        if std::env::var_os(CHILD).is_none() {
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "srt_process_errors_and_debug_do_not_expose_credentials",
                ])
                .env(CHILD, "1")
                .env("FFREPORT", "file=S7-inherited-report-%p.log:level=32")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "isolated SRT process assertions failed\n{}",
                String::from_utf8_lossy(&child.stdout)
            );
            return;
        }
        for (mode, code) in [("publish-fail", 43), ("encoders-fail", 47)] {
            let fake = FakeFfmpeg::new(mode);
            let error = FfmpegOutput::new(fake.config(), target.clone())
                .and_then(FfmpegOutput::finish)
                .unwrap_err();
            for text in [
                error.to_string(),
                format!("{error:?}"),
                format!("{error:#?}"),
            ] {
                no_leaks(
                    &text,
                    &[
                        BASE,
                        "relay.example",
                        "-hide_banner",
                        "-encoders",
                        "mpegts",
                        "file=S7-inherited-report",
                    ],
                );
            }
            let OutputError::FfmpegFailed { status, stderr } = error else {
                panic!("expected FFmpeg exit failure")
            };
            assert_eq!(stderr.trim(), "Stream output failed");
            assert!(
                status.ends_with(&code.to_string()),
                "process exit status changed"
            );
            if mode == "publish-fail" {
                assert_eq!(
                    fs::read_to_string(fake.dir.path().join("ffreport")).unwrap(),
                    "absent"
                );
            }
        }
        let fake = FakeFfmpeg::new("capture");
        let mut config = fake.config();
        config.extra_output_args.push("-report".into());
        let Err(error) = FfmpegOutput::new(config, target) else {
            panic!("SRT -report must fail")
        };
        for text in [
            error.to_string(),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            no_leaks(&text, &[BASE, "relay.example"]);
        }
        assert!(
            matches!(error, OutputError::InvalidConfig(ref reason) if reason == "FFmpeg reports are unavailable for SRT output")
        );
        assert!(
            !fake.dir.path().join("called").exists(),
            "-report reached FFmpeg"
        );
    }

    #[cfg(unix)]
    fn install(dir: &Path, mode: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let executable = dir.join(mode);
        fs::write(
            &executable,
            r#"#!/bin/sh
set -eu
dir=${0%/*}
mode=${0##*/}
: > "$dir/called"
case " $* " in
    *' -protocols '*)
        printf '%s\0' "$@" > "$dir/probe"
        case "$mode" in
            output) printf 'Input:\n  tcp\nOutput:\n  srt\n' ;;
            input) printf 'Input:\n  srt\nOutput:\n  tcp\n' ;;
            stderr) printf 'Output:\n  srt\n' >&2 ;;
            nonzero) printf 'Output:\n  srt\n'; exit 19 ;;
            empty) ;;
        esac
        exit 0 ;;
    *' -encoders '*)
        if [ "$mode" = encoders-fail ]; then /bin/cat "$dir/sensitive" >&2; exit 47; fi
        printf ' V..... libx264\n V..... libx265\n A..... aac\n A..... libopus\n'; exit 0 ;;
    *' -version '*) printf 'ffmpeg version 8.0.1\n'; exit 0 ;;
    *' -f null '*) exit 0 ;;
esac
printf '%s\0' "$@" > "$dir/publish"
if [ "${FFREPORT+x}" ]; then printf present; else printf absent; fi > "$dir/ffreport"
/bin/cat >/dev/null
if [ "$mode" = publish-fail ]; then /bin/cat "$dir/sensitive" >&2; exit 43; fi
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        executable
    }

    #[cfg(windows)]
    fn install(dir: &Path, mode: &str) -> PathBuf {
        // Follow the Windows fake-FFmpeg mode naming and the RTMP test's temp executable pattern.
        let source = dir.join("fake_ffmpeg.rs");
        let executable = dir.join(format!("{mode}.exe"));
        fs::write(&source, r###"
use std::{env, fs, io, process, thread, time::{Duration, Instant}};
fn main() {
    let executable = env::current_exe().unwrap();
    let dir = executable.parent().unwrap();
    let mode = executable.file_stem().unwrap().to_str().unwrap();
    let args: Vec<String> = env::args().skip(1).collect();
    fs::write(dir.join("called"), "").unwrap();
    let capture = |name: &str| fs::write(dir.join(name), format!("{}\0", args.join("\0"))).unwrap();
    if args.iter().any(|arg| arg == "-protocols") {
        capture("probe");
        match mode {
            "output" => print!("Input:\n  tcp\nOutput:\n  srt\n"),
            "input" => print!("Input:\n  srt\nOutput:\n  tcp\n"),
            "stderr" => eprint!("Output:\n  srt\n"),
            "nonzero" => { println!("Output:\n  srt"); process::exit(19); }
            "timeout" => thread::sleep(Duration::from_secs(12)),
            _ => (),
        }
        return;
    }
    let fail = |status| {
        eprint!("{}", fs::read_to_string(dir.join("sensitive")).unwrap());
        process::exit(status);
    };
    if args.iter().any(|arg| arg == "-encoders") {
        if mode == "encoders-fail" { fail(47); }
        println!(" V..... libx264\n V..... libx265\n A..... aac\n A..... libopus");
        return;
    }
    if args.iter().any(|arg| arg == "-version") { println!("ffmpeg version 8.0.1"); return; }
    if args.windows(2).any(|pair| pair == ["-f", "null"]) { return; }
    capture("publish");
    let report = if env::var_os("FFREPORT").is_some() { "present" } else { "absent" };
    fs::write(dir.join("ffreport"), report).unwrap();
    let readers: Vec<_> = args.iter().filter(|arg| arg.starts_with(r"\\.\pipe\")).cloned().map(|name| thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match fs::File::open(&name) {
                Ok(mut pipe) => { let _ = io::copy(&mut pipe, &mut io::sink()); break; }
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                Err(_) => panic!("fixture did not connect to input pipe"),
            }
        }
    })).collect();
    if args.iter().any(|arg| matches!(arg.as_str(), "pipe:0" | "pipe:" | "-")) {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
    }
    for reader in readers { reader.join().unwrap(); }
    if mode == "publish-fail" { fail(43); }
}
"###).unwrap();
        let status = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(source)
            .arg("--edition=2021")
            .arg("-o")
            .arg(&executable)
            .status()
            .unwrap();
        assert!(status.success());
        executable
    }
}
