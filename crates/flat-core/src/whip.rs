fn outer(c: char) -> bool {
    c == '\u{feff}' || c.is_whitespace() && c != '\u{85}'
}
pub fn has_whip_scheme(input: &str) -> bool {
    input
        .trim_start_matches(outer)
        .split_once("://")
        .is_some_and(|(s, _)| s.eq_ignore_ascii_case("whip") || s.eq_ignore_ascii_case("whips"))
}
pub fn is_whip_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]")
}

pub fn whip_authority(value: &str, plain: bool) -> Option<String> {
    let (host, port) = if value.ends_with(']') {
        (value, None)
    } else {
        value
            .rsplit_once(':')
            .map_or((value, None), |(h, p)| (h, Some(p)))
    };
    if plain && !is_whip_loopback_host(host) {
        return None;
    }
    let mut h = host.to_ascii_lowercase();
    if let Some(addr) = h.strip_prefix('[') {
        let ip = addr.strip_suffix(']')?.parse::<std::net::Ipv6Addr>().ok()?;
        h = if let Some(v4) = ip.to_ipv4_mapped() {
            let [a, b, c, d] = v4.octets();
            format!(
                "[::ffff:{:x}:{:x}]",
                u16::from_be_bytes([a, b]),
                u16::from_be_bytes([c, d])
            )
        } else {
            format!("[{ip}]")
        };
    } else if h.parse::<std::net::Ipv4Addr>().is_err() {
        let last = h.rsplit('.').next()?;
        if h.len() > 253
            || last.bytes().all(|b| b.is_ascii_digit())
            || last
                .strip_prefix("0x")
                .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            || h.split('.').any(|l| {
                l.is_empty()
                    || l.len() > 63
                    || l.starts_with('-')
                    || l.ends_with('-')
                    || !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return None;
        }
    }
    if let Some(p) = port {
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = p.parse::<std::num::NonZeroU16>().ok()?;
        h.push_str(&format!(":{n}"));
    }
    Some(h)
}
pub fn valid_whip_escapes(s: &str, endpoint: bool) -> bool {
    s.is_ascii()
        && s.match_indices('%').all(|(i, _)| {
            s.get(i + 1..i + 3)
                .filter(|v| v.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|v| u8::from_str_radix(v, 16).ok())
                .is_some_and(|b| !b.is_ascii_control() && b != 92 && (!endpoint || b != 47))
        })
}
pub fn normalize_whip_endpoint(input: &str) -> Option<String> {
    normalize(input, false)
}
pub(crate) fn normalize(input: &str, storage: bool) -> Option<String> {
    if !has_whip_scheme(input) {
        return None;
    }
    let (scheme, rest) = input.trim_matches(outer).split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let rest = if storage {
        rest.split(['?', '#']).next()?
    } else {
        rest
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = whip_authority(
        if storage {
            authority.rsplit('@').next()?
        } else {
            authority
        },
        scheme == "whip",
    )?;
    if !valid_whip_escapes(path, true)
        || !path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:@/%".contains(c))
        || path
            .to_ascii_lowercase()
            .replace("%2e", ".")
            .split('/')
            .any(|v| matches!(v, "." | ".."))
    {
        return None;
    }
    Some(format!(
        "{scheme}://{host}{}",
        if path.is_empty() { "/" } else { path }
    ))
}
