//! Decode only path-relevant escapes. Each view retains the byte boundaries
//! of the original line, so replacing a user never re-encodes its directory.
use std::collections::BTreeMap;

const MARKER: &str = "[REDACTED]";
/// The UTF-16 code unit of a `\uXXXX` escape at the start of `s`.
fn code_unit(s: &str) -> Option<u32> {
    let hex = s.strip_prefix("\\u")?.get(..4)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}
/// Whether `s` starts with a surrogate escape that is not half of a valid pair.
fn lone_surrogate(s: &str) -> bool {
    code_unit(s).is_some_and(|unit| (0xD800..=0xDFFF).contains(&unit)) && escape(s).is_none()
}
fn escape(s: &str) -> Option<(char, usize)> {
    if s.starts_with("\\\\") {
        return Some(('\\', 2));
    }
    if let Some(unit) = code_unit(s) {
        if !(0xD800..=0xDBFF).contains(&unit) {
            // A lone low surrogate is not a scalar value.
            return Some((char::from_u32(unit)?, 6));
        }
        let low = code_unit(&s[6..]).filter(|low| (0xDC00..=0xDFFF).contains(low))?;
        let scalar = 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
        return Some((char::from_u32(scalar)?, 12));
    }
    if s.starts_with('\\') {
        return super::json_token_escape(s);
    }
    if !s.starts_with('%') {
        return None;
    }
    for n in [3, 6, 9, 12] {
        let part = s.get(..n)?;
        if part.as_bytes()[n - 3] != b'%' {
            return None;
        }
        if let Some(decoded) = super::decode_percent(part, false) {
            return Some((decoded.chars().next()?, n));
        }
    }
    None
}

fn prefix(s: &str, p: &str) -> bool {
    s.get(..p.len()).is_some_and(|v| v.eq_ignore_ascii_case(p))
}
fn drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}
fn file(s: &str) -> Option<&str> {
    if !prefix(s, "file://") {
        return None;
    }
    let p = &s[7..];
    let p = if prefix(p, "localhost/") { &p[9..] } else { p };
    if p.starts_with('/') && drive(&p[1..]) {
        Some(&p[1..])
    } else {
        Some(p)
    }
}
fn root(s: &str) -> Option<(usize, bool)> {
    let path = file(s).unwrap_or(s);
    let win = drive(path);
    let tail = if win {
        let rest = path[2..].trim_start_matches(['/', '\\']);
        if !prefix(rest, "users") || !rest[5..].starts_with(['/', '\\']) {
            return None;
        }
        rest[5..].trim_start_matches(['/', '\\'])
    } else {
        path.strip_prefix("/home/")
            .or_else(|| path.strip_prefix("/Users/"))?
            .trim_start_matches('/')
    };
    Some((s.len() - tail.len(), win))
}
fn whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}
fn terminal(c: char) -> bool {
    "\",]})".contains(c)
}
/// The length of a backslash run at the start of `s` that ends in a quote.
fn escaped_quote(s: &str) -> Option<usize> {
    let tail = s.trim_start_matches('\\');
    let slashes = s.len() - tail.len();
    (slashes > 0 && tail.starts_with('"')).then_some(slashes)
}
fn absolute(s: &str) -> bool {
    s.starts_with('/') || drive(s) || file(s).is_some()
}

fn redact_line(raw: &str) -> String {
    if !raw.contains(['/', '\\', '%']) {
        return raw.to_owned();
    }
    let mut view = raw.to_owned();
    let mut map: Vec<usize> = (0..=raw.len()).collect();
    let mut ranges = BTreeMap::new();
    for depth in 0..=8 {
        let mut prev = None;
        for (i, c) in view.char_indices() {
            let before = prev.replace(c);
            if before.is_some_and(|p: char| !whitespace(p) && !"\"'([{=,:;<".contains(p)) {
                continue;
            }
            let Some((len, win)) = root(&view[i..]) else {
                continue;
            };
            let start = i + len;
            let mut end = start;
            if prefix(&view[start..], MARKER) {
                end += MARKER.len()
            }
            while end < view.len() {
                let rest = &view[end..];
                let ch = rest.chars().next().unwrap();
                let next = end + ch.len_utf8();
                let literal = map[next] - map[end] == ch.len_utf8();
                if depth == 8 && escape(rest).is_some() {
                    return MARKER.into();
                }
                if (!literal && ch.is_control())
                    || ch == '%' && escape(rest).is_none()
                    || !win && rest.starts_with("\\u") && escape(rest).is_none()
                    || lone_surrogate(rest)
                {
                    end = view.len();
                    break;
                }
                if ch == '/' || win && ch == '\\' {
                    break;
                }
                // Keep every backslash that escapes a closing quote. A run is checked once.
                if !win && ch == '\\' && !view[start..end].ends_with('\\') {
                    if let Some(slashes) = escaped_quote(rest) {
                        let quote = end + slashes;
                        if map[quote + 1] - map[quote] == 1 {
                            break;
                        }
                    }
                }
                if literal
                    && (terminal(ch)
                        || ch == '\''
                            && before == Some('\'')
                            && view[next..]
                                .chars()
                                .next()
                                .is_none_or(|p| whitespace(p) || terminal(p))
                        || whitespace(ch)
                            && absolute(raw[map[end]..].trim_start_matches(whitespace)))
                {
                    break;
                }
                end = next;
            }
            let range = map[start]..map[end];
            ranges.insert(map[i], range);
        }
        if !view.contains(['%', '\\']) {
            break;
        }
        let mut decoded = String::new();
        let mut offsets = Vec::new();
        let mut pos = 0;
        while pos < view.len() {
            let rest = &view[pos..];
            if let Some((ch, len)) = escape(rest) {
                offsets.extend(std::iter::repeat_n(map[pos], ch.len_utf8()));
                decoded.push(ch);
                pos += len;
            } else {
                let ch = rest.chars().next().unwrap();
                offsets.extend_from_slice(&map[pos..pos + ch.len_utf8()]);
                decoded.push(ch);
                pos += ch.len_utf8();
            }
        }
        if decoded == view {
            break;
        }
        if depth == 8
            && (decoded.contains("home") || decoded.to_ascii_lowercase().contains("users"))
        {
            return MARKER.into();
        }
        offsets.push(raw.len());
        map = offsets;
        view = decoded;
    }
    let mut result = String::new();
    let mut cursor = 0;
    for range in ranges.into_values() {
        if range.is_empty() || raw[range.clone()].eq_ignore_ascii_case(MARKER) {
            continue;
        }
        if range.start >= cursor {
            result.push_str(&raw[cursor..range.start]);
            result.push_str(MARKER);
        }
        cursor = cursor.max(range.end)
    }
    result.push_str(&raw[cursor..]);
    result
}
pub fn redact_user_profile_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for part in text.split_inclusive(['\r', '\n']) {
        let line = part.trim_end_matches(['\r', '\n']);
        out.push_str(&redact_line(line));
        out.push_str(&part[line.len()..]);
    }
    out
}

