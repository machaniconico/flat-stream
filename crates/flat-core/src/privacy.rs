use crate::PrivacyGuardConfig;
mod profile;
pub use profile::redact_user_profile_paths;

// Browser text is never a diagnostic input, even before URL validation.
// Project serialization remains independent of these debug projections.
impl std::fmt::Debug for crate::LayerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::LayerKind::*;
        f.write_str(match self {
            Browser { .. } => "Browser([REDACTED])",
            Screen { .. } => "Screen",
            Window { .. } => "Window",
            Camera { .. } => "Camera",
            Guest { .. } => "Guest",
            Media { .. } => "Media",
            Image { .. } => "Image",
            Text { .. } => "Text",
            ColorCard { .. } => "ColorCard",
            Widget { .. } => "Widget",
            CommentPin { .. } => "CommentPin",
            SubtitleOverlay { .. } => "SubtitleOverlay",
        })
    }
}

impl std::fmt::Debug for crate::Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Layer").field("kind", &self.kind).finish_non_exhaustive()
    }
}

impl std::fmt::Debug for crate::Slide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Slide").field("layers", &self.layers).finish_non_exhaustive()
    }
}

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
    redact_user_profile_paths(&mask(&mask_whip(text), Vec::new()))
}

/// Remove credentials before applying the general diagnostic filters.
pub fn redact_stream_secrets(text: &str, secrets: &[&str]) -> String {
    let mut masked = mask_whip(text);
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

/// The character and length of a JSON `\/` or `\uXXXX` escape at the start of `s`, at any
/// nesting depth. Such an escape spells one character of a token, unlike `\n` or `\"`.
fn json_token_escape(s: &str) -> Option<(char, usize)> {
    let tail = s.trim_start_matches('\\');
    let slashes = s.len() - tail.len();
    if slashes == 0 {
        return None;
    }
    if tail.starts_with('/') {
        return Some(('/', slashes + 1));
    }
    let hex = tail.strip_prefix('u')?.get(..4)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let c = char::from_u32(u32::from_str_radix(hex, 16).ok()?);
    // One half of a surrogate pair is never a delimiter.
    Some((c.unwrap_or(char::REPLACEMENT_CHARACTER), slashes + 5))
}

/// Punctuation in an unquoted URL that may be data or its end.
const URL_PUNCTUATION: [char; 6] = [',', ';', ')', ']', '}', '\''];

const WHIP_FIELDS: [&str; 3] = ["location", "credential", "username"];

/// The character and length of a JSON `\n`, `\r`, `\t` or whitespace `\uXXXX` escape at the start
/// of `s`, at any nesting depth.
fn json_space_escape(s: &str) -> Option<(char, usize)> {
    let tail = s.trim_start_matches('\\');
    let slashes = s.len() - tail.len();
    if slashes > 0 {
        for (letter, c) in [('n', '\n'), ('r', '\r'), ('t', '\t')] {
            if tail.starts_with(letter) {
                return Some((c, slashes + 1));
            }
        }
    }
    json_token_escape(s).filter(|(c, _)| c.is_whitespace())
}

/// Skip literal and JSON-escaped whitespace, including Unicode spaces such as U+00A0. Also
/// returns whether it contained a line break.
fn skip_space(mut s: &str) -> (&str, bool) {
    let mut line_break = false;
    while let Some(c) = s.chars().next() {
        let (c, len) = if c.is_whitespace() {
            (c, c.len_utf8())
        } else if let Some(escape) = json_space_escape(s) {
            escape
        } else {
            break;
        };
        line_break |= matches!(c, '\r' | '\n');
        s = &s[len..];
    }
    (s, line_break)
}

/// Skip the end of a quoted or unquoted key, up to its `:` or `=`.
fn skip_key_end(mut s: &str) -> &str {
    loop {
        let rest = skip_space(s)
            .0
            .trim_start_matches('\\')
            .trim_start_matches(is_quote);
        if rest.len() == s.len() {
            return s;
        }
        s = rest;
    }
}

/// Whether `value` holds only JSON punctuation, such as the `[` of `"location":[]`.
fn is_structure(value: &str) -> bool {
    value
        .chars()
        .all(|c| c.is_whitespace() || is_quote(c) || r"\[]{}(),:;".contains(c))
}

/// Whether an unquoted field value is a JSON container or literal instead of a secret.
fn is_json_value(value: &str) -> bool {
    matches!(value, "null" | "true" | "false")
        || (value.starts_with(['[', '{']) && is_structure(value))
}

/// The offset of every `mark` in `text` and the number of backslashes directly before it.
fn marks<'a>(text: &'a str, mark: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
    text.match_indices(mark).map(|(i, _)| {
        let head = &text[..i];
        (i, head.len() - head.trim_end_matches('\\').len())
    })
}

/// The string layer that a quote after `slashes` backslashes delimits: 1 for `"`, 2 for `\"` and
/// 4 for `\\\"`. The other backslashes are escaped data, so `\\"` delimits layer 1.
fn quote_layer(slashes: usize) -> usize {
    1 << (slashes + 1).trailing_zeros()
}

/// The innermost string layer that is open at the end of `before`, or 0 outside a string.
fn innermost_layer(before: &str) -> usize {
    open_layers(before, "\"")
        .checked_ilog2()
        .map_or(0, |n| 1 << n)
}

