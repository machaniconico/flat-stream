use crate::PrivacyGuardConfig;

pub fn should_mask_window_title(title: &str, cfg: &PrivacyGuardConfig) -> bool {
    if !cfg.enabled {
        return false;
    }
    let title = title.to_lowercase();
    cfg.sensitive_window_keywords.iter().any(|word| {
        let word = word.trim();
        !word.is_empty() && title.contains(&word.to_lowercase())
    })
}

// Return byte offsets for the secret only, preserving the header or stream endpoint.
fn secret_range(s: &str) -> Option<std::ops::Range<usize>> {
    if let Some(scheme) = ["rtmp://", "rtmps://"].into_iter().find(|scheme| {
        s.get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
    }) {
        let url = s[scheme.len()..]
            .split(|c: char| c.is_whitespace() || r#""',;(){}"#.contains(c))
            .next()?;
        let (host, path) = url.split_once('/')?;
        let path = path.split(['[', ']']).next()?;
        let (app, key) = path.split_once('/')?;
        let start = scheme.len() + host.len() + app.len() + 2;
        return (!host.is_empty() && !app.is_empty() && !key.is_empty())
            .then_some(start..start + key.len());
    }
    let (start, prefix_len) = if s.get(..6).is_some_and(|v| v.eq_ignore_ascii_case("bearer"))
        && s[6..].starts_with([' ', '\t'])
    {
        (s.len() - s[6..].trim_start_matches([' ', '\t']).len(), 0)
    } else {
        let prefix = ["sk-", "ghp_", "AIza"]
            .into_iter()
            .find(|p| s.starts_with(p))?;
        (0, prefix.len())
    };
    let token = s[start..]
        .split(|c: char| !c.is_ascii_alphanumeric() && !"-._~+/=".contains(c))
        .next()?
        .trim_end_matches('.');
    if start > 0 && s[start + token.len()..].starts_with("://") {
        return None;
    }
    (token.len() > prefix_len).then_some(start..start + token.len())
}

/// Strict UTF-8 percent decoding. Only form fields interpret '+' as space.
pub fn decode_percent(value: &str, form: bool) -> Option<String> {
    let mut bytes = value.bytes();
    let mut out = Vec::with_capacity(value.len());
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let hi = (bytes.next()? as char).to_digit(16)?;
                let lo = (bytes.next()? as char).to_digit(16)?;
                (hi * 16 + lo) as u8
            }
            b'+' if form => b' ',
            _ => b,
        });
    }
    String::from_utf8(out).ok()
}

const CREDENTIAL_KEYS: [&str; 3] = ["passphrase", "streamid", "api_key"];

/// Whether `s` ends with a credential key and its `=`.
fn ends_with_credential_key(s: &str) -> bool {
    s.strip_suffix('=').is_some_and(|s| {
        let key = s
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap_or_default();
        CREDENTIAL_KEYS
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
    })
}

fn credential_tail(s: &str) -> Option<&str> {
    let key_quote = s.chars().next().filter(|c| is_quote(*c));
    let key = &s[usize::from(key_quote.is_some())..];
    let name = CREDENTIAL_KEYS.into_iter().find(|name| {
        key.get(..name.len())
            .is_some_and(|v| v.eq_ignore_ascii_case(name))
    })?;
    let mut tail = &key[name.len()..];
    if let Some(q) = key_quote {
        tail = tail.strip_prefix(q)?;
    }
    tail.trim_start_matches([' ', '\t'])
        .strip_prefix(['=', ':'])
}

fn is_quote(c: char) -> bool {
    matches!(c, '\'' | '"')
}

/// Whether a quote followed by `rest` ends its string. `',tail` stays part of the value.
fn closes_quote(rest: &str) -> bool {
    rest.trim_start_matches([',', ';', ':', '.', ']', ')', '}', '>'])
        .chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || is_quote(c) || matches!(c, '[' | '(' | '{' | '<'))
}

/// Whether `s` ends with a string-literal prefix such as the `b` of `b'...'`.
fn ends_with_literal_prefix(s: &str) -> bool {
    let word = s
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default();
    matches!(
        word.to_ascii_lowercase().as_str(),
        "b" | "r" | "f" | "u" | "br" | "rb" | "fr" | "rf"
    )
}

