//! A1 Multi-RTMP / Dual Output: flat-core 受け入れテスト(仕様書のみに基づく独立テスト)。
//!
//! 対象は `StreamPlatform` / `StreamOrientation` / `StreamTarget` / `Project.stream_targets` と
//! `redact_stream_secrets`。公開 API は crate root から参照する。

use flat_core::{
    redact_stream_secrets, stream_url_base_for_storage, valid_stream_target_id, PresetKind,
    Project, StreamOrientation, StreamPlatform, StreamTarget, StudioMacro, MAX_STREAM_TARGETS,
};

fn target(id: &str, platform: StreamPlatform) -> StreamTarget {
    StreamTarget {
        id: id.into(),
        platform,
        name: format!("name-{id}"),
        url_base: platform.default_url_base().into(),
        orientation: platform.allowed_orientations()[0],
        enabled: true,
        video_bitrate_kbps: None,
    }
}

fn empty_project() -> Project {
    Project::from_json("{}").expect("empty object is a valid project")
}

/// JSON テキストのトップレベルのキーを出現順に返す(整形の有無に依存しない)。
fn top_level_keys(json: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    let mut current = String::new();
    let mut chars = json.chars().peekable();
    while let Some(c) = chars.next() {
        if in_string {
            if escaped {
                escaped = false;
                current.push(c);
            } else if c == '\\' {
                escaped = true;
                current.push(c);
            } else if c == '"' {
                in_string = false;
                if depth == 1 {
                    // 直後(空白を除く)が ':' ならキー
                    let mut rest = chars.clone();
                    while let Some(&next) = rest.peek() {
                        if next.is_whitespace() {
                            rest.next();
                        } else {
                            break;
                        }
                    }
                    if rest.peek() == Some(&':') {
                        keys.push(std::mem::take(&mut current));
                    }
                }
                current.clear();
            } else {
                current.push(c);
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                current.clear();
            }
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    keys
}

#[test]
fn stream_targets_are_omitted_from_json_when_empty() {
    let project = empty_project();
    assert!(project.stream_targets.is_empty());
    let value: serde_json::Value = serde_json::from_str(&project.to_json().unwrap()).unwrap();
    assert!(value.get("stream_targets").is_none());

    for kind in PresetKind::all() {
        let json = Project::from_preset(kind).to_json().unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(
            value.get("stream_targets").is_none(),
            "preset {kind:?} must not emit stream_targets"
        );
        assert!(!json.contains("stream_targets"), "preset {kind:?}");
    }
}

#[test]
fn stream_targets_round_trip_without_secrets() {
    let mut project = empty_project();
    // macros が空だと位置を検証できないので 1 件入れる
    project.macros = vec![StudioMacro {
        id: "m1".into(),
        name: "M".into(),
        steps: Vec::new(),
    }];
    let mut with_bitrate = target("shorts", StreamPlatform::YoutubeShorts);
    with_bitrate.video_bitrate_kbps = Some(4500);
    let mut disabled = target("tw", StreamPlatform::Twitch);
    disabled.enabled = false;
    project.stream_targets = vec![
        target("yt", StreamPlatform::Youtube),
        with_bitrate,
        disabled,
        target("custom", StreamPlatform::Custom),
    ];
    assert_eq!(project.stream_targets.len(), MAX_STREAM_TARGETS);

    let json = project.to_json().unwrap();
    let restored = Project::from_json(&json).unwrap();
    assert_eq!(restored.stream_targets, project.stream_targets);
    assert_eq!(restored, project);

    assert!(!json.contains("\"stream_key\""));
    assert!(!json.contains("\"url\""));
    assert!(!json.contains("\"key\""));

    let keys = top_level_keys(&json);
    let macros = keys.iter().position(|k| k == "macros").expect("macros key");
    let targets = keys
        .iter()
        .position(|k| k == "stream_targets")
        .expect("stream_targets key");
    assert_eq!(targets, macros + 1, "stream_targets must follow macros: {keys:?}");
}

#[test]
fn stream_target_json_drops_unknown_secret_fields() {
    let json = r#"{
        "stream_targets": [{
            "id": "a",
            "platform": "youtube",
            "name": "Main",
            "url_base": "rtmp://a.rtmp.youtube.com/live2",
            "orientation": "landscape",
            "stream_key": "SECRET_STREAM_KEY_1",
            "url": "rtmp://host/app/SECRET_URL_TAIL_2",
            "key": "SECRET_PLAIN_KEY_3"
        }]
    }"#;
    let project = Project::from_json(json).expect("unknown keys must not be rejected");
    assert_eq!(project.stream_targets.len(), 1);
    let loaded = &project.stream_targets[0];
    assert_eq!(loaded.id, "a");
    assert_eq!(loaded.platform, StreamPlatform::Youtube);
    assert!(loaded.enabled, "enabled defaults to true");
    assert_eq!(loaded.video_bitrate_kbps, None);

    let output = project.to_json().unwrap();
    for secret in [
        "SECRET_STREAM_KEY_1",
        "SECRET_URL_TAIL_2",
        "SECRET_PLAIN_KEY_3",
    ] {
        assert!(!output.contains(secret), "{secret} leaked into JSON");
    }
    assert!(!output.contains("\"stream_key\"") && !output.contains("\"url\""));
    assert!(StreamTarget::default().enabled);
}

#[test]
fn stream_target_url_base_is_reduced_for_storage() {
    let table = [
        (
            "rtmp://a.rtmp.youtube.com/live2/abcd-1234",
            "rtmp://a.rtmp.youtube.com/live2",
        ),
        (
            "rtmps://live-api-s.facebook.com:443/rtmp/",
            "rtmps://live-api-s.facebook.com:443/rtmp",
        ),
        ("rtmp://user:pw@host/app/key?token=1", "rtmp://host/app"),
        (
            "srt://relay.example:9000?streamid=abc&passphrase=secret",
            "srt://relay.example:9000",
        ),
        ("https://example.com/x", ""),
        ("", ""),
        // 補足(仕様の手順 1〜5 から導かれるもの)
        ("  rtmp://host  ", "rtmp://host"),
        ("RTMPS://h.example/app/k", "rtmps://h.example/app"),
        ("rtmp://h//app/k", "rtmp://h/app"),
        ("rtmp://h:1935", "rtmp://h:1935"),
        ("rtmp://h/app#frag", "rtmp://h/app"),
        ("srt://host:9000/ignored/path", "srt://host:9000"),
        ("srt://host?x=1#y", "srt://host"),
        ("rtmp://host:0/app", ""),
        ("rtmp://host:65536/app", ""),
        ("rtmp://host:abc/app", ""),
        ("rtmp:///app", ""),
        ("rtmp://ho st/app", ""),
        ("ftp://host/app", ""),
        ("not a url", ""),
    ];
    for (input, expected) in table {
        let actual = stream_url_base_for_storage(input);
        assert_eq!(actual, expected, "input {input:?}");
        // 冪等
        assert_eq!(
            stream_url_base_for_storage(&actual),
            actual,
            "idempotent for {input:?}"
        );
    }
}

#[test]
fn stream_target_ids_follow_the_allowed_charset() {
    assert!(!valid_stream_target_id(""));
    assert!(!valid_stream_target_id(&"a".repeat(65)));
    assert!(!valid_stream_target_id("a b"));
    assert!(!valid_stream_target_id(" "));
    assert!(!valid_stream_target_id("a/b"));
    assert!(!valid_stream_target_id("あ"));
    assert!(!valid_stream_target_id("abc\u{e9}"));
    assert!(!valid_stream_target_id("a.b"));
    assert!(!valid_stream_target_id("a\n"));

    assert!(valid_stream_target_id("a"));
    assert!(valid_stream_target_id("Z"));
    assert!(valid_stream_target_id("0"));
    assert!(valid_stream_target_id("-"));
    assert!(valid_stream_target_id("_"));
    assert!(valid_stream_target_id(&"a".repeat(64)));
    assert!(valid_stream_target_id("Ab-09_z"));
}

#[test]
fn project_sanitize_limits_and_dedupes_stream_targets() {
    let mut project = empty_project();
    project.stream_targets = vec![
        target("a", StreamPlatform::Youtube),
        target("bad id", StreamPlatform::Twitch),
        target("b", StreamPlatform::Twitch),
        target("a", StreamPlatform::Kick), // 後から出た重複
        target("c", StreamPlatform::Custom),
        target("d", StreamPlatform::Custom),
        target("e", StreamPlatform::Custom),
    ];
    project.sanitize();
    let ids: Vec<&str> = project.stream_targets.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d"]);
    // 先に出た方が残る
    assert_eq!(project.stream_targets[0].platform, StreamPlatform::Youtube);

    let mut six = empty_project();
    six.stream_targets = ["a", "b", "a", "c", "b", "d"]
        .into_iter()
        .map(|id| target(id, StreamPlatform::Custom))
        .collect();
    six.sanitize();
    let ids: Vec<&str> = six.stream_targets.iter().map(|t| t.id.as_str()).collect();
    assert!(ids.len() <= MAX_STREAM_TARGETS);
    assert_eq!(ids, ["a", "b", "c", "d"]);
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len());
}

