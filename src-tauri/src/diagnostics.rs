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
        if trimmed.is_empty() {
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
        if !scheme.eq_ignore_ascii_case("srt") {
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
    fn scan(&mut self, s: &str) {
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
                let mut chars = raw.chars();
                let mut plain = String::new();
                while let Some(c) = chars.next() {
                    plain.push(if c == '\\' {
                        chars.next().unwrap_or(c)
                    } else {
                        c
                    });
                }
                self.add(&plain);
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
pub(crate) fn safe_display(msg: &str, secrets: &[String]) -> Option<String> {
    let mut set = Secrets::default();
    for s in secrets {
        set.url(s)
    }
    set.display(msg)
}
pub(crate) fn safe_error(raw: &str, code: OutputErrorCode, secrets: &[String]) -> Option<String> {
    let mut set = Secrets::default();
    for s in secrets {
        set.url(s)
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
    if !matches!(scheme, "rtmp" | "rtmps" | "srt") {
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
    let bundle = serde_json::to_value(Bundle {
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
    let bytes = serde_json::to_string(&bundle).map_err(|_| FAIL)?;
    if !valid_numbers(&bundle) || set.hits(&bytes) || set.collision(&bundle) {
        return Err(FAIL.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::Secrets;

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
}
