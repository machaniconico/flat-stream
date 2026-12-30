#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WhipError {
    #[error("Invalid WHIP endpoint URL")]
    InvalidEndpoint,
    #[error("Invalid WHIP Bearer token")]
    InvalidBearer,
    #[error("WHIP output is unavailable")]
    Unavailable,
    #[error("WHIP requires H.264 or AV1 video and Opus audio")]
    UnsupportedCodec,
    #[error("WHIP requires the desktop media transport")]
    ManagedTransportRequired,
    #[error("Invalid WHIP SDP offer")]
    InvalidOffer,
    #[error("WHIP response must be application/sdp")]
    InvalidAnswerType,
    #[error("Invalid WHIP SDP answer")]
    InvalidAnswer,
    #[error("WHIP response is missing Location")]
    MissingLocation,
    #[error("WHIP response has an unsafe Location")]
    UnsafeLocation,
    #[error("WHIP POST redirect rejected")]
    RedirectRejected,
    #[error("WHIP network request failed")]
    Network,
    #[error("WHIP operation timed out")]
    Timeout,
    #[error("WHIP authentication required (HTTP 401)")]
    Unauthorized,
    #[error("WHIP access denied (HTTP 403)")]
    Forbidden,
    #[error("WHIP method not allowed (HTTP 405)")]
    MethodNotAllowed,
    #[error("WHIP answer format not acceptable (HTTP 406)")]
    NotAcceptable,
    #[error("WHIP offer media type unsupported (HTTP 415)")]
    UnsupportedMediaType,
    #[error("WHIP rate limited (HTTP 429)")]
    RateLimited { retry_after_seconds: Option<u64> },
    #[error("WHIP server error (HTTP {status})")]
    Server {
        status: u16,
        retry_after_seconds: Option<u64>,
    },
    #[error("Unexpected WHIP response (HTTP {0})")]
    UnexpectedStatus(u16),
    #[error("WHIP session cleanup failed (HTTP {0})")]
    DeleteStatus(u16),
    #[error("WHIP media transport failed")]
    MediaFailed,
    #[error("WHIP media transport stop could not be confirmed")]
    StopUnconfirmed,
}
#[derive(Clone, PartialEq, Eq)] // custom Debug, omit all raw fields with a fixed marker
pub struct WhipIceServer {
    pub url: String,
    pub username: Option<String>,
    pub credential: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WhipRtcpTelemetry {
    pub rtt_ms: Option<f64>,
    pub packet_loss_pct: Option<f64>,
    pub cumulative_lost: u32,
    pub jitter: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhipRtcpError {
    Truncated,
    InvalidVersion,
    InvalidPacketType,
    InvalidLength,
    InvalidPadding,
}
impl WhipError {
    pub fn retry_after_seconds(&self) -> Option<u64> {
        match self {
            Self::RateLimited {
                retry_after_seconds,
            }
            | Self::Server {
                retry_after_seconds,
                ..
            } => *retry_after_seconds,
            _ => None,
        }
    }
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Network
                | Self::Timeout
                | Self::RateLimited { .. }
                | Self::Server { .. }
                | Self::MediaFailed
        )
    }
}
impl std::fmt::Debug for WhipIceServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WhipIceServer(***)")
    }
}
pub fn parse_whip_retry_after(value: &str) -> Option<u64> {
    let v = value.trim_matches([' ', '\t']);
    v.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| v.parse().ok())
        .flatten()
}

