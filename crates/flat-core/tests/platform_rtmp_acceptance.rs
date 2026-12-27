use flat_core::{
    AudioCodec, OutputConfig, PlatformRateControl, PlatformRtmpVideo, PresetKind, Project,
    RecordFormat, RecordingEncoderConfig, StreamPlatform, VideoCodec,
};
use serde_json::{json, Value};

const OPTIONS: [&str; 3] = [
    "enhanced_rtmp",
    "dynamic_bitrate",
    "dynamic_bitrate_min_kbps",
];

fn load(output: Value) -> Project {
    Project::from_json(&json!({ "output": output }).to_string()).unwrap()
}

fn wire(project: &Project) -> Value {
    serde_json::from_str(&project.to_json().unwrap()).unwrap()
}

fn assert_sparse(value: &Value) {
    for key in OPTIONS {
        assert!(value.get(key).is_none(), "{key} present in {value}");
    }
}

#[test]
fn platform_rtmp_legacy_json_and_recording_profiles_stay_sparse() {
    let defaults = OutputConfig::default();
    assert!(!defaults.enhanced_rtmp && !defaults.dynamic_bitrate);
    assert_eq!(defaults.dynamic_bitrate_min_kbps, None);
    assert_sparse(&serde_json::to_value(defaults).unwrap());
    assert_sparse(&serde_json::to_value(RecordingEncoderConfig::default()).unwrap());

    let legacy = Project::from_preset(PresetKind::GameStream);
    let legacy_json = legacy.to_json().unwrap();
    assert_eq!(
        serde_json::to_string(&legacy.output).unwrap(),
        concat!(
            r#"{"width":1920,"height":1080,"fps":60,"video_bitrate_kbps":6000,"audio_bitrate_kbps":160,"#,
            r#""audio_sample_rate":48000,"audio_channels":2,"encoder":"auto","record_format":"mp4","#,
            r#""encoder_preset":"veryfast","keyframe_interval_secs":2,"replay_buffer_seconds":30,"#,
            r#""record_enabled":false,"stream_enabled":false,"record_path":"recording.mp4","rtmp_url":null}"#,
        ),
    );
    let mut with_defaults = wire(&legacy);
    with_defaults["output"]["enhanced_rtmp"] = json!(false);
    with_defaults["output"]["dynamic_bitrate"] = json!(false);
    with_defaults["output"]["dynamic_bitrate_min_kbps"] = Value::Null;
    let restored = Project::from_json(&with_defaults.to_string()).unwrap();
    assert_eq!(restored.to_json().unwrap(), legacy_json);
    assert_sparse(&wire(&restored)["output"]);

    for (recording, expected) in [
        (Value::Null, (VideoCodec::H264, AudioCodec::Aac)),
        (
            json!({
                "video_codec": "h265", "audio_codec": "flac",
                "enhanced_rtmp": true, "dynamic_bitrate": true,
                "dynamic_bitrate_min_kbps": 1234
            }),
            (VideoCodec::H265, AudioCodec::Flac),
        ),
    ] {
        let project = load(json!({
            "video_codec": "h264", "audio_codec": "aac", "video_bitrate_kbps": 6000,
            "enhanced_rtmp": true, "dynamic_bitrate": true,
            "dynamic_bitrate_min_kbps": 2500, "recording_encoder": recording
        }));
        let output = &project.output;
        assert!(output.enhanced_rtmp && output.dynamic_bitrate);
        assert_eq!(output.dynamic_bitrate_min_kbps, Some(2500));
        let saved = wire(&project);
        assert_eq!(saved["output"]["enhanced_rtmp"], true);
        assert_eq!(saved["output"]["dynamic_bitrate"], true);
        assert_eq!(saved["output"]["dynamic_bitrate_min_kbps"], 2500);
        assert_sparse(&saved["output"]["recording_encoder"]);
        assert_sparse(&serde_json::to_value(RecordingEncoderConfig::from(output)).unwrap());
        assert_eq!(
            Project::from_json(&project.to_json().unwrap())
                .unwrap()
                .output,
            *output
        );
        let effective = output.effective_recording_config();
        assert_eq!((effective.video_codec, effective.audio_codec), expected);
        assert!(!effective.enhanced_rtmp && !effective.dynamic_bitrate);
        assert_eq!(effective.dynamic_bitrate_min_kbps, None);
        assert_sparse(&serde_json::to_value(&effective).unwrap());

        if recording.is_null() {
            let webm = OutputConfig {
                record_format: RecordFormat::Webm,
                ..output.clone()
            }
            .effective_recording_config();
            assert_eq!(
                (webm.video_codec, webm.audio_codec),
                (VideoCodec::Vp9, AudioCodec::Opus)
            );
            assert_sparse(&serde_json::to_value(webm).unwrap());
        }
    }
}

