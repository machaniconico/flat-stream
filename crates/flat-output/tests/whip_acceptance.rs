use flat_core::{
    normalize_whip_endpoint, redact_sensitive_text, stream_url_base_for_storage, OutputConfig,
    StreamOrientation, StreamPlatform, StreamTarget,
};
use flat_output::{
    validate_rtmp_url, validate_stream_url,
    whip::{
        parse_whip_ice_links, parse_whip_receiver_report, parse_whip_retry_after, WhipError,
        WhipIceServer, WhipRtcpError,
    },
    FfmpegConfig, FfmpegOutput, OutputError, OutputStats, StreamUrl,
};

#[test]
fn tagged_whip_urls_are_distinct_from_http_rtmp_and_srt() {
    for (input, tagged, wire) in [
        (
            "\u{feff} WhIpS://EXAMPLE.Test:00443/a//B/%41/\u{3000}",
            "whips://example.test:443/a//B/%41/",
            "https://example.test:443/a//B/%41/",
        ),
        (
            "wHiP://LOCALHOST:08080",
            "whip://localhost:8080/",
            "http://localhost:8080/",
        ),
        (
            "WHIPS://[::FFFF:192.0.2.1]",
            "whips://[::ffff:c000:201]/",
            "https://[::ffff:c000:201]/",
        ),
        (
            "whips://[1:0:0:2:0:0:3:4]",
            "whips://[1::2:0:0:3:4]/",
            "https://[1::2:0:0:3:4]/",
        ),
    ] {
        assert_eq!(normalize_whip_endpoint(input).as_deref(), Some(tagged));
        let url = StreamUrl::parse(input).unwrap();
        assert!(url.is_whip());
        assert!(!url.is_srt());
        assert_eq!(url.as_str(), tagged);
        assert_eq!(url.whip_http_url().as_deref(), Some(wire));
        assert!(validate_stream_url(input).is_ok());
        assert_eq!(
            validate_rtmp_url(tagged).unwrap_err().to_string(),
            "invalid RTMP URL: expected RTMP or RTMPS"
        );
    }
    for url in ["https://example.com/x", "http://localhost/x"] {
        assert_eq!(normalize_whip_endpoint(url), None);
        assert!(StreamUrl::parse(url).is_err());
    }
    let rtmp = StreamUrl::parse("rtmps://example.test/live/key").unwrap();
    assert!(rtmp.is_secure());
    assert!(!rtmp.is_whip() && !rtmp.is_srt());
    assert_eq!(rtmp.whip_http_url(), None);
    let srt = StreamUrl::parse("srt://example.test:9000").unwrap();
    assert!(srt.is_srt() && !srt.is_whip());
    assert_eq!(srt.whip_http_url(), None);
}

#[test]
fn plaintext_whip_uses_exact_loopback_host_spellings() {
    for (authority, expected) in [
        ("LOCALHOST:8080", "whip://localhost:8080/live"),
        ("127.0.0.1", "whip://127.0.0.1/live"),
        ("[::1]:65535", "whip://[::1]:65535/live"),
    ] {
        let input = format!("whip://{authority}/live");
        assert_eq!(normalize_whip_endpoint(&input).as_deref(), Some(expected));
        assert_eq!(StreamUrl::parse(&input).unwrap().as_str(), expected);
        assert_eq!(stream_url_base_for_storage(&input), expected);
    }
    for authority in [
        "127.0.0.2",
        "127.1",
        "2130706433",
        "0177.0.0.1",
        "0x7f000001",
        "[0:0:0:0:0:0:0:1]",
        "[::ffff:127.0.0.1]",
        "localhost.example.test",
        "example.test",
        "localhost.",
        "localhost:0",
        "localhost:65536",
        "localhost:+80",
        "localhost:0x50",
        "::1",
        "[::1%25lo0]",
    ] {
        let url = format!("whip://{authority}/live");
        assert_eq!(normalize_whip_endpoint(&url), None, "{authority}");
        assert!(StreamUrl::parse(&url).is_err(), "{authority}");
        assert_eq!(stream_url_base_for_storage(&url), "", "{authority}");
    }
}