/// `closes_quote` for quotes in or around an SRT URL, where the next field may be unquoted:
/// `',passphrase=` and `',b'` end the string, while `',tail` stays part of the value.
fn closes_url_quote(rest: &str) -> bool {
    if closes_quote(rest) {
        return true;
    }
    let next = rest.trim_start_matches([',', ';', ']', ')', '}']);
    let tail = next.trim_start_matches(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-'));
    let name = &next[..next.len() - tail.len()];
    next.len() < rest.len()
        && !name.is_empty()
        && (tail.trim_start_matches([' ', '\t']).starts_with(['=', ':'])
            || (tail.starts_with(is_quote) && ends_with_literal_prefix(name)))
}

/// Whether an outer quote after a non-credential URL field ends the URL. A separator always
/// follows a closed string; other closers may precede bare tokens and the next field.
fn closes_url_before_field(rest: &str) -> bool {
    if rest.starts_with([',', ';']) {
        return true;
    }
    let end = rest
        .find(|c: char| c.is_whitespace() || is_quote(c) || matches!(c, '&' | '=' | ':'))
        .unwrap_or(rest.len());
    let (head, tail) = rest.split_at(end);
    head.starts_with([']', ')', '}'])
        && (tail.starts_with(['=', ':'])
            || (tail.starts_with(is_quote) && ends_with_literal_prefix(head)))
}

/// Whether the last query field of `url` holds a credential, so that a quote may be its data.
fn in_credential_field(url: &str) -> bool {
    let query = url.split_once('?').map_or("", |(_, query)| query);
    let field = query.rsplit('&').next().unwrap_or_default();
    token_starts(field).any(|i| credential_tail(&field[i..]).is_some())
}

/// Length of the unquoted query value after `key`, which includes its `=`. A `#` starts the
/// fragment, except in an SRT Access Control stream id (`#!::` or `#!:{`) and at the start of
/// another credential, where it is data. `streamid=#fragment` is an empty stream id.
fn unquoted_query_value(key: &str, value: &str) -> usize {
    let field = value.split('&').next().unwrap_or_default();
    let stream_id = key
        .get(.."streamid".len())
        .is_some_and(|name| name.eq_ignore_ascii_case("streamid"));
    if field.contains("#!:") || (!stream_id && field.starts_with('#')) {
        return field.len();
    }
    field.find('#').unwrap_or(field.len())
}

/// Drop the closing quote of a whole quoted field such as `'passphrase=value'`.
/// `before` is the text preceding the key; quotes inside the value are kept.
pub fn trim_field_quote<'a>(before: &str, value: &'a str) -> &'a str {
    if before.ends_with('\'') {
        // An apostrophe can be data, so only the last one of the token is the closing quote.
        return value
            .trim_end_matches([',', ';', ':', '.', ']', ')', '}', '>', '"'])
            .strip_suffix('\'')
            .unwrap_or(value);
    }
    if before.ends_with('"') {
        let mut escaped = false;
        for (i, c) in value.char_indices() {
            if c == '"' && !escaped && closes_quote(&value[i + 1..]) {
                return &value[..i];
            }
            escaped = !escaped && c == '\\';
        }
    }
    value
}

/// Quotes still open at the end of `before`, looking only at its last line.
fn open_quotes(before: &str) -> Vec<char> {
    let line = before.rsplit(['\r', '\n']).next().unwrap_or_default();
    let mut open = Vec::new();
    // The escaped quote that is open inside the string, such as the first one of `\"x\"`.
    let mut nested = None;
    let mut prev = None;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if is_quote(c) {
            let next = line[i + 1..].chars().next();
            let position = open.iter().position(|q| *q == c);
            match (position, next) {
                // A quote directly before the URL always opens it.
                (None, None) => open.push(c),
                (Some(p), Some(n)) if !escaped && (c == '"' || !n.is_alphanumeric()) => {
                    open.truncate(p);
                    nested = None;
                }
                (Some(_), Some(_)) if escaped && nested == Some(c) => nested = None,
                // `\"` without an opening `\"` ends a string such as `"C:\dir\"`.
                (Some(p), Some(n))
                    if escaped
                        && (n.is_whitespace() || matches!(n, ',' | ';' | ']' | ')' | '}')) =>
                {
                    open.truncate(p);
                    nested = None;
                }
                (Some(_), Some(_)) if escaped => nested = Some(c),
                // The apostrophe of a word such as `can't` opens nothing.
                (None, _)
                    if !escaped
                        && (!prev.is_some_and(char::is_alphanumeric)
                            || ends_with_literal_prefix(&line[..i])) =>
                {
                    open.push(c);
                }
                _ => {}
            }
        }
        escaped = !escaped && c == '\\';
        prev = Some(c);
    }
    open
}

/// Length up to the closing quote of a URL query value that starts with a quote.
/// An unclosed quote reaches the end of the line. None means that the quote is data or
/// belongs to the URL itself. `outer` holds the quotes around the URL.
fn quoted_query_value(value: &str, outer: &[char]) -> Option<usize> {
    let q = value
        .chars()
        .next()
        .filter(|c| is_quote(*c) && !outer.contains(c))?;
    let mut escaped = false;
    let mut end = value.len();
    for (i, c) in value.char_indices().skip(1) {
        if matches!(c, '\r' | '\n') {
            end = i;
            break;
        }
        if is_quote(c) && !escaped {
            let rest = &value[i + 1..];
            if c == q && (rest.starts_with(['&', '#']) || closes_url_quote(rest)) {
                return Some(i);
            }
            if outer.contains(&c) && (c == '"' || closes_url_quote(rest)) {
                return None;
            }
        }
        escaped = !escaped && c == '\\';
    }
    Some(end)
}

