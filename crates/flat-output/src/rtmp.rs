use crate::OutputError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtmpUrl(StreamUrl);

impl RtmpUrl {
    pub fn parse(input: &str) -> Result<Self, OutputError> {
        let url = StreamUrl::parse(input)?;
        if url.is_srt() || url.is_whip() {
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
    bearer: Option<String>,
    srt: bool,
    raw: String,
    secure: bool,
    host: String,
    port: Option<u16>,
    path: String,
}

impl std::fmt::Debug for StreamUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.srt || self.is_whip() {
            return f.write_str("StreamUrl(***)");
        }
        f.debug_tuple("StreamUrl").field(&self.host).finish()
    }
}

const SRT_KEYS: &[&str] = &[
    "mode",
    "transtype",
    "latency",
    "pkt_size",
    "payload_size",
    "pbkeylen",
    "passphrase",
    "streamid",
];

fn srt_pairs(url: &str) -> impl Iterator<Item = (&str, &str)> {
    url.split_once('?')
        .into_iter()
        .flat_map(|(_, query)| query.split('&'))
        .filter(|s| !s.is_empty())
        .map(|s| s.split_once('=').unwrap_or((s, "")))
        .map(|(key, v)| {
            (
                if key == "payload_size" {
                    "pkt_size"
                } else {
                    key
                },
                v,
            )
        })
}

fn validate_srt_query(url: &str) -> Result<(), OutputError> {
    use OutputError::InvalidRtmpUrl;
    let mut seen = std::collections::HashMap::new();
    for (key, raw) in srt_pairs(url) {
        if key.is_empty()
            || (!SRT_KEYS.contains(&key)
                && flat_core::decode_percent(key, false)
                    .is_some_and(|k| SRT_KEYS.iter().any(|name| name.eq_ignore_ascii_case(&k))))
        {
            return Err(InvalidRtmpUrl("invalid SRT option name".into()));
        }
        let invalid = || InvalidRtmpUrl(format!("invalid SRT option: {key}"));
        let value = match key {
            "mode" if !matches!(raw, "caller" | "listener" | "rendezvous") => return Err(invalid()),
            "transtype" if !matches!(raw, "live" | "file") => return Err(invalid()),
            "latency" | "pkt_size" | "pbkeylen" => {
                if !raw.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid());
                }
                let n = raw.parse::<u32>().map_err(|_| invalid())?;
                let valid = match key {
                    "latency" => (20_000..=8_000_000).contains(&n),
                    "pkt_size" => (188..=1456).contains(&n),
                    _ => matches!(n, 0 | 16 | 24 | 32),
                };
                if !valid {
                    return Err(invalid());
                }
                n.to_string()
            }
            "passphrase" | "streamid" => flat_core::decode_percent(raw, true)
                .filter(|s| {
                    !s.is_empty()
                        && !s.chars().any(char::is_control)
                        && (key != "passphrase" || (10..=79).contains(&s.len()))
                })
                .ok_or_else(invalid)?,
            _ => raw.to_owned(),
        };
        if seen.get(key).is_some_and(|prev| prev != &value) {
            return Err(InvalidRtmpUrl("conflicting SRT query options".into()));
        }
        seen.insert(key, value);
    }
    if seen.get("pbkeylen").is_some_and(|v| v != "0") && !seen.contains_key("passphrase") {
        return Err(InvalidRtmpUrl("SRT pbkeylen requires a passphrase".into()));
    }
    Ok(())
}

impl StreamUrl {
    pub fn ffmpeg_srt_url(&self) -> String {
        let mut url = self.raw.clone();
        if !self.srt {
            return url;
        }
        url[..3].make_ascii_lowercase();
        for (key, value) in [
            ("mode", "caller"),
            ("transtype", "live"),
            ("pkt_size", "1316"),
            ("latency", "120000"),
        ] {
            if srt_pairs(&self.raw).any(|(k, _)| k == key) {
                continue;
            }
            match url.split_once('?') {
                None => url.push('?'),
                Some((_, query)) if !query.is_empty() && !query.ends_with('&') => url.push('&'),
                _ => {}
            }
            url.push_str(key);
            url.push('=');
            url.push_str(value);
        }
        url
    }

    pub fn is_srt(&self) -> bool {
        self.srt
    }

    pub fn parse(input: &str) -> Result<Self, OutputError> {
        if flat_core::has_whip_scheme(input) {
            let raw = flat_core::normalize_whip_endpoint(input)
                .ok_or(crate::whip::WhipError::InvalidEndpoint)?;
            let mut url = Self::parse(&raw.replacen("whip", "rtmp", 1))?;
            url.raw = raw;
            url.secure = false;
            return Ok(url);
        }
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
        if scheme == "srt" {
            validate_srt_query(input)?;
        }
        Ok(Self {
            bearer: None,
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

impl StreamUrl {
    pub fn is_whip(&self) -> bool {
        flat_core::has_whip_scheme(&self.raw)
    }
    pub fn whip_http_url(&self) -> Option<String> {
        self.is_whip().then(|| self.raw.replacen("whip", "http", 1))
    }
    pub fn whip_bearer(&self) -> Option<&str> {
        self.bearer.as_deref()
    }
    pub fn with_whip_bearer(
        mut self,
        bearer: Option<&str>,
    ) -> Result<Self, crate::whip::WhipError> {
        use crate::whip::WhipError;
        if !self.is_whip() {
            return Err(WhipError::InvalidEndpoint);
        }
        self.bearer = bearer
            .map(|s| s.trim_matches([' ', '\t']))
            .filter(|s| !s.is_empty())
            .map(String::from);
        if let Some(token) = self.whip_bearer() {
            let body = token.trim_end_matches('=');
            if body.is_empty()
                || token.len() > 4096
                || !body
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._~+/-".contains(&c))
                || self.reflects_bearer(&self.raw)
            {
                return Err(WhipError::InvalidBearer);
            }
        }
        Ok(self)
    }
    pub fn reflects_bearer(&self, value: &str) -> bool {
        let Some(token) = self.whip_bearer() else {
            return false;
        };
        let mut s = value.to_owned();
        loop {
            let rest = s.split_once("://").map_or(s.as_str(), |(_, r)| r);
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            if token.len() >= 8 && s.contains(token)
                || host
                    .split(['.', ':'])
                    .any(|v| v.eq_ignore_ascii_case(token))
                || path.split(['/', '?', '&']).any(|v| {
                    v == token
                        || v.split_once('=')
                            .is_some_and(|(k, v)| k == token || v == token)
                })
            {
                return true;
            }
            if !s.contains('%') {
                return false;
            }
            // Decode percent octets independently, including beside non-UTF8 path bytes.
            let mut decoded = Vec::with_capacity(s.len());
            let mut bytes = s.as_bytes();
            while let Some((&first, rest)) = bytes.split_first() {
                bytes = rest;
                if first == b'%' && rest.len() >= 2 {
                    if let (Some(a), Some(b)) = (
                        (rest[0] as char).to_digit(16),
                        (rest[1] as char).to_digit(16),
                    ) {
                        decoded.push((16 * a + b) as u8);
                        bytes = &rest[2..];
                        continue;
                    }
                }
                decoded.push(first)
            }
            if decoded.len() == s.len() {
                return false;
            }
            s = String::from_utf8_lossy(&decoded).into_owned();
        }
    }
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