/// The offset of every `"` in `text` that delimits string layer `layer` or one around it.
fn string_delimiters(text: &str, layer: usize) -> impl Iterator<Item = usize> + '_ {
    marks(text, "\"")
        .filter(move |(_, slashes)| quote_layer(*slashes) <= layer)
        .map(|(i, _)| i)
}

/// Whether `s` starts inside a word, so that a `'` before it is an apostrophe or an escaped quote.
fn starts_word(s: &str) -> bool {
    s.starts_with(char::is_alphanumeric)
}

/// The backslashes before a `'` that closes a value come in multiples of this number, if `slashes`
/// backslashes escape the opening `'`: 2 for `'` and `\'`, 4 for `\\'` and 8 for `\\\\'`.
fn single_quote_stride(slashes: usize) -> usize {
    slashes.checked_ilog2().map_or(2, |n| 2 << n)
}

/// Whether a `'` after `slashes` backslashes closes a `'...'` string that is open at the end of
/// `before`, as in `{"log":"msg='credential=\\\\'"}`. `rest` follows the quote.
fn closes_single_quote(before: &str, slashes: usize, rest: &str) -> bool {
    let line = before.rsplit(['\r', '\n']).next().unwrap_or("");
    // Only the innermost JSON string counts, and it doubles the backslashes inside it.
    let layer = innermost_layer(line);
    let start = string_delimiters(line, layer).last().map_or(0, |i| i + 1);
    let text = &line[start..];
    let open = marks(text, "'").fold(false, |open, (i, n)| {
        if open {
            // An even number closes the string, as in `dir='C:\\'`, except inside a word.
            n % 2 != 0 || starts_word(&text[i + 1..])
        } else {
            // The apostrophe of a word such as `can't` does not open a string.
            n == 0 && !text[..i].ends_with(char::is_alphanumeric)
        }
    });
    if !open || starts_word(rest) {
        return false;
    }
    let stride = if layer == 0 { 2 } else { 4 * layer };
    if slashes.checked_rem(stride) == Some(0) {
        return true;
    }
    // An escaped quote opens a value only if the same quote closes it inside the JSON string.
    let end = string_delimiters(rest, layer).next().unwrap_or(rest.len());
    let quote = format!("{}'", "\\".repeat(slashes));
    let closed = marks(&rest[..end], &quote).any(|(i, n)| {
        n % single_quote_stride(slashes) == 0 && !starts_word(&rest[i + quote.len()..])
    });
    !closed
}

/// How many of the backslashes that start `value` are data before the quote that closes the string
/// around it, as in `{"log":"credential=\\","x":1}`. An opening quote has no such backslashes, and
/// without an open string the quote cannot close one.
fn data_backslashes(before: &str, value: &str) -> usize {
    let slashes = value.len() - value.trim_start_matches('\\').len();
    if let Some(rest) = value[slashes..].strip_prefix('\'') {
        let data = slashes > 0 && closes_single_quote(before, slashes, rest);
        return if data { slashes } else { 0 };
    }
    let layer = quote_layer(slashes);
    if value[slashes..].starts_with('"') && open_layers(before, "\"") & layer != 0 {
        slashes + 1 - layer
    } else {
        0
    }
}

/// The sum of the string layers that are open at the end of `before`, looking only at its last line.
fn open_layers(before: &str, mark: &str) -> usize {
    let line = before.rsplit(['\r', '\n']).next().unwrap_or("");
    marks(line, mark).fold(0, |open, (_, slashes)| {
        let layer = quote_layer(slashes);
        // A quote also ends every deeper layer.
        (open & (layer - 1)) | (!open & layer)
    })
}

/// Offset of the quote that closes `value`, which follows the opening `quote` after `before`. A
/// single-quoted value also ends with the JSON string around it.
fn closing_quote(before: &str, quote: &str, value: &str) -> Option<usize> {
    // An escaped JSON layer doubles every backslash before the delimiter.
    if quote.ends_with('"') {
        return marks(value, quote)
            .find(|(_, n)| n % (2 * quote.len()) == 0)
            .map(|(i, _)| i);
    }
    let slashes = quote.len() - 1;
    let stride = single_quote_stride(slashes);
    let closer = |text: &str| {
        marks(text, quote)
            .find(|(i, n)| {
                // `\\\'` in a `\'` value is either a backslash and the closing quote or an
                // escaped quote, which a word follows.
                n % stride == 0
                    && (slashes == 0
                        || n % (2 * stride) == 0
                        || !starts_word(&value[i + quote.len()..]))
            })
            .map(|(i, _)| i)
    };
    let layer = innermost_layer(before);
    let end = string_delimiters(value, layer)
        .next()
        .unwrap_or(value.len());
    let inner = if slashes == 0 && layer > 0 {
        // The JSON string around a `'` also doubles the backslashes, so its `\\'` is an escaped
        // quote, unless no other quote closes the value inside that string.
        let closers =
            |stride: usize| marks(&value[..end], quote).filter(move |(_, n)| n % stride == 0);
        closers(4 * layer)
            .next()
            .or_else(|| closers(2).last())
            .map(|(i, _)| i)
    } else {
        closer(&value[..end])
    };
    inner.or_else(|| {
        // The `"` of a log such as `5" disk` opens no JSON string, so a later `"` that JSON
        // punctuation does not follow can be part of the value.
        let end = string_delimiters(value, layer).find(|i| ends_json_string(&value[i + 1..]));
        closer(&value[..end.unwrap_or(value.len())]).or(end)
    })
}