/// Range inside a value quoted with escaped quotes, such as the `\"value\"` of a JSON string.
/// The closing quote has the same escaping as the opening one. An unclosed or ambiguous quote
/// reaches the end of the line. None means that the value has no such quote or is empty.
fn escaped_quoted_value(value: &str) -> Option<std::ops::Range<usize>> {
    let slashes = value.len() - value.trim_start_matches('\\').len();
    if slashes == 0 || !value[slashes..].starts_with(is_quote) {
        return None;
    }
    let start = slashes + 1;
    let quote = &value[..start];
    let line = value[start..].split(['\r', '\n']).next()?;
    // The same quote unescaped ends the string around the URL, so the escaped one closed the
    // URL. The other quote is data.
    if line.is_empty() || line.starts_with(&quote[slashes..]) {
        return None;
    }
    let len = line
        .match_indices(quote)
        .find(|(i, _)| {
            let rest = &line[i + quote.len()..];
            !line[..*i].ends_with('\\') && (rest.starts_with(['&', '#']) || closes_url_quote(rest))
        })
        .map_or(line.len(), |(i, _)| i);
    Some(start..start + len)
}

fn url_end(text: &str, start: usize, outer: &[char]) -> usize {
    let url = &text[start..];
    let mut skip = 0;
    let mut prev = None;
    let mut escaped = false;
    for (i, c) in url.char_indices() {
        if i >= skip {
            if c.is_whitespace() {
                return start + i;
            }
            if c == '\\' && ends_with_credential_key(&url[..i]) {
                if let Some(range) = escaped_quoted_value(&url[i..]) {
                    let quote = &url[i..i + range.start];
                    let end = i + range.end;
                    let closed = url[end..].starts_with(quote);
                    skip = end + if closed { quote.len() } else { 0 };
                }
            }
            if is_quote(c) && !escaped {
                if outer.contains(&c) {
                    let rest = &url[i + 1..];
                    if c == '"'
                        || closes_url_quote(rest)
                        || (closes_url_before_field(rest) && !in_credential_field(&url[..i]))
                    {
                        return start + i;
                    }
                } else if prev == Some('=') {
                    if let Some(len) = quoted_query_value(&url[i..], outer) {
                        // Only a credential may extend the URL without a closing quote.
                        let closed = url[i + len..].starts_with(c);
                        if closed || ends_with_credential_key(&url[..i]) {
                            skip = i + len + usize::from(closed);
                        }
                    }
                }
            }
        }
        escaped = !escaped && c == '\\';
        prev = Some(c);
    }
    text.len()
}

/// End of the SRT URL at `start`, from the quotes around that URL alone.
pub fn srt_url_end(text: &str, start: usize) -> usize {
    url_end(text, start, &open_quotes(&text[..start]))
}

fn detached_credential_range(before: &str, s: &str) -> Option<std::ops::Range<usize>> {
    let tail = credential_tail(s)?;
    let value = tail.trim_start_matches([' ', '\t']);
    // Leave a following detached key for the scanner instead of masking its name.
    if tail.len() != value.len() && credential_tail(value).is_some() {
        return None;
    }
    let start = s.len() - value.len();
    if let Some(range) = escaped_quoted_value(value) {
        return Some(start + range.start..start + range.end);
    }
    if let Some(q) = value.chars().next().filter(|c| is_quote(*c)) {
        let mut escaped = false;
        for (i, c) in value.char_indices().skip(1) {
            let closed = c == q
                && !escaped
                && (q == '"' || !value[i + 1..].starts_with(char::is_alphanumeric));
            if closed || matches!(c, '\r' | '\n') {
                return Some(start + 1..start + i);
            }
            escaped = !escaped && c == '\\';
        }
        return Some(start + 1..s.len());
    }
    let value = value.split(char::is_whitespace).next()?;
    Some(start..start + trim_field_quote(before, value).len())
}

/// Offsets that start a token, where a credential key may begin.
fn token_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    let mut boundary = true;
    text.char_indices().filter_map(move |(i, c)| {
        let start = boundary.then_some(i);
        boundary = !c.is_ascii_alphanumeric() && c != '_';
        start
    })
}

