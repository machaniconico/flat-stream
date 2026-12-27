use crate::StreamPlatform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformRateControl {
    Any,
    CbrRecommended,
    CbrRequired,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformRtmpVideo {
    H264Only,
    EnhancedLimited,
    EnhancedSupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformStreamLimits {
    pub recommended_video_max_kbps: Option<u32>,
    pub hard_video_max_kbps: Option<u32>,
    pub audio_min_kbps: Option<u32>,
    pub audio_max_kbps: Option<u32>,
    pub recommended_audio_kbps: Option<u32>,
    pub keyframe_min_secs: u32,
    pub keyframe_max_secs: u32,
    pub recommended_keyframe_secs: u32,
    pub rate_control: PlatformRateControl,
    pub rtmp_video: PlatformRtmpVideo,
}

impl StreamPlatform {
    pub fn stream_limits(self) -> Option<PlatformStreamLimits> {
        use PlatformRateControl::*;
        use PlatformRtmpVideo::*;
        let standard = PlatformStreamLimits {
            recommended_video_max_kbps: Some(6000),
            hard_video_max_kbps: None,
            audio_min_kbps: None,
            audio_max_kbps: Some(320),
            recommended_audio_kbps: Some(160),
            keyframe_min_secs: 2,
            keyframe_max_secs: 2,
            recommended_keyframe_secs: 2,
            rate_control: CbrRecommended,
            rtmp_video: H264Only,
        };
        Some(match self {
            Self::Custom => return None,
            Self::Twitch => PlatformStreamLimits {
                hard_video_max_kbps: Some(8000),
                rtmp_video: EnhancedLimited,
                ..standard
            },
            Self::Youtube | Self::YoutubeShorts => PlatformStreamLimits {
                recommended_video_max_kbps: None,
                hard_video_max_kbps: Some(51000),
                audio_min_kbps: Some(128),
                audio_max_kbps: Some(384),
                recommended_audio_kbps: None,
                keyframe_max_secs: 4,
                rtmp_video: EnhancedSupported,
                ..standard
            },
            Self::Kick => PlatformStreamLimits {
                recommended_video_max_kbps: None,
                hard_video_max_kbps: Some(8000),
                recommended_audio_kbps: None,
                rate_control: CbrRequired,
                ..standard
            },
            Self::X => PlatformStreamLimits {
                recommended_video_max_kbps: Some(9000),
                hard_video_max_kbps: Some(12000),
                audio_max_kbps: Some(128),
                recommended_audio_kbps: Some(128),
                keyframe_max_secs: 3,
                recommended_keyframe_secs: 3,
                rate_control: Any,
                ..standard
            },
            Self::Facebook => PlatformStreamLimits {
                audio_max_kbps: Some(128),
                recommended_audio_kbps: Some(128),
                ..standard
            },
            Self::Niconico => PlatformStreamLimits {
                audio_max_kbps: Some(192),
                recommended_audio_kbps: Some(128),
                ..standard
            },
            Self::Twitcasting => PlatformStreamLimits {
                audio_min_kbps: Some(128),
                audio_max_kbps: Some(256),
                recommended_audio_kbps: None,
                ..standard
            },
            Self::Tiktok | Self::Bilibili => standard,
        })
    }

    pub fn infer_from_url(url: &str) -> Option<Self> {
        let url = url.trim();
        if url.contains('#') || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
        let (scheme, rest) = url.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("rtmp") && !scheme.eq_ignore_ascii_case("rtmps") {
            return None;
        }
        let authority = rest.split(['/', '?']).next()?;
        let host = if let Some((host, port)) = authority.split_once(':') {
            if !port.bytes().all(|c| c.is_ascii_digit()) || port.parse::<u16>().ok()? == 0 {
                return None;
            }
            host
        } else {
            authority
        };
        let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
        if host.len() > 253
            || host.split('.').any(|l| {
                l.is_empty()
                    || l.len() > 63
                    || l.starts_with('-')
                    || l.ends_with('-')
                    || !l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
        {
            return None;
        }
        if host == "ingest.global-contribute.live-video.net" {
            return Some(Self::Twitch);
        }
        [
            ("youtube.com", Self::Youtube),
            ("twitch.tv", Self::Twitch),
            ("contribute.live-video.net", Self::Twitch),
            ("kick.com", Self::Kick),
            ("x.com", Self::X),
            ("twitter.com", Self::X),
            ("pscp.tv", Self::X),
            ("pscp.com", Self::X),
            ("facebook.com", Self::Facebook),
            ("tiktok.com", Self::Tiktok),
            ("tiktokv.com", Self::Tiktok),
            ("tiktokcdn.com", Self::Tiktok),
            ("nicovideo.jp", Self::Niconico),
            ("twitcasting.tv", Self::Twitcasting),
            ("bilibili.com", Self::Bilibili),
            ("live-push.bilivideo.com", Self::Bilibili),
        ]
        .into_iter()
        .find_map(|(suffix, p)| {
            host.strip_suffix(suffix)
                .filter(|prefix| prefix.is_empty() || prefix.ends_with('.'))
                .map(|_| p)
        })
    }
}