/// Whether `rest` can follow the `"` that ends a JSON string.
fn ends_json_string(rest: &str) -> bool {
    let rest = skip_space(rest).0.trim_start_matches('\\');
    rest.is_empty() || rest.starts_with([',', ':', ']', '}', '"'])
}

/// Whether `quote` after `before` ends the string around an empty field, as in
/// `{"log":"Location: ","x":1}`, so that `value` is the JSON structure after that string.
fn closes_string(before: &str, quote: &str, value: &str) -> bool {
    is_structure(value)
        && value.trim_start().starts_with([',', ']', '}'])
        && open_layers(before, &quote[quote.len() - 1..]) & quote_layer(quote.len() - 1) != 0
}

/// Whether `s` starts with a header such as `Name: value` or with another secret field. After a
/// line break, such text shows that the previous field was empty.
fn starts_field(s: &str) -> bool {
    let len = s
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .unwrap_or(s.len());
    let (name, tail) = s.split_at(len);
    if WHIP_FIELDS.iter().any(|f| name.eq_ignore_ascii_case(f)) {
        return skip_key_end(tail).starts_with([':', '=']);
    }
    // A value such as `user:123` has no space after its colon.
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && tail
            .strip_prefix(':')
            .is_some_and(|v| v.is_empty() || skip_space(v).0.len() < v.len())
}

/// Token starts hidden by the letter of a preceding JSON escape, as in `\nLocation:`.
fn escaped_token_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.match_indices('\\')
        .filter(|(i, _)| !text[..*i].ends_with('\\'))
        .filter_map(|(i, _)| json_space_escape(&text[i..]).map(|(_, len)| i + len))
}

/// Length of the unquoted token at the start of `text`.
fn token_len(text: &str, stop: impl Fn(char) -> bool) -> usize {
    let mut len = 0;
    while let Some(c) = text[len..].chars().next() {
        let (c, width) = json_token_escape(&text[len..]).unwrap_or((c, c.len_utf8()));
        if stop(c) {
            break;
        }
        len += width;
    }
    len
}

/// Length of the unquoted URL at the start of `url`. Punctuation such as `,` or `)` is valid
/// inside a path, so only its trailing run is left to the surrounding text.
fn whip_url_len(url: &str) -> usize {
    let host = url
        .split_once(':')
        .and_then(|(_, rest)| rest.strip_prefix("//"))
        .or_else(|| url.strip_prefix("//"));
    // A closing bracket of an IPv6 authority belongs to the URL.
    let authority = host
        .and_then(|v| v.strip_prefix('['))
        .and_then(|v| v.split_once(']'))
        .filter(|(ip, _)| ip.parse::<std::net::Ipv6Addr>().is_ok())
        .map_or(0, |(_, tail)| url.len() - tail.len());
    let tail = &url[authority..];
    let len = token_len(tail, |c| {
        c.is_whitespace() || c.is_control() || matches!(c, '"' | '<' | '>' | '\\')
    });
    // `{` alone opens an object, as in `"location":{"x":1}`.
    authority
        + tail[..len]
            .trim_end_matches(|c| c == '{' || URL_PUNCTUATION.contains(&c))
            .len()
}

fn whip_secret_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    whip_secrets(text).into_iter().map(|(r, _)| r).collect()
}