#[test]
fn whip_endpoint_and_storage_distinguish_launch_from_sanitization() {
    let pasted = "whips://user:pass@example.test/a/b?key=secret#tag";
    assert_eq!(normalize_whip_endpoint(pasted), None);
    assert!(StreamUrl::parse(pasted).is_err());
    assert_eq!(
        stream_url_base_for_storage(pasted),
        "whips://example.test/a/b"
    );
    for invalid in [
        "whips://bad_host.test/x",
        "whips://one..test/x",
        "whips://-one.test/x",
        "whips://one.test./x",
        "whips://one.123/x",
        "whips://one.0x/x",
        "whips://127.1/x",
        "whips://example.test/x?",
        "whips://example.test/x#",
        "whips://@example.test/x",
        "whips://example.test/a%2Fb",
        "whips://example.test/%2e%2E/x",
        "whips://example.test/a/./b",
        "whips://example.test/a b",
        "whips://example.test/a\tb",
        "whips://example.test/a\\b",
        "whips://example.test/%",
        "whips://example.test/%AZ",
        "whips://example.test/%00",
        "whips://example.test/%7f",
        "whips://example.test/%5C",
        "whips://example.test/é",
        "\u{0085}whips://example.test/x",
    ] {
        assert_eq!(normalize_whip_endpoint(invalid), None, "{invalid:?}");
        assert!(StreamUrl::parse(invalid).is_err(), "{invalid:?}");
    }
    for (input, expected) in [
        (pasted, "whips://example.test/a/b"),
        ("whips://example.test/a/b/", "whips://example.test/a/b/"),
        ("whips://example.test", "whips://example.test/"),
        ("whips://bad_host.test/x", ""),
    ] {
        let output = OutputConfig {
            rtmp_url: Some(input.into()),
            ..Default::default()
        };
        let target = StreamTarget {
            id: "s7".into(),
            name: "Destination".into(),
            platform: StreamPlatform::Custom,
            orientation: StreamOrientation::Landscape,
            enabled: true,
            url_base: input.into(),
            video_bitrate_kbps: None,
        };
        let output = wire::project(&output, &["rtmp_url"]);
        let target = wire::project(&target, &["url_base"]);
        let endpoint = (!expected.is_empty()).then(|| format!("{expected:?}"));
        assert_eq!(
            output["rtmp_url"].as_deref(),
            Some(endpoint.as_deref().unwrap_or("null"))
        );
        assert_eq!(
            target["url_base"].as_deref(),
            Some(format!("{expected:?}").as_str())
        );
        for fields in [&output, &target] {
            assert!(fields
                .keys()
                .all(|key| !key.to_ascii_lowercase().contains("bearer") && *key != "stream_key"));
            for sentinel in ["user:pass@", "key=secret", "#tag"] {
                assert!(!fields
                    .values()
                    .flatten()
                    .any(|value| value.contains(sentinel)));
            }
        }
        if !expected.is_empty() {
            assert_eq!(StreamUrl::parse(expected).unwrap().as_str(), expected);
        }
    }
}

