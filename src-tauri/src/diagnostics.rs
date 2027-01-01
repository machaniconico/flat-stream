use flat_core::{redact_sensitive_text, redact_stream_secrets, stream_url_base_for_storage};
use serde::Serialize;
use serde_json::Value;
const FAIL: &str = "Could not export a safe diagnostic bundle";
const MAX: u64 = 9_007_199_254_740_991;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputErrorCode {
    ConnectionFailed,
    AllTargetsFailed,
    RenderFailed,
    EncoderFailed,
    StopUnconfirmed,
    OutputError,
}
impl OutputErrorCode {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::ConnectionFailed => "Connection failed",
            Self::AllTargetsFailed => "All stream targets failed",
            Self::RenderFailed => "Render failed",
            Self::EncoderFailed => "Encoder failed",
            Self::StopUnconfirmed => "配信エンコーダーの停止を確認できませんでした。",
            Self::OutputError => "[REDACTED]",
        }
    }
}
pub struct DiagnosticBundleInput<'a> {
    pub mode: &'a str,
    pub os: &'a str,
    pub app_version: Option<&'a str>,
    pub exported_at_ms: f64,
    pub output_settings: &'a flat_core::OutputConfig,
    pub output_status: &'a crate::OutputStatus,
    pub capabilities: Option<&'a crate::SystemCapabilities>,
    pub renderer: Option<Option<&'a crate::RendererStatus>>,
    pub single_stream_url: Option<&'a str>,
    pub stream_target_urls: &'a [Option<&'a str>],
    pub secret_candidates: &'a [&'a str],
}
fn decode(s: &str) -> Option<String> {
    if !s.contains('%') {
        return None;
    }
    flat_core::decode_percent(s, false)
}
fn normalized(s: &str) -> String {
    let mut b = s.as_bytes().to_vec();
    for i in 2..b.len() {
        if b[i - 2] == b'%' && b[i - 1].is_ascii_hexdigit() && b[i].is_ascii_hexdigit() {
            b[i - 1..=i].make_ascii_uppercase();
        }
    }
    String::from_utf8(b).unwrap()
}
#[derive(Default)]
struct Secrets {
    inputs: std::collections::HashSet<String>,
    forms: std::collections::HashSet<String>,
}
impl Secrets {
    fn add(&mut self, s: &str) {
        self.spellings(s);
        let mut next = decode(s);
        while let Some(decoded) = next {
            self.spellings(&decoded);
            next = decode(&decoded);
        }
    }
    fn spellings(&mut self, s: &str) {
        let trimmed =
            s.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
        if trimmed.is_empty() || is_masked(trimmed) {
            return;
        }
        if trimmed != s {
            self.spelling(trimmed)
        }
        self.spelling(s);
    }
    fn spelling(&mut self, s: &str) {
        if !self.inputs.insert(s.to_owned()) {
            return;
        }
        let mut encoded = String::new();
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                encoded.push(b as char)
            } else {
                encoded.push_str(&format!("%{b:02X}"))
            }
        }
        for v in [s, encoded.as_str()] {
            self.forms.insert(normalized(v));
            let escaped = serde_json::to_string(v).unwrap();
            self.forms
                .insert(normalized(&escaped[1..escaped.len() - 1]));
        }
    }
    fn url(&mut self, s: &str) {
        self.add(s);
        let Some((scheme, rest)) = s.split_once("://") else {
            return;
        };
        let (rest, frag) = rest.split_once('#').unwrap_or((rest, ""));
        self.fragment(frag);
        let (rest, q) = rest.split_once('?').unwrap_or((rest, ""));
        for item in q.split('&') {
            if let Some((key, v)) = item.split_once('=') {
                self.add(v);
                if scheme.trim().eq_ignore_ascii_case("srt")
                    && matches!(key, "passphrase" | "streamid")
                {
                    if let Some(decoded) = flat_core::decode_percent(v, true) {
                        self.add(&decoded);
                    }
                }
            }
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if let Some((user, _)) = authority.rsplit_once('@') {
            for v in user.split(':') {
                self.add(v)
            }
        }
        if flat_core::has_whip_scheme(s) {
            self.resource_path(path);
            for part in q.split(['&', '=']) {
                self.add_form(part)
            }
        } else if !scheme.eq_ignore_ascii_case("srt") {
            if let Some((_, tail)) = path.split_once('/') {
                self.add(tail);
                for v in tail.split('/') {
                    self.add(v)
                }
            }
        }
    }
    /// A raw `#` may start an SRT Access Control stream id such as `#!::u=name,s=secret`
    /// instead of a fragment, so register the whole id and each of its values.
    fn fragment(&mut self, frag: &str) {
        if frag.is_empty() {
            return;
        }
        self.add_form(frag);
        self.add_form(&format!("#{frag}"));
        for field in frag.split('&') {
            self.add_form(field);
            // A comma can be data, so register the whole value before its subfields.
            if let Some((_, v)) = field.split_once('=') {
                self.add_form(v);
            }
            for item in field.split(',') {
                if let Some((_, v)) = item.split_once('=') {
                    self.add_form(v);
                }
            }
        }
        if let Some((id, _)) = frag.split_once('&') {
            self.add_form(&format!("#{id}"));
        }
    }
    fn add_form(&mut self, s: &str) {
        self.add(s);
        if let Some(form) = flat_core::decode_percent(s, true) {
            self.add(&form);
        }
    }
    fn text(&mut self, s: &str) {
        self.scan(s);
        let mut next = decode(s);
        while let Some(decoded) = next {
            self.scan(&decoded);
            next = decode(&decoded);
        }
    }
    fn resource(&mut self, raw: &str) {
        self.add_form(raw);
        let (path, query) = split_reference(raw);
        for part in query.split(['?', '&', '=', '#']) {
            self.add_form(part)
        }
        self.resource_path(after_resource_prefix(path));
    }
    fn whip(&mut self, raw: &str) {
        if flat_core::has_whip_scheme(raw) {
            self.url(raw)
        } else {
            self.resource(raw)
        }
    }
    /// Punctuation inside an unquoted URL may be data or the end of the URL, so also register
    /// the shorter readings of every path segment and query value.
    fn cuts(&mut self, url: &str) {
        let host = if url.contains("//[") {
            url.find(']').map_or(0, |i| i + 1)
        } else {
            0
        };
        if let Some(i) = url[host..].find(URL_PUNCTUATION) {
            self.whip(&url[..host + i]);
        }
        let (path, query) = split_reference(url);
        for part in path.split('/').filter(|s| s.contains(CUTS)) {
            for (reading, _) in readings(part) {
                self.resource_path(reading);
            }
        }
        for part in query.split(['?', '&', '#']).filter(|s| s.contains(CUTS)) {
            let value = part
                .split_once('=')
                .filter(|(key, _)| !key.contains(CUTS))
                .map_or(part, |(_, value)| value);
            for (piece, head) in readings(value) {
                if head {
                    self.add_form(piece);
                    continue;
                }
                let (key, value) = piece.split_once('=').unwrap_or(("", piece));
                // The key of a later `next=1` is not a value and could match any bundle, but
                // the `=` of `sec==` is padding.
                let bare = piece.trim_end_matches('=');
                let values = [piece, if bare == key { bare } else { value }];
                for v in values {
                    if v.len() >= MIN_PIECE && !v.ends_with(':') {
                        self.add_form(v);
                    }
                }
            }
        }
    }
    fn resource_path(&mut self, path: &str) {
        self.add(path);
        for part in path.split('/').filter(|s| !matches!(*s, "." | "..")) {
            self.add(part);
            let mut next = decode(part);
            while let Some(decoded) = next {
                for segment in decoded.split('/').filter(|s| !matches!(*s, "." | "..")) {
                    self.spellings(segment);
                }
                next = decode(&decoded);
            }
        }
    }
    fn scan(&mut self, s: &str) {
        for (r, is_url) in flat_core::whip_secrets(s) {
            let before = &s[..r.start];
            let raw = &s[r.clone()];
            // These URLs are found without a field, so a quote before them need not delimit them.
            let bare_url = flat_core::has_whip_scheme(raw)
                || raw.to_ascii_lowercase().contains("/whip/resource/");
            // Each JSON layer around an escaped `"` adds one level of escaping to the value. A `'`
            // is not escaped by the layers around it, so they are unknown.
            let levels =
                before
                    .strip_suffix('"')
                    .filter(|_| !bare_url)
                    .map_or(MAX_LAYERS, |head| {
                        let slashes = head.len() - head.trim_end_matches('\\').len();
                        (slashes + 1).ilog2() as usize + 1
                    });
            let mut spellings = vec![raw.to_owned()];
            // The JSON pass runs last, so `plain` ends as the fully unescaped value.
            let mut plain = raw.to_owned();
            for decode in [unquote, json_unescape] {
                plain = raw.to_owned();
                for _ in 0..levels {
                    if !plain.contains('\\') {
                        break;
                    }
                    let next = decode(&plain);
                    if next == plain {
                        break;
                    }
                    spellings.push(next.clone());
                    plain = next;
                }
            }
            let quoted = before.ends_with('"') || (before.ends_with('\'') && !bare_url);
            for spelling in &spellings {
                self.add_form(spelling);
            }
            // A URL is only split after unescaping every layer, because `WHIP\/Resource\/` and
            // `WHIP\u002fResource\u002f` hide the resource prefix. The `/` of an opaque credential is
            // data and not a path separator.
            if is_url
                || plain.contains("://")
                || plain.starts_with("//")
                || plain.to_ascii_lowercase().starts_with("/whip/resource/")
            {
                self.whip(&plain);
                if !quoted {
                    self.cuts(&plain);
                }
            }
            // Only the whole token: a lone `,` or `}` as a path segment would match any bundle.
            let rest = &s[r.end..];
            let tail = rest.len() - rest.trim_start_matches(URL_PUNCTUATION).len();
            if tail > 0 {
                self.add(&s[r.start..r.end + tail]);
            }
        }
        for range in flat_core::srt_credential_ranges(s) {
            let quoted = s[..range.start].ends_with(['\'', '"']);
            let raw = &s[range];
            self.add(raw);
            if let Some(form) = flat_core::decode_percent(raw, true) {
                self.add(&form);
            }
            // Redaction keeps an ambiguous `'` or `\"` in the value; also match the value before it.
            for quote in ["'", "\\\""] {
                if let Some((end, _)) = raw.match_indices(quote).find(|(i, _)| {
                    !raw[i + quote.len()..]
                        .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                }) {
                    self.add(raw[..end].trim_end_matches('\\'));
                }
            }
            if quoted {
                self.add(&unquote(raw));
            }
        }
        let lower = s.to_ascii_lowercase();
        for (i, _) in s.char_indices() {
            let tail = &lower[i..];
            if ["rtmp://", "rtmps://", "srt://"]
                .iter()
                .any(|p| tail.starts_with(p))
            {
                let url = if tail.starts_with("srt://") {
                    &s[i..flat_core::srt_url_end(s, i)]
                } else {
                    s[i..]
                        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
                        .next()
                        .unwrap()
                };
                self.url(url);
                // Quotes around the URL can remain at its end, such as the `\"` of a JSON string.
                let unquoted = url.trim_end_matches(['\'', '"']).trim_end_matches('\\');
                if url.ends_with(['\'', '"']) {
                    self.url(unquoted);
                }
                // Markup can end a URL, but the same characters can also be data.
                if let Some(end) = url.find(['<', '>']) {
                    self.url(&url[..end]);
                }
            }
            let value = if tail.starts_with("bearer")
                && tail.as_bytes().get(6).is_some_and(u8::is_ascii_whitespace)
            {
                Some(s[i + 6..].trim_start())
            } else if let Some(prefix) = ["sk-", "ghp_", "AIza"]
                .into_iter()
                .find(|p| s[i..].starts_with(p))
            {
                let token = s[i..]
                    .split(|c: char| !c.is_ascii_alphanumeric() && !"-._~+/=".contains(c))
                    .next()
                    .unwrap()
                    .trim_end_matches('.');
                if token.len() > prefix.len() {
                    self.add(token);
                }
                continue;
            } else {
                [
                    ("access", "token"),
                    ("refresh", "token"),
                    ("client", "secret"),
                    ("api", "key"),
                    ("stream", "key"),
                    ("oauth", "token"),
                    ("pass", "phrase"),
                    ("stream", "id"),
                ]
                .iter()
                .find_map(|(a, b)| {
                    let rest = tail
                        .strip_prefix(a)?
                        .trim_start_matches([' ', '_', '-'])
                        .strip_prefix(b)?
                        .trim_start()
                        .strip_prefix([':', '='])?
                        .trim_start();
                    Some(&s[s.len() - rest.len()..])
                })
            };
            if let Some(v) = value {
                if v.starts_with(['\'', '"']) {
                    self.add(v[1..].split(v.as_bytes()[0] as char).next().unwrap())
                } else {
                    let v = v
                        .split(|c: char| c.is_whitespace() || "&#,;".contains(c))
                        .next()
                        .unwrap();
                    self.add(flat_core::trim_field_quote(&s[..i], v))
                }
            }
        }
    }
    fn hits(&self, s: &str) -> bool {
        if redact_diagnostic_user_paths(s) != s { return true; }
        let text = normalized(s);
        self.forms.iter().any(|key| text.contains(key))
    }
    fn collision(&self, v: &Value) -> bool {
        match v {
            Value::String(s) => self.hits(s),
            Value::Object(o) => o.iter().any(|(k, v)| self.hits(k) || self.collision(v)),
            Value::Array(a) => a.iter().any(|v| self.collision(v)),
            _ => false,
        }
    }
    fn display(&self, s: &str) -> Option<String> {
        [s, "[REDACTED]"]
            .into_iter()
            .find(|m| !self.hits(m))
            .map(String::from)
    }
}
const URL_PUNCTUATION: [char; 6] = [',', ';', ')', ']', '}', '\''];
/// Punctuation around or between the readings of a value, including opening marks.
const CUTS: [char; 10] = [',', ';', ')', ']', '}', '\'', '"', '(', '[', '{'];
const MIN_PIECE: usize = 4;
/// Longest reading in pieces, which bounds the work for a long list.
const MAX_PIECES: usize = 32;
/// Whether `value` is already masked. Its `]` may count as trailing punctuation.
fn is_masked(value: &str) -> bool {
    let marker = match value.split_once("://") {
        Some((_, rest)) if flat_core::has_whip_scheme(value) => rest,
        _ => value,
    };
    ["[REDACTED", "[REDACTED]"]
        .iter()
        .any(|m| marker.eq_ignore_ascii_case(m))
}
/// The readings of a value that `CUTS` split, and whether each one starts the value.
fn readings(value: &str) -> Vec<(&str, bool)> {
    let mut pieces = Vec::new();
    let mut start = 0;
    for piece in value.split(CUTS) {
        if !piece.is_empty() {
            pieces.push(start..start + piece.len());
        }
        // Every mark in `CUTS` is one byte long.
        start += piece.len() + 1;
    }
    let mut found = Vec::new();
    for (n, first) in pieces.iter().enumerate() {
        // The value may be enclosed, as in `'ab,cd'`, but the `x` of `);x` is other text.
        let head = n == 0
            && (first.start == 0 || value[..first.start].ends_with(['\'', '"', '(', '[', '{']));
        for last in pieces[n..].iter().take(MAX_PIECES) {
            let reading = &value[first.start..last.end];
            let bare = reading.trim_end_matches(':');
            // The marker of a masked value and the scheme of a following URL are not secrets.
            if bare.eq_ignore_ascii_case("REDACTED")
                || (bare != reading
                    && ["whip", "whips", "rtmp", "rtmps", "srt"]
                        .iter()
                        .any(|scheme| bare.eq_ignore_ascii_case(scheme)))
            {
                continue;
            }
            if head {
                found.push((reading, true));
                if bare != reading {
                    found.push((bare, true));
                }
            } else if reading.len() >= MIN_PIECE && bare == reading {
                // A short piece such as the `2` of `v1,2` would match any bundle. A longer reading
                // from the same start adds nothing, because it contains this one.
                found.push((reading, false));
                break;
            }
        }
    }
    found
}
/// More JSON string layers than any log nests.
const MAX_LAYERS: usize = 8;
/// Split a URL or relative reference into its path and the rest from the first `?` or `#`.
/// The authority ends at the first `/`, `?` or `#`.
fn split_reference(raw: &str) -> (&str, &str) {
    let delimiters = ['/', '?', '#'];
    let rest = raw
        .split_once("://")
        .filter(|(scheme, _)| !scheme.contains(delimiters))
        .map(|(_, r)| r)
        .or_else(|| raw.strip_prefix("//"))
        .map_or(raw, |r| {
            let r = &r[r.find(delimiters).unwrap_or(r.len())..];
            r.strip_prefix('/').unwrap_or(r)
        });
    rest.split_at(rest.find(['?', '#']).unwrap_or(rest.len()))
}
/// The part of `path` after its `whip/resource/` prefix, whose slashes may still be JSON-escaped.
fn after_resource_prefix(path: &str) -> &str {
    let lower = path.to_ascii_lowercase();
    lower
        .match_indices("whip")
        // `whip` must be a whole path segment, unlike in `notwhip/resource/`.
        .filter(|(i, _)| *i == 0 || lower[..*i].ends_with('/'))
        .find_map(|(i, word)| {
            let tail = lower[i + word.len()..]
                .trim_start_matches('\\')
                .strip_prefix("/resource")?
                .trim_start_matches('\\')
                .strip_prefix('/')?;
            Some(&path[path.len() - tail.len()..])
        })
        .unwrap_or(path)
}
/// Remove one JSON string layer, which unlike `unquote` also decodes `\uXXXX`.
fn json_unescape(raw: &str) -> String {
    serde_json::from_str(&format!("\"{raw}\"")).unwrap_or_else(|_| unquote(raw))
}
fn unquote(raw: &str) -> String {
    let mut chars = raw.chars();
    let mut plain = String::new();
    while let Some(c) = chars.next() {
        plain.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    plain
}
pub fn redact_diagnostic_user_paths(text: &str) -> String {
    flat_core::redact_user_profile_paths(text)
}

pub(crate) fn safe_display(msg: &str, secrets: &[String]) -> Option<String> {
    let mut set = Secrets::default();
    for s in secrets {
        set.url(s);
        set.text(s);
    }
    set.display(&redact_diagnostic_user_paths(msg))
}
pub(crate) fn safe_error(raw: &str, code: OutputErrorCode, secrets: &[String]) -> Option<String> {
    let mut set = Secrets::default();
    for s in secrets {
        set.url(s);
        set.text(s);
    }
    set.text(raw);
    let clean = redact_sensitive_text(&redact_stream_secrets(
        raw,
        &secrets.iter().map(String::as_str).collect::<Vec<_>>(),
    ));
    let fixed = if code == OutputErrorCode::RenderFailed && clean == "render failed" {
        "render failed"
    } else {
        code.message()
    };
    set.display(fixed)
}
fn endpoint(raw: Option<&str>, set: &mut Secrets) -> Option<String> {
    let raw = raw?;
    set.url(raw);
    let base = stream_url_base_for_storage(raw);
    let (scheme, rest) = base.split_once("://")?;
    // Storage reduction lowercases the scheme and validates IPv6 and decimal ports.
    if !matches!(scheme, "rtmp" | "rtmps" | "srt" | "whip" | "whips") {
        return None;
    }
    let authority = rest.split('/').next()?;
    if !authority.starts_with('[') {
        let host = authority.split(':').next()?;
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return None;
        }
    }
    Some(format!("{scheme}://[REDACTED]"))
}
fn version(s: &str) -> bool {
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    };
    let (s, build) = s.split_once('+').unwrap_or((s, "0"));
    let (s, pre) = s.split_once('-').unwrap_or((s, "0"));
    valid(build)
        && valid(pre)
        && s.split('.').count() == 3
        && s.split('.')
            .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
}
#[derive(Serialize)]
struct Failure {
    code: OutputErrorCode,
    message: &'static str,
}
fn error(raw: Option<&str>, code: Option<OutputErrorCode>, set: &mut Secrets) -> Option<Failure> {
    let text = raw.unwrap_or_default();
    set.text(text);
    let clean = redact_sensitive_text(&redact_stream_secrets(text, &[]));
    let code = code.or_else(|| (!clean.is_empty()).then_some(OutputErrorCode::OutputError))?;
    Some(Failure {
        code,
        message: code.message(),
    })
}
fn count(n: Option<u64>) -> Option<u64> {
    n.filter(|v| *v <= MAX)
}
fn rate(n: Option<f64>) -> Option<f64> {
    n.filter(|v| v.is_finite() && *v >= 0.).map(f64::abs)
}
#[derive(Serialize)]
struct Stats {
    video_frames: u64,
    audio_blocks: u64,
    video_bytes: u64,
    audio_bytes: u64,
    bytes_written: u64,
    dropped_frames: u64,
    started_at_ms: u64,
    elapsed_ms: u64,
    live: bool,
    render_dropped_frames: Option<u64>,
    encode_dropped_frames: Option<u64>,
    network_dropped_frames: Option<u64>,
    actual_fps: Option<f64>,
    actual_bitrate_kbps: Option<f64>,
}
fn stats(s: &flat_output::OutputStats) -> Stats {
    Stats {
        video_frames: s.video_frames,
        audio_blocks: s.audio_blocks,
        video_bytes: s.video_bytes,
        audio_bytes: s.audio_bytes,
        bytes_written: s.bytes_written,
        dropped_frames: s.dropped_frames,
        started_at_ms: s.started_at_ms,
        elapsed_ms: s.elapsed_ms,
        live: s.live,
        render_dropped_frames: count(s.render_dropped_frames),
        encode_dropped_frames: count(s.encode_dropped_frames),
        network_dropped_frames: count(s.network_dropped_frames),
        actual_fps: rate(s.actual_fps),
        actual_bitrate_kbps: rate(s.actual_bitrate_kbps),
    }
}
#[derive(Serialize)]
struct Destination {
    target_index: usize,
    platform: flat_core::StreamPlatform,
    orientation: flat_core::StreamOrientation,
    endpoint: Option<String>,
    width: u32,
    height: u32,
    video_bitrate_kbps: u32,
    effective_video_bitrate_kbps: Option<u32>,
    frames_written: u64,
    dropped_frames: u64,
    elapsed_ms: u64,
    adjusting: bool,
    live: bool,
    reconnecting: bool,
    reconnect_attempts: u32,
    next_retry_in_ms: Option<u64>,
    retry_available: bool,
    last_error: Option<Failure>,
    render_dropped_frames: Option<u64>,
    encode_dropped_frames: Option<u64>,
    network_dropped_frames: Option<u64>,
    actual_fps: Option<f64>,
    actual_bitrate_kbps: Option<f64>,
}
#[derive(Serialize)]
struct Settings {
    width: u32,
    height: u32,
    fps: u32,
    video_bitrate_kbps: u32,
    audio_bitrate_kbps: u32,
    video_codec: flat_core::VideoCodec,
    audio_codec: flat_core::AudioCodec,
    encoder: flat_core::VideoEncoderKind,
    rate_control: flat_core::RateControlMode,
    record_format: flat_core::RecordFormat,
    dynamic_bitrate: bool,
    endpoint: Option<String>,
}
#[derive(Serialize)]
struct Status {
    recording_paused: bool,
    replay_buffer_active: bool,
    texture_share_live: bool,
    virtual_camera_live: bool,
    streaming_adjusting: bool,
    effective_video_bitrate_kbps: Option<u32>,
    single_stream_live: bool,
    reconnecting: bool,
    reconnect_attempts: u32,
    next_retry_in_ms: Option<u64>,
    retry_available: bool,
    single_stream_endpoint: Option<String>,
    recording_error: Option<Failure>,
    streaming_error: Option<Failure>,
    recording: Stats,
    streaming: Stats,
}
#[derive(Serialize)]
struct Capabilities {
    ffmpeg_available: bool,
    ffprobe_available: bool,
    recording_available: bool,
    streaming_available: bool,
    available_encoders: Vec<flat_core::VideoEncoderKind>,
    native_capture: bool,
    native_audio: bool,
}
#[derive(Serialize)]
struct Renderer<'a> {
    backend: Option<&'a str>,
    gpu_error_count: Option<u64>,
}
#[derive(Serialize)]
struct App<'a> {
    name: &'static str,
    version: Option<&'a str>,
    mode: &'a str,
}
#[derive(Serialize)]
struct Bundle<'a> {
    schema_version: u8,
    exported_at_ms: u64,
    app: App<'a>,
    os: &'a str,
    capabilities: Capabilities,
    renderer: Renderer<'a>,
    active_encoder: flat_core::VideoEncoderKind,
    output_settings: Settings,
    output_status: Status,
    stream_targets: Vec<Destination>,
}