/// The range of every WHIP secret, and whether it is a URL or `Location` instead of an opaque value
/// such as a TURN credential, where a `/` separates nothing.
pub fn whip_secrets(text: &str) -> Vec<(std::ops::Range<usize>, bool)> {
    let lower = text.to_ascii_lowercase();
    let mut ranges = Vec::new();
    for i in token_starts(text).chain(escaped_token_starts(text)) {
        let rest = &lower[i..];
        if rest.starts_with("whips://") || rest.starts_with("whip://") {
            ranges.push((i..i + whip_url_len(rest), true));
            continue;
        }
        let Some(field) = WHIP_FIELDS
            .into_iter()
            .chain(["bearer"])
            .find(|s| rest.starts_with(s))
        else {
            continue;
        };
        let mut v = &text[i + field.len()..];
        if field == "bearer" {
            if v.starts_with([' ', '\t']) {
                v = v.trim_start_matches([' ', '\t']);
                let n = v
                    .find(|c: char| !c.is_ascii_alphanumeric() && !"-._~+/=".contains(c))
                    .unwrap_or(v.len());
                if n > 0 && !v[n..].starts_with("://") {
                    let start = text.len() - v.len();
                    ranges.push((start..start + n, false))
                }
            }
            continue;
        }
        v = skip_key_end(v);
        if !v.starts_with([':', '=']) {
            continue;
        }
        let line_break;
        (v, line_break) = skip_space(&v[1..]);
        if line_break && starts_field(v) {
            continue;
        }
        let mut start = text.len() - v.len();
        let line = v.split(['\r', '\n']).next().unwrap_or("");
        let mut end = start + line.len();
        let slashes = line.len() - line.trim_start_matches('\\').len();
        let data = data_backslashes(&text[..start], line);
        let quoted = data == 0 && line[slashes..].starts_with(is_quote);
        if data > 0 {
            end = start + data;
        } else if quoted {
            // The closing quote has the same escaping as the opening one.
            let q = &line[..slashes + 1];
            let before = &text[..start];
            start += q.len();
            if let Some(len) = closing_quote(before, q, &line[q.len()..]) {
                end = start + len;
            }
            if closes_string(before, q, &text[start..end]) {
                continue;
            }
        } else if field == "location" {
            end = start + whip_url_len(line);
        } else {
            end = start
                + token_len(line, |c| {
                    c.is_whitespace()
                        || c.is_control()
                        || matches!(
                            c,
                            ';' | ',' | '"' | '\'' | '\\' | ')' | ']' | '}' | '<' | '>'
                        )
                })
        }
        let raw = &text[start..end];
        if raw.trim().is_empty() || (!quoted && is_json_value(raw)) {
            continue;
        }
        ranges.push((start..end, field == "location"))
    }
    for (i, _) in lower.match_indices("/whip/resource/") {
        let start = text[..i]
            .rfind(|c: char| c.is_whitespace() || "\"'<>{}]),;=\\".contains(c))
            .map_or(0, |n| n + text[n..].chars().next().unwrap().len_utf8());
        ranges.push((start..i + whip_url_len(&text[i..]), true));
    }
    // An already masked value is not a secret. Its `]` may count as trailing punctuation.
    ranges.retain(|(r, _)| {
        let raw = &text[r.clone()];
        let value = match raw.split_once("://") {
            Some((_, rest)) if crate::has_whip_scheme(raw) => rest,
            _ => raw,
        };
        !["[REDACTED", "[REDACTED]"]
            .iter()
            .any(|marker| value.eq_ignore_ascii_case(marker))
    });
    ranges.sort_by_key(|(r, _)| r.start);
    ranges
}

/// The part of `url` after its `://`, whose slashes may be JSON-escaped as in `https:\/\/`.
fn after_scheme(url: &str) -> Option<&str> {
    let mut rest = url.split_once(':')?.1;
    for _ in 0..2 {
        let len = match json_token_escape(rest) {
            Some(('/', len)) => len,
            _ => usize::from(rest.starts_with('/')),
        };
        rest = rest.get(len..).filter(|_| len > 0)?;
    }
    Some(rest)
}