#[test]
fn whip_bearer_is_validated_and_never_part_of_stream_url() {
    let base = StreamUrl::parse("whips://example.test/ingest").unwrap();
    let secret = "Abcdefgh-123.+/=";
    let bound = base
        .clone()
        .with_whip_bearer(Some(" \t Abcdefgh-123.+/= \t "))
        .unwrap();
    assert_eq!(bound.whip_bearer(), Some(secret));
    assert_eq!(bound.as_str(), base.as_str());
    assert_eq!(bound.whip_http_url(), base.whip_http_url());
    assert!(!format!("{bound:?} {bound:#?}").contains(secret));
    for absent in [None, Some(" \t ")] {
        assert_eq!(
            base.clone().with_whip_bearer(absent).unwrap().whip_bearer(),
            None
        );
    }
    let limit = "x".repeat(4096);
    assert_eq!(
        base.clone()
            .with_whip_bearer(Some(&limit))
            .unwrap()
            .whip_bearer(),
        Some(limit.as_str())
    );
    let oversized = "x".repeat(4097);
    for token in [
        "abc\r\nX: value",
        "Bearer abc",
        "abc def",
        "abc\tdef",
        "tökén",
        "abc=def",
        "=",
        &oversized,
    ] {
        assert_eq!(
            base.clone().with_whip_bearer(Some(token)).unwrap_err(),
            WhipError::InvalidBearer
        );
    }
    for (url, token) in [
        ("whips://example.test/short", "short"),
        ("whips://short.test/ingest", "short"),
        ("whips://example.test/a/%2573hort", "short"),
        ("whips://example.test/a-prefixAbcdefgh-suffix", "Abcdefgh"),
    ] {
        assert_eq!(
            StreamUrl::parse(url)
                .unwrap()
                .with_whip_bearer(Some(token))
                .unwrap_err(),
            WhipError::InvalidBearer
        );
    }
    let legacy = StreamUrl::parse("rtmp://example.test/live/key").unwrap();
    for token in [None, Some(secret)] {
        assert_eq!(
            legacy.clone().with_whip_bearer(token).unwrap_err(),
            WhipError::InvalidEndpoint
        );
    }
}

#[test]
fn ffmpeg_stream_entry_rejects_whip_before_spawning() {
    let config = FfmpegConfig {
        ffmpeg_bin: "/__flat_whip_s7_missing__/ffmpeg".into(),
        ..FfmpegConfig::new(160, 90, 20)
    };
    let result = FfmpegOutput::stream_url(config, "whips://example.test/whip");
    let Err(error) = result else {
        panic!("FFmpeg accepted a managed WHIP URL")
    };
    assert!(matches!(
        error,
        OutputError::Whip(WhipError::ManagedTransportRequired)
    ));
    assert_eq!(
        error.to_string(),
        "WHIP requires the desktop media transport"
    );
}

fn ice(url: &str, auth: Option<(&str, &str)>) -> WhipIceServer {
    WhipIceServer {
        url: url.into(),
        username: auth.map(|(user, _)| user.into()),
        credential: auth.map(|(_, credential)| credential.into()),
    }
}

#[test]
fn ice_links_parse_ordered_relations_quoted_pairs_and_safe_debug() {
    let first = r#"<STUN:Stun.Example:03478>; REL="alternate ice-server", <TURN:Relay.Example>; ReL=ICE-SERVER; UserName="s7,peer"; Credential="s7,\"password;tail"; CREDENTIAL-TYPE=Password"#;
    let mut lines = vec![
        first.to_owned(),
        "<stun:stun.example:3478>; rel=ice-server".into(),
    ];
    let mut expected = vec![
        ice("stun:stun.example:3478", None),
        ice(
            "turn:relay.example",
            Some(("s7,peer", "s7,\"password;tail")),
        ),
    ];
    for scheme in ["turn", "turns"] {
        for (query, normalized) in [
            ("", ""),
            ("?transport=UDP", "?transport=udp"),
            ("?transport=TcP", "?transport=tcp"),
        ] {
            for auth in [None, Some(("s7-user", "s7-password"))] {
                let params = if auth.is_some() {
                    "; username=s7-user; credential=s7-password"
                } else {
                    ""
                };
                lines.push(format!(
                    "<{scheme}:Other.Example:05349{query}>; rel=ice-server{params}"
                ));
                expected.push(ice(
                    &format!("{scheme}:other.example:5349{normalized}"),
                    auth,
                ));
            }
        }
    }
    let input: Vec<_> = lines.iter().map(String::as_str).collect();
    let parsed = parse_whip_ice_links(&input);
    assert_eq!(parsed, expected);
    for secret in ["s7,peer", "password", "relay.example", "stun.example"] {
        assert!(!format!("{parsed:?} {parsed:#?}").contains(secret));
    }
}