#[test]
fn stream_target_sanitize_enforces_platform_orientation_and_bitrate() {
    let mut t = target("a", StreamPlatform::Youtube);
    t.orientation = StreamOrientation::Portrait;
    t.sanitize();
    assert_eq!(t.orientation, StreamOrientation::Landscape);

    let mut t = target("a", StreamPlatform::YoutubeShorts);
    t.orientation = StreamOrientation::Landscape;
    t.sanitize();
    assert_eq!(t.orientation, StreamOrientation::Portrait);

    // 両方許可のプラットフォームは維持する
    for platform in [StreamPlatform::Twitcasting, StreamPlatform::Custom] {
        for orientation in [StreamOrientation::Landscape, StreamOrientation::Portrait] {
            let mut t = target("a", platform);
            t.orientation = orientation;
            t.sanitize();
            assert_eq!(t.orientation, orientation, "{platform:?}");
        }
    }

    for (input, expected) in [
        (Some(99), Some(100)),
        (Some(0), Some(100)),
        (Some(100), Some(100)),
        (Some(5_000), Some(5_000)),
        (Some(200_000), Some(200_000)),
        (Some(200_001), Some(200_000)),
        (Some(u32::MAX), Some(200_000)),
        (None, None),
    ] {
        let mut t = target("a", StreamPlatform::Custom);
        t.video_bitrate_kbps = input;
        t.sanitize();
        assert_eq!(t.video_bitrate_kbps, expected, "bitrate {input:?}");
    }

    // url_base は保存用の縮約を通る
    let mut t = target("a", StreamPlatform::Youtube);
    t.url_base = "rtmp://user:pw@a.rtmp.youtube.com/live2/KEY?x=1".into();
    t.sanitize();
    assert_eq!(t.url_base, "rtmp://a.rtmp.youtube.com/live2");
}

