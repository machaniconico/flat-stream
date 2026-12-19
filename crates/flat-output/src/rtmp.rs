use crate::OutputError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtmpUrl(StreamUrl);

impl RtmpUrl {
    pub fn parse(input: &str) -> Result<Self, OutputError> {
        let url = StreamUrl::parse(input)?;
        if url.is_srt() {
            return Err(OutputError::InvalidRtmpUrl("expected RTMP or RTMPS".into()));
        }
        Ok(Self(url))
    }
}

impl std::ops::Deref for RtmpUrl {
    type Target = StreamUrl;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub fn validate_stream_url(input: &str) -> Result<StreamUrl, OutputError> {
    StreamUrl::parse(input)
}

#[derive(Clone, PartialEq, Eq)]
pub struct StreamUrl {
    srt: bool,
    raw: String,
    secure: bool,
    host: String,
    port: Option<u16>,
    path: String,
}

impl std::fmt::Debug for StreamUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("StreamUrl").field(&self.host).finish()
    }
}

impl StreamUrl {
    pub fn is_srt(&self) -> bool {
        self.srt
    }

    pub fn parse(input: &str) -> Result<Self, OutputError> {
        if input.is_empty() {
            return Err(OutputError::InvalidRtmpUrl("URL is empty".to_string()));
        }
        if input.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(OutputError::InvalidRtmpUrl(
                "URL must not contain whitespace or control characters".to_string(),
            ));
        }
        let lower = input.to_ascii_lowercase();
        let (scheme, rest) = if let Some(rest) = lower.strip_prefix("rtmp://") {
            ("rtmp", &input[input.len() - rest.len()..])
        } else if let Some(rest) = lower.strip_prefix("rtmps://") {
            ("rtmps", &input[input.len() - rest.len()..])
        } else if let Some(rest) = lower.strip_prefix("srt://") {
            ("srt", &input[input.len() - rest.len()..])
        } else {
            return Err(OutputError::InvalidRtmpUrl(
                "scheme must be rtmp://, rtmps:// or srt://".to_string(),
            ));
        };
        if rest.is_empty() {
            return Err(OutputError::InvalidRtmpUrl("host is missing".to_string()));
        }
        let (authority, path) = match rest.find(['/', '?', '#']) {
            Some(idx) => (&rest[..idx], rest[idx..].to_string()),
            None => (rest, String::new()),
        };
        if authority.is_empty() {
            return Err(OutputError::InvalidRtmpUrl("host is missing".to_string()));
        }
        if authority.contains('@') {
            return Err(OutputError::InvalidRtmpUrl(
                "userinfo is not supported in RTMP URLs".to_string(),
            ));
        }
        let (host, port_str) = if let Some(stripped) = authority.strip_prefix('[') {
            let end = stripped
                .find(']')
                .ok_or_else(|| OutputError::InvalidRtmpUrl("unterminated IPv6 host".to_string()))?;
            let host = &stripped[..end];
            let tail = &stripped[end + 1..];
            if host.is_empty() {
                return Err(OutputError::InvalidRtmpUrl("host is empty".to_string()));
            }
            if let Some(port_part) = tail.strip_prefix(':') {
                (host, Some(port_part))
            } else if tail.is_empty() {
                (host, None)
            } else {
                return Err(OutputError::InvalidRtmpUrl(
                    "invalid characters after IPv6 host".to_string(),
                ));
            }
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            }
        };
        if host.is_empty() {
            return Err(OutputError::InvalidRtmpUrl("host is empty".to_string()));
        }
        if (authority.starts_with('[') && host.parse::<std::net::Ipv6Addr>().is_err())
            || (!authority.starts_with('[') && host.contains(':'))
        {
            return Err(OutputError::InvalidRtmpUrl("invalid host".into()));
        }
        if !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
        {
            return Err(OutputError::InvalidRtmpUrl("invalid host".into()));
        }
        let port = match port_str {
            Some("") => {
                return Err(OutputError::InvalidRtmpUrl(
                    "port is empty after ':'".to_string(),
                ))
            }
            Some(p) => {
                if !p.chars().all(|c| c.is_ascii_digit()) {
                    return Err(OutputError::InvalidRtmpUrl("port must be numeric".into()));
                }
                let value: u32 = p
                    .parse()
                    .map_err(|_| OutputError::InvalidRtmpUrl("invalid port".into()))?;
                if value == 0 || value > 65_535 {
                    return Err(OutputError::InvalidRtmpUrl("port out of range".into()));
                }
                Some(value as u16)
            }
            None => None,
        };
        if path.contains('#') {
            return Err(OutputError::InvalidRtmpUrl(
                "fragment is not allowed in RTMP URLs".to_string(),
            ));
        }
        Ok(Self {
            raw: input.to_string(),
            srt: scheme == "srt",
            secure: scheme == "rtmps",
            host: host.to_string(),
            port,
            path,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn is_secure(&self) -> bool {
        self.secure
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

pub fn validate_rtmp_url(input: &str) -> Result<RtmpUrl, OutputError> {
    RtmpUrl::parse(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_validation() {
        let url = validate_stream_url("srt://[::1]:9000?mode=caller").unwrap();
        assert!(url.is_srt());
        assert_eq!(url.port(), Some(9000));
        assert!(validate_rtmp_url(url.as_str()).is_err());
        assert!(validate_stream_url("srt://host").is_ok());
        for bad in [
            "srt://",
            "srt://:1",
            "srt://a:0",
            "srt://h:65536",
            "srt://a:b",
            "srt://a b",
            "srt://a\0",
            "srt://a:1:2",
        ] {
            assert!(validate_stream_url(bad).is_err());
        }
    }

    #[test]
    fn valid_rtmp_and_rtmps_urls_parse() {
        let url = validate_rtmp_url("rtmp://localhost:1935/live/stream-key").unwrap();
        assert!(!url.is_secure());
        assert_eq!(url.host(), "localhost");
        assert_eq!(url.port(), Some(1935));
        assert_eq!(url.path(), "/live/stream-key");
        assert_eq!(url.as_str(), "rtmp://localhost:1935/live/stream-key");

        let secure = validate_rtmp_url("rtmps://a.rtmp.youtube.com/live2/key").unwrap();
        assert!(secure.is_secure());
        assert_eq!(secure.host(), "a.rtmp.youtube.com");
        assert_eq!(secure.port(), None);

        let ipv6 = validate_rtmp_url("rtmp://[::1]:1935/live/x").unwrap();
        assert_eq!(ipv6.host(), "::1");
        assert_eq!(ipv6.port(), Some(1935));

        validate_rtmp_url("rtmp://127.0.0.1/live").unwrap();
    }

    #[test]
    fn invalid_rtmp_urls_are_rejected() {
        let invalid = [
            "",
            "http://example.com/live",
            "https://example.com/live",
            "rtsp://example.com/live",
            "rtmp://",
            "rtmp:///live",
            "rtmp://:1935/live",
            "rtmp://host:abc/live",
            "rtmp://host:0/live",
            "rtmp://host:70000/live",
            "rtmp://host:/live",
            "rtmp://user:pass@host/live",
            "rtmp://host/live key",
            "rtmp://host/live\nkey",
            "rtmp://bad host/live",
            "rtmp://host/live#frag",
            "not-a-url",
        ];
        for value in invalid {
            let result = validate_rtmp_url(value);
            let is_invalid = matches!(&result, Err(OutputError::InvalidRtmpUrl(_)));
            assert!(is_invalid, "expected reject for {value:?}, got {result:?}");
        }
    }
}