#[test]
fn platform_rtmp_rejects_invalid_json_and_normalizes_dynamic_floor() {
    for key in &OPTIONS[..2] {
        for invalid in ["null", "1", "0", r#""true""#, "{}", "[]"] {
            let input = format!(r#"{{"output":{{"{key}":{invalid}}}}}"#);
            assert!(Project::from_json(&input).is_err(), "{input}");
        }
    }
    for invalid in [
        "1.5",
        "-1",
        "4294967296",
        "1e20",
        r#""2500""#,
        "true",
        "false",
        "{}",
        "[]",
    ] {
        let input = format!(r#"{{"output":{{"dynamic_bitrate_min_kbps":{invalid}}}}}"#);
        assert!(Project::from_json(&input).is_err(), "{input}");
    }

    for (mode, enabled, target, raw, normalized_target, expected) in [
        ("cbr", true, 6000, "null", 6000, None),
        ("cbr", true, 6000, "0", 6000, Some(100)),
        ("cbr", true, 6000, "2500.0", 6000, Some(2500)),
        ("cbr", true, 6000, "2.5e3", 6000, Some(2500)),
        ("cbr", true, 6000, "7000", 6000, Some(6000)),
        ("cbr", false, 6000, "4294967295", 6000, Some(6000)),
        ("cqp", true, 6000, "2500", 6000, Some(2500)),
        ("vbr", true, 200000, "200000", 199999, Some(199999)),
    ] {
        let input = format!(
            r#"{{"output":{{"rate_control":"{mode}","video_bitrate_kbps":{target},"dynamic_bitrate":{enabled},"dynamic_bitrate_min_kbps":{raw}}}}}"#
        );
        let project = Project::from_json(&input).unwrap();
        assert_eq!(
            project.output.video_bitrate_kbps, normalized_target,
            "{input}"
        );
        assert_eq!(project.output.dynamic_bitrate, enabled, "{input}");
        assert_eq!(project.output.dynamic_bitrate_min_kbps, expected, "{input}");
        let mut sanitized = project.output.clone();
        sanitized.sanitize();
        assert_eq!(sanitized, project.output);
        assert_eq!(
            wire(&project)["output"].get(OPTIONS[2]).cloned(),
            expected.map(|n| json!(n))
        );
    }
    assert_eq!(load(json!({})).output.dynamic_bitrate_min_kbps, None);
}

fn platform(key: &str) -> StreamPlatform {
    serde_json::from_value(json!(key)).unwrap()
}

#[test]
fn platform_stream_limits_match_every_studio_platform() {
    use PlatformRateControl::{Any, CbrRecommended as Recommended, CbrRequired as Required};
    use PlatformRtmpVideo::{EnhancedLimited as Limited, EnhancedSupported as Supported, H264Only};

    for (key, video, audio, keyframes, rate_control, rtmp_video) in [
        (
            "twitch",
            (Some(6000), Some(8000)),
            (None, Some(320), Some(160)),
            (2, 2, 2),
            Recommended,
            Limited,
        ),
        (
            "youtube",
            (None, Some(51000)),
            (Some(128), Some(384), None),
            (2, 4, 2),
            Recommended,
            Supported,
        ),
        (
            "youtube_shorts",
            (None, Some(51000)),
            (Some(128), Some(384), None),
            (2, 4, 2),
            Recommended,
            Supported,
        ),
        (
            "kick",
            (None, Some(8000)),
            (None, Some(320), None),
            (2, 2, 2),
            Required,
            H264Only,
        ),
        (
            "x",
            (Some(9000), Some(12000)),
            (None, Some(128), Some(128)),
            (2, 3, 3),
            Any,
            H264Only,
        ),
        (
            "facebook",
            (Some(6000), None),
            (None, Some(128), Some(128)),
            (2, 2, 2),
            Recommended,
            H264Only,
        ),
        (
            "tiktok",
            (Some(6000), None),
            (None, Some(320), Some(160)),
            (2, 2, 2),
            Recommended,
            H264Only,
        ),
        (
            "niconico",
            (Some(6000), None),
            (None, Some(192), Some(128)),
            (2, 2, 2),
            Recommended,
            H264Only,
        ),
        (
            "twitcasting",
            (Some(6000), None),
            (Some(128), Some(256), None),
            (2, 2, 2),
            Recommended,
            H264Only,
        ),
        (
            "bilibili",
            (Some(6000), None),
            (None, Some(320), Some(160)),
            (2, 2, 2),
            Recommended,
            H264Only,
        ),
    ] {
        let limits = platform(key).stream_limits().unwrap();
        assert_eq!(
            (
                limits.recommended_video_max_kbps,
                limits.hard_video_max_kbps
            ),
            video,
            "{key}"
        );
        assert_eq!(
            (
                limits.audio_min_kbps,
                limits.audio_max_kbps,
                limits.recommended_audio_kbps
            ),
            audio,
            "{key}"
        );
        assert_eq!(
            (
                limits.keyframe_min_secs,
                limits.keyframe_max_secs,
                limits.recommended_keyframe_secs
            ),
            keyframes,
            "{key}"
        );
        assert_eq!(limits.rate_control, rate_control, "{key}");
        assert_eq!(limits.rtmp_video, rtmp_video, "{key}");
        assert_eq!(serde_json::to_value(platform(key)).unwrap(), key);
    }
    assert!(platform("custom").stream_limits().is_none());
    for (key, url, requires_key) in [
        ("twitch", "rtmp://live.twitch.tv/app", true),
        ("youtube", "rtmp://a.rtmp.youtube.com/live2", true),
        ("youtube_shorts", "rtmp://a.rtmp.youtube.com/live2", true),
        ("kick", "", true),
        ("x", "", true),
        ("facebook", "rtmps://live-api-s.facebook.com:443/rtmp", true),
        ("tiktok", "", true),
        ("niconico", "", true),
        ("twitcasting", "", true),
        ("bilibili", "", true),
        ("custom", "", false),
    ] {
        let platform = platform(key);
        assert_eq!(platform.default_url_base(), url, "{key}");
        assert_eq!(platform.requires_stream_key(), requires_key, "{key}");
    }
}

#[test]
fn platform_inference_uses_only_rtmp_host_at_label_boundaries() {
    for (suffix, key) in [
        ("youtube.com", "youtube"),
        ("twitch.tv", "twitch"),
        ("contribute.live-video.net", "twitch"),
        ("kick.com", "kick"),
        ("x.com", "x"),
        ("twitter.com", "x"),
        ("pscp.tv", "x"),
        ("pscp.com", "x"),
        ("facebook.com", "facebook"),
        ("tiktok.com", "tiktok"),
        ("tiktokv.com", "tiktok"),
        ("tiktokcdn.com", "tiktok"),
        ("nicovideo.jp", "niconico"),
        ("twitcasting.tv", "twitcasting"),
        ("bilibili.com", "bilibili"),
        ("live-push.bilivideo.com", "bilibili"),
    ] {
        for host in [suffix.to_owned(), format!("edge.{suffix}")] {
            let url =
                format!(" rtmps://{host}:65535/twitch.tv/youtube_shorts/fake-key?k=fake-query ");
            assert_eq!(
                StreamPlatform::infer_from_url(&url),
                Some(platform(key)),
                "{url}"
            );
        }
    }
    for (url, key) in [
        (
            " RTMPS://A.RTMPS.YouTube.COM.:443/live2/fake-key ",
            "youtube",
        ),
        ("rtmp://a.rtmp.youtube.com:1/live2/fake-key", "youtube"),
        (
            "rtmp://ingest.global-contribute.live-video.net/live/fake-key",
            "twitch",
        ),
        (
            "rtmp://liveorigin.dlive.nicovideo.jp/live/input",
            "niconico",
        ),
    ] {
        assert_eq!(
            StreamPlatform::infer_from_url(url),
            Some(platform(key)),
            "{url}"
        );
    }
    for url in [
        "",
        "rtmp://",
        "rtmp:///twitch.tv",
        "rtmp://bad-twitch.tv/live",
        "rtmp://twitch.tv.example.test/live",
        "rtmp://example.test/twitch.tv?site=twitch.tv",
        "rtmp://abc123.global-contribute.live-video.net/live",
        "rtmp://sub.ingest.global-contribute.live-video.net/live",
        "rtmp://global-contribute.live-video.net/live",
        "https://twitch.tv/live",
        "srt://twitch.tv:9000",
        "rtmp://127.0.0.1/twitch.tv",
        "rtmp://[::1]/live",
        "rtmp://user:fake-password@twitch.tv/live",
        "rtmp://twitch.tv:/live",
        "rtmp://twitch.tv:0/live",
        "rtmp://twitch.tv:65536/live",
        "rtmp://twitch.tv:+1/live",
        "rtmp://twitch.tv:443x/live",
        "rtmp://twitch.tv/live#fake",
        "rtmp://twitch.tv/live fake",
        "rtmp://twitch.tv/live\nkey",
        "rtmp://twitch.tv../live",
        "rtmp://x..twitch.tv/live",
        "rtmp://-x.twitch.tv/live",
        "rtmp://x-.twitch.tv/live",
        "rtmp://x_.twitch.tv/live",
        "rtmp://é.twitch.tv/live",
        "rtmp://%74witch.tv/live",
    ] {
        assert_eq!(StreamPlatform::infer_from_url(url), None, "{url}");
    }
}