#[test]
fn stream_target_name_truncates_on_char_boundaries() {
    let mut t = target("a", StreamPlatform::Custom);
    t.name = "あ".repeat(100);
    t.sanitize();
    assert_eq!(t.name.chars().count(), 64);

    let mut t = target("a", StreamPlatform::Custom);
    t.name = "😀".repeat(100);
    t.sanitize();
    assert_eq!(t.name.chars().count(), 64);
    assert!(t.name.chars().all(|c| c == '😀'));

    let mut t = target("a", StreamPlatform::Custom);
    t.name = "  \u{7}ab\tc\n\u{0}d  ".into();
    t.sanitize();
    assert_eq!(t.name, "abcd");

    // 空は許可する
    let mut t = target("a", StreamPlatform::Custom);
    t.name = " \u{7} ".into();
    t.sanitize();
    assert_eq!(t.name, "");

    // 64 文字ちょうどは変わらない
    let mut t = target("a", StreamPlatform::Custom);
    t.name = "x".repeat(64);
    t.sanitize();
    assert_eq!(t.name, "x".repeat(64));
}

#[test]
fn stream_platform_presets_match_spec_table() {
    use StreamOrientation::{Landscape, Portrait};
    // (serde 名, default_url_base, 許可する向き, キー必須)
    let table: [(&str, &str, &[StreamOrientation], bool); 11] = [
        ("youtube", "rtmp://a.rtmp.youtube.com/live2", &[Landscape], true),
        (
            "youtube_shorts",
            "rtmp://a.rtmp.youtube.com/live2",
            &[Portrait],
            true,
        ),
        ("twitch", "rtmp://live.twitch.tv/app", &[Landscape], true),
        ("tiktok", "", &[Portrait], true),
        ("kick", "", &[Landscape], true),
        ("niconico", "", &[Landscape], true),
        ("twitcasting", "", &[Landscape, Portrait], true),
        ("x", "", &[Landscape], true),
        (
            "facebook",
            "rtmps://live-api-s.facebook.com:443/rtmp",
            &[Landscape],
            true,
        ),
        ("bilibili", "", &[Landscape], true),
        ("custom", "", &[Landscape, Portrait], false),
    ];
    assert_eq!(StreamPlatform::ALL.len(), 11);
    for (platform, (name, url_base, orientations, key_required)) in
        StreamPlatform::ALL.into_iter().zip(table)
    {
        assert_eq!(
            serde_json::to_value(platform).unwrap(),
            serde_json::Value::String(name.into()),
            "serde name"
        );
        let parsed: StreamPlatform =
            serde_json::from_value(serde_json::Value::String(name.into())).unwrap();
        assert_eq!(parsed, platform);
        assert_eq!(platform.default_url_base(), url_base, "{name}");
        assert_eq!(platform.allowed_orientations(), orientations, "{name}");
        assert_eq!(platform.requires_stream_key(), key_required, "{name}");
    }
    assert_eq!(StreamPlatform::default(), StreamPlatform::Custom);
    assert_eq!(StreamOrientation::default(), StreamOrientation::Landscape);
    assert_eq!(
        serde_json::to_value(StreamOrientation::Portrait).unwrap(),
        serde_json::Value::String("portrait".into())
    );
    assert_eq!(MAX_STREAM_TARGETS, 4);
}

