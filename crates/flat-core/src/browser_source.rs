//! Browser policy shared by the supervisor and the isolated host.
use std::net::IpAddr;
use BrowserUrlDenial::Denied;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BrowserUrlMode {
    PublicHttps,
    Localhost,
}
pub struct BrowserUrlDecision {
    pub mode: BrowserUrlMode,
    pub host: String,
    pub port: u16,
}
#[derive(Debug)]
pub enum BrowserUrlDenial {
    Denied,
    LocalhostApprovalRequired,
}
#[derive(Debug)]
pub struct BrowserHtmlDenied;
#[derive(Debug)]
pub struct BrowserDnsDenied;
#[derive(Clone, Copy)]
pub enum BrowserDocumentMode {
    PublicHttps,
    Localhost { port: u16 },
    LocalHtml,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrowserRequestKind {
    Navigation,
    Subresource,
    WebSocket,
}

pub fn validate_local_html(bytes: &[u8]) -> Result<(), BrowserHtmlDenied> {
    if (1..=1048576).contains(&bytes.len())
        && !bytes.contains(&0)
        && std::str::from_utf8(bytes).is_ok()
    {
        Ok(())
    } else {
        Err(BrowserHtmlDenied)
    }
}
pub fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(ip) => {
            if let Some(ip) = ip.to_ipv4_mapped() {
                is_public_address(ip.into())
            } else {
                let [a, b, ..] = ip.segments();
                (0x2000..=0x3fff).contains(&a)
                    && !matches!(
                        (a, b),
                        (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                    )
            }
        }
    }
}
pub fn validate_dns_answers(answers: &[IpAddr]) -> Result<Vec<IpAddr>, BrowserDnsDenied> {
    if !answers.is_empty() && answers.iter().copied().all(is_public_address) {
        Ok(answers.to_vec())
    } else {
        Err(BrowserDnsDenied)
    }
}
fn public_name(host: &str) -> bool {
    let Some((_, last)) = host.rsplit_once('.') else {
        return false;
    };
    host.len() <= 253
        && last.bytes().any(|b| b.is_ascii_alphabetic())
        && !last
            .strip_prefix("0x")
            .is_some_and(|v| v.bytes().all(|b| b.is_ascii_hexdigit()))
        && !matches!(host, "home.arpa" | "localhost.localdomain")
        && ![".localhost", ".local", ".internal", ".home.arpa"]
            .iter()
            .any(|s| host.ends_with(s))
        && host.split('.').all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}
pub fn check_url(
    url: &str,
    localhost_approved: bool,
) -> Result<BrowserUrlDecision, BrowserUrlDenial> {
    parse(url, localhost_approved, false)
}
fn parse(url: &str, approved: bool, socket: bool) -> Result<BrowserUrlDecision, BrowserUrlDenial> {
    if url.len() > 4096
        || url
            .bytes()
            .any(|c| !c.is_ascii_graphic() || matches!(c, b'\\' | b'"' | b'<' | b'>'))
    {
        return Err(Denied);
    }
    for (i, _) in url.match_indices('%') {
        let digits = url.get(i + 1..i + 3).ok_or(Denied)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit())
            || matches!(
                u8::from_str_radix(digits, 16),
                Err(_) | Ok(0..=31 | 127 | 92)
            )
        {
            return Err(Denied);
        }
    }
    let (scheme, rest) = url.split_once("://").ok_or(Denied)?;
    let auth = rest.split(['/', '?', '#']).next().ok_or(Denied)?;
    let (host, port) = match auth.split_once(':') {
        None => (auth, None),
        Some((h, p)) if !p.starts_with('0') && p.bytes().all(|b| b.is_ascii_digit()) => {
            (h, Some(p.parse::<u16>().map_err(|_| Denied)?))
        }
        _ => return Err(Denied),
    };
    match (scheme, socket) {
        ("https", false) | ("wss", true)
            if port.unwrap_or(443) == 443 && public_name(&host.to_ascii_lowercase()) =>
        {
            Ok(BrowserUrlDecision {
                mode: BrowserUrlMode::PublicHttps,
                host: host.to_ascii_lowercase(),
                port: 443,
            })
        }
        ("http", false) | ("ws", true) if host == "localhost" => {
            if approved {
                Ok(BrowserUrlDecision {
                    mode: BrowserUrlMode::Localhost,
                    host: "127.0.0.1".into(),
                    port: port.unwrap_or(80),
                })
            } else {
                Err(BrowserUrlDenial::LocalhostApprovalRequired)
            }
        }
        _ => Err(Denied),
    }
}
pub fn check_request(
    document: BrowserDocumentMode,
    kind: BrowserRequestKind,
    method: &str,
    url: &str,
    redirects: u8,
) -> Result<BrowserUrlDecision, BrowserUrlDenial> {
    let socket = kind == BrowserRequestKind::WebSocket;
    if redirects > 5 || !(method == "GET" || !socket && method == "HEAD") {
        return Err(Denied);
    }
    let d = parse(url, true, socket)?;
    match (document, d.mode) {
        (BrowserDocumentMode::PublicHttps, BrowserUrlMode::PublicHttps) => Ok(d),
        (BrowserDocumentMode::Localhost { port }, BrowserUrlMode::Localhost) if port == d.port => {
            Ok(d)
        }
        _ => Err(Denied),
    }
}
pub mod wire;

pub const MAX_BROWSER_CSS_BYTES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserCssDenied;

impl std::fmt::Display for BrowserCssDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("css_invalid")
    }
}

pub fn validate_browser_css(bytes: &[u8]) -> Result<(), BrowserCssDenied> {
    if bytes.len() <= MAX_BROWSER_CSS_BYTES && !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok() {
        Ok(())
    } else {
        Err(BrowserCssDenied)
    }
}