#[test]
fn profile_path_unicode_boundaries() {
    for space in ['\u{feff}', '\u{0085}'] {
        assert_eq!(
            redact_user_profile_paths(&format!("{space}/home/ren{space}/Users/kai")),
            format!("{space}/home/[REDACTED]{space}/Users/[REDACTED]")
        );
    }
}

// Keep these cases identical to src/test/profilePaths.test.ts.
#[test]
fn profile_path_surrogates_and_escaped_quotes() {
    for (input, expected) in [
        (r#""/home/alice\uD800" ok"#, r#""/home/[REDACTED]"#),
        (r#""/home/\uD83D\u002Fsecret""#, r#""/home/[REDACTED]"#),
        (r#""/home/alice\uDE00\uD83D/x" ok"#, r#""/home/[REDACTED]"#),
        (
            r#""/home/alice\uD83D\uD83D\uDE00/x" ok"#,
            r#""/home/[REDACTED]"#,
        ),
        (r#""/home/a\\uD800b/x" ok"#, r#""/home/[REDACTED]"#),
        (
            r#""C:\\Users\\alice\uD800bob\\x" ok"#,
            r#""C:\\Users\\[REDACTED]"#,
        ),
        (r#""/home/\uD83D\uDE00/x" ok"#, r#""/home/[REDACTED]/x" ok"#),
        (
            r#""/home/\ud83d\ude00\u002Fx" ok"#,
            r#""/home/[REDACTED]\u002Fx" ok"#,
        ),
        (
            r#""/home/\\uD83D\\uDE00/x" ok"#,
            r#""/home/[REDACTED]/x" ok"#,
        ),
        (
            r#""C:\\Users\\a\uD83D\uDE00b\\x" ok"#,
            r#""C:\\Users\\[REDACTED]\\x" ok"#,
        ),
        (
            r#"{"error":"path=\"/Users/bob\""}"#,
            r#"{"error":"path=\"/Users/[REDACTED]\""}"#,
        ),
        (
            r#"{"error":"path=\"/home/bob\", next"}"#,
            r#"{"error":"path=\"/home/[REDACTED]\", next"}"#,
        ),
        (
            r#"{"error":"{\"path\":\"\\\"/Users/bob\\\"\"}"}"#,
            r#"{"error":"{\"path\":\"\\\"/Users/[REDACTED]\\\"\"}"}"#,
        ),
        (
            r#"{"error":"/Users/bob\\"}"#,
            r#"{"error":"/Users/[REDACTED]\\"}"#,
        ),
        (
            r#"{"error":"path=\"\/Users\/bob\""}"#,
            r#"{"error":"path=\"\/Users\/[REDACTED]\""}"#,
        ),
    ] {
        let redacted = redact_user_profile_paths(input);
        assert_eq!(redacted, expected, "{input}");
        assert_eq!(redact_user_profile_paths(&redacted), expected, "{input}");
        if input.starts_with('{') {
            serde_json::from_str::<serde_json::Value>(&redacted).expect(input);
        }
    }
}

// "/Users/" inside a drive path is also a Unix root, so a lone surrogate fails closed.
#[test]
fn profile_path_drive_overlap() {
    assert_eq!(
        redact_user_profile_paths(r#""C:/Users/\uD800%2Fsecret" ok"#),
        r#""C:/Users/\[REDACTED]"#
    );
}