#[test]
fn redacts_explicit_stream_secrets_everywhere() {
    let text = "ffmpeg said: bad key LIVE_abc123xyz while pushing; again LIVE_abc123xyz";
    let redacted = redact_stream_secrets(text, &["LIVE_abc123xyz"]);
    assert!(!redacted.contains("LIVE_abc123xyz"), "{redacted}");
    assert!(redacted.contains("***"));
    assert!(redacted.contains("ffmpeg said"));

    let two = redact_stream_secrets("a=FIRST_SECRET b=SECOND_SECRET", &["FIRST_SECRET", "SECOND_SECRET"]);
    assert!(!two.contains("FIRST_SECRET") && !two.contains("SECOND_SECRET"), "{two}");
}

#[test]
fn redacts_rtmp_tail_segments_and_query_tokens() {
    let redacted = redact_stream_secrets(
        "connect rtmp://h/app/TAILKEY?sign=SIGNTOKEN failed",
        &[],
    );
    assert!(redacted.contains("rtmp://h/app"), "{redacted}");
    assert!(!redacted.contains("TAILKEY"), "{redacted}");
    assert!(!redacted.contains("SIGNTOKEN"), "{redacted}");
    assert!(!redacted.contains("sign="), "{redacted}");
    assert!(redacted.contains("***"));

    let secure = redact_stream_secrets(
        "rtmps://live-api-s.facebook.com:443/rtmp/FBKEY123/extra?x=1 closed",
        &[],
    );
    assert!(secure.contains("rtmps://live-api-s.facebook.com:443/rtmp"), "{secure}");
    assert!(!secure.contains("FBKEY123") && !secure.contains("extra"), "{secure}");
}

#[test]
fn redacts_srt_passphrase_and_streamid() {
    let redacted = redact_stream_secrets(
        "open srt://h:9000?streamid=SID_VALUE&passphrase=PASS_VALUE timeout",
        &[],
    );
    assert!(redacted.contains("srt://h:9000"), "{redacted}");
    assert!(!redacted.contains("SID_VALUE"), "{redacted}");
    assert!(!redacted.contains("PASS_VALUE"), "{redacted}");
    assert!(!redacted.contains("passphrase="), "{redacted}");
    assert!(redacted.contains("timeout"));
}

#[test]
fn redacts_url_userinfo() {
    let redacted = redact_stream_secrets("auth rtmp://alice:hunter2@host/app/k1 rejected", &[]);
    assert!(!redacted.contains("hunter2"), "{redacted}");
    assert!(!redacted.contains("alice"), "{redacted}");
    assert!(!redacted.contains('@'), "{redacted}");
    assert!(redacted.contains("host/app"), "{redacted}");
    assert!(!redacted.contains("/k1"), "{redacted}");

    let srt = redact_stream_secrets("srt://bob:pw9@relay.example:9000?streamid=s", &[]);
    assert!(!srt.contains("bob") && !srt.contains("pw9") && !srt.contains("streamid=s"), "{srt}");
    assert!(srt.contains("relay.example:9000"));
}

#[test]
fn stream_secret_redaction_is_idempotent_and_keeps_plain_text() {
    let inputs = [
        "connect rtmp://h/app/TAILKEY?sign=SIGNTOKEN failed with LIVE_key",
        "srt://h:9000?streamid=SID&passphrase=PASS",
        "rtmp://alice:hunter2@host/app/k1",
        "no urls here, only LIVE_key",
    ];
    for input in inputs {
        let once = redact_stream_secrets(input, &["LIVE_key"]);
        let twice = redact_stream_secrets(&once, &["LIVE_key"]);
        assert_eq!(once, twice, "not idempotent for {input:?}");
    }

    for plain in [
        "Connection failed after 3 retries",
        "frame dimensions 320x180 do not match expected 180x320",
        "",
    ] {
        assert_eq!(redact_stream_secrets(plain, &[]), plain);
        assert_eq!(redact_stream_secrets(plain, &["unrelated-secret"]), plain);
        // 空の secret は無視する(全文字列を "***" にしない)
        assert_eq!(redact_stream_secrets(plain, &[""]), plain);
    }
}