fn mask_whip(text: &str) -> String {
    let mut out = String::new();
    let mut cursor = 0;
    let mut ranges = whip_secret_ranges(text);
    // A log can repeat the URL of a `Location` without its header.
    let mut urls = std::collections::HashSet::new();
    for r in &ranges {
        let raw = &text[r.clone()];
        let Some(rest) = after_scheme(raw) else {
            continue;
        };
        if crate::has_whip_scheme(raw) {
            continue;
        }
        urls.insert(raw);
        if text[..r.start].ends_with('"') {
            continue;
        }
        // Punctuation in an unquoted URL may be its end, so the repetition can be shorter. The
        // authority is skipped because a `]` closes an IPv6 address there.
        let authority = token_len(rest, |c| matches!(c, '/' | '?' | '#'));
        let path = raw.len() - rest.len() + authority;
        urls.extend(
            raw[path..]
                .match_indices(URL_PUNCTUATION)
                .map(|(i, _)| &raw[..path + i])
                .filter(|url| url.len() > path && !url.ends_with('/')),
        );
    }
    for url in urls {
        ranges.extend(text.match_indices(url).map(|(i, _)| i..i + url.len()));
    }
    ranges.sort_by_key(|r| r.start);
    for r in ranges {
        if r.start >= cursor {
            out.push_str(&text[cursor..r.start]);
            let raw = &text[r.clone()];
            if crate::has_whip_scheme(raw) {
                out.push_str(&raw[..raw.find("://").unwrap() + 3].to_ascii_lowercase())
            }
            out.push_str("[REDACTED]");
        }
        cursor = cursor.max(r.end);
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Project;

    #[test]
    fn whip_keys_may_be_separated_from_their_colon() {
        for field in WHIP_FIELDS {
            for space in [
                "\n", "\r\n", "\t", "\u{b}", "\u{a0}", "\u{3000}", r"\n", r"\r\n\t", r"\\n",
                r"\u00a0",
            ] {
                for (open, close) in [
                    (format!("{{\"{field}\"{space}:\""), "\"}"),
                    (format!("{{\"{field}\"{space}:{space}\""), "\"}"),
                    (format!("{field}{space}="), " next"),
                ] {
                    assert_eq!(
                        redact_sensitive_text(&format!("{open}secret_nl_1{close}")),
                        format!("{open}[REDACTED]{close}")
                    );
                }
            }
        }
        // The next field also starts after such a separator.
        assert_eq!(
            redact_sensitive_text("username=\ncredential\n: secret_nl_1"),
            "username=\ncredential\n: [REDACTED]"
        );
    }

    #[test]
    fn whip_single_quoted_values_in_json_keep_escaped_quotes() {
        for (input, expected) in [
            (
                r#"{"log":"credential='p\\'w_SECRET'"}"#,
                r#"{"log":"credential='[REDACTED]'"}"#,
            ),
            (
                r#"{"a":"{\"log\":\"credential='p\\\\'w_SECRET'\"}"}"#,
                r#"{"a":"{\"log\":\"credential='[REDACTED]'\"}"}"#,
            ),
            // An even number of decoded backslashes leaves the quote unescaped.
            (
                r#"{"log":"credential='p\\\\' x='y'"}"#,
                r#"{"log":"credential='[REDACTED]' x='y'"}"#,
            ),
            // No other quote closes the value inside its string.
            (
                r#"{"log":"credential='p\\'","x":"it's"}"#,
                r#"{"log":"credential='[REDACTED]'","x":"it's"}"#,
            ),
            // Outside JSON the backslash is itself escaped.
            (r"credential='p\\' x='y'", r"credential='[REDACTED]' x='y'"),
            (r"credential='p\'w_SECRET'", "credential='[REDACTED]'"),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
        }
        // A truncated log has no end of the JSON string.
        let out = redact_sensitive_text(r#"{"log":"credential='p\\'w_SECRET'"#);
        assert!(!out.contains("w_SECRET"), "{out}");
    }

    #[test]
    fn whip_quoted_punctuation_after_an_escaped_backslash_is_a_secret() {
        for (input, expected) in [
            (
                r#"{"dir":"C:\\","username":",,,,","x":1}"#,
                r#"{"dir":"C:\\","username":"[REDACTED]","x":1}"#,
            ),
            (
                r#"{"log":"{\"dir\":\"C:\\\\\",\"username\":\",,,,\",\"x\":1}"}"#,
                r#"{"log":"{\"dir\":\"C:\\\\\",\"username\":\"[REDACTED]\",\"x\":1}"}"#,
            ),
            // The end of a string also ends the escaped quotes inside it.
            (
                r#"{"size":"5\" disk","log":"{\"username\":\",,,,\",\"x\":1}"}"#,
                r#"{"size":"5\" disk","log":"{\"username\":\"[REDACTED]\",\"x\":1}"}"#,
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
        }
        let empty = r#"{"dir":"C:\\","log":"Location: ","x":1}"#;
        assert_eq!(redact_sensitive_text(empty), empty);
    }

    #[test]
    fn whip_repeated_locations_with_escaped_slashes_are_masked() {
        assert_eq!(
            redact_sensitive_text(
                r#"{"err":"201 Location: https:\/\/host\/s\/sec_tok_123\r\nDELETE https:\/\/host\/s\/sec_tok_123"}"#
            ),
            r#"{"err":"201 Location: [REDACTED]\r\nDELETE [REDACTED]"}"#
        );
        for slash in ["/", r"\/", r"\\/", r"\u002f"] {
            let url = format!("https:{slash}{slash}host{slash}s{slash}sec_tok_123");
            for suffix in ["", ");next=1"] {
                let out =
                    redact_sensitive_text(&format!("(Location: {url}{suffix} DELETE {url} x"));
                assert!(out.ends_with(" DELETE [REDACTED] x"), "{out}");
            }
        }
    }

    #[test]
    fn whip_escaped_fields_keep_inner_quotes_in_the_secret() {
        for input in [
            r#"{"log":"{\"credential\":\"ab\\\"TURN_SECRET_TAIL\"}"}"#,
            r#"{"log":"{\"location\":\"ab\\\"TURN_SECRET_TAIL\"}"}"#,
        ] {
            assert!(!redact_sensitive_text(input).contains("TURN_SECRET_TAIL"));
        }
    }

    #[test]
    fn whip_fields_are_found_across_json_escaped_whitespace() {
        for (input, secret) in [
            (
                r#"{"err":"HTTP/1.1 201 Created\r\nLocation: https://whip.example.com/sessions/sec_tok_123\r\nDELETE https://whip.example.com/sessions/sec_tok_123"}"#,
                "sec_tok_123",
            ),
            (
                r#"{"log":"{\n\"credential\":\n\"TURN_SECRET_TAIL\"\n}"}"#,
                "TURN_SECRET_TAIL",
            ),
            (r"a\tusername=user_9", "user_9"),
            (r"a\\ncredential=\\r\\n\\tturn_sec_1", "turn_sec_1"),
            (r"a\u000acredential:\u0020turn_sec_1", "turn_sec_1"),
            (r"a\nwhips://host/publish/sec_9", "sec_9"),
            ("credential:\r\n \"turn_sec_1\"", "turn_sec_1"),
        ] {
            let out = redact_sensitive_text(input);
            assert!(!out.contains(secret), "{out}");
            assert!(out.contains("[REDACTED]"), "{out}");
        }
        for input in [
            "Location: \r\nContent-Length: 0",
            r"Location: \r\nContent-Length: 0",
            "credential=\nretry: x",
        ] {
            assert_eq!(redact_sensitive_text(input), input);
        }
        for input in ["username:\nuser:sec_9", "credential=\nsec_9=="] {
            assert!(!redact_sensitive_text(input).contains("sec_9"), "{input}");
        }
        assert_eq!(
            redact_sensitive_text(r"username=\ncredential=turn_sec_1"),
            r"username=\ncredential=[REDACTED]"
        );
        // Without a backslash the letter belongs to the word.
        assert!(whip_secret_ranges("nlocation: value").is_empty());
    }

    #[test]
    fn whip_fields_ignore_json_structure() {
        for input in [
            r#"{"location":[]}"#,
            r#"{"location":{}}"#,
            r#"{"location": [], "x":1}"#,
            r#"{"credential":[]}"#,
            r#"{"username":{}}"#,
            r#"{"log":"Location:\r\n"}"#,
            r#"{"log":"Location:\r\n","x":1}"#,
        ] {
            assert!(whip_secret_ranges(input).is_empty(), "{input}");
            assert_eq!(redact_sensitive_text(input), input);
        }
    }

    #[test]
    fn whip_quoted_punctuation_is_a_secret() {
        for (input, expected) in [
            (r#"credential="::::""#, r#"credential="[REDACTED]""#),
            (r#"{"credential":"::::"}"#, r#"{"credential":"[REDACTED]"}"#),
            (
                r#"{"username":",,,,","x":1}"#,
                r#"{"username":"[REDACTED]","x":1}"#,
            ),
            (
                r#"{"log":"{\"credential\":\"::::\"}"}"#,
                r#"{"log":"{\"credential\":\"[REDACTED]\"}"}"#,
            ),
            ("credential='[]'", "credential='[REDACTED]'"),
            ("credential=::::", "credential=[REDACTED]"),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
        }
        // Here the quote ends the string around an empty field.
        for input in [
            r#"{"log":"Location: ","x":1}"#,
            r#"{"a":"{\"log\":\"credential=\",\"x\":1}"}"#,
            r#"credential="  ""#,
        ] {
            assert!(whip_secret_ranges(input).is_empty(), "{input}");
        }
    }

    #[test]
    fn whip_fields_skip_unicode_and_escaped_spaces() {
        for space in [
            "\u{a0}",
            "\u{3000}",
            " \u{a0}\t",
            r"\u00a0",
            r"\u00A0",
            r"\\u00a0",
            r"\u3000",
        ] {
            for field in ["credential=", "location:", "username:"] {
                assert_eq!(
                    redact_sensitive_text(&format!("{field}{space}sec_nbsp_1")),
                    format!("{field}{space}[REDACTED]")
                );
            }
            // The `a` of `\u00a0` is not a line break, so this value is not another header.
            let out = redact_sensitive_text(&format!("location:{space}sec_nbsp_1: x"));
            assert!(!out.contains("sec_nbsp_1"), "{out}");
        }
    }

    #[test]
    fn whip_fields_ignore_unquoted_json_literals() {
        for field in WHIP_FIELDS {
            for literal in ["null", "true", "false"] {
                for input in [
                    format!(r#"{{"{field}":{literal}}}"#),
                    format!(r#"{{"{field}": {literal}, "x":1}}"#),
                    format!(r#"{{"log":"{{\"{field}\":{literal}}}"}}"#),
                ] {
                    assert!(whip_secret_ranges(&input).is_empty(), "{input}");
                }
                for input in [
                    format!(r#"{{"{field}":"{literal}"}}"#),
                    format!("{field}={literal}_9"),
                ] {
                    assert_eq!(whip_secret_ranges(&input).len(), 1, "{input}");
                }
            }
        }
    }

    #[test]
    fn whip_repeated_locations_are_masked_without_their_suffix() {
        for suffix in [");next=1", ",x", ";a,b", "}]x", "';x"] {
            let out = redact_sensitive_text(&format!(
                "201 (Location: https://whip.example.com/sessions/sec_tok_123{suffix}\nDELETE https://whip.example.com/sessions/sec_tok_123 -> 500"
            ));
            assert!(!out.contains("sec_tok_123"), "{out}");
            assert!(out.ends_with("\nDELETE [REDACTED] -> 500"), "{out}");
        }
        // Neither the authority nor a bare directory is a repeated session.
        let out = redact_sensitive_text(
            "Location: https://[::1]/s/,sec_9\nGET https://[::1]/s/ https://[::1]:80/x",
        );
        assert!(
            out.ends_with("\nGET https://[::1]/s/ https://[::1]:80/x"),
            "{out}"
        );
    }

    #[test]
    fn whip_urls_keep_interior_punctuation() {
        for c in [',', ';', ')', '\'', ']', '}'] {
            for p in [
                "Location: https://host/s/",
                "location=https://[::1]/s/",
                "whips://host/app/",
                "GET /whip/resource/",
            ] {
                let out = redact_sensitive_text(&format!("{p}abc{c}SECRET_TAIL next"));
                assert!(!out.contains("SECRET_TAIL"), "{out}");
                assert!(out.ends_with("[REDACTED] next"), "{out}");
            }
        }
    }

    #[test]
    fn whip_tokens_end_at_json_escapes_but_keep_escaped_characters() {
        for prefix in [
            "Location: https://host/s/",
            "whips://host/app/",
            "credential=",
        ] {
            for suffix in [
                r"\nnext",
                r"\r\nnext",
                r"\tnext",
                r#"\"}"}"#,
                r"\u000anext",
                r"\\nnext",
            ] {
                let input = format!("{prefix}secret{suffix}");
                let ranges = whip_secret_ranges(&input);
                assert_eq!(ranges.last().unwrap().end, prefix.len() + 6, "{input}");
            }
        }
        for input in [
            r#"{"e":"Location: https:\/\/host\/s\/SECRET_TAIL"}"#,
            r#"{"e":"Location: https:\\/\\/host\\/s\\/SECRET_TAIL"}"#,
            r#"{"e":"Location: https://host/s?a=b\u0026sig=SECRET_TAIL"}"#,
            r#"{"e":"credential=ab\/SECRET_TAIL"}"#,
        ] {
            let out = redact_sensitive_text(input);
            assert!(!out.contains("SECRET_TAIL"), "{out}");
            assert!(out.ends_with(r#"[REDACTED]"}"#), "{out}");
        }
    }

    #[test]
    fn whip_unquoted_ice_values_keep_closing_delimiters() {
        for field in ["credential", "username"] {
            for suffix in [
                "\"}", "'", ")", "]", "}", "<", ">", ";", ",", "\t", "\\\"}", "\u{1}",
            ] {
                assert_eq!(
                    redact_sensitive_text(&format!("{field}=turn_sec_1{suffix}")),
                    format!("{field}=[REDACTED]{suffix}")
                );
            }
        }
        assert_eq!(
            redact_sensitive_text(
                r#"{"log":"Link: <turn:t.example.net:3478>; rel=ice-server; username=u; credential=turn_sec_1"}"#
            ),
            r#"{"log":"Link: <turn:t.example.net:3478>; rel=ice-server; username=[REDACTED]; credential=[REDACTED]"}"#
        );
    }

    #[test]
    fn whip_masking_is_idempotent() {
        assert_eq!(
            redact_stream_secrets("whips://h/k", &[]),
            "whips://[REDACTED]"
        );
        for input in [
            "whips://h/k",
            "(whips://h/k), next",
            "Location: https://host/s/abc)",
            "Location: whips://h/k",
            "credential=abc; username=\"u\"",
        ] {
            let once = redact_sensitive_text(input);
            assert!(
                once.contains("[REDACTED]") && !once.contains("]]"),
                "{once}"
            );
            assert_eq!(redact_sensitive_text(&once), once);
            assert_eq!(redact_stream_secrets(input, &[]), once);
        }
        // Text attached to a marker is still masked.
        assert!(!redact_sensitive_text("whips://[REDACTED]tail").contains("tail"));
    }

    #[test]
    fn whip_values_in_nested_json_are_masked() {
        let input = r#"{"a":"{\"b\":\"{\\\"credential\\\":\\\"SECRET_TAIL\\\"}\"}"}"#;
        assert_eq!(
            redact_sensitive_text(input),
            input.replace("SECRET_TAIL", "[REDACTED]")
        );
        let object = r#"{"location":{"x":1}}"#;
        assert_eq!(redact_sensitive_text(object), object);
    }

    #[test]
    fn whip_urls_stop_before_log_delimiters() {
        for prefix in [
            "Location: https://host/",
            "location=",
            "whip://host/",
            "whips://[::1]/",
        ] {
            for suffix in [
                " (ok)", "\t", "\r", "\n", ")", "]", "}", ",", ";", ">", "\"", "'",
            ] {
                let input = format!("{prefix}secret{suffix}");
                let ranges = whip_secret_ranges(&input);
                assert_eq!(ranges[0].end, prefix.len() + 6, "{input:?}");
            }
        }
    }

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
                r#"dir="C:\Users\[REDACTED]\" url=srt://host:9000?passphrase="[REDACTED]""#,
                r#"dir="C:\Users\[REDACTED]\" url=srt://host:9000 ***"#,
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

    #[test]
    fn whip_masked_values_are_recognized_in_any_case() {
        for log in [
            "Location: [redacted]",
            "credential: [Redacted]",
            "whips://[redacted]",
            r#"{"username":"[redacted]"}"#,
        ] {
            assert!(whip_secrets(log).is_empty(), "{log}");
            assert_eq!(redact_sensitive_text(log), log);
        }
    }

    #[test]
    fn whip_escaped_backslashes_before_a_closing_quote_are_data() {
        for (input, expected) in [
            (
                r#"{"log":"credential=\\","x":1}"#,
                r#"{"log":"credential=[REDACTED]","x":1}"#,
            ),
            (
                r#"{"log":"username: \\\\","x":1}"#,
                r#"{"log":"username: [REDACTED]","x":1}"#,
            ),
            (
                r#"{"log":"Location: \\","a":"/schema_version/b"}"#,
                r#"{"log":"Location: [REDACTED]","a":"/schema_version/b"}"#,
            ),
            // Five backslashes are two escaped ones and the `\"` that closes the inner string.
            (
                r#"{"a":"{\"log\":\"credential=\\\\\",\"x\":1}"}"#,
                r#"{"a":"{\"log\":\"credential=[REDACTED]\",\"x\":1}"}"#,
            ),
            // `\"` and `\\\"` still open a quoted value.
            (
                r#"{"log":"credential=\"a,b\"","x":1}"#,
                r#"{"log":"credential=\"[REDACTED]\"","x":1}"#,
            ),
            (
                r#"{"a":"{\"log\":\"credential=\\\"a,b\\\"\",\"x\":1}"}"#,
                r#"{"a":"{\"log\":\"credential=\\\"[REDACTED]\\\"\",\"x\":1}"}"#,
            ),
            // No string is open, so the quote cannot close one.
            (
                r#"credential=\\"SECRET\\""#,
                r#"credential=\\"[REDACTED]\\""#,
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
            assert_eq!(redact_sensitive_text(expected), expected);
        }
    }

    #[test]
    fn whip_escaped_backslashes_before_a_closing_single_quote_are_data() {
        for (input, expected) in [
            (
                r#"{"log":"msg='Location: \\'","a":"/schema_version/b"}"#,
                r#"{"log":"msg='Location: [REDACTED]'","a":"/schema_version/b"}"#,
            ),
            (
                r#"{"log":"msg='credential=\\\\'","x":1}"#,
                r#"{"log":"msg='credential=[REDACTED]'","x":1}"#,
            ),
            (
                r#"{"log":"msg='credential=\\\\' and 'more'","x":1}"#,
                r#"{"log":"msg='credential=[REDACTED]' and 'more'","x":1}"#,
            ),
            // No other quote closes the string.
            (
                r#"{"log":"can't: msg='credential=\\' failed","x":1}"#,
                r#"{"log":"can't: msg='credential=[REDACTED]' failed","x":1}"#,
            ),
            (
                r#"{"a":"{\"log\":\"msg='credential=\\\\\\\\'\",\"x\":1}"}"#,
                r#"{"a":"{\"log\":\"msg='credential=[REDACTED]'\",\"x\":1}"}"#,
            ),
            (
                r"msg='credential=\\' next=1",
                r"msg='credential=[REDACTED]' next=1",
            ),
            // An escaped quote still opens a value inside the string.
            (
                r#"{"log":"msg='credential=\\'a,b\\''","x":1}"#,
                r#"{"log":"msg='credential=\\'[REDACTED]\\''","x":1}"#,
            ),
            (
                r"msg='credential=\'a,b\''",
                r"msg='credential=\'[REDACTED]\''",
            ),
            // No single-quoted string is open.
            (
                r#"{"log":"can't: credential=\\'a,b\\'","x":1}"#,
                r#"{"log":"can't: credential=\\'[REDACTED]\\'","x":1}"#,
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), expected, "{input}");
            assert_eq!(redact_sensitive_text(expected), expected);
        }
    }

    #[test]
    fn whip_single_quoted_values_never_cross_the_json_string() {
        for (input, expected) in [
            (
                r#"{"log":"msg='Location: \\' (can't retry)","a":"/schema_version/b"}"#,
                r#"{"log":"msg='Location: [REDACTED]' (can't retry)","a":"/schema_version/b"}"#,
            ),
            (
                r#"{"log":"msg='Location: \\' (can\\'t retry)","a":"/schema_version/b"}"#,
                r#"{"log":"msg='Location: [REDACTED]' (can\\'t retry)","a":"/schema_version/b"}"#,
            ),
            (
                r#"{"log":"msg='Location: \\' and 'more'","a":"/schema_version/b"}"#,
                r#"{"log":"msg='Location: [REDACTED]' and 'more'","a":"/schema_version/b"}"#,
            ),
            (
                r#"{"log":"dir='C:\\' msg=' Location: \\\\'","a":"/schema_version/b"}"#,
                r#"{"log":"dir='C:\\' msg=' Location: [REDACTED]'","a":"/schema_version/b"}"#,
            ),
            (
                r#"{"log":"dir='C:\\' msg='[1] Location: \\'","a":"/schema_version/b"}"#,
                r#"{"log":"dir='C:\\' msg='[1] Location: [REDACTED]'","a":"/schema_version/b"}"#,
            ),
            // Four backslashes are data before the `\\'` that closes the value.
            (
                r#"{"log":"msg='Location: \\'https://host/s\\\\\\''","a":"/schema_version/b"}"#,
                r#"{"log":"msg='Location: \\'[REDACTED]\\''","a":"/schema_version/b"}"#,
            ),
            (
                r#"{"a":"{\"log\":\"msg='Location: \\\\'https://host/s\\\\\\\\\\\\''\",\"a\":\"/schema_version/b\"}"}"#,
                r#"{"a":"{\"log\":\"msg='Location: \\\\'[REDACTED]\\\\''\",\"a\":\"/schema_version/b\"}"}"#,
            ),
            // No quote closes the value inside the JSON string.
            (
                r#"{"log":"credential='abc","x":"it's"}"#,
                r#"{"log":"credential='[REDACTED]","x":"it's"}"#,
            ),
            (
                r#"{"log":"credential=\\'abc","x":"y\\'"}"#,
                r#"{"log":"credential=\\'[REDACTED]","x":"y\\'"}"#,
            ),
            (
                r#"{"log":"msg='Location: '","a":"/schema_version/b"}"#,
                r#"{"log":"msg='Location: '","a":"/schema_version/b"}"#,
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), expected, "{input}");
            assert_eq!(redact_sensitive_text(expected), expected);
        }
    }

    #[test]
    fn whip_escaped_single_quotes_inside_a_value_are_masked() {
        for (input, expected) in [
            (
                r"credential=\'p\\\'w_SECRET\'",
                r"credential=\'[REDACTED]\'",
            ),
            (
                r#"{"log":"credential=\\'p\\\\\\'w_SECRET\\'","x":1}"#,
                r#"{"log":"credential=\\'[REDACTED]\\'","x":1}"#,
            ),
            // The first `"` opens no JSON string.
            (
                r#"5" disk credential='a"w_SECRET' x"#,
                r#"5" disk credential='[REDACTED]' x"#,
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
        }
    }
}