fn valid_numbers(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_u64().is_none_or(|n| n <= MAX),
        Value::Array(a) => a.iter().all(valid_numbers),
        Value::Object(o) => o.values().all(valid_numbers),
        _ => true,
    }
}
pub fn build_diagnostic_bundle(i: DiagnosticBundleInput<'_>) -> Result<String, String> {
    build_with_browser(Default::default(), i)
}

pub(crate) fn build_with_browser(browser: crate::engine::browser_source::BrowserDiagnosticCounts,
    i: DiagnosticBundleInput<'_>) -> Result<String, String> {
    if !matches!(i.mode, "desktop" | "browser")
        || !(0.0..=MAX as f64).contains(&i.exported_at_ms)
        || i.exported_at_ms.fract() != 0.
    {
        return Err(FAIL.into());
    }
    let os = match (i.mode, i.os) {
        ("browser", _) => "browser",
        (_, os @ ("linux" | "windows" | "macos")) => os,
        _ => "other",
    };
    let c = i.capabilities;
    let r = i.renderer.unwrap_or_else(|| c.map(|c| &c.renderer));
    let mut encoders = Vec::new();
    if let Some(c) = c {
        for e in &c.available_encoders {
            if !encoders.contains(e) {
                encoders.push(*e)
            }
        }
    }
    let cfg = i.output_settings;
    let o = i.output_status;
    let mut set = Secrets::default();
    for s in i.secret_candidates {
        set.text(s);
        set.add(s)
    }
    for s in [
        o.recording.warning.as_deref(),
        o.streaming.warning.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        set.text(s)
    }
    for s in [&cfg.record_path, &cfg.encoder_preset] {
        set.text(s)
    }
    let mut rows = Vec::new();
    for (index, t) in o.stream_targets.iter().enumerate() {
        let url = i
            .stream_target_urls
            .get(index)
            .copied()
            .unwrap_or(Some(&t.endpoint));
        rows.push(Destination {
            target_index: index + 1,
            platform: t.platform,
            orientation: t.orientation,
            endpoint: endpoint(url, &mut set),
            width: t.width,
            height: t.height,
            video_bitrate_kbps: t.video_bitrate_kbps,
            effective_video_bitrate_kbps: t.effective_video_bitrate_kbps,
            frames_written: t.frames_written,
            dropped_frames: t.dropped_frames,
            elapsed_ms: t.elapsed_ms,
            adjusting: t.adjusting,
            live: t.live,
            reconnecting: t.reconnecting,
            reconnect_attempts: t.reconnect_attempts,
            next_retry_in_ms: count(t.next_retry_in_ms),
            retry_available: t.retry_available,
            last_error: error(t.last_error.as_deref(), t.last_error_code, &mut set),
            render_dropped_frames: count(t.render_dropped_frames),
            encode_dropped_frames: count(t.encode_dropped_frames),
            network_dropped_frames: count(t.network_dropped_frames),
            actual_fps: rate(t.actual_fps),
            actual_bitrate_kbps: rate(t.actual_bitrate_kbps),
        });
    }
    let mut bundle = serde_json::to_value(Bundle {
        schema_version: 1,
        exported_at_ms: i.exported_at_ms as u64,
        os,
        app: App {
            name: "Flat Stream",
            version: i.app_version.filter(|s| version(s)),
            mode: i.mode,
        },
        capabilities: Capabilities {
            ffmpeg_available: c.is_some_and(|c| c.ffmpeg_available),
            ffprobe_available: c.is_some_and(|c| c.ffprobe_available),
            recording_available: c.is_some_and(|c| c.recording_available),
            streaming_available: c.is_some_and(|c| c.streaming_available),
            available_encoders: encoders,
            native_capture: c.is_some_and(|c| c.native_capture.available),
            native_audio: c.is_some_and(|c| c.native_audio.available),
        },
        renderer: Renderer {
            backend: r
                .map(|r| r.backend.as_str())
                .filter(|s| matches!(*s, "wgpu" | "software")),
            gpu_error_count: count(r.map(|r| r.gpu_error_count)),
        },
        active_encoder: o.active_encoder,
        output_settings: Settings {
            width: cfg.width,
            height: cfg.height,
            fps: cfg.fps,
            video_bitrate_kbps: cfg.video_bitrate_kbps,
            audio_bitrate_kbps: cfg.audio_bitrate_kbps,
            video_codec: cfg.video_codec,
            audio_codec: cfg.audio_codec,
            encoder: cfg.encoder,
            rate_control: cfg.rate_control,
            record_format: cfg.record_format,
            dynamic_bitrate: cfg.dynamic_bitrate,
            endpoint: endpoint(cfg.rtmp_url.as_deref(), &mut set),
        },
        output_status: Status {
            recording_paused: o.recording_paused,
            replay_buffer_active: o.replay_buffer_active,
            texture_share_live: o.texture_share_live,
            virtual_camera_live: o.virtual_camera_live,
            streaming_adjusting: o.streaming_adjusting,
            effective_video_bitrate_kbps: o.effective_video_bitrate_kbps,
            single_stream_live: o.single_stream_live,
            reconnecting: o.reconnecting,
            reconnect_attempts: o.reconnect_attempts,
            next_retry_in_ms: count(o.next_retry_in_ms),
            retry_available: o.retry_available,
            single_stream_endpoint: endpoint(i.single_stream_url, &mut set),
            recording_error: error(
                o.recording_error.as_deref(),
                o.recording_error_code,
                &mut set,
            ),
            streaming_error: error(
                o.streaming_error.as_deref(),
                o.streaming_error_code,
                &mut set,
            ),
            recording: stats(&o.recording),
            streaming: stats(&o.streaming),
        },
        stream_targets: rows,
    })
    .map_err(|_| FAIL)?;
    if i.mode == "desktop" && browser != Default::default() {
        bundle["browser_sources"] = serde_json::to_value(browser).map_err(|_| FAIL)?;
    }
    let bytes = serde_json::to_string(&bundle).map_err(|_| FAIL)?;
    let decoded: Value = serde_json::from_slice(bytes.as_bytes()).map_err(|_| FAIL)?;
    if !valid_numbers(&bundle) || set.hits(&bytes) || set.collision(&bundle) || set.collision(&decoded) {
        return Err(FAIL.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::{
        build_diagnostic_bundle, safe_display, safe_error, DiagnosticBundleInput, OutputErrorCode,
        Secrets,
    };

    #[test]
    fn whip_log_delimiters_are_excluded_from_bundle_secrets() {
        let engine = crate::engine::StudioEngine::new_with_manual_output_ticks_for_test();
        let settings = engine.get_project().output;
        let mut status = engine.get_output_stats();
        for (log, secret) in [
            ("201 Location: https://whip.example.com/sessions/sec_tok_123 (ok)\nDELETE https://whip.example.com/sessions/sec_tok_123 -> 500", "sec_tok_123"),
            ("(whips://live.example.com/app/key_123) POST https://live.example.com/app/key_123", "key_123"),
        ] {
            let mut set = Secrets::default();
            set.text(log);
            assert!(set.forms.contains(secret));
            status.streaming_error = Some(log.into());
            let bundle = build_diagnostic_bundle(DiagnosticBundleInput {
                mode: "desktop", os: "linux", app_version: None, exported_at_ms: 1.,
                output_settings: &settings, output_status: &status, capabilities: None,
                renderer: None, single_stream_url: None, stream_target_urls: &[], secret_candidates: &[],
            });
            if secret == "key_123" {
                // The path component "app" collides with a mandatory schema key.
                assert_eq!(bundle.unwrap_err(), super::FAIL);
            } else {
                assert!(!bundle.unwrap().contains(secret));
            }
        }
    }

    #[test]
    fn whip_tokens_end_at_json_escapes_in_bundles() {
        let engine = crate::engine::StudioEngine::new_with_manual_output_ticks_for_test();
        let settings = engine.get_project().output;
        let status = engine.get_output_stats();
        let export = |streaming_error: &str, candidates: &[&str]| {
            let mut status = status.clone();
            status.streaming_error = Some(streaming_error.into());
            build_diagnostic_bundle(DiagnosticBundleInput {
                mode: "desktop",
                os: "linux",
                app_version: None,
                exported_at_ms: 1.,
                output_settings: &settings,
                output_status: &status,
                capabilities: None,
                renderer: None,
                single_stream_url: None,
                stream_target_urls: &[],
                secret_candidates: candidates,
            })
        };
        let log = r#"{"err":"201 Location: https://whip.example.com/sessions/sec_tok_123\nDELETE https://whip.example.com/sessions/sec_tok_123"}"#;
        assert!(!export(log, &[]).unwrap().contains("sec_tok_123"));
        // A mandatory schema key as the token proves that the token itself is registered.
        assert_eq!(
            export(&log.replace("sec_tok_123", "schema_version"), &[]).unwrap_err(),
            super::FAIL
        );

        let candidate = r#"{"log":"{\"url\":\"whips://live.example.com/s/sec_tok_123\"}"}"#;
        // The path component "s" collides with mandatory schema keys.
        assert_eq!(
            export("DELETE sec_tok_123 failed", &[candidate]).unwrap_err(),
            super::FAIL
        );
        let distinct = candidate.replace("/s/", "/publish/");
        // The error message is a fixed string, so check the registration itself.
        for registered in [log, candidate, distinct.as_str()] {
            let mut set = Secrets::default();
            set.text(registered);
            assert!(set.forms.contains("sec_tok_123"), "{registered}");
        }
        assert!(!export("DELETE sec_tok_123 failed", &[distinct.as_str()])
            .unwrap()
            .contains("sec_tok_123"));
    }

    #[test]
    fn whip_url_punctuation_registers_every_reading() {
        for prefix in ["Location: https://host/sessions/", "whips://[::1]/publish/"] {
            let mut set = Secrets::default();
            set.text(&format!("{prefix}abc),SECRET_TAIL); next"));
            for secret in ["abc", "abc),SECRET_TAIL"] {
                assert!(set.forms.contains(secret), "{prefix} {secret}");
            }
            let url = prefix.trim_start_matches("Location: ");
            assert!(set.forms.contains(&format!("{url}abc),SECRET_TAIL);")));
        }
        let mut set = Secrets::default();
        set.text("Location: https://host/sessions/, next");
        assert!(!set.forms.contains(","));
        let mut set = Secrets::default();
        set.text(r#"{"e":"Location: https:\/\/host\/sessions\/sec_9\u003fsig=sec_8"}"#);
        for secret in ["sec_9", "sec_8"] {
            assert!(set.forms.contains(secret));
        }
    }

    #[test]
    fn whip_candidates_register_every_reading_and_still_export() {
        let engine = crate::engine::StudioEngine::new_with_manual_output_ticks_for_test();
        let settings = engine.get_project().output;
        let mut status = engine.get_output_stats();
        let mut export = |streaming_error: &str, candidate: &str| {
            status.streaming_error = Some(streaming_error.into());
            build_diagnostic_bundle(DiagnosticBundleInput {
                mode: "desktop",
                os: "linux",
                app_version: None,
                exported_at_ms: 1.,
                output_settings: &settings,
                output_status: &status,
                capabilities: None,
                renderer: None,
                single_stream_url: None,
                stream_target_urls: &[],
                secret_candidates: &[candidate],
            })
        };
        for (candidate, secret) in [
            (
                "201 (Location: https://whip.example.com/v1,2/uid/sec_tok_123);next=1",
                "sec_tok_123",
            ),
            (
                "201 (Location: https://whip.example.com/v1,2/uid?token=sec_tok_123);x",
                "sec_tok_123",
            ),
            (
                r"201 (Location: https:\/\/whip.example.com\/v1,2\u002fuid\u002fsec_tok_123);next=1",
                "sec_tok_123",
            ),
            (
                "Location: https://whip.example.com/sessions/v1,sec_tok_123;x",
                "sec_tok_123",
            ),
            (
                r#"{"err":"HTTP/1.1 201 Created\r\nLocation: https://whip.example.com/sessions/sec_tok_123\r\nDELETE https://whip.example.com/sessions/sec_tok_123"}"#,
                "sec_tok_123",
            ),
            (
                r#"{"log":"{\n\"credential\":\n\"TURN_SECRET_TAIL\"\n}"}"#,
                "TURN_SECRET_TAIL",
            ),
            (
                "Location: https://whip.example.com?token=sec_tok_123",
                "sec_tok_123",
            ),
            ("Location: https://whip.example.com#frag_sec", "frag_sec"),
            (
                "Location: https://whip.example.com/sessions?token=v1,sec_tok_123;x",
                "sec_tok_123",
            ),
            (
                "Location: https://whip.example.com#v1,sec_tok_123;x",
                "sec_tok_123",
            ),
            (
                "Location: https://whip.example.com/sessions?token=v1,sec_tok_123==);next=opaque_9",
                "sec_tok_123",
            ),
            (
                "Location: https://whip.example.com/sessions?auth_9=v1;sig=sec_tok_123,x",
                "sec_tok_123",
            ),
            (
                "DELETE 'https://whip.example.com/whip/resource/sec_tok_123';next=1",
                "sec_tok_123",
            ),
            ("credential=\u{a0}sec_nbsp_1", "sec_nbsp_1"),
            (r#"{"log":"credential=\u00a0sec_nbsp_2"}"#, "sec_nbsp_2"),
            (r#"{"log":"credential=\\u00a0sec_nbsp_2"}"#, "sec_nbsp_2"),
            (r#"credential="::::""#, "::::"),
            (
                "Location: /sessions/sec_tok_123?then_9=https://whip.example.com/x_9",
                "sec_tok_123",
            ),
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains(secret), "{candidate}");
            let message = format!("DELETE {secret} failed");
            assert_eq!(
                safe_display(&message, &[candidate.into()]).as_deref(),
                Some("[REDACTED]")
            );
            assert!(!export(&message, candidate).unwrap().contains(secret));
            assert!(!export(candidate, "").unwrap().contains(secret));
            // A mandatory schema key as the secret proves that the bundle check sees it.
            let collision = candidate.replace(secret, "schema_version");
            assert_eq!(export("failed", &collision).unwrap_err(), super::FAIL);
        }
    }

    #[test]
    fn whip_credentials_are_not_split_like_urls() {
        let engine = crate::engine::StudioEngine::new_with_manual_output_ticks_for_test();
        let settings = engine.get_project().output;
        let status = engine.get_output_stats();
        let export = |candidate: &str| {
            build_diagnostic_bundle(DiagnosticBundleInput {
                mode: "desktop",
                os: "linux",
                app_version: None,
                exported_at_ms: 1.,
                output_settings: &settings,
                output_status: &status,
                capabilities: None,
                renderer: None,
                single_stream_url: None,
                stream_target_urls: &[],
                secret_candidates: &[candidate],
            })
        };
        for candidate in [
            r#"credential="abc/schema_version""#,
            r#"username="abc/schema_version""#,
            "credential=abc/schema_version",
            r#"{"credential":"abc\/schema_version"}"#,
            "Bearer abc/schema_version",
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains("abc/schema_version"), "{candidate}");
            assert!(!set.forms.contains("schema_version"), "{candidate}");
            assert!(export(candidate).is_ok(), "{candidate}");
        }
        for candidate in [
            r#"location="abc/schema_version""#,
            r#"credential="https://host/abc/schema_version""#,
            r#"credential="//host/abc/schema_version""#,
            r#"credential="/whip/resource/schema_version""#,
        ] {
            assert_eq!(export(candidate).unwrap_err(), super::FAIL, "{candidate}");
        }
    }

    #[test]
    fn whip_quoting_and_separators_register_the_exact_secret() {
        for (candidate, secrets) in [
            ("{\"credential\"\n:\"secret_nl_1\"}", &["secret_nl_1"][..]),
            (r#"{"log":"credential\n=secret_nl_1"}"#, &["secret_nl_1"]),
            (
                r#"{"a":"{\"err\":\"Location: 'https://host/sessions/sec_9\\u003fsig=sec_8'\"}"}"#,
                &["sec_9", "sec_8"],
            ),
            (r#"{"log":"credential='p\\'w_SECRET'"}"#, &["p'w_SECRET"]),
            (r#"{"a":"{\"log\":\"username='a\\\\u0040b'\"}"}"#, &["a@b"]),
            (r#"{"dir":"C:\\","username":",,,,","x":1}"#, &[",,,,"]),
            (
                "201 (Location: https://host/s?token='ab,cd');next=1",
                &["ab,cd"],
            ),
            (
                "201 (Location: https://host/s/'sec_tok_123:');next=1",
                &["sec_tok_123:", "sec_tok_123"],
            ),
            ("Location: https://host/s/(sec_9)", &["sec_9"]),
            ("Location: https://host/s/['sec_9'],x", &["sec_9"]),
            ("Location: https://host/s#'ab,cd';x", &["ab,cd"]),
            ("Location: https://host/s/v1,'ab,cd';x", &["ab,cd"]),
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            for secret in secrets {
                assert!(set.forms.contains(*secret), "{candidate} -> {secret}");
            }
        }
        // Other text after the URL is not a secret.
        for (candidate, other) in [
            ("Location: https://host/sessions/);x", "x"),
            ("Location: https://host/sessions/v1,2", "2"),
            ("Location: https://host/sessions/','whips://host/y", "whips"),
            ("Location: https://host/sessions/sec_9,status: 5", "status"),
            ("Location: [REDACTED]);next=1", "REDACTED"),
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(!set.forms.contains(other), "{candidate}");
        }
    }

    #[test]
    fn whip_fields_with_json_structure_do_not_block_the_export() {
        let engine = crate::engine::StudioEngine::new_with_manual_output_ticks_for_test();
        let settings = engine.get_project().output;
        let status = engine.get_output_stats();
        for candidate in [
            r#"{"location":[]}"#,
            r#"{"location":{}}"#,
            r#"{"credential":[]}"#,
            r#"{"username":{}}"#,
            r#"{"log":"Location:\r\n"}"#,
            r#"{"log":"Location: ","x":1}"#,
            r#"{"location":null}"#,
            r#"{"credential":true,"username":false}"#,
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.is_empty(), "{candidate} -> {:?}", set.forms);
            let bundle = build_diagnostic_bundle(DiagnosticBundleInput {
                mode: "desktop",
                os: "linux",
                app_version: None,
                exported_at_ms: 1.,
                output_settings: &settings,
                output_status: &status,
                capabilities: None,
                renderer: None,
                single_stream_url: None,
                stream_target_urls: &[],
                secret_candidates: &[candidate],
            });
            assert!(bundle.is_ok(), "{candidate}");
        }
    }

    #[test]
    fn whip_urls_in_single_quotes_are_unescaped_through_every_json_layer() {
        let mut set = Secrets::default();
        set.text(r#"{"a":"{\"err\":\"'whips://host/publish/sec_9\\\\u003fsig=sec_8'\"}"}"#);
        for secret in ["sec_9", "sec_8"] {
            assert!(set.forms.contains(secret), "{secret}");
        }
        // A backslash that no layer can remove must not repeat the unescaping forever.
        set.text(r#"location="/whip/resource/sec_7\u005c""#);
        assert!(set.forms.contains("sec_7\\"));
    }

    #[test]
    fn safe_error_scans_the_text_of_every_candidate() {
        // The fixed message is "Connection failed", so only a registered word can hide it.
        for (candidate, expected) in [
            ("Location: https://host/sessions/failed", "[REDACTED]"),
            (
                r#"Link: <turn:t.example.net:3478>; rel="ice-server"; credential="Connection""#,
                "[REDACTED]",
            ),
            (
                "Location: https://host/sessions/sec_tok_123",
                "Connection failed",
            ),
        ] {
            assert_eq!(
                safe_error("x", OutputErrorCode::ConnectionFailed, &[candidate.into()]).as_deref(),
                Some(expected),
                "{candidate}"
            );
        }
    }

    #[test]
    fn whip_display_scans_every_candidate_and_quoted_pair() {
        for (candidate, message, secret) in [
            (
                r#"Link: <turn:t.example.net:3478>; rel="ice-server"; username="u"; credential="turn_sec_1""#,
                "TURN auth failed: turn_sec_1",
                "turn_sec_1",
            ),
            (
                "location: https://whip.example.com/s/sec_1",
                "DELETE sec_1 failed",
                "sec_1",
            ),
            (
                r#"Link: <turn:t.example.net:3478>; rel="ice-server"; username="u"; credential="p\"w""#,
                r#"TURN failed: p"w"#,
                r#"p"w"#,
            ),
            (
                r#"username="user\\name""#,
                r#"TURN failed: user\name"#,
                r#"user\name"#,
            ),
            (
                r#"{"log":"{\"credential\":\"ab\\\"TURN_SECRET_TAIL\"}"}"#,
                r#"ab"TURN_SECRET_TAIL"#,
                r#"ab"TURN_SECRET_TAIL"#,
            ),
            (
                r#"{"log":"Link: <turn:t.example.net:3478>; rel=ice-server; username=u; credential=turn_sec_1"}"#,
                "TURN auth failed: turn_sec_1",
                "turn_sec_1",
            ),
            (
                r#"{"log":"{\"url\":\"whips://live.example.com/s/sec_tok_123\"}"}"#,
                "DELETE sec_tok_123 failed",
                "sec_tok_123",
            ),
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains(secret));
            assert_eq!(
                safe_display(message, &[candidate.into()]).as_deref(),
                Some("[REDACTED]")
            );
        }
    }

    #[test]
    fn whip_paths_register_decoded_segments_independently() {
        for prefix in [
            "Location: https://whip.example.com/whip/resource/",
            "Location: https://host/sessions/",
            "whips://host/app/",
        ] {
            let candidate = format!("{prefix}id%2Fsec_9");
            let mut set = Secrets::default();
            set.text(&candidate);
            for secret in ["id%2Fsec_9", "id/sec_9", "sec_9"] {
                assert!(set.forms.contains(secret));
            }
            for msg in ["session id/sec_9 failed", "session sec_9 failed"] {
                assert_eq!(
                    safe_display(msg, std::slice::from_ref(&candidate)).as_deref(),
                    Some("[REDACTED]")
                );
            }
        }
    }

    #[test]
    fn srt_secrets_are_registered_without_surrounding_quotes() {
        for (input, secret) in [
            (
                r#"err="bad url: srt://host:9000?passphrase="my_real_secret_123"""#,
                "my_real_secret_123",
            ),
            (
                r#"e="srt://h?passphrase="top private_tail",mode=caller""#,
                "top private_tail",
            ),
            (
                r#"{"msg":"srt://host:9000?passphrase=\"top private_tail\""}"#,
                "top private_tail",
            ),
            (
                r#"{"msg":"\"srt://h?passphrase=my_real_secret_123\""}"#,
                "my_real_secret_123",
            ),
            (
                "['srt://h?mode=caller',retrying,'a=1&passphrase=top&private_tail']",
                "top&private_tail",
            ),
            (
                "e='srt://h?mode=caller',retry&backoff,passphrase=top&private_tail",
                "top&private_tail",
            ),
        ] {
            let mut set = Secrets::default();
            set.text(input);
            // Compare whole forms, since `hits` also matches any shorter fragment.
            assert!(set.forms.contains(secret), "{input} -> {:?}", set.forms);
            assert!(set.hits(secret));
        }
    }

    #[test]
    fn srt_fragment_values_keep_their_commas() {
        let mut set = Secrets::default();
        set.url("srt://host:9000?streamid=#!::r=live&passphrase=a,my_real_secret_123");
        assert!(set.forms.contains("a,my_real_secret_123"));
        assert!(set.forms.contains("live"));
    }

    #[test]
    fn scans_complete_srt_values_with_apostrophes() {
        for input in [
            r#"{"url":"srt://example.com:9000?passphrase=it's_a_secret_123"}"#,
            "srt://example.com:9000?passphrase=it's_a_secret_123",
            "srt://host?streamid=it's_a_secret_123&latency=20",
        ] {
            let mut secrets = Secrets::default();
            secrets.scan(input);
            assert!(secrets.inputs.contains("it's_a_secret_123"));
            assert!(!secrets.inputs.contains("it"));
        }
        let mut secrets = Secrets::default();
        secrets.scan("'srt://host?streamid=private' next");
        assert!(secrets.inputs.contains("private"));
        assert!(secrets.inputs.contains("srt://host?streamid=private"));
    }

    #[test]
    fn scans_srt_query_values_up_to_the_url_quote() {
        for (input, expected) in [
            (
                r#"url="srt://example.com:9000?passphrase=" passphrase="my_real_secret_123""#,
                &["my_real_secret_123"][..],
            ),
            (
                r#"{"url":"srt://example.com:9000?streamid='tis_live","api_key":"it's_my_real_secret_123"}"#,
                &["'tis_live", "it's_my_real_secret_123"],
            ),
            (
                "['srt://host:9000?streamid=srt://foo?bar','passphrase=my_real_secret_123']",
                &["my_real_secret_123", "srt://foo?bar"],
            ),
        ] {
            let mut secrets = Secrets::default();
            secrets.scan(input);
            for secret in expected {
                assert!(secrets.inputs.contains(*secret), "{secret}: {input}");
            }
            assert!(!secrets.inputs.contains("my_real_secret_123']"));
        }
    }

    #[test]
    fn scans_srt_credentials_across_urls_quotes_and_nested_keys() {
        for (input, expected) in [
            (
                r#"srt://h?passphrase="my_real_secret_123""#,
                &["my_real_secret_123"][..],
            ),
            (
                "'streamid=abc',private_tail'",
                &["abc", "abc',private_tail"],
            ),
            (
                "streamid=passphrase: my_real_secret_123",
                &["my_real_secret_123"],
            ),
            (
                "srt://h?passphrase=Flat+Stream\u{3000}retry",
                &["Flat+Stream", "Flat Stream"],
            ),
            (
                "srt://h?passphrase=Flat+Stream</url>",
                &["Flat+Stream", "Flat Stream"],
            ),
            (
                "['streamid=srt://foo?bar','streamid=#!::r=my_real_secret_123,m=publish']",
                &["srt://foo?bar", "#!::r=my_real_secret_123,m=publish"],
            ),
            (
                "{'streamid':'x_srt://foo?bar','passphrase':'part1&part2_secret_123'}",
                &["x_srt://foo?bar", "part1&part2_secret_123"],
            ),
            (
                "error='bad url: srt://host:9000?passphrase=my_real_secret_123' next",
                &["my_real_secret_123"],
            ),
            (
                "{'error':'bad url: srt://host:9000?mode=caller','streamid':'#!::r=my_real_secret_123,m=publish'}",
                &["#!::r=my_real_secret_123,m=publish"],
            ),
        ] {
            let mut secrets = Secrets::default();
            secrets.scan(input);
            for secret in expected {
                assert!(secrets.inputs.contains(*secret), "{secret}: {input}");
            }
        }
        let mut secrets = Secrets::default();
        secrets.scan("srt://h?passphrase=Flat+Stream\u{3000}retry");
        assert!(secrets.hits("Flat Stream"));
    }

    #[test]
    fn scans_srt_quoted_values_and_following_fields() {
        for (input, secret) in [
            (
                r#"srt://h?passphrase= "my_real_secret_123""#,
                "my_real_secret_123",
            ),
            ("srt://h?passphrase='top private_tail", "top private_tail"),
            (
                "error='bad url: srt://host:9000?mode=caller',passphrase='top secret_tail'",
                "top secret_tail",
            ),
            (
                "streamid='srt://foo?bar',passphrase='top secret_tail'",
                "top secret_tail",
            ),
            (
                "streamid='srt://foo?bar',streamid='#!::r=my_real_secret_123,m=publish'",
                "#!::r=my_real_secret_123,m=publish",
            ),
            (
                "srt://host:9000?passphrase='top secret_tail',mode=caller",
                "top secret_tail",
            ),
            (
                "srt://host:9000?streamid='#!::r=my_real_secret_123,m=publish',mode=caller",
                "#!::r=my_real_secret_123,m=publish",
            ),
            (
                "[b'bad url: srt://host:9000?mode=caller',b'passphrase=part1&part2_secret']",
                "part1&part2_secret",
            ),
        ] {
            let mut secrets = Secrets::default();
            secrets.scan(input);
            assert!(secrets.inputs.contains(secret), "{secret}: {input}");
            assert!(secrets.hits(secret));
        }
    }

    #[test]
    fn registers_access_control_stream_id_values() {
        let input = "srt://host:9000?streamid=#!::u=alice,s=my_real_secret_123";
        let mut url = Secrets::default();
        url.url(input);
        let mut scan = Secrets::default();
        scan.scan(input);
        for secrets in [url, scan] {
            for secret in [
                "#!::u=alice,s=my_real_secret_123",
                "!::u=alice,s=my_real_secret_123",
                "my_real_secret_123",
            ] {
                assert!(secrets.inputs.contains(secret), "{secret}");
            }
            assert!(secrets.hits("rejected my_real_secret_123"));
        }

        let mut secrets = Secrets::default();
        secrets.url("srt://host?streamid=#!::u=a+b,s=top%2Dsecret+x&passphrase=other_secret");
        for secret in [
            "#!::u=a+b,s=top%2Dsecret+x",
            "#!::u=a b,s=top-secret x",
            "top-secret x",
            "other_secret",
        ] {
            assert!(secrets.inputs.contains(secret), "{secret}");
        }
    }

    #[test]
    fn scans_credentials_after_ambiguous_quotes() {
        for (input, secret, url) in [
            (
                "e='srt://h?mode=caller',retrying,passphrase=top&private_tail",
                "top&private_tail",
                "srt://h?mode=caller",
            ),
            (
                r#"dir="C:\Users\bob\" url=srt://host:9000?passphrase="my_real_secret_123""#,
                "my_real_secret_123",
                r#"srt://host:9000?passphrase="my_real_secret_123""#,
            ),
        ] {
            let mut secrets = Secrets::default();
            secrets.scan(input);
            assert!(secrets.inputs.contains(secret), "{secret}: {input}");
            assert!(secrets.inputs.contains(url), "{url}: {input}");
            assert!(secrets.hits(secret));
        }
    }

    #[test]
    fn scans_credentials_after_empty_detached_fields() {
        for (input, secret) in [
            (
                "streamid: passphrase: my_real_secret_123",
                "my_real_secret_123",
            ),
            ("passphrase= streamid= secret123", "secret123"),
            ("streamid: Bearer my_real_secret_123", "my_real_secret_123"),
        ] {
            let mut secrets = Secrets::default();
            secrets.scan(input);
            assert!(secrets.inputs.contains(secret));
        }
    }

    #[test]
    fn quoted_and_punctuated_keys_have_token_boundaries() {
        let mut secrets = Secrets::default();
        secrets.text(r#"bad key "sk-Flat" (ghp_Flat) AIzaFlat."#);
        for key in ["sk-Flat", "ghp_Flat", "AIzaFlat"] {
            assert!(secrets.hits(key));
        }
    }

    #[test]
    fn derived_spellings_do_not_suppress_later_inputs() {
        let mut secrets = Secrets::default();
        secrets.add(r#"a"b"#);
        secrets.add(r#"a\"b"#);
        assert!(secrets.hits(r#"a\\\"b"#));
        assert!(secrets.hits("a%5c%22b"));
    }

    /// Export with one endpoint, so that the bundle contains `://[REDACTED]`.
    fn export_with(url: &str, candidates: &[&str]) -> Result<String, String> {
        let engine = crate::engine::StudioEngine::new_with_manual_output_ticks_for_test();
        build_diagnostic_bundle(DiagnosticBundleInput {
            mode: "desktop",
            os: "linux",
            app_version: None,
            exported_at_ms: 1.,
            output_settings: &engine.get_project().output,
            output_status: &engine.get_output_stats(),
            capabilities: None,
            renderer: None,
            single_stream_url: Some(url),
            stream_target_urls: &[],
            secret_candidates: candidates,
        })
    }

    #[test]
    fn whip_masked_values_in_any_case_are_not_secrets() {
        for marker in ["[redacted]", "[Redacted]", "[REDACTED]"] {
            let candidates = [
                format!("Location: {marker}"),
                format!("Location: https://host/sess_9/{marker}"),
                format!("Location: https://host/sess_9/{marker});next=1"),
            ];
            let mut set = Secrets::default();
            candidates.iter().for_each(|s| set.text(s));
            let marker = marker.trim_matches(['[', ']']);
            for form in [
                marker.to_owned(),
                format!("[{marker}"),
                format!("[{marker}]"),
            ] {
                assert!(!set.forms.contains(&form), "{form}");
            }
            let candidates = candidates.each_ref().map(String::as_str);
            let bundle = export_with("whips://live.example.com/live_9/key_9", &candidates);
            assert!(bundle.unwrap().contains("whips://[REDACTED]"));
        }
    }

    #[test]
    fn whip_escaped_backslash_before_a_closing_quote_is_data() {
        for candidate in [
            r#"{"log":"Location: \\","a":"/schema_version/b"}"#,
            r#"{"log":"credential=\\","a":"/schema_version/b"}"#,
            r#"{"a":"{\"log\":\"Location: \\\\\",\"a\":\"/schema_version/b\"}"}"#,
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains("\\"), "{candidate}");
            assert!(!set.forms.contains("schema_version"), "{candidate}");
            let bundle = export_with("whips://live.example.com/live_9/key_9", &[candidate]);
            assert!(bundle.is_ok(), "{candidate}");
        }
    }

    #[test]
    fn whip_escaped_backslash_before_a_closing_single_quote_is_data() {
        for candidate in [
            r#"{"log":"msg='Location: \\'","a":"/schema_version/b"}"#,
            r#"{"log":"msg='Location: \\\\'","a":"/schema_version/b"}"#,
            r#"{"log":"msg='credential=\\\\'","a":"//h/schema_version/b"}"#,
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains("\\"), "{candidate}");
            assert!(!set.forms.contains("schema_version"), "{candidate}");
            let bundle = export_with("whips://live.example.com/live_9/key_9", &[candidate]);
            assert!(bundle.is_ok(), "{candidate}");
        }
    }

    #[test]
    fn whip_resource_prefix_is_stripped_in_any_case() {
        for candidate in [
            r#"{"username":"\/WHIP\/Resource\/sec_tok_123"}"#,
            r#"{"location":"https://host/schema_version/WHIP\/Resource\/sec_tok_123"}"#,
            r#"{"credential":"https://host/schema_version/WHIP\/Resource\/sec_tok_123"}"#,
            r#"{"log":"Location: https://host/schema_version/WHIP\/Resource\/sec_tok_123"}"#,
            r#"{"a":"{\"location\":\"https://host/schema_version/WHIP\\\/Resource\\\/sec_tok_123\"}"}"#,
            r#"credential="https://host/schema_version/WHIP/Resource/sec_tok_123""#,
            r#"credential="https://host/schema_version/whip/resource/sec_tok_123""#,
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains("sec_tok_123"), "{candidate}");
            for form in ["WHIP", "Resource", "whip", "resource", "schema_version"] {
                assert!(!set.forms.contains(form), "{candidate}: {form}");
            }
            let bundle = export_with("whips://live.example.com/live_9/key_9", &[candidate]);
            assert!(bundle.is_ok(), "{candidate}");
        }
    }

    #[test]
    fn whip_escaped_urls_in_fields_register_their_userinfo() {
        for field in ["credential", "username", "location"] {
            let candidate = format!(r#"{{"{field}":"whips:\/\/user_9:sec_tok_123@host\/app_9"}}"#);
            let mut set = Secrets::default();
            set.text(&candidate);
            for form in ["user_9", "sec_tok_123", "app_9"] {
                assert!(set.forms.contains(form), "{candidate}: {form}");
            }
        }
    }

    #[test]
    fn whip_url_shaped_credentials_register_their_segments() {
        for candidate in [
            r#"credential="https://host/abc/sec_tok_123""#,
            r#"credential="//host/abc/sec_tok_123""#,
            r#"{"credential":"\/whip\/resource\/sec_tok_123"}"#,
            r#"{"username":"\/WHIP\/Resource\/sec_tok_123"}"#,
            "credential=https://host/abc(sec_tok_123",
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains("sec_tok_123"), "{candidate}");
            let collision = candidate.replace("sec_tok_123", "schema_version");
            let url = "whips://live.example.com/live_9/key_9";
            assert_eq!(export_with(url, &[&collision]).unwrap_err(), super::FAIL);
        }
    }

    #[test]
    fn whip_escaped_resource_prefix_in_location_is_stripped() {
        let candidate = r#"{"location":"https://host/schema_version/WHIP\/Resource\/sec_9"}"#;
        let mut set = Secrets::default();
        set.text(candidate);
        assert!(set.forms.contains("sec_9"));
        assert!(!set.forms.contains("schema_version"));
        assert!(export_with("whips://live.example.com/live_9/key_9", &[candidate]).is_ok());
    }

    #[test]
    fn whip_single_quoted_values_do_not_register_sibling_json_fields() {
        for (candidate, secret) in [
            (
                r#"{"log":"msg='Location: \\' (can't retry)","a":"/schema_version/b"}"#,
                r"\",
            ),
            (
                r#"{"log":"msg='Location: \\' and 'more'","a":"/schema_version/b"}"#,
                r"\",
            ),
            (
                r#"{"log":"dir='C:\\' msg=' Location: \\\\'","a":"/schema_version/b"}"#,
                r"\",
            ),
            (
                r#"{"log":"dir='C:\\' msg='[1] Location: \\'","a":"/schema_version/b"}"#,
                r"\",
            ),
            (
                r#"{"log":"msg='Location: \\'https://host/s\\\\\\''","a":"/schema_version/b"}"#,
                r"https://host/s\",
            ),
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains(secret), "{candidate}");
            assert!(!set.forms.contains("schema_version"), "{candidate}");
            let bundle = export_with("whips://live.example.com/live_9/key_9", &[candidate]);
            assert!(bundle.is_ok(), "{candidate}");
        }
    }

    #[test]
    fn whip_resource_prefix_must_start_at_a_path_segment() {
        let url = "whips://live.example.com/live_9/key_9";
        for candidate in [
            "Location: https://host/schema_version/notwhip/resource/sec_9",
            r#"{"location":"https:\/\/host\/schema_version\/notwhip\/resource\/sec_9"}"#,
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            // Without the prefix every segment is opaque, so none of them may be skipped.
            for form in ["schema_version", "notwhip", "resource", "sec_9"] {
                assert!(set.forms.contains(form), "{candidate}: {form}");
            }
            assert_eq!(export_with(url, &[candidate]).unwrap_err(), super::FAIL);
        }
        let candidate =
            "Location: https://host/schema_version/notwhip/resource/a/whip/resource/sec_9";
        let mut set = Secrets::default();
        set.text(candidate);
        assert!(set.forms.contains("sec_9"));
        assert!(!set.forms.contains("schema_version"));
        assert!(export_with(url, &[candidate]).is_ok());
    }

    #[test]
    fn whip_urls_are_split_only_after_unescaping_every_layer() {
        for candidate in [
            r#"{"location":"https://host/schema_version/WHIP\u002fResource\u002fsec_9"}"#,
            r#"{"credential":"https://host/schema_version/WHIP\u002fResource\u002fsec_9"}"#,
            r#"{"log":"Location: https://host/schema_version/WHIP\u002fResource\u002fsec_9"}"#,
            r#"{"a":"{\"location\":\"https://host/schema_version/WHIP\\u002fResource\\u002fsec_9\"}"}"#,
        ] {
            let mut set = Secrets::default();
            set.text(candidate);
            assert!(set.forms.contains("sec_9"), "{candidate}");
            assert!(!set.forms.contains("schema_version"), "{candidate}");
            let bundle = export_with("whips://live.example.com/live_9/key_9", &[candidate]);
            assert!(bundle.is_ok(), "{candidate}");
        }
    }

    #[test]
    fn whip_nested_json_urls_register_no_partly_escaped_segments() {
        let candidate = r#"{"outer":"{\"location\":\"https:\\/\\/example.com\\/whip\\/tok123\"}"}"#;
        let mut set = Secrets::default();
        set.text(candidate);
        for form in ["https://example.com/whip/tok123", "whip/tok123", "tok123"] {
            assert!(set.forms.contains(form), "{form}");
        }
        for form in [r"\", r"https:\", r"example.com\", r"whip\", "example.com"] {
            assert!(!set.forms.contains(form), "{form}");
        }
    }
}