#[test]
fn ice_links_skip_bad_targets_parameters_and_unclosed_lines() {
    let mut bad: Vec<String> = [
        "<stun:bad.test>; rel=not-ice-server",
        "<stun:bad.test>; rel=next; rel=ice-server",
        "<turn:user@bad.test>; rel=ice-server",
        "<turn:bad.test#frag>; rel=ice-server",
        "<turn://bad.test>; rel=ice-server",
        "<https:bad.test>; rel=ice-server",
        "<turn:bad.test>; rel=ice-server; username=u; username=v; credential=p",
        "<turn:bad.test>; rel=ice-server; username=u; credential=p; credential=q",
        "<turn:bad.test>; rel=ice-server; credential-type=password; credential-type=password",
        "<turn:bad.test>; rel=ice-server; username=u; credential=p; credential-type=oauth",
        "<turn:bad.test>; rel=ice-server; username=\"unclosed, <stun:ignored.test>; rel=ice-server",
        "<stun:unclosed.test; rel=ice-server, <stun:ignored.test>; rel=ice-server",
        "<stun:bad.test?>; rel=ice-server",
        "<stun:bad.test?transport=udp>; rel=ice-server",
        "<stun:bad.test>; rel=ice-server; username=u",
        "<stun:bad.test>; rel=ice-server; credential=p",
        "<stun:bad.test>; rel=ice-server; credential-type=password",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for scheme in ["turn", "turns"] {
        for (query, params) in [
            ("?transport=sctp", ""),
            ("?transport=udp&extra=x", ""),
            ("", "; username=u"),
            ("", "; credential=c"),
            ("", "; username=\"\"; credential=c"),
            ("", "; username=u; credential=\"\""),
        ] {
            bad.push(format!(
                "<{scheme}:bad.test{query}>; rel=ice-server{params}"
            ));
        }
    }
    let mut headers: Vec<_> = bad.iter().map(String::as_str).collect();
    headers.push("<stun:ok.test>; rel=ice-server; rel=alternate");
    assert_eq!(parse_whip_ice_links(&headers), [ice("stun:ok.test", None)]);
    let more: Vec<_> = (0..34)
        .map(|n| format!("<stun:relay{n}.test>; rel=ice-server"))
        .collect();
    let headers: Vec<_> = more.iter().map(String::as_str).collect();
    let expected: Vec<_> = (0..32)
        .map(|n| ice(&format!("stun:relay{n}.test"), None))
        .collect();
    assert_eq!(parse_whip_ice_links(&headers), expected);
    let excess = "x".repeat(32 * 1024);
    assert!(parse_whip_ice_links(&[&excess, "<stun:later.test>; rel=ice-server"]).is_empty());
}

#[test]
fn retry_after_accepts_only_unsigned_decimal_seconds() {
    for (input, seconds) in [("0", 0), (" 42\t", 42), ("18446744073709551615", u64::MAX)] {
        assert_eq!(parse_whip_retry_after(input), Some(seconds));
    }
    for input in [
        "18446744073709551616",
        "Wed, 21 Oct 2015 07:28:00 GMT",
        "+5",
        "-5",
        "1,2",
        "",
        " ",
        "1 2",
        "１２",
    ] {
        assert_eq!(parse_whip_retry_after(input), None, "{input:?}");
    }
}

const MEDIA: u32 = 0x2600_0001;
const REPORTER: u32 = 0x1400_0002;

fn report(blocks: &[[u8; 24]], extension: &[u8], padding: u8) -> Vec<u8> {
    let mut packet = vec![
        0x80 | blocks.len() as u8 | if padding > 0 { 0x20 } else { 0 },
        201,
        0,
        0,
    ];
    packet.extend(REPORTER.to_be_bytes());
    for block in blocks {
        packet.extend(block);
    }
    packet.extend(extension);
    packet.resize(packet.len() + usize::from(padding), 0);
    if padding > 0 {
        *packet.last_mut().unwrap() = padding;
    }
    let words_minus_one = (packet.len() / 4 - 1) as u16;
    packet[2..4].copy_from_slice(&words_minus_one.to_be_bytes());
    packet
}

fn block(ssrc: u32, fraction: u8, loss: u32, lsr: u32, dlsr: u32) -> [u8; 24] {
    let mut block = [0; 24];
    block[0..4].copy_from_slice(&ssrc.to_be_bytes());
    block[4] = fraction;
    block[5..8].copy_from_slice(&loss.to_be_bytes()[1..]);
    block[12..16].copy_from_slice(&0x1234_5678_u32.to_be_bytes());
    block[16..20].copy_from_slice(&lsr.to_be_bytes());
    block[20..24].copy_from_slice(&dlsr.to_be_bytes());
    block
}

#[test]
fn receiver_report_selects_media_ssrc_and_decodes_loss_jitter_and_rtt() {
    let mut packet = report(
        &[
            block(REPORTER, 255, 100, 0, 0),
            block(MEDIA, 64, 7, 0x10000, 0x8000),
        ],
        &[],
        0,
    );
    let parse = |packet: &[u8]| {
        parse_whip_receiver_report(packet, 0x28000, MEDIA)
            .unwrap()
            .unwrap()
    };
    let media = parse(&packet);
    assert_eq!(media.packet_loss_pct, Some(25.0));
    assert_eq!(media.jitter, 0x1234_5678);
    assert_eq!(media.cumulative_lost, 7);
    assert_eq!(media.rtt_ms, Some(1000.0));
    for fraction in 0..=255 {
        packet[8 + 24 + 4] = fraction;
        assert_eq!(
            parse(&packet).packet_loss_pct,
            Some(f64::from(fraction) * 100.0 / 256.0)
        );
    }
}

#[test]
fn receiver_report_rejects_invalid_headers_lengths_and_padding() {
    use WhipRtcpError::*;
    let good_block = block(MEDIA, 64, 7, 0, 0);
    let good = report(&[good_block], &[], 0);
    let mut trailing = good.clone();
    trailing.extend(report(&[], &[], 0));
    let mut overlap = good.clone();
    overlap[0] |= 0x20;
    *overlap.last_mut().unwrap() = 4;
    let mut zero_pad = report(&[good_block], &[], 4);
    *zero_pad.last_mut().unwrap() = 0;
    let mut unaligned = zero_pad.clone();
    *unaligned.last_mut().unwrap() = 3;
    for (packet, error) in [
        (vec![0x81, 201, 0], Truncated),
        (vec![0x41, 201, 0, 0], InvalidVersion),
        (vec![0x81, 200, 0, 0], InvalidPacketType),
        (good[..31].to_vec(), Truncated),
        (trailing, InvalidLength),
        (vec![0x80, 201, 0, 0], InvalidLength),
        (vec![0x81, 201, 0, 1, 0, 0, 0, 0], InvalidLength),
        (vec![0xa1, 201, 0, 1, 0, 0, 0, 0], InvalidLength),
        (zero_pad, InvalidPadding),
        (unaligned, InvalidPadding),
        (overlap, InvalidPadding),
    ] {
        assert_eq!(
            parse_whip_receiver_report(&packet, 0, MEDIA),
            Err(error),
            "{packet:02x?}"
        );
    }
    let expected = parse_whip_receiver_report(&good, 0, MEDIA);
    assert!(matches!(expected, Ok(Some(_))));
    for (extension, pad) in [([].as_slice(), 4), ([1, 2, 3, 4].as_slice(), 0)] {
        assert_eq!(
            parse_whip_receiver_report(&report(&[good_block], extension, pad), 0, MEDIA),
            expected
        );
    }
}

#[test]
fn receiver_report_round_trip_handles_zero_negative_and_wrap() {
    for (arrival, lsr, dlsr, expected) in [
        (0x20000, 0, 0, None),
        (0x20000, 0x10000, 0, Some(1000.0)),
        (0x20000, 0x10000, 0x10000, Some(0.0)),
        (0x20000, 0x10000, 0x10001, None),
        (0x20000, 0x10000, 0x8000_0000, None),
        (0x8001_0000, 0x10000, 0, None),
        (0x0001_0000, 0xffff_0000, 0x8000, Some(1500.0)),
    ] {
        let packet = report(&[block(MEDIA, 64, 7, lsr, dlsr)], &[], 0);
        let telemetry = parse_whip_receiver_report(&packet, arrival, MEDIA)
            .unwrap()
            .unwrap();
        assert_eq!(telemetry.rtt_ms, expected);
        assert_eq!(telemetry.packet_loss_pct, Some(25.0));
    }
}

#[test]
fn receiver_report_handles_no_match_and_signed_24_bit_loss() {
    for packet in [
        report(&[], &[], 0),
        report(&[block(REPORTER, 0, 0, 0, 0)], &[], 0),
    ] {
        assert_eq!(parse_whip_receiver_report(&packet, 0, MEDIA), Ok(None));
    }
    for (bits, expected) in [(0xff_ffff, 0), (0x80_0000, 0), (0x7f_ffff, 8_388_607)] {
        let packet = report(&[block(MEDIA, 0, bits, 0, 0)], &[], 0);
        let stats = parse_whip_receiver_report(&packet, 0, MEDIA)
            .unwrap()
            .unwrap();
        assert_eq!(stats.cumulative_lost, expected);
    }
}

#[test]
fn whip_stats_serialize_only_present_gauges() {
    let old = wire::project(&OutputStats::default(), &[]);
    for key in ["rtt_ms", "packet_loss_pct"] {
        assert!(!old.contains_key(key));
    }
    let stats = OutputStats {
        rtt_ms: Some(0.0),
        packet_loss_pct: Some(25.0),
        ..Default::default()
    };
    let fields = wire::project(&stats, &[]);
    assert_eq!(fields["rtt_ms"].as_deref(), Some("0.0"));
    assert_eq!(fields["packet_loss_pct"].as_deref(), Some("25.0"));
    let round_trip: OutputStats = wire::read_stats_json(&wire::stats_json(fields));
    assert_eq!(
        (round_trip.rtt_ms, round_trip.packet_loss_pct),
        (Some(0.0), Some(25.0))
    );
    let legacy: OutputStats = wire::read_stats_json(&wire::stats_json(old));
    assert_eq!((legacy.rtt_ms, legacy.packet_loss_pct), (None, None));
}

#[test]
fn whip_privacy_masks_header_url_resource_and_ice_credential() {
    for (input, expected) in [
        (
            "before aUtHoRiZaTiOn: bEaReR S7secret.=\nnext",
            "before aUtHoRiZaTiOn: bEaReR [REDACTED]\nnext",
        ),
        (
            "peer WhIpS://user:pass@example.test/p?q=key#frag ready",
            "peer whips://[REDACTED] ready",
        ),
        (
            "Location: https://example.test/opaque?x=y\nGeolocation: retained",
            "Location: [REDACTED]\nGeolocation: retained",
        ),
        (
            "location=../other/private?key=value\nnext",
            "location=[REDACTED]\nnext",
        ),
        (
            "found /whip/resource/opaque?sig=hidden#tail here",
            "found [REDACTED] here",
        ),
        (
            "Link: <turn:relay.test>; rel=ice-server; credential=\"s7,secret;tail\"",
            "Link: <turn:relay.test>; rel=ice-server; credential=\"[REDACTED]\"",
        ),
        (
            r#"{"authorization":"Bearer secret.=","Location":"..\/slot\u003fopaque","note":"retained"}"#,
            r#"{"authorization":"Bearer [REDACTED]","Location":"[REDACTED]","note":"retained"}"#,
        ),
        (
            "Location: \nLocation: /private/next\nready",
            "Location: \nLocation: [REDACTED]\nready",
        ),
        (
            "SRT://relay?streamid=encoded%23id#keep",
            "SRT://relay?streamid=[REDACTED]#keep",
        ),
    ] {
        assert_eq!(redact_sensitive_text(input), expected);
    }
    let rtmp = redact_sensitive_text("before rtmps://relay.example/live/LegacyRtmpKey after");
    assert!(!rtmp.contains("LegacyRtmpKey"));
    assert!(rtmp.starts_with("before ") && rtmp.ends_with(" after") && rtmp.contains("[REDACTED]"));
}

// The flat-output harness can use Serde directly. This adapter records the
// top-level keys on config objects and reads/writes the flat stats JSON shape.
mod wire {
    use serde::{
        de::{self, value, DeserializeOwned, IntoDeserializer, Visitor},
        ser::{self, Impossible, SerializeStruct},
        Serialize,
    };
    use std::collections::BTreeMap;

    type Fields = BTreeMap<&'static str, Option<String>>;
    type Error = value::Error;

    pub(super) fn project(value: &impl Serialize, selected: &[&str]) -> Fields {
        match value.serialize(Probe { selected }).unwrap() {
            Wire::Object(fields) => fields,
            Wire::Scalar(_) => panic!("expected a serialized struct"),
        }
    }

    pub(super) fn stats_json(fields: Fields) -> String {
        let entries: Vec<_> = fields
            .into_iter()
            .map(|(key, value)| format!("{key:?}:{}", value.expect("missing JSON scalar")))
            .collect();
        format!("{{{}}}", entries.join(","))
    }

    pub(super) fn read_stats_json<T: DeserializeOwned>(json: &str) -> T {
        let body = json.strip_prefix('{').unwrap().strip_suffix('}').unwrap();
        let entries = body.split(',').map(|field| {
            let (key, scalar) = field.split_once(':').unwrap();
            (
                key.strip_prefix('"').unwrap().strip_suffix('"').unwrap(),
                Scalar(scalar),
            )
        });
        T::deserialize(value::MapDeserializer::new(entries)).unwrap()
    }

    struct Scalar<'a>(&'a str);

    impl<'de> IntoDeserializer<'de, Error> for Scalar<'de> {
        type Deserializer = Self;
        fn into_deserializer(self) -> Self {
            self
        }
    }

    impl<'de> de::Deserializer<'de> for Scalar<'de> {
        type Error = Error;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            match self.0 {
                "null" => visitor.visit_unit(),
                "true" => visitor.visit_bool(true),
                "false" => visitor.visit_bool(false),
                number => {
                    if let Ok(unsigned) = number.parse::<u64>() {
                        visitor.visit_u64(unsigned)
                    } else if let Ok(signed) = number.parse::<i64>() {
                        visitor.visit_i64(signed)
                    } else {
                        visitor.visit_f64(number.parse().map_err(de::Error::custom)?)
                    }
                }
            }
        }

        fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            if self.0 == "null" {
                visitor.visit_none()
            } else {
                visitor.visit_some(self)
            }
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf unit unit_struct newtype_struct seq tuple tuple_struct
            map struct enum identifier ignored_any
        }
    }

    enum Wire {
        Scalar(String),
        Object(Fields),
    }

    #[derive(Clone, Copy)]
    struct Probe<'a> {
        selected: &'a [&'a str],
    }

    struct Object<'a> {
        probe: Probe<'a>,
        fields: Fields,
    }

    impl SerializeStruct for Object<'_> {
        type Ok = Wire;
        type Error = Error;

        fn serialize_field<T: Serialize + ?Sized>(
            &mut self,
            key: &'static str,
            value: &T,
        ) -> Result<(), Error> {
            let selected = self.probe.selected;
            let scalar = if selected.is_empty() || selected.contains(&key) {
                match value.serialize(self.probe)? {
                    Wire::Scalar(scalar) => Some(scalar),
                    Wire::Object(_) => return Err(ser::Error::custom("expected a JSON scalar")),
                }
            } else {
                None
            };
            self.fields.insert(key, scalar);
            Ok(())
        }

        fn end(self) -> Result<Wire, Error> {
            Ok(Wire::Object(self.fields))
        }
    }

    macro_rules! number_serializers {
        ($($method:ident($kind:ty)),* $(,)?) => {
            $(fn $method(self, value: $kind) -> Result<Wire, Error> {
                Ok(Wire::Scalar(format!("{value:?}")))
            })*
        };
    }

    macro_rules! unsupported_serializers {
        ($( $method:ident($($arg:ident: $ty:ty),*) -> $result:ty; )*) => {
            $(fn $method(self, $($arg: $ty),*) -> Result<$result, Error> {
                Err(ser::Error::custom("unexpected shape for flat JSON projection"))
            })*
        };
    }

    impl<'a> ser::Serializer for Probe<'a> {
        type Ok = Wire;
        type Error = Error;
        type SerializeStruct = Object<'a>;
        type SerializeSeq = Impossible<Wire, Error>;
        type SerializeTuple = Impossible<Wire, Error>;
        type SerializeTupleStruct = Impossible<Wire, Error>;
        type SerializeTupleVariant = Impossible<Wire, Error>;
        type SerializeMap = Impossible<Wire, Error>;
        type SerializeStructVariant = Impossible<Wire, Error>;

        number_serializers!(
            serialize_bool(bool),
            serialize_i8(i8),
            serialize_i16(i16),
            serialize_i32(i32),
            serialize_i64(i64),
            serialize_i128(i128),
            serialize_u8(u8),
            serialize_u16(u16),
            serialize_u32(u32),
            serialize_u64(u64),
            serialize_u128(u128),
            serialize_f32(f32),
            serialize_f64(f64),
        );

        fn serialize_str(self, value: &str) -> Result<Wire, Error> {
            // These projected endpoint values are restricted to printable ASCII.
            assert!(value.bytes().all(|byte| (0x20..0x7f).contains(&byte)));
            Ok(Wire::Scalar(format!("{value:?}")))
        }
        fn serialize_none(self) -> Result<Wire, Error> {
            self.serialize_unit()
        }
        fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Wire, Error> {
            value.serialize(self)
        }
        fn serialize_unit(self) -> Result<Wire, Error> {
            Ok(Wire::Scalar("null".into()))
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<Wire, Error> {
            self.serialize_unit()
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
        ) -> Result<Wire, Error> {
            self.serialize_str(variant)
        }
        fn serialize_newtype_struct<T: Serialize + ?Sized>(
            self,
            _: &'static str,
            value: &T,
        ) -> Result<Wire, Error> {
            value.serialize(self)
        }
        fn serialize_newtype_variant<T: Serialize + ?Sized>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<Wire, Error> {
            Err(ser::Error::custom("unexpected newtype variant"))
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Object<'a>, Error> {
            Ok(Object {
                probe: self,
                fields: Fields::new(),
            })
        }
        unsupported_serializers! {
            serialize_char(_value: char) -> Wire;
            serialize_bytes(_value: &[u8]) -> Wire;
            serialize_seq(_len: Option<usize>) -> Self::SerializeSeq;
            serialize_tuple(_len: usize) -> Self::SerializeTuple;
            serialize_tuple_struct(_name: &'static str, _len: usize) -> Self::SerializeTupleStruct;
            serialize_tuple_variant(_name: &'static str, _index: u32, _variant: &'static str, _len: usize) -> Self::SerializeTupleVariant;
            serialize_map(_len: Option<usize>) -> Self::SerializeMap;
            serialize_struct_variant(_name: &'static str, _index: u32, _variant: &'static str, _len: usize) -> Self::SerializeStructVariant;
        }
    }
}