/// Share the exact value boundaries between redaction and diagnostic collision checks.
/// The sorted ranges may overlap when one value contains another credential.
pub fn srt_credential_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut query_keys = std::collections::HashSet::new();

    // Pass 1: query fields, each URL on its own.
    for (start, _) in text.to_ascii_lowercase().match_indices("srt://") {
        let outer = open_quotes(&text[..start]);
        let end = url_end(text, start, &outer);
        let Some(query) = text[start..end].find('?').map(|i| start + i + 1) else {
            continue;
        };
        let mut quoted_end = query;
        for key in token_starts(&text[query..end]).map(|i| query + i) {
            if key >= quoted_end && text[quoted_end..key].contains('#') {
                break;
            }
            let Some(value) = credential_tail(&text[key..end])
                .map(|tail| end - tail.len())
                .filter(|value| text[..*value].ends_with('='))
            else {
                continue;
            };
            // Pass 2 also reads a value detached by a space, and one whose opening quote
            // is the same as the URL's. An empty value before the URL's quote is complete,
            // unless that quote is directly followed by text and so opens the value.
            // A URL quote earlier in the same field may have ended the URL before this key.
            let field = text[query..key].rfind('&').map_or(query, |i| query + i + 1);
            let detached = if text[field..key].contains(|c| outer.contains(&c)) {
                true
            } else if value == end {
                let mut rest = text[value..].chars();
                match rest.next() {
                    Some(' ' | '\t') => true,
                    Some(c) if is_quote(c) => {
                        let after = rest.as_str();
                        // `"[value` opens a value although `closes_quote` accepts a bracket.
                        !closes_quote(after)
                            || after.starts_with(|c: char| {
                                !c.is_whitespace() && !matches!(c, ',' | ';' | ']' | ')' | '}')
                            })
                    }
                    _ => false,
                }
            } else {
                text[value..].starts_with(|c| outer.contains(&c))
            };
            if !detached {
                query_keys.insert(key);
            }
            if let Some(range) = escaped_quoted_value(&text[value..]) {
                ranges.push(value + range.start..value + range.end);
                quoted_end = quoted_end.max(value + range.end);
            } else if let Some(len) = quoted_query_value(&text[value..], &outer) {
                ranges.push(value + 1..value + len);
                quoted_end = quoted_end.max(value + len);
            } else {
                let len = unquoted_query_value(&text[key..value], &text[value..end]);
                ranges.push(value..value + len);
                quoted_end = quoted_end.max(value + len);
            }
        }
    }

    // Pass 2: every other key, including keys inside another credential's value.
    for key in token_starts(text).filter(|key| !query_keys.contains(key)) {
        if let Some(range) = detached_credential_range(&text[..key], &text[key..]) {
            ranges.push(key + range.start..key + range.end);
        }
    }

    ranges.retain(|range| !range.is_empty());
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    ranges.dedup();
    ranges
}