fn fields(value: &str, separator: char) -> impl Iterator<Item = &str> {
    let (mut quote, mut escape, mut angle) = (false, false, false);
    value.split(move |c| {
        if escape {
            escape = false
        } else if quote && c == '\\' {
            escape = true
        } else if !angle && c == '"' {
            quote = !quote
        } else if !quote && c == '<' {
            angle = true
        } else if !quote && c == '>' {
            angle = false
        } else {
            return !quote && !angle && c == separator;
        }
        false
    })
}
fn token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_~|".contains(&b) || b == 96)
}
fn parameter(s: &str) -> Option<(String, String)> {
    let (k, v) = s.trim().split_once('=')?;
    if !token(k.trim()) {
        return None;
    }
    let v = v.trim();
    let mut out = String::new();
    if token(v) {
        out.push_str(v)
    } else {
        let mut chars = v.strip_prefix('"')?.strip_suffix('"')?.chars();
        while let Some(c) = chars.next() {
            out.push(match c {
                '"' => return None,
                '\\' => chars.next()?,
                _ => c,
            })
        }
    }
    Some((k.trim().to_ascii_lowercase(), out))
}
pub fn is_sdp_content_type(value: &str) -> bool {
    let mut parts = fields(value, ';');
    parts
        .next()
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("application/sdp"))
        && parts.all(|s| parameter(s).is_some())
}
fn ice_link(value: &str) -> Option<WhipIceServer> {
    let mut parts = fields(value, ';');
    let (scheme, target) = parts
        .next()?
        .trim()
        .strip_prefix('<')?
        .strip_suffix('>')?
        .split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "stun" | "turn" | "turns") {
        return None;
    }
    let (host, query) = target
        .split_once('?')
        .map_or((target, None), |(h, q)| (h, Some(q)));
    let mut url = format!("{scheme}:{}", flat_core::whip_authority(host, false)?);
    if let Some(q) = query {
        let transport = q.strip_prefix("transport=")?.to_ascii_lowercase();
        if scheme == "stun" || !matches!(transport.as_str(), "udp" | "tcp") {
            return None;
        }
        url.push_str(&format!("?transport={transport}"));
    }
    let (mut rel, mut username, mut credential, mut kind) = (None, None, None, None);
    for part in parts {
        if token(part.trim())
            && !matches!(
                part.trim().to_ascii_lowercase().as_str(),
                "rel" | "username" | "credential" | "credential-type"
            )
        {
            continue;
        }
        let (k, v) = parameter(part)?;
        if v.chars().any(char::is_control) {
            return None;
        }
        let slot = match k.as_str() {
            "rel" if rel.is_none() => &mut rel,
            "username" => &mut username,
            "credential" => &mut credential,
            "credential-type" => &mut kind,
            _ => continue,
        };
        if v.is_empty() || slot.replace(v).is_some() {
            return None;
        }
    }
    if !rel?
        .split_ascii_whitespace()
        .any(|v| v.eq_ignore_ascii_case("ice-server"))
        || username.is_some() != credential.is_some()
        || kind
            .as_ref()
            .is_some_and(|k| !k.eq_ignore_ascii_case("password"))
        || scheme == "stun" && (username.is_some() || kind.is_some())
    {
        return None;
    }
    Some(WhipIceServer {
        url,
        username,
        credential,
    })
}
pub fn parse_whip_ice_links(headers: &[&str]) -> Vec<WhipIceServer> {
    let mut remaining = 32768;
    let mut result = Vec::new();
    for line in headers {
        if line.len() > remaining {
            break;
        }
        remaining -= line.len();
        for entry in fields(line, ',').filter_map(ice_link) {
            if !result.contains(&entry) {
                result.push(entry);
                if result.len() == 32 {
                    return result;
                }
            }
        }
    }
    result
}
pub fn parse_whip_receiver_report(
    packet: &[u8],
    arrival_ntp_short: u32,
    media_ssrc: u32,
) -> Result<Option<WhipRtcpTelemetry>, WhipRtcpError> {
    use WhipRtcpError::*;
    if packet.len() < 4 {
        return Err(Truncated);
    }
    if packet[0] >> 6 != 2 {
        return Err(InvalidVersion);
    }
    if packet[1] != 201 {
        return Err(InvalidPacketType);
    }
    let declared = (usize::from(u16::from_be_bytes([packet[2], packet[3]])) + 1) * 4;
    let min = 8 + 24 * usize::from(packet[0] & 31);
    if packet.len() < declared {
        return Err(Truncated);
    }
    if packet.len() != declared || declared < min {
        return Err(InvalidLength);
    }
    if packet[0] & 32 != 0 {
        let pad = usize::from(packet[declared - 1]);
        if pad == 0 || pad & 3 != 0 || pad > declared - min {
            return Err(InvalidPadding);
        }
    }
    for b in packet[8..min].chunks_exact(24) {
        let word = |i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap());
        if word(0) != media_ssrc {
            continue;
        }
        let lsr = word(16);
        let elapsed = arrival_ntp_short.wrapping_sub(lsr);
        let dlsr = word(20);
        return Ok(Some(WhipRtcpTelemetry {
            rtt_ms: (lsr != 0 && elapsed < 0x80000000 && dlsr <= elapsed)
                .then(|| f64::from(elapsed - dlsr) * 1000. / 65536.),
            packet_loss_pct: Some(f64::from(b[4]) * 100. / 256.),
            cumulative_lost: if b[5] & 128 != 0 {
                0
            } else {
                word(4) & 0xffffff
            },
            jitter: word(12),
        }));
    }
    Ok(None)
}

#[test]
fn ice_links_allow_valueless_extensions_only() {
    let link = "<stun:relay.example.test>; rel=ice-server";
    assert!(ice_link(&format!("{link}; extension")).is_some());
    assert!(ice_link(&format!("{link}; Credential")).is_none());
}
