use crate::OutputError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtmpUrl {
    raw: String,
    secure: bool,
    host: String,
    port: Option<u16>,
    path: String,
}

impl RtmpUrl {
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
        } else {
            return Err(OutputError::InvalidRtmpUrl(
                "scheme must be rtmp:// or rtmps://".to_string(),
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
        if !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
        {
            return Err(OutputError::InvalidRtmpUrl(format!("invalid host: {host}")));
        }
        let port = match port_str {
            Some("") => {
                return Err(OutputError::InvalidRtmpUrl(
                    "port is empty after ':'".to_string(),
                ))
            }
            Some(p) => {
                if !p.chars().all(|c| c.is_ascii_digit()) {
                    return Err(OutputError::InvalidRtmpUrl(format!(
                        "port must be numeric: {p}"
                    )));
                }
                let value: u32 = p
                    .parse()
                    .map_err(|_| OutputError::InvalidRtmpUrl(format!("invalid port: {p}")))?;
                if value == 0 || value > 65_535 {
                    return Err(OutputError::InvalidRtmpUrl(format!(
                        "port out of range: {p}"
                    )));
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