/// Mask the union of all secrets and `urls`, with every range taken from the original text.
fn mask(text: &str, urls: Vec<std::ops::Range<usize>>) -> String {
    let mut spans: Vec<_> = srt_credential_ranges(text)
        .into_iter()
        .chain(
            token_starts(text)
                .filter_map(|i| secret_range(&text[i..]).map(|r| i + r.start..i + r.end)),
        )
        .map(|range| (range, false))
        .chain(urls.into_iter().map(|range| (range, true)))
        .collect();
    spans.sort_unstable_by_key(|(range, is_url)| (range.start, *is_url));

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut spans = spans.into_iter().peekable();
    while let Some((range, is_url)) = spans.next() {
        // Overlapping or adjacent secrets share one marker.
        let mut end = range.end;
        while let Some((next, _)) = spans.next_if(|(next, _)| next.start <= end) {
            end = end.max(next.end);
        }
        out.push_str(&text[cursor..range.start]);
        if is_url {
            let url = &text[range.clone()];
            let base = crate::stream_url_base_for_storage(url);
            out.push_str(&base);
            if (base != url || end > range.end) && !base.ends_with("***") {
                out.push_str(" ***");
            }
        } else {
            out.push_str("[REDACTED]");
        }
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Mask common API keys, bearer credentials and RTMP stream keys in diagnostic text.
pub fn redact_sensitive_text(text: &str) -> String {
    mask(text, Vec::new())
}

/// Remove credentials before applying the general diagnostic filters.
pub fn redact_stream_secrets(text: &str, secrets: &[&str]) -> String {
    let mut masked = text.to_owned();
    let mut secrets = secrets.to_vec();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for secret in secrets {
        if !secret.is_empty() {
            masked = masked.replace(secret, "***");
        }
    }
    let lower = masked.to_ascii_lowercase();
    let mut urls = Vec::new();
    let mut pos = 0;
    while let Some(offset) = ["rtmp://", "rtmps://", "srt://"]
        .iter()
        .filter_map(|scheme| lower[pos..].find(scheme))
        .min()
    {
        let start = pos + offset;
        pos = if lower[start..].starts_with("srt://") {
            srt_url_end(&masked, start)
        } else {
            masked[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>'))
                .map_or(masked.len(), |len| start + len)
        };
        urls.push(start..pos);
    }
    // The second pass covers secrets left in a reduced URL, such as a key used as its host.
    redact_sensitive_text(&mask(&masked, urls))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Project;

    #[test]
    fn guard_defaults_and_bounds() {
        let mut project: Project = serde_json::from_str("{}").unwrap();
        assert!(!project.privacy_guard.enabled);
        assert!(project.privacy_guard.blur_notifications);
        assert_eq!(project.privacy_guard.blur_strength, 24);
        assert!(serde_json::to_value(&project)
            .unwrap()
            .get("privacy_guard")
            .is_none());
        let cfg = &mut project.privacy_guard;
        cfg.blur_strength = 0;
        cfg.sensitive_window_keywords = vec![" \t".into(), " A\u{85}WS ".into(), "😀".repeat(65)];
        cfg.sensitive_window_keywords
            .extend((0..40).map(|i| i.to_string()));
        project.sanitize();
        let cfg = &mut project.privacy_guard;
        assert_eq!(cfg.blur_strength, 4);
        assert_eq!(cfg.sensitive_window_keywords.len(), 32);
        assert_eq!(cfg.sensitive_window_keywords[0], "AWS");
        assert_eq!(cfg.sensitive_window_keywords[1], "😀".repeat(64));
        assert_eq!(cfg.sensitive_window_keywords[31], "29");
        cfg.blur_strength = 255;
        cfg.sanitize();
        assert_eq!(cfg.blur_strength, 48);
    }

    #[test]
    fn guard_matches_only_enabled_nonempty_keywords() {
        let mut cfg = PrivacyGuardConfig::default();
        assert!(!should_mask_window_title("AWS", &cfg));
        cfg.enabled = true;
        assert!(should_mask_window_title("editor: .ENV.local", &cfg));
        cfg.sensitive_window_keywords = vec![String::new(), "  ".into(), "École".into()];
        assert!(!should_mask_window_title("ordinary", &cfg));
        assert!(should_mask_window_title("école - mail", &cfg));
    }

    #[test]
    fn masks_credentials_in_context() {
        assert_eq!(
            redact_sensitive_text("鍵=sk-proj_abc-123, ghp_12345; \"AIza123_X\""),
            "鍵=[REDACTED], [REDACTED]; \"[REDACTED]\""
        );
        assert_eq!(
            redact_sensitive_text("Authorization: bEaReR  abc.de-f_+/==\nnext"),
            "Authorization: bEaReR  [REDACTED]\nnext"
        );
        for scheme in ["rtmp", "rtmps"] {
            let endpoint = format!("{scheme}://host:1935/live/");
            assert_eq!(
                redact_sensitive_text(&format!("{endpoint}key-123?auth=test")),
                format!("{endpoint}[REDACTED]")
            );
        }
        let normal = "通常の配信 desk-top, Bearer rtmp://host/live/";
        assert_eq!(redact_sensitive_text(normal), normal);
    }

    #[test]
    fn srt_query_apostrophes_follow_url_quoting() {
        for input in [
            r#"{"url":"srt://example.com:9000?passphrase=it's_a_secret_123"}"#,
            "srt://example.com:9000?passphrase=it's_a_secret_123",
            "srt://host?label=it's&streamid=it's_a_secret_123&latency=20",
        ] {
            assert_eq!(
                redact_sensitive_text(input),
                input.replace("it's_a_secret_123", "[REDACTED]")
            );
            assert!(!redact_stream_secrets(input, &[]).contains("'s_a_secret_123"));
        }
        let quoted = "'srt://host:9000?passphrase=private' next";
        assert_eq!(
            redact_sensitive_text(quoted),
            "'srt://host:9000?passphrase=[REDACTED]' next"
        );
        assert!(redact_stream_secrets(quoted, &[]).ends_with("' next"));
        assert_eq!(
            redact_sensitive_text("STREAMID: '#!::r=private,m=publish'"),
            "STREAMID: '[REDACTED]'"
        );
    }

    #[test]
    fn srt_query_values_end_at_the_url_quote() {
        for (input, sensitive, stream) in [
            (
                r#"url="srt://example.com:9000?passphrase=" passphrase="my_real_secret_123""#,
                r#"url="srt://example.com:9000?passphrase=" passphrase="[REDACTED]""#,
                r#"url="srt://example.com:9000 ***" passphrase="[REDACTED]""#,
            ),
            (
                r#"{"url":"srt://example.com:9000?streamid='tis_live","api_key":"it's_my_real_secret_123"}"#,
                r#"{"url":"srt://example.com:9000?streamid=[REDACTED]","api_key":"[REDACTED]"}"#,
                r#"{"url":"srt://example.com:9000 ***","api_key":"[REDACTED]"}"#,
            ),
            (
                "['srt://host:9000?streamid=srt://foo?bar','passphrase=my_real_secret_123']",
                "['srt://host:9000?streamid=[REDACTED]','passphrase=[REDACTED]']",
                "['srt://host:9000 ***','passphrase=[REDACTED]']",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
        }
    }

    #[test]
    fn quoted_fields_end_at_their_closing_quote() {
        for (input, expected) in [
            (
                r#"["passphrase=secret","mode=caller"]"#,
                r#"["passphrase=[REDACTED]","mode=caller"]"#,
            ),
            (
                "'passphrase=it's_secret' next",
                "'passphrase=[REDACTED]' next",
            ),
            (r#"["api_key=a\",b"]"#, r#"["api_key=[REDACTED]"]"#),
            ("passphrase=it's']", "passphrase=[REDACTED]"),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
        }
    }

    #[test]
    fn empty_detached_fields_leave_following_credentials_visible_to_scanner() {
        for (input, expected) in [
            (
                "streamid: passphrase: my_real_secret_123",
                "streamid: passphrase: [REDACTED]",
            ),
            (
                "passphrase= streamid= secret123",
                "passphrase= streamid= [REDACTED]",
            ),
            (
                "streamid: Bearer my_real_secret_123",
                "streamid: [REDACTED] [REDACTED]",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
            assert_eq!(redact_stream_secrets(input, &[]), expected);
        }
    }

    #[test]
    fn srt_credentials_do_not_leak_across_urls_quotes_and_nested_keys() {
        for (input, sensitive, stream) in [
            (
                r#"srt://h?passphrase="my_real_secret_123""#,
                r#"srt://h?passphrase="[REDACTED]""#,
                "srt://h ***",
            ),
            (
                "'streamid=abc',private_tail'",
                "'streamid=[REDACTED]'",
                "'streamid=[REDACTED]'",
            ),
            (
                "streamid=passphrase: my_real_secret_123",
                "streamid=[REDACTED] [REDACTED]",
                "streamid=[REDACTED] [REDACTED]",
            ),
            (
                "srt://h?passphrase=Flat+Stream\u{3000}retry",
                "srt://h?passphrase=[REDACTED]\u{3000}retry",
                "srt://h ***\u{3000}retry",
            ),
            (
                "['streamid=srt://foo?bar','streamid=#!::r=my_real_secret_123,m=publish']",
                "['streamid=[REDACTED]']",
                "['streamid=[REDACTED]']",
            ),
            (
                "{'streamid':'x_srt://foo?bar','passphrase':'part1&part2_secret_123'}",
                "{'streamid':'[REDACTED]','passphrase':'[REDACTED]'}",
                "{'streamid':'[REDACTED]','passphrase':'[REDACTED]'}",
            ),
            (
                "error='bad url: srt://host:9000?passphrase=my_real_secret_123' next",
                "error='bad url: srt://host:9000?passphrase=[REDACTED]' next",
                "error='bad url: srt://host:9000 ***' next",
            ),
            (
                "{'error':'bad url: srt://host:9000?mode=caller','streamid':'#!::r=my_real_secret_123,m=publish'}",
                "{'error':'bad url: srt://host:9000?mode=caller','streamid':'[REDACTED]'}",
                "{'error':'bad url: srt://host:9000 ***','streamid':'[REDACTED]'}",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_sensitive_text(sensitive), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
            assert_eq!(redact_stream_secrets(stream, &[]), stream);
        }
    }

    #[test]
    fn srt_values_stay_masked_when_quoting_is_ambiguous() {
        for input in [
            r#"srt://h?passphrase="top private_tail"&latency=20"#,
            r#"srt://h?passphrase="top private_tail"#,
            r#"srt://h?passphrase=top"private_tail"#,
            "srt://h?passphrase=top<private_tail",
            "'srt://h?passphrase=top',private_tail'",
            "can't open srt://h?passphrase=it',private_tail",
            "'srt://h?passphrase=it's_private_tail' next",
            "passphrase='it's_private_tail' next",
            r#""streamid=top",private_tail""#,
            r#"{"url":"srt://h?passphrase=top\"private_tail"}"#,
            "\"\nsrt://h?mode=x\",\"passphrase\":\"top private_tail\"",
            r#"rtmp://h/app/key?passphrase="top private_tail""#,
        ] {
            for output in [
                redact_sensitive_text(input),
                redact_stream_secrets(input, &[]),
            ] {
                assert!(!output.contains("private_tail"), "{input} -> {output}");
            }
        }
    }

    #[test]
    fn srt_quoted_values_and_following_fields_are_masked() {
        for (input, sensitive, stream) in [
            (
                r#"srt://h?passphrase= "my_real_secret_123""#,
                r#"srt://h?passphrase= "[REDACTED]""#,
                r#"srt://h *** "[REDACTED]""#,
            ),
            (
                "srt://h?passphrase='top private_tail",
                "srt://h?passphrase='[REDACTED]",
                "srt://h ***",
            ),
            (
                "error='bad url: srt://host:9000?mode=caller',passphrase='top secret_tail'",
                "error='bad url: srt://host:9000?mode=caller',passphrase='[REDACTED]'",
                "error='bad url: srt://host:9000 ***',passphrase='[REDACTED]'",
            ),
            (
                "streamid='srt://foo?bar',passphrase='top secret_tail'",
                "streamid='[REDACTED]',passphrase='[REDACTED]'",
                "streamid='[REDACTED]',passphrase='[REDACTED]'",
            ),
            (
                "streamid='srt://foo?bar',streamid='#!::r=my_real_secret_123,m=publish'",
                "streamid='[REDACTED]',streamid='[REDACTED]'",
                "streamid='[REDACTED]',streamid='[REDACTED]'",
            ),
            (
                "srt://host:9000?passphrase='top secret_tail',mode=caller",
                "srt://host:9000?passphrase='[REDACTED]',mode=caller",
                "srt://host:9000 ***",
            ),
            (
                "srt://host:9000?streamid='#!::r=my_real_secret_123,m=publish',mode=caller",
                "srt://host:9000?streamid='[REDACTED]',mode=caller",
                "srt://host:9000 ***",
            ),
            (
                "[b'bad url: srt://host:9000?mode=caller',b'passphrase=part1&part2_secret']",
                "[b'bad url: srt://host:9000?mode=caller',b'passphrase=[REDACTED]']",
                "[b'bad url: srt://host:9000 ***',b'passphrase=[REDACTED]']",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_sensitive_text(sensitive), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
            assert_eq!(redact_stream_secrets(stream, &[]), stream);
        }
    }

    #[test]
    fn srt_quote_variants_do_not_leak() {
        for input in [
            "e='srt://h?mode=caller',latency=20,passphrase='top private_tail'",
            "e='srt://h?mode=caller',latency=20,passphrase=top&private_tail",
            "e='srt://h?mode=caller',retrying,passphrase='top private_tail'",
            "e='srt://h?mode=caller';passphrase='top private_tail'",
            "e='srt://h?passphrase='top private_tail',mode=caller'",
            "srt://h?passphrase='top',private_tail' next",
            "srt://h?passphrase='it's private_tail'&latency=20",
            "srt://h?label='tis next passphrase=top&private_tail",
            "srt://h?label='a b'&passphrase='top private_tail'",
            "srt://h?passphrase=\t'top private_tail'",
            "[rb'url: srt://h?mode=caller', b'passphrase=top&private_tail']",
        ] {
            for output in [
                redact_sensitive_text(input),
                redact_stream_secrets(input, &[]),
            ] {
                assert!(!output.contains("private_tail"), "{input} -> {output}");
            }
        }
    }

    #[test]
    fn srt_access_control_stream_ids_are_masked() {
        for (input, sensitive, stream) in [
            (
                "srt://host:9000?streamid=#!::u=alice,s=my_real_secret_123",
                "srt://host:9000?streamid=[REDACTED]",
                "srt://host:9000 ***",
            ),
            (
                "'srt://host:9000?streamid=#!::u=alice,s=my_real_secret_123&passphrase=#top&latency=20' next",
                "'srt://host:9000?streamid=[REDACTED]&passphrase=[REDACTED]&latency=20' next",
                "'srt://host:9000 ***' next",
            ),
            (
                "srt://host:9000?streamid=live#!::s=my_real_secret_123 next",
                "srt://host:9000?streamid=[REDACTED] next",
                "srt://host:9000 *** next",
            ),
            (
                "srt://host:9000?passphrase=top#fragment",
                "srt://host:9000?passphrase=[REDACTED]#fragment",
                "srt://host:9000 ***",
            ),
            (
                "srt://host:9000?streamid=#fragment",
                "srt://host:9000?streamid=#fragment",
                "srt://host:9000 ***",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
        }
    }

    #[test]
    fn srt_url_quote_closes_before_bare_tokens() {
        for (input, sensitive, stream) in [
            (
                "e='srt://h?mode=caller',retrying,passphrase=top&private_tail",
                "e='srt://h?mode=caller',retrying,passphrase=[REDACTED]",
                "e='srt://h ***',retrying,passphrase=[REDACTED]",
            ),
            (
                "['srt://h?mode=caller',retrying,b'passphrase=top&private_tail']",
                "['srt://h?mode=caller',retrying,b'passphrase=[REDACTED]']",
                "['srt://h ***',retrying,b'passphrase=[REDACTED]']",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
        }
        // Inside a credential the quote stays ambiguous, so everything after it is masked.
        for input in [
            "'srt://h?passphrase=top',private_tail,mode=caller'",
            "e='srt://h?passphrase=a',retrying,passphrase=top&private_tail",
        ] {
            for output in [
                redact_sensitive_text(input),
                redact_stream_secrets(input, &[]),
            ] {
                assert!(!output.contains("private_tail"), "{input} -> {output}");
            }
        }
    }

    #[test]
    fn backslash_before_a_closing_quote_does_not_keep_it_open() {
        for (input, sensitive, stream) in [
            (
                r#"dir="C:\Users\bob\" url=srt://host:9000?passphrase="my_real_secret_123""#,
                r#"dir="C:\Users\bob\" url=srt://host:9000?passphrase="[REDACTED]""#,
                r#"dir="C:\Users\bob\" url=srt://host:9000 ***"#,
            ),
            (
                r#"dir="C:\a\", tmp="C:\b\",url=srt://host:9000?passphrase="my_real_secret_123""#,
                r#"dir="C:\a\", tmp="C:\b\",url=srt://host:9000?passphrase="[REDACTED]""#,
                r#"dir="C:\a\", tmp="C:\b\",url=srt://host:9000 ***"#,
            ),
            // A pair of escaped quotes stays inside the JSON string.
            (
                r#"{"error":"bad \"url\" srt://host:9000?passphrase=my_real_secret_123","code":1}"#,
                r#"{"error":"bad \"url\" srt://host:9000?passphrase=[REDACTED]","code":1}"#,
                r#"{"error":"bad \"url\" srt://host:9000 ***","code":1}"#,
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
        }
    }

    #[test]
    fn srt_values_after_the_url_quote_are_masked() {
        for (input, sensitive, stream) in [
            (
                r#"err="bad url: srt://host:9000?passphrase="my_real_secret_123"""#,
                r#"err="bad url: srt://host:9000?passphrase="[REDACTED]"""#,
                r#"err="bad url: srt://host:9000 ***"[REDACTED]"""#,
            ),
            (
                r#"e="srt://h?passphrase="top private_tail",mode=caller""#,
                r#"e="srt://h?passphrase="[REDACTED]",mode=caller""#,
                r#"e="srt://h ***"[REDACTED]",mode=caller""#,
            ),
            // The quote closes the URL when a container or the end of the text follows.
            (
                r#"["srt://h?passphrase=","mode=caller"]"#,
                r#"["srt://h?passphrase=","mode=caller"]"#,
                r#"["srt://h ***","mode=caller"]"#,
            ),
            (
                r#"url="srt://h?passphrase=""#,
                r#"url="srt://h?passphrase=""#,
                r#"url="srt://h ***""#,
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
        }
    }

    #[test]
    fn srt_values_in_escaped_quotes_are_masked() {
        for (input, sensitive, stream) in [
            (
                r#"{"msg":"srt://host:9000?passphrase=\"top private_tail\""}"#,
                r#"{"msg":"srt://host:9000?passphrase=\"[REDACTED]\""}"#,
                r#"{"msg":"srt://host:9000 ***"}"#,
            ),
            (
                r#"{"msg":"\"srt://h?passphrase=my_real_secret_123\""}"#,
                r#"{"msg":"\"srt://h?passphrase=[REDACTED]"}"#,
                r#"{"msg":"\"srt://h ***"}"#,
            ),
            (
                r#"{"msg":"passphrase=\"top private_tail\"","code":1}"#,
                r#"{"msg":"passphrase=\"[REDACTED]\"","code":1}"#,
                r#"{"msg":"passphrase=\"[REDACTED]\"","code":1}"#,
            ),
            (
                r#"{"msg":"srt://h?passphrase=\"top private_tail\"&latency=20"}"#,
                r#"{"msg":"srt://h?passphrase=\"[REDACTED]\"&latency=20"}"#,
                r#"{"msg":"srt://h ***"}"#,
            ),
            // Without a closing quote the value reaches the end of the line.
            (
                "srt://h?passphrase=\\\"top private_tail\nnext",
                "srt://h?passphrase=\\\"[REDACTED]\nnext",
                "srt://h ***\nnext",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_sensitive_text(sensitive), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
        }
    }

    #[test]
    fn srt_escaped_value_may_start_with_the_other_quote() {
        let input = r#"{"msg":"passphrase=\"'top private_tail\""}"#;
        let expected = r#"{"msg":"passphrase=\"[REDACTED]\""}"#;
        assert_eq!(redact_sensitive_text(input), expected);
        assert_eq!(redact_stream_secrets(input, &[]), expected);
    }

    #[test]
    fn srt_value_after_the_url_quote_may_start_with_punctuation() {
        for value in [
            ",my_real_secret_123",
            "[my_real_secret_123]",
            "(my_real_secret_123)",
            "{my_real_secret_123}",
            "<my_real_secret_123>",
            "'my_real_secret_123'",
        ] {
            let input = format!(r#"err="srt://h?passphrase="{value}"""#);
            assert_eq!(
                redact_sensitive_text(&input),
                r#"err="srt://h?passphrase="[REDACTED]"""#,
                "{input}"
            );
            assert_eq!(
                redact_stream_secrets(&input, &[]),
                r#"err="srt://h ***"[REDACTED]"""#,
                "{input}"
            );
        }
    }

    #[test]
    fn srt_url_quote_closes_before_any_separated_token() {
        for (input, sensitive, stream) in [
            (
                "['srt://h?mode=caller',retrying,'a=1&passphrase=top&private_tail']",
                "['srt://h?mode=caller',retrying,'a=1&passphrase=[REDACTED]",
                "['srt://h ***',retrying,'a=1&passphrase=[REDACTED]",
            ),
            (
                "e='srt://h?mode=caller',retry&backoff,passphrase=top&private_tail",
                "e='srt://h?mode=caller',retry&backoff,passphrase=[REDACTED]",
                "e='srt://h ***',retry&backoff,passphrase=[REDACTED]",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), sensitive);
            assert_eq!(redact_stream_secrets(input, &[]), stream);
        }
    }

    #[test]
    fn masks_bearer_tokens_in_unquoted_credentials() {
        for field in ["api_key: ", "passphrase="] {
            assert_eq!(
                redact_sensitive_text(&format!("{field}Bearer abc123")),
                format!("{field}[REDACTED] [REDACTED]")
            );
        }
    }

    #[test]
    fn masks_overlapping_rtmp_and_passphrase_once() {
        assert_eq!(
            redact_sensitive_text("rtmp://host/live/key?passphrase=a"),
            "rtmp://host/live/[REDACTED]"
        );
    }

    #[test]
    fn masks_rtmp_stream_keys_after_the_first_path_segment() {
        for (input, expected) in [
            (
                "url=\"rtmp://a.rtmp.youtube.com/live2/abcd-efgh-ijkl\" next",
                "url=\"rtmp://a.rtmp.youtube.com/live2/[REDACTED]\" next",
            ),
            (
                "(rtmp://live.twitch.tv/app/live_123_abc)\nnext",
                "(rtmp://live.twitch.tv/app/[REDACTED])\nnext",
            ),
            (
                "RTMP://host/live/key/extra?auth=test next",
                "RTMP://host/live/[REDACTED] next",
            ),
            (
                "[rTmPs://[::1]:1935/custom/配信キー]",
                "[rTmPs://[::1]:1935/custom/[REDACTED]]",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
        }
    }
}
