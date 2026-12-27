use super::{
    FfmpegConfig,
    PreflightSeverity::{self, *},
    Project, StreamUrl,
};
use flat_core::{
    AudioCodec,
    PlatformRateControl::*,
    PlatformRtmpVideo::*,
    RateControlMode::*,
    StreamPlatform::{self, *},
    VideoCodec::*,
};

pub(super) fn evaluate(
    project: &Project,
    single: Option<&str>,
) -> Option<(PreflightSeverity, String)> {
    let config = FfmpegConfig::from_output_config(&project.output, "ffmpeg");
    let mut severity = Pass;
    let mut lines = Vec::new();
    let mut check = |platform: StreamPlatform, slot: String, rate: u32| {
        let Some(l) = platform.stream_limits() else {
            return;
        };
        let label = match platform {
            Twitch => "Twitch",
            Youtube => "YouTube Live",
            YoutubeShorts => "YouTube Shorts Live",
            Kick => "Kick",
            X => "X (Twitter) Live",
            Facebook => "Facebook Live",
            Tiktok => "TikTok LIVE",
            Niconico => "ニコニコ生放送",
            Twitcasting => "ツイキャス",
            Bilibili => "Bilibili Live",
            Custom => return,
        };
        let mut line = format!("{slot}（{label}）");
        let mut issue = |level: PreflightSeverity, text: String| {
            severity = severity.max(level);
            line.push_str(" ・ ");
            line.push_str(&text);
        };
        let video = match config.video_codec {
            H264 => "H.264",
            H265 => "H.265",
            Av1 => "AV1",
            Vp9 => "VP9",
        };
        if matches!(config.video_codec, H265 | Av1) && config.audio_codec == AudioCodec::Aac {
            match l.rtmp_video {
                H264Only => issue(
                    Fail,
                    format!("{video} ではなく H.264 と AAC を使用してください"),
                ),
                _ if !config.enhanced_rtmp => {
                    issue(Fail, format!("{video} には Enhanced RTMP が必要です"))
                }
                EnhancedLimited => issue(
                    Warn,
                    format!("{video} の受信対応を確認してください（標準は H.264 と AAC）"),
                ),
                EnhancedSupported => {}
            }
        } else if config.validate_rtmp().is_err() {
            let audio = match config.audio_codec {
                AudioCodec::Aac => "AAC",
                AudioCodec::Opus => "Opus",
                AudioCodec::Flac => "FLAC",
                AudioCodec::Alac => "ALAC",
                AudioCodec::Pcm => "PCM",
            };
            let msg = if config.enhanced_rtmp {
                format!(
                    "{video} / {audio} は Enhanced RTMP に対応していません（H.264・H.265・AV1 と AAC を選択してください）"
                )
            } else {
                format!(
                    "{video} / {audio} は RTMP に対応していません（H.264 と AAC を選択してください）"
                )
            };
            issue(Fail, msg);
        }
        if config.rate_control != Cqp {
            let rate = rate.clamp(100, config.rate_control.target_limit());
            if let Some(max) = l.hard_video_max_kbps.filter(|&m| rate > m) {
                issue(
                    Fail,
                    format!("映像 {rate} kbps は上限 {max} kbps を超えています"),
                )
            } else if let Some(max) = l.recommended_video_max_kbps.filter(|&m| rate > m) {
                issue(
                    Warn,
                    format!("映像 {rate} kbps は推奨上限 {max} kbps を超えています"),
                )
            }
        }
        let audio = config.audio_bitrate_kbps;
        if let Some(min) = l.audio_min_kbps.filter(|&m| audio < m) {
            issue(
                Warn,
                format!("音声 {audio} kbps を {min} kbps 以上にしてください"),
            )
        }
        if let Some(max) = l.audio_max_kbps.filter(|&m| audio > m) {
            issue(
                Warn,
                format!("音声 {audio} kbps を {max} kbps 以下にしてください"),
            )
        }
        let seconds = config.keyframe_interval_secs;
        if !(l.keyframe_min_secs..=l.keyframe_max_secs).contains(&seconds) {
            issue(
                Warn,
                format!(
                    "キーフレーム {seconds} 秒を推奨の {} 秒にしてください",
                    l.recommended_keyframe_secs
                ),
            )
        }
        if config.rate_control != Cbr {
            let mode = if config.rate_control == Vbr {
                "VBR"
            } else {
                "CQP"
            };
            match l.rate_control {
                Any => {}
                CbrRecommended => issue(Warn, format!("{mode} を使用中。CBR を推奨します")),
                CbrRequired => issue(Fail, format!("{mode} を使用中。CBR が必要です")),
            }
        }
        lines.push(line);
    };
    if let Some(p) = single.and_then(StreamPlatform::infer_from_url) {
        check(p, "単一配信".into(), config.video_bitrate_kbps)
    }
    for (i, t) in project
        .stream_targets
        .iter()
        .enumerate()
        .filter(|(_, t)| t.enabled)
    {
        let base = t.url_base.trim();
        if !base.is_empty() && !StreamUrl::parse(base).is_ok_and(|u| !u.is_srt()) {
            continue;
        }
        let p = if t.platform == Custom {
            StreamPlatform::infer_from_url(base).unwrap_or(Custom)
        } else {
            t.platform
        };
        check(
            p,
            format!("ターゲット {}", i + 1),
            t.video_bitrate_kbps.unwrap_or(config.video_bitrate_kbps),
        );
    }
    (!lines.is_empty()).then(|| (severity, lines.join("。")))
}
