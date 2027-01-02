use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use thiserror::Error;

pub const MAX_STREAM_TARGETS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamPlatform {
    Youtube,
    YoutubeShorts,
    Twitch,
    Tiktok,
    Kick,
    Niconico,
    Twitcasting,
    X,
    Facebook,
    Bilibili,
    #[default]
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamOrientation {
    #[default]
    Landscape,
    Portrait,
}

impl StreamPlatform {
    pub const ALL: [Self; 11] = [
        Self::Youtube,
        Self::YoutubeShorts,
        Self::Twitch,
        Self::Tiktok,
        Self::Kick,
        Self::Niconico,
        Self::Twitcasting,
        Self::X,
        Self::Facebook,
        Self::Bilibili,
        Self::Custom,
    ];
    pub fn default_url_base(self) -> &'static str {
        match self {
            Self::Youtube | Self::YoutubeShorts => "rtmp://a.rtmp.youtube.com/live2",
            Self::Twitch => "rtmp://live.twitch.tv/app",
            Self::Facebook => "rtmps://live-api-s.facebook.com:443/rtmp",
            _ => "",
        }
    }
    pub fn allowed_orientations(self) -> &'static [StreamOrientation] {
        use StreamOrientation::*;
        match self {
            Self::YoutubeShorts | Self::Tiktok => &[Portrait],
            Self::Custom | Self::Twitcasting => &[Landscape, Portrait],
            _ => &[Landscape],
        }
    }
    pub fn requires_stream_key(self) -> bool {
        self != Self::Custom
    }
}
/// 永続化される定義。ストリームキーのフィールドを持たない。
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamTarget {
    pub id: String,
    pub platform: StreamPlatform,
    pub name: String,
    #[serde(serialize_with = "serialize_base")]
    pub url_base: String,
    pub orientation: StreamOrientation,
    pub enabled: bool, // Default 実装は true
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_bitrate_kbps: Option<u32>,
}

pub use crate::whip::*;
pub fn has_srt_scheme(input: &str) -> bool {
    input
        .trim_start()
        .get(..6)
        .is_some_and(|v| v.eq_ignore_ascii_case("srt://"))
}

fn serialize_single_url<S: serde::Serializer>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if let Some(url) = value
        .as_deref()
        .filter(|url| has_srt_scheme(url) || has_whip_scheme(url))
    {
        let base = stream_url_base_for_storage(url);
        return (!base.is_empty()).then_some(base).serialize(serializer);
    }
    value.serialize(serializer)
}

fn serialize_base<S: serde::Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&stream_url_base_for_storage(value))
}
impl std::fmt::Debug for StreamTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamTarget")
            .field("id", &self.id)
            .field(
                "url_base",
                &if has_whip_scheme(&self.url_base) {
                    "***".into()
                } else {
                    stream_url_base_for_storage(&self.url_base)
                },
            )
            .finish_non_exhaustive()
    }
}
impl Default for StreamTarget {
    fn default() -> Self {
        Self {
            id: String::new(),
            platform: StreamPlatform::Custom,
            name: String::new(),
            url_base: String::new(),
            orientation: StreamOrientation::Landscape,
            enabled: true,
            video_bitrate_kbps: None,
        }
    }
}
impl StreamTarget {
    pub fn sanitize(&mut self) {
        self.name.retain(|c| !c.is_control());
        self.name = self.name.trim().chars().take(64).collect();
        self.url_base = stream_url_base_for_storage(&self.url_base);
        let allowed = self.platform.allowed_orientations();
        if !allowed.contains(&self.orientation) {
            self.orientation = allowed[0];
        }
        self.video_bitrate_kbps = self.video_bitrate_kbps.map(|v| v.clamp(100, 200_000));
    }
}
pub fn valid_stream_target_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub fn stream_url_base_for_storage(input: &str) -> String {
    if has_whip_scheme(input) {
        return crate::whip::normalize(input, true).unwrap_or_default();
    }
    fn reduce(input: &str) -> Option<String> {
        let (scheme, rest) = input.trim().split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "rtmp" | "rtmps" | "srt") {
            return None;
        }
        let mut parts = rest.split(['?', '#']).next()?.split('/');
        let authority = parts.next()?.rsplit('@').next()?;
        let (host, port) = if authority.starts_with('[') {
            let (host, tail) = authority.split_once(']')?;
            host[1..].parse::<std::net::Ipv6Addr>().ok()?;
            (
                host,
                if tail.is_empty() {
                    None
                } else {
                    Some(tail.strip_prefix(':')?)
                },
            )
        } else {
            authority
                .split_once(':')
                .map_or((authority, None), |(h, p)| (h, Some(p)))
        };
        if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
        if let Some(p) = port {
            if !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().ok()? == 0 {
                return None;
            }
        }
        let mut base = format!("{scheme}://{authority}");
        if scheme != "srt" {
            if let Some(app) = parts.find(|p| !p.is_empty()) {
                let app = app.trim_end();
                if !app.is_empty() {
                    base.push('/');
                    base.push_str(app);
                }
            }
        }
        Some(base)
    }
    reduce(input).unwrap_or_default()
}

pub const DEFAULT_CANVAS_WIDTH: u32 = 1920;
pub const DEFAULT_CANVAS_HEIGHT: u32 = 1080;
pub const DEFAULT_FPS: u32 = 60;
/// 出力キャンバスの長辺の上限(8K UHD)。縦横どちら向きでも同じ上限を使う。
/// flat-render・録画/配信設定・フロントエンド(src/lib/projectJson.ts)の唯一の基準
pub const MAX_CANVAS_LONG_SIDE: u32 = 7680;
/// 出力キャンバスの短辺の上限(8K UHD)
pub const MAX_CANVAS_SHORT_SIDE: u32 = 4320;

/// 出力キャンバスの大きさが上限内か(0 は不可。長辺 <= 7680 かつ 短辺 <= 4320、向きは問わない)
pub fn canvas_size_supported(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width.max(height) <= MAX_CANVAS_LONG_SIDE
        && width.min(height) <= MAX_CANVAS_SHORT_SIDE
}

/// 幅・高さを `canvas_size_supported` を満たす範囲へ丸める。
/// 各辺を 1..=長辺上限 に収め、両辺が短辺上限を超える場合は短い方(同じなら高さ)を短辺上限にする
pub fn clamp_canvas_size(width: u32, height: u32) -> (u32, u32) {
    let width = width.clamp(1, MAX_CANVAS_LONG_SIDE);
    let height = height.clamp(1, MAX_CANVAS_LONG_SIDE);
    if width.min(height) <= MAX_CANVAS_SHORT_SIDE {
        (width, height)
    } else if width >= height {
        (width, MAX_CANVAS_SHORT_SIDE)
    } else {
        (MAX_CANVAS_SHORT_SIDE, height)
    }
}

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("failed to serialize project: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("failed to access project file: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid project: {0}")]
    Invalid(String),
}

pub fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        fallback
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CropRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Default for CropRect {
    fn default() -> Self {
        Self {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        }
    }
}

impl CropRect {
    pub fn sanitize(&mut self) {
        self.left = finite_or(self.left, 0.0).clamp(0.0, 1.0);
        self.top = finite_or(self.top, 0.0).clamp(0.0, 1.0);
        self.right = finite_or(self.right, 0.0).clamp(0.0, 1.0);
        self.bottom = finite_or(self.bottom, 0.0).clamp(0.0, 1.0);
        if self.left + self.right > 1.0 {
            let sum = self.left + self.right;
            self.left /= sum;
            self.right /= sum;
        }
        if self.top + self.bottom > 1.0 {
            let sum = self.top + self.bottom;
            self.top /= sum;
            self.bottom /= sum;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.left <= 0.0 || self.top <= 0.0 || self.right <= 0.0 || self.bottom <= 0.0
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Transform {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub opacity: f32,
    pub corner_radius: f32,
    pub rotation: f32,
    pub z_index: i32,
    pub visible: bool,
    pub locked: bool,
    pub blur_radius: f32,
    pub crop: CropRect,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: DEFAULT_CANVAS_WIDTH as f32,
            height: DEFAULT_CANVAS_HEIGHT as f32,
            opacity: 1.0,
            corner_radius: 0.0,
            rotation: 0.0,
            z_index: 0,
            visible: true,
            locked: false,
            blur_radius: 0.0,
            crop: CropRect::default(),
        }
    }
}

impl Transform {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
            ..Self::default()
        }
    }

    pub fn full_canvas(width: f32, height: f32) -> Self {
        Self::new(0.0, 0.0, width, height)
    }

    pub fn sanitize(&mut self) {
        self.x = finite_or(self.x, 0.0).clamp(-COORD_LIMIT, COORD_LIMIT);
        self.y = finite_or(self.y, 0.0).clamp(-COORD_LIMIT, COORD_LIMIT);
        self.width = finite_or(self.width, 0.0).clamp(0.0, COORD_LIMIT);
        self.height = finite_or(self.height, 0.0).clamp(0.0, COORD_LIMIT);
        self.opacity = finite_or(self.opacity, 1.0).clamp(0.0, 1.0);
        self.corner_radius = finite_or(self.corner_radius, 0.0).max(0.0);
        self.rotation = finite_or(self.rotation, 0.0);
        self.blur_radius = finite_or(self.blur_radius, 0.0).clamp(0.0, 512.0);
        self.crop.sanitize();
    }

    /// 描画用の sanitize。[`Transform::sanitize`] と同じだが width/height は
    /// [`MAGIC_UNION_EXTENT_LIMIT`] まで保つ(Magic Move の目隠し union を描画時に切り詰めない)
    pub fn sanitize_for_draw(&mut self) {
        let (width, height) = (self.width, self.height);
        self.sanitize();
        self.width = finite_or(width, 0.0).clamp(0.0, MAGIC_UNION_EXTENT_LIMIT);
        self.height = finite_or(height, 0.0).clamp(0.0, MAGIC_UNION_EXTENT_LIMIT);
    }

    pub fn sanitized(mut self) -> Self {
        self.sanitize();
        self
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WidgetKind {
    #[default]
    Countdown,
    Stopwatch,
    ChatAlert,
}

fn widget_duration() -> u32 { 300 }
fn widget_label() -> String { "まもなく配信開始".into() }
fn widget_accent() -> [u8; 4] { [122, 167, 255, 255] }
fn widget_background() -> [u8; 4] { [15, 18, 23, 224] }
fn widget_text() -> [u8; 4] { [233, 236, 242, 255] }

pub fn format_widget_clock(
    kind: WidgetKind, duration_sec: u32, running: bool,
    started_at_ms: Option<u64>, elapsed_ms: u64, now_ms: u64,
) -> String {
    let delta = if running { now_ms.saturating_sub(started_at_ms.unwrap_or(now_ms)) } else { 0 };
    let elapsed = elapsed_ms.saturating_add(delta).min(86_400_000) / 1000;
    let seconds = match kind {
        WidgetKind::Countdown => u64::from(duration_sec.clamp(1, 86400)).saturating_sub(elapsed),
        WidgetKind::Stopwatch => elapsed,
        WidgetKind::ChatAlert => return String::new(),
    };
    let mm_ss = format!("{:02}:{:02}", seconds / 60 % 60, seconds % 60);
    if seconds >= 3600 { format!("{:02}:{mm_ss}", seconds / 3600) } else { mm_ss }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayerKind {
    Screen {
        #[serde(default)]
        source_id: String,
    },
    Window {
        #[serde(default)]
        source_id: String,
        #[serde(default)]
        title: String,
    },
    Camera {
        #[serde(default)]
        device_id: String,
    },
    Guest {
        room_id: String,
        guest_name: String,
        #[serde(default)]
        invite_url: String,
        #[serde(default = "default_true")]
        audio_enabled: bool,
        #[serde(default)]
        muted: bool,
    },
    Media {
        #[serde(default)]
        path: String,
        #[serde(default = "default_true")]
        looping: bool,
        #[serde(default = "default_true")]
        playing: bool,
        #[serde(default = "default_one")]
        volume: f32,
        #[serde(default)]
        muted: bool,
    },
    Browser {
        #[serde(default)]
        url: String,
        #[serde(default = "default_browser_width")]
        width: u32,
        #[serde(default = "default_browser_height")]
        height: u32,
        #[serde(default)]
        css: String,
        #[serde(default = "default_browser_fps")]
        fps: u32,
        #[serde(default, deserialize_with = "browser_option", skip_serializing_if = "is_false")]
        shutdown_when_hidden: bool,
        #[serde(default, deserialize_with = "browser_option", skip_serializing_if = "is_false")]
        refresh_on_activate: bool,
        #[serde(default, deserialize_with = "browser_option", skip_serializing_if = "BrowserAudioRouting::is_disabled")]
        audio_routing: BrowserAudioRouting,
        #[serde(default, deserialize_with = "browser_option", skip_serializing_if = "is_false")]
        local_html: bool,
    },
    Image {
        #[serde(default)]
        path: String,
    },
    Text {
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        #[serde(default = "default_font_size")]
        font_size: f32,
        #[serde(default = "default_text_color")]
        color: String,
    },
    ColorCard {
        #[serde(default = "default_card_color")]
        color: String,
    },
    Widget {
        #[serde(default)]
        widget_kind: WidgetKind,
        #[serde(default = "widget_label")]
        label: String,
        #[serde(default = "widget_duration")]
        duration_sec: u32,
        #[serde(default)]
        running: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at_ms: Option<u64>,
        #[serde(default)]
        elapsed_ms: u64,
        #[serde(default = "widget_accent")]
        accent_color: [u8; 4],
        #[serde(default = "widget_background")]
        bg_color: [u8; 4],
        #[serde(default = "widget_text")]
        text_color: [u8; 4],
    },
    CommentPin {
        #[serde(default)]
        comment_id: String,
        #[serde(default)]
        author: String,
        #[serde(default)]
        message: String,
    },
    SubtitleOverlay {
        #[serde(default)]
        text: String,
        #[serde(default)]
        language: Option<String>,
    },
}

fn default_true() -> bool {
    true
}

fn default_one() -> f32 {
    1.0
}

fn default_browser_width() -> u32 {
    1280
}

fn default_browser_height() -> u32 {
    720
}

fn default_browser_fps() -> u32 {
    30
}


fn default_font_size() -> f32 {
    32.0
}

fn default_text_color() -> String {
    "#f5f5f7".to_string()
}

fn default_card_color() -> String {
    "#2f6fed".to_string()
}

pub const PRIVACY_GROUP: &str = "privacy";

/// Max magnitude for layer x/y/width/height (same value as COORD_LIMIT in src/lib/scene.ts).
pub const COORD_LIMIT: f32 = 1_000_000.0;

/// Magic Move の目隠し外接矩形(union)の width/height 上限(src/lib/scene.ts の MAGIC_UNION_EXTENT_LIMIT と同じ値)。
/// union は x/y が ±COORD_LIMIT、両端の右端・下端が最大 2×COORD_LIMIT なので幅は最大 3×COORD_LIMIT になる。
/// COORD_LIMIT で切り詰めると遠い左端から伸びる union の右端が手前にずれ、秘密が露出する。
/// 描画側(renderer の端点 f64 写像と可視域クリップ)はこの値まで安全に扱える
pub const MAGIC_UNION_EXTENT_LIMIT: f32 = 4.0 * COORD_LIMIT;

/// Stable draw order (back to front). Key: `(is_privacy_group, z_index, privacy_priority)`.
/// "privacy" グループの専用目隠しは z_index に関係なく常に非 privacy 層より前面のバンドに置く
/// (通常レイヤーの追加・並べ替えで z_index が目隠しを超えても秘密が目隠しの上に描かれない)。
/// ぼかしだけの層はバンドに含めない。各バンド内は ascending `z_index`、同じ `z_index` では
/// ascending [`Layer::privacy_priority`] (plain < blurred)。それも同じなら入力順を保つ。
/// src/lib/scene.ts の compareDrawOrder と同じ。
pub fn sort_layers_for_draw(layers: &mut [&Layer]) {
    layers.sort_by_key(|l| (l.is_privacy_group(), l.transform.z_index, l.privacy_priority()));
}

/// `#RGB` / `#RRGGBB` / `#RRGGBBAA` を RGBA に変換する。前後の空白と先頭の `#` は無視し、
/// 非 ASCII や長さ不正は不透明の黒、16 進でない成分は 0 として扱う。
pub fn parse_color(value: &str) -> [u8; 4] {
    let hex = value.trim().trim_start_matches('#');
    if !hex.is_ascii() {
        return [0, 0, 0, 255];
    }
    let parse_pair = |s: &str| u8::from_str_radix(s, 16).unwrap_or(0);
    match hex.len() {
        3 => {
            let r = hex.as_bytes()[0] as char;
            let g = hex.as_bytes()[1] as char;
            let b = hex.as_bytes()[2] as char;
            let expand = |c: char| {
                let s = format!("{c}{c}");
                u8::from_str_radix(&s, 16).unwrap_or(0)
            };
            [expand(r), expand(g), expand(b), 255]
        }
        4 => {
            // #RGBA: 各桁を 2 倍展開(#0000 -> alpha 0)
            let expand = |i: usize| {
                let c = hex.as_bytes()[i] as char;
                u8::from_str_radix(&format!("{c}{c}"), 16).unwrap_or(0)
            };
            [expand(0), expand(1), expand(2), expand(3)]
        }
        6 => [
            parse_pair(&hex[0..2]),
            parse_pair(&hex[2..4]),
            parse_pair(&hex[4..6]),
            255,
        ],
        8 => [
            parse_pair(&hex[0..2]),
            parse_pair(&hex[2..4]),
            parse_pair(&hex[4..6]),
            parse_pair(&hex[6..8]),
        ],
        _ => [0, 0, 0, 255],
    }
}

/// Magic Move の目隠しで「どちらの色が不透明か」を比べるためのアルファ(0..=255)。
/// 解釈できない色は 0(透明扱い)にする安全側の判定で、描画用の [`parse_color`] とは別物。
/// 前後の空白(White_Space)を除いたうえで:
/// - `transparent`(大文字小文字不問)は 0
/// - `#` 始まり(`#` の重複可)は ASCII 16 進のみ: `#RGB` / `#RRGGBB` は 255、`#RGBA` は A×17、
///   `#RRGGBBAA` は AA。それ以外の長さや 16 進でない文字(`+`・非 ASCII を含む)は 0
/// - `rgb()` / `rgba()`(大文字小文字不問、カンマ区切りか空白区切り)は 3 成分が数値か % であること。
///   アルファはカンマ区切りなら 4 つ目、空白区切りなら `/` の後。無ければ 255、
///   数値は round(clamp(a, 0, 1) × 255)、% は round(clamp(p, 0, 100) × 2.55)。形式不正は 0
/// - それ以外(色名・hsl・空文字など)は 0
///
/// src/lib/scene.ts の colorAlpha と同じ。
pub fn color_alpha(value: &str) -> u8 {
    let s = value.trim();
    if s.eq_ignore_ascii_case("transparent") {
        return 0;
    }
    if let Some(rest) = s.strip_prefix('#') {
        let hex = rest.trim_start_matches('#');
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return 0;
        }
        let digit = |i: usize| (hex.as_bytes()[i] as char).to_digit(16).unwrap_or(0) as u8;
        return match hex.len() {
            3 | 6 => 255,
            4 => digit(3) * 17,
            8 => digit(6) * 16 + digit(7),
            _ => 0,
        };
    }
    rgb_alpha(s).unwrap_or(0)
}

/// `rgb()` / `rgba()` のアルファ。形式不正は None
fn rgb_alpha(s: &str) -> Option<u8> {
    let bytes = s.as_bytes();
    let body = if bytes.len() >= 5 && bytes[..5].eq_ignore_ascii_case(b"rgba(") {
        &s[5..]
    } else if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"rgb(") {
        &s[4..]
    } else {
        return None;
    };
    let inner = body.strip_suffix(')')?.trim();
    let (channels, alpha): (Vec<&str>, Option<&str>) = if inner.contains(',') {
        if inner.contains('/') {
            return None;
        }
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        match parts.len() {
            3 => (parts, None),
            4 => (parts[..3].to_vec(), Some(parts[3])),
            _ => return None,
        }
    } else {
        match inner.split_once('/') {
            Some((left, alpha)) => (left.split_whitespace().collect(), Some(alpha.trim())),
            None => (inner.split_whitespace().collect(), None),
        }
    };
    if channels.len() != 3 || !channels.iter().all(|c| css_number(c).is_some()) {
        return None;
    }
    let Some(alpha) = alpha else {
        return Some(255);
    };
    let (value, percent) = css_number(alpha)?;
    let scaled = if percent {
        value.clamp(0.0, 100.0) * 2.55
    } else {
        value.clamp(0.0, 1.0) * 255.0
    };
    Some(scaled.round() as u8)
}

/// CSS の数値(末尾 `%` 可)。`[+-]? (digits [. digits?] | . digits) ([eE] [+-]? digits)?` の ASCII のみ。
/// f64::from_str が受け付ける inf / NaN などは受け付けない(TS の Number と解釈を揃える)
fn css_number(s: &str) -> Option<(f64, bool)> {
    let (number, percent) = match s.strip_suffix('%') {
        Some(number) => (number, true),
        None => (s, false),
    };
    let b = number.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut mantissa = digits(&mut i);
    if i < b.len() && b[i] == b'.' {
        i += 1;
        mantissa += digits(&mut i);
    }
    if mantissa == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    number.parse::<f64>().ok().map(|value| (value, percent))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LayerFilter {
    pub id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub kind: LayerFilterKind,
}

fn default_key_color() -> String {
    "#00b140".into()
}
fn default_similarity() -> f32 {
    0.35
}
fn default_smoothness() -> f32 {
    0.1
}
fn default_spill() -> f32 {
    0.2
}
fn default_sharpen() -> f32 {
    0.5
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ColorGradePreset {
    #[default]
    Sepia,
    Mono,
    Vintage,
    Cinema,
    Warm,
    Cool,
}

fn default_rgb_key() -> [u8; 3] {
    [0, 177, 64]
}

fn sanitize_key_color(key_color: &mut String) {
    if !key_color
        .strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        *key_color = default_key_color();
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundMode {
    #[default]
    Transparent,
    Blur,
    Color,
}

fn default_feather() -> f32 {
    0.25
}

fn default_half() -> f32 {
    0.5
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayerFilterKind {
    LumaKey {
        #[serde(default)]
        luma_min: f32,
        #[serde(default = "default_one")]
        luma_max: f32,
        #[serde(default)]
        luma_min_smooth: f32,
        #[serde(default)]
        luma_max_smooth: f32,
    },
    ColorKey {
        #[serde(default = "default_rgb_key")]
        key_color: [u8; 3],
        #[serde(default = "default_smoothness")]
        similarity: f32,
        #[serde(default = "default_smoothness")]
        smoothness: f32,
    },
    ColorGrade {
        #[serde(default)]
        preset: ColorGradePreset,
        #[serde(default = "default_one")]
        intensity: f32,
    },
    Scroll {
        #[serde(default)]
        offset_x: f32,
        #[serde(default)]
        offset_y: f32,
    },
    Vignette {
        #[serde(default = "default_half")]
        strength: f32,
        #[serde(default = "default_half")]
        softness: f32,
    },
    BackgroundRemoval {
        #[serde(default)]
        mode: BackgroundMode,
        #[serde(default = "default_one")]
        strength: f32,
        #[serde(default = "default_feather")]
        edge_feather: f32,
        #[serde(default = "default_half")]
        temporal_smoothing: f32,
        #[serde(default = "default_half")]
        background_blur: f32,
        #[serde(default = "default_key_color")]
        background_color: String,
    },
    ChromaKey {
        #[serde(default = "default_key_color")]
        key_color: String,
        #[serde(default = "default_similarity")]
        similarity: f32,
        #[serde(default = "default_smoothness")]
        smoothness: f32,
        #[serde(default = "default_spill")]
        spill: f32,
    },
    ColorCorrection {
        #[serde(default)]
        brightness: f32,
        #[serde(default)]
        contrast: f32,
        #[serde(default)]
        saturation: f32,
        #[serde(default = "default_one")]
        gamma: f32,
    },
    Sharpen {
        #[serde(default = "default_sharpen")]
        amount: f32,
    },
    Flip {
        #[serde(default)]
        horizontal: bool,
        #[serde(default)]
        vertical: bool,
    },
}

impl LayerFilterKind {
    fn sanitize(&mut self) {
        match self {
            Self::LumaKey { luma_min, luma_max, luma_min_smooth, luma_max_smooth } => {
                *luma_min = finite_or(*luma_min, 0.0).clamp(0.0, 1.0);
                *luma_max = finite_or(*luma_max, 1.0).clamp(*luma_min, 1.0);
                *luma_min_smooth = finite_or(*luma_min_smooth, 0.0).clamp(0.0, 1.0);
                *luma_max_smooth = finite_or(*luma_max_smooth, 0.0).clamp(0.0, 1.0);
            }
            Self::ColorKey { similarity, smoothness, .. } => {
                *similarity = finite_or(*similarity, 0.1).clamp(0.0, 1.0);
                *smoothness = finite_or(*smoothness, 0.1).clamp(0.0, 1.0);
            }
            Self::ColorGrade { intensity, .. } => {
                *intensity = finite_or(*intensity, 1.0).clamp(0.0, 1.0);
            }
            Self::Scroll { offset_x, offset_y } => {
                *offset_x = finite_or(*offset_x, 0.0).clamp(-1.0, 1.0);
                *offset_y = finite_or(*offset_y, 0.0).clamp(-1.0, 1.0);
            }
            Self::Vignette { strength, softness } => {
                *strength = finite_or(*strength, 0.5).clamp(0.0, 1.0);
                *softness = finite_or(*softness, 0.5).clamp(0.0, 1.0);
            }
            Self::BackgroundRemoval {
                strength, edge_feather, temporal_smoothing, background_blur, background_color, ..
            } => {
                *strength = finite_or(*strength, 1.0).clamp(0.0, 1.0);
                *edge_feather = finite_or(*edge_feather, default_feather()).clamp(0.0, 1.0);
                *temporal_smoothing = finite_or(*temporal_smoothing, 0.5).clamp(0.0, 0.95);
                *background_blur = finite_or(*background_blur, 0.5).clamp(0.0, 1.0);
                sanitize_key_color(background_color);
            }
            Self::ChromaKey {
                key_color,
                similarity,
                smoothness,
                spill,
            } => {
                sanitize_key_color(key_color);
                *similarity = finite_or(*similarity, default_similarity()).clamp(0.0, 1.0);
                *smoothness = finite_or(*smoothness, default_smoothness()).clamp(0.0, 1.0);
                *spill = finite_or(*spill, default_spill()).clamp(0.0, 1.0);
            }
            Self::ColorCorrection {
                brightness,
                contrast,
                saturation,
                gamma,
            } => {
                *brightness = finite_or(*brightness, 0.0).clamp(-1.0, 1.0);
                *contrast = finite_or(*contrast, 0.0).clamp(-1.0, 1.0);
                *saturation = finite_or(*saturation, 0.0).clamp(-1.0, 1.0);
                *gamma = finite_or(*gamma, 1.0).clamp(0.1, 3.0);
            }
            Self::Sharpen { amount } => {
                *amount = finite_or(*amount, default_sharpen()).clamp(0.0, 2.0);
            }
            Self::Flip { .. } => {}
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Layer {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub transform: Transform,
    pub kind: LayerKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<LayerFilter>,
}

impl Layer {
    pub fn new(id: impl Into<String>, name: impl Into<String>, kind: LayerKind) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            group_id: None,
            filters: Vec::new(),
            transform: Transform::default(),
            kind,
        }
    }

    pub fn with_transform(mut self, transform: Transform) -> Self {
        self.transform = transform;
        self
    }

    pub fn validate_filter_ids(&self) -> Result<(), CoreError> {
        let mut ids = HashSet::new();
        for filter in &self.filters {
            if !ids.insert(&filter.id) {
                return Err(CoreError::Invalid(format!(
                    "Duplicate filter id '{}' in layer '{}'",
                    filter.id, self.id
                )));
            }
        }
        Ok(())
    }

    /// Privacy masks (blurred layers or the "privacy" group) must cover other layers.
    /// Equivalent to `privacy_priority() > 0`.
    pub fn is_privacy_mask(&self) -> bool {
        self.privacy_priority() > 0
    }

    /// 専用目隠し("privacy" グループ)か。ぼかしだけの層は含めない
    pub fn is_privacy_group(&self) -> bool {
        self.group_id.as_deref() == Some(PRIVACY_GROUP)
    }

    /// Tie-break priority on equal `z_index` (higher is drawn in front):
    /// 0 = plain layer, 1 = blurred layer (`blur_radius > 0`),
    /// 2 = dedicated "privacy" group mask (regardless of blur). A blurred secret
    /// layer must never end up in front of the dedicated mask covering it.
    pub fn privacy_priority(&self) -> u8 {
        if self.is_privacy_group() {
            2
        } else if self.transform.blur_radius > 0.0 {
            1
        } else {
            0
        }
    }

    pub fn sanitize(&mut self) {
        self.transform.sanitize();
        for filter in &mut self.filters {
            filter.kind.sanitize();
        }
        self.kind.sanitize();
    }
}

fn sanitize_http_url(url: &mut String) {
    url.retain(|c| !c.is_control());
    if !url.starts_with("https://") && !url.starts_with("http://") {
        url.clear();
    }
}

impl LayerKind {
    pub fn sanitize(&mut self) {
        match self {
            LayerKind::Widget { duration_sec, elapsed_ms, .. } => {
                *duration_sec = (*duration_sec).clamp(1, 86400);
                *elapsed_ms = (*elapsed_ms).min(86_400_000);
            }
            LayerKind::Guest { room_id, guest_name, invite_url, .. } => {
                room_id.retain(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
                room_id.truncate(64);
                if room_id.is_empty() {
                    room_id.push_str("room");
                }
                *guest_name = guest_name.chars().filter(|c| !c.is_control()).take(80).collect();
                sanitize_http_url(invite_url);
            }
            LayerKind::Text { font_size, font_family, .. } => {
                if let Some(mut name) = font_family.take() {
                    name.retain(|c| !c.is_control());
                    let short: String = name.trim().chars().take(128).collect();
                    let trimmed = short.trim();
                    if !trimmed.is_empty() {
                        *font_family = Some(trimmed.to_owned());
                    }
                }
                *font_size = finite_or(*font_size, 32.0).clamp(1.0, 1024.0);
            }
            LayerKind::Media { path, volume, .. } => {
                path.retain(|c| !c.is_control());
                *volume = finite_or(*volume, 1.0).clamp(0.0, 2.0);
            }
            LayerKind::Browser { url, width, height, fps, .. } => {
                sanitize_http_url(url);
                *width = (*width).clamp(64, 3840);
                *height = (*height).clamp(64, 3840);
                *fps = (*fps).clamp(1, 60);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    Linear,
    EaseInOut,
    Spring,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    #[default]
    MagicMove,
    Cut,
    Fade,
    SwipeLeft,
    SwipeRight,
    SwipeUp,
    SwipeDown,
    SlideLeft,
    SlideRight,
    SlideUp,
    SlideDown,
    ZoomIn,
    ZoomOut,
    CrossZoom,
    IrisOpen,
    IrisClose,
    DiamondWipe,
    ClockWipe,
    BarnDoorOpen,
    BarnDoorClose,
    DiagonalWipe,
    BlindsHorizontal,
    BlindsVertical,
    Pixelate,
    Flash,
    Glitch,
    Stinger,
    FadeToColor,
}

impl TransitionKind {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    #[default]
    H264,
    H265,
    Av1,
    Vp9,
}

impl VideoCodec {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    #[default]
    Aac,
    Opus,
    Flac,
    Alac,
    Pcm,
}

impl AudioCodec {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StingerConfig {
    pub path: String,
    pub cut_point_ms: u64,
    pub audio_enabled: bool,
    pub audio_volume: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MagicMoveTransition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stinger: Option<StingerConfig>,
    #[serde(default, skip_serializing_if = "TransitionKind::is_default")]
    pub kind: TransitionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_color: Option<[u8; 3]>,
    pub duration_ms: u64,
    pub easing: Easing,
}

impl Default for MagicMoveTransition {
    fn default() -> Self {
        Self {
            kind: TransitionKind::default(),
            fade_color: None,
            stinger: None,
            duration_ms: 450,
            easing: Easing::EaseInOut,
        }
    }
}

impl MagicMoveTransition {
    pub fn new(duration_ms: u64, easing: Easing) -> Self {
        Self {
            duration_ms,
            easing,
            ..Self::default()
        }
    }

    pub fn is_instant(&self) -> bool {
        self.duration_ms == 0 || self.kind == TransitionKind::Cut
    }

    /// Returns eased progress in `0.0..=1.0` for elapsed milliseconds.
    /// A zero-millisecond transition snaps immediately to completion.
    pub fn progress(&self, elapsed_ms: u64) -> f32 {
        ease(self.easing, self.raw_progress(elapsed_ms))
    }

    pub(crate) fn raw_progress(&self, elapsed_ms: u64) -> f32 {
        if self.is_instant() {
            return 1.0;
        }
        (elapsed_ms as f64 / self.duration_ms as f64).clamp(0.0, 1.0) as f32
    }

    pub fn sanitize(&mut self) {
        self.duration_ms = self.duration_ms.min(60_000);
        if let Some(config) = &mut self.stinger {
            let path: String = config.path.trim().chars().take(4096).collect();
            config.path = path.trim_end().to_owned();
            config.cut_point_ms = config.cut_point_ms.min(self.duration_ms);
            config.audio_volume = if config.audio_volume.is_finite() {
                config.audio_volume.clamp(0.0, 2.0)
            } else {
                0.0
            };
        }
    }

    pub fn stinger_cut_ms(&self) -> u64 {
        self.stinger.as_ref().map_or(self.duration_ms / 2, |c| {
            c.cut_point_ms.min(self.duration_ms)
        })
    }
}

pub fn ease(easing: Easing, t: f32) -> f32 {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    match easing {
        Easing::Linear => t,
        Easing::EaseInOut => t * t * (3.0 - 2.0 * t),
        Easing::Spring => {
            if t <= 0.0 {
                0.0
            } else if t >= 1.0 {
                1.0
            } else {
                let raw = 1.0 - (-6.0 * t).exp() * (8.0 * t).cos();
                raw.clamp(0.0, 1.0)
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Slide {
    pub id: String,
    pub name: String,
    #[serde(default = "default_slide_background")]
    pub background: String,
    #[serde(default)]
    pub layers: Vec<Layer>,
    #[serde(default)]
    pub transition: MagicMoveTransition,
}

fn default_slide_background() -> String {
    "#101014".to_string()
}

impl Slide {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            background: default_slide_background(),
            layers: Vec::new(),
            transition: MagicMoveTransition::default(),
        }
    }

    pub fn with_layers(mut self, layers: Vec<Layer>) -> Self {
        self.layers = layers;
        self
    }

    pub fn with_transition(mut self, transition: MagicMoveTransition) -> Self {
        self.transition = transition;
        self
    }

    pub fn sanitize(&mut self) {
        self.transition.sanitize();
        for layer in &mut self.layers {
            layer.sanitize();
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AudioSourceKind {
    Microphone,
    SystemAudio,
    Application,
    #[default]
    Virtual,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DspPreset {
    #[default]
    Off,
    Talk,
    Game,
    Music,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BusRouting {
    pub monitor: bool,
    pub stream: bool,
    pub record: bool,
}

impl Default for BusRouting {
    fn default() -> Self {
        Self {
            monitor: true,
            stream: true,
            record: true,
        }
    }
}

impl BusRouting {
    pub fn all() -> Self {
        Self::default()
    }

    pub fn none() -> Self {
        Self {
            monitor: false,
            stream: false,
            record: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AudioPluginFormat {
    Vst3,
    Clap,
    Vst2,
}

impl AudioPluginFormat {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "vst3" => Some(Self::Vst3),
            "clap" => Some(Self::Clap),
            "vst2" => Some(Self::Vst2),
            _ => None,
        }
    }
}

// Derived unit enums also accept objects such as {"vst3":null}.
impl<'de> Deserialize<'de> for AudioPluginFormat {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?)
            .ok_or_else(|| serde::de::Error::custom("invalid audio plugin format"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioPluginSlot {
    pub id: String,
    pub plugin_id: String,
    pub name: String,
    pub format: AudioPluginFormat,
    #[serde(default = "default_plugin_true")]
    pub enabled: bool,
    #[serde(default = "default_plugin_true")]
    pub bypass_on_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_b64: Option<String>,
}

fn default_plugin_true() -> bool {
    true
}

fn deserialize_plugin_chain<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<AudioPluginSlot>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    let mut slots = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            Some(AudioPluginSlot {
                id: v["id"].as_str()?.into(),
                plugin_id: v["plugin_id"].as_str()?.into(),
                name: v["name"].as_str().unwrap_or_default().into(),
                format: AudioPluginFormat::parse(v["format"].as_str()?)?,
                enabled: v["enabled"].as_bool().unwrap_or(true),
                bypass_on_error: v["bypass_on_error"].as_bool().unwrap_or(true),
                state_b64: v["state_b64"].as_str().map(str::to_owned),
            })
        })
        .collect();
    sanitize_plugins(&mut slots);
    Ok(slots)
}

fn sanitize_plugins(slots: &mut Vec<AudioPluginSlot>) {
    use crate::audio_plugin_protocol::{valid_id, valid_state};
    let mut seen = std::collections::HashSet::new();
    slots.retain_mut(|s| {
        if seen.len() == 8
            || !valid_id(&s.id, 64)
            || !valid_id(&s.plugin_id, 128)
            || !seen.insert(s.id.clone())
        {
            return false;
        }
        let name = s.name.trim_matches(' ');
        s.name = if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            s.plugin_id.clone()
        } else {
            name.to_owned()
        };
        s.state_b64 = s
            .state_b64
            .take()
            .filter(|v| !v.is_empty() && valid_state(v));
        true
    });
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AudioSourceConfig {
    #[serde(
        default = "default_record_tracks",
        skip_serializing_if = "is_default_record_tracks"
    )]
    pub record_tracks: u8,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_spec: Option<String>,
    #[serde(default)]
    pub kind: AudioSourceKind,
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub buses: BusRouting,
    #[serde(default)]
    pub dsp_preset: DspPreset,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ducking_enabled: bool,
    #[serde(default = "default_ducking_amount", skip_serializing_if = "is_default_ducking_amount")]
    pub ducking_amount_db: f32,
    #[serde(default = "default_ducking_threshold", skip_serializing_if = "is_default_ducking_threshold")]
    pub ducking_threshold_db: f32,
    #[serde(default = "default_noise_gate_db")]
    pub noise_gate_db: f32,
    #[serde(default = "default_limiter_enabled")]
    pub limiter_enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "is_zero_u32",
        deserialize_with = "deserialize_sync_offset_ms"
    )]
    pub sync_offset_ms: u32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub balance: f32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mono_downmix: bool,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub eq_low_db: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub eq_mid_db: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub eq_high_db: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub noise_suppression: f32,
    #[serde(default = "default_one", skip_serializing_if = "is_one")]
    pub expander_ratio: f32,
    #[serde(default = "default_expander_threshold", skip_serializing_if = "is_default_expander_threshold")]
    pub expander_threshold_db: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub low_pass_hz: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub high_pass_hz: f32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub invert_polarity: bool,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub pre_gain_db: f32,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "deserialize_plugin_chain")]
    pub plugin_chain: Vec<AudioPluginSlot>,
}

fn default_expander_threshold() -> f32 {
    -80.0
}

fn is_default_expander_threshold(value: &f32) -> bool {
    *value == default_expander_threshold()
}

fn is_one(value: &f32) -> bool {
    *value == 1.0
}

pub fn sanitize_cutoff(hz: f32, min: f32, max: f32) -> f32 {
    if hz.is_finite() && hz > 0.0 { hz.clamp(min, max) } else { 0.0 }
}

fn deserialize_sync_offset_ms<'de, D: serde::Deserializer<'de>>(de: D) -> Result<u32, D::Error> {
    use serde::de::{Error, Unexpected, Visitor};

    struct Offset;
    impl Visitor<'_> for Offset {
        type Value = u32;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an integer from -2147483648 to 4294967295")
        }

        fn visit_i64<E: Error>(self, value: i64) -> Result<u32, E> {
            // Older projects allowed signed offsets.
            if !(i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&value) {
                return Err(E::invalid_value(Unexpected::Signed(value), &self));
            }
            Ok(value.clamp(0, 2000) as u32)
        }

        fn visit_u64<E: Error>(self, value: u64) -> Result<u32, E> {
            u32::try_from(value)
                .map(|ms| ms.min(2000))
                .map_err(|_| E::invalid_value(Unexpected::Unsigned(value), &self))
        }
    }

    de.deserialize_any(Offset)
}

fn is_zero_f32(value: &f32) -> bool {
    *value == 0.0
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserAudioRouting {
    #[default]
    Disabled,
    Monitor,
    Stream,
    Record,
}
impl BrowserAudioRouting {
    fn is_disabled(&self) -> bool { *self == Self::Disabled }
}

fn browser_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    T::deserialize(d).map_err(|_| serde::de::Error::custom("invalid browser option"))
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_ducking_amount() -> f32 {
    -12.0
}

fn is_default_ducking_amount(value: &f32) -> bool {
    *value == default_ducking_amount()
}

fn default_ducking_threshold() -> f32 {
    -32.0
}

fn is_default_ducking_threshold(value: &f32) -> bool {
    *value == default_ducking_threshold()
}

fn default_noise_gate_db() -> f32 {
    -50.0
}

fn default_limiter_enabled() -> bool {
    true
}

impl Default for AudioSourceConfig {
    fn default() -> Self {
        Self {
            record_tracks: default_record_tracks(),
            id: String::new(),
            name: String::new(),
            app_name: None,
            device_spec: None,
            kind: AudioSourceKind::Virtual,
            gain_db: 0.0,
            muted: false,
            buses: BusRouting::default(),
            dsp_preset: DspPreset::Off,
            ducking_enabled: false,
            ducking_amount_db: default_ducking_amount(),
            ducking_threshold_db: default_ducking_threshold(),
            noise_gate_db: default_noise_gate_db(),
            limiter_enabled: default_limiter_enabled(),
            sync_offset_ms: 0,
            balance: 0.0,
            mono_downmix: false,
            eq_low_db: 0.0,
            eq_mid_db: 0.0,
            eq_high_db: 0.0,
            noise_suppression: 0.0,
            expander_ratio: 1.0,
            expander_threshold_db: -80.0,
            low_pass_hz: 0.0,
            high_pass_hz: 0.0,
            invert_polarity: false,
            pre_gain_db: 0.0,
            plugin_chain: Vec::new(),
        }
    }
}

impl AudioSourceConfig {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            ..Self::default()
        }
    }

    pub fn sanitize(&mut self) {
        sanitize_plugins(&mut self.plugin_chain);
        self.record_tracks &= 0x3f;
        self.device_spec = self.device_spec.take().and_then(|mut spec| {
            let original_len = spec.len();
            spec.retain(|c| !c.is_control());
            let trimmed = spec.trim();
            // Keep an invalid explicit route invalid, never redirect it to a default device.
            if trimmed.starts_with("dshow:") && trimmed.len() != original_len {
                return Some("dshow:".into());
            }
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        self.gain_db = finite_or(self.gain_db, 0.0).clamp(-96.0, 24.0);
        self.sync_offset_ms = self.sync_offset_ms.min(2000);
        self.balance = finite_or(self.balance, 0.0).clamp(-1.0, 1.0);
        for band in [&mut self.eq_low_db, &mut self.eq_mid_db, &mut self.eq_high_db] {
            let db = finite_or(*band, 0.0).clamp(-12.0, 12.0);
            *band = if db == 0.0 { 0.0 } else { db };
        }
        self.pre_gain_db = finite_or(self.pre_gain_db, 0.0).clamp(-30.0, 30.0);
        self.high_pass_hz = sanitize_cutoff(self.high_pass_hz, 20.0, 500.0);
        self.low_pass_hz = sanitize_cutoff(self.low_pass_hz, 1000.0, 20000.0);
        self.expander_threshold_db = finite_or(self.expander_threshold_db, -80.0).clamp(-80.0, 0.0);
        self.expander_ratio = finite_or(self.expander_ratio, 1.0).clamp(1.0, 10.0);
        self.noise_suppression = finite_or(self.noise_suppression, 0.0).clamp(0.0, 1.0);
        self.ducking_amount_db = finite_or(self.ducking_amount_db, default_ducking_amount()).clamp(-30.0, 0.0);
        self.ducking_threshold_db = finite_or(self.ducking_threshold_db, default_ducking_threshold()).clamp(-60.0, -6.0);
        self.noise_gate_db = finite_or(self.noise_gate_db, -50.0).clamp(-120.0, -1.0);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommentItem {
    pub id: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub timestamp_ms: u64,
    #[serde(default)]
    pub pinned: bool,
}

impl CommentItem {
    pub fn new(id: impl Into<String>, author: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            author: author.into(),
            message: message.into(),
            platform: String::new(),
            timestamp_ms: 0,
            pinned: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TopicItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub color: String,
}

impl Default for TopicItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            description: String::new(),
            color: "#2f6fed".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct HighlightMarker {
    pub id: String,
    pub timestamp_ms: u64,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SubtitleEntry {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub translation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

impl SubtitleEntry {
    pub fn sanitize(&mut self) {
        if self.end_ms < self.start_ms {
            self.end_ms = self.start_ms;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CanvasSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub enabled: bool,
}

impl Default for CanvasSpec {
    fn default() -> Self {
        Self {
            width: DEFAULT_CANVAS_WIDTH,
            height: DEFAULT_CANVAS_HEIGHT,
            fps: DEFAULT_FPS,
            enabled: true,
        }
    }
}

impl CanvasSpec {
    pub fn sanitize(&mut self) {
        (self.width, self.height) = clamp_canvas_size(self.width, self.height);
        self.fps = self.fps.clamp(1, 240);
    }

    pub fn landscape_16_9() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: DEFAULT_FPS,
            enabled: true,
        }
    }

    pub fn portrait_9_16() -> Self {
        Self {
            width: 1080,
            height: 1920,
            fps: DEFAULT_FPS,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DualCanvasConfig {
    pub landscape: CanvasSpec,
    pub portrait: CanvasSpec,
    pub auto_reframe: bool,
}

impl Default for DualCanvasConfig {
    fn default() -> Self {
        Self {
            landscape: CanvasSpec::landscape_16_9(),
            portrait: CanvasSpec::portrait_9_16(),
            auto_reframe: true,
        }
    }
}

impl DualCanvasConfig {
    pub fn sanitize(&mut self) {
        self.landscape.sanitize();
        self.portrait.sanitize();
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecordFormat {
    #[default]
    Mp4,
    Fmp4,
    Mkv,
    Webm,
    Flv,
}

impl RecordFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mp4 | Self::Fmp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
            Self::Flv => "flv",
        }
    }
}

pub const MAX_RECORD_SPLIT_MINUTES: u32 = 1440;
pub const MAX_RECORD_SPLIT_SIZE_MB: u32 = 1_048_576;

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoderKind {
    #[default]
    Auto,
    X264,
    Nvenc,
    Amf,
    Qsv,
    Vaapi,
    VideoToolbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RateControlMode {
    #[default]
    Cbr,
    Vbr,
    Cqp,
}

impl RateControlMode {
    pub fn target_limit(self) -> u32 {
        200_000 - u32::from(self == Self::Vbr)
    }

    pub fn minimum_peak(self, target: u32) -> u32 {
        target.saturating_add(u32::from(self == Self::Vbr))
    }
}

// JS parses integral exponents and signed zero as ordinary numbers. Restrict
// this conversion to the six unsigned encoder fields at the JSON boundary.
fn unsigned<T: TryFrom<u32>, E: serde::de::Error>(n: serde_json::Number) -> Result<T, E> {
    let value = n
        .as_f64()
        .filter(|v| v.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(v))
        .ok_or_else(|| E::custom("expected an unsigned integer"))?;
    T::try_from(value as u32).map_err(|_| E::custom("encoder value out of range"))
}

fn encoder_number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    unsigned(Deserialize::deserialize(d)?)
}

fn optional_encoder_number<'de, D: serde::Deserializer<'de>, T: TryFrom<u32>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<serde_json::Number>::deserialize(d)?
        .map(unsigned)
        .transpose()
}

fn recording_profile<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<RecordingEncoderConfig>, D::Error> {
    Option::<serde_json::Map<String, serde_json::Value>>::deserialize(d)?
        .map(|map| {
            serde_json::from_value(serde_json::Value::Object(map)).map_err(serde::de::Error::custom)
        })
        .transpose()
}

const DEFAULT_VIDEO_BITRATE_KBPS: u32 = 6000;
const DEFAULT_AUDIO_BITRATE_KBPS: u32 = 160;
const DEFAULT_KEYFRAME_INTERVAL_SECS: u32 = 2;

fn is_default_video_bitrate_kbps(value: &u32) -> bool {
    *value == DEFAULT_VIDEO_BITRATE_KBPS
}

fn is_default_audio_bitrate_kbps(value: &u32) -> bool {
    *value == DEFAULT_AUDIO_BITRATE_KBPS
}

fn is_default_keyframe_interval_secs(value: &u32) -> bool {
    *value == DEFAULT_KEYFRAME_INTERVAL_SECS
}

fn is_default_preset(value: &str) -> bool {
    value == DEFAULT_ENCODER_PRESET
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum H264Profile {
    High,
    Main,
    Baseline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NvencMultipass {
    Disabled,
    Qres,
    Fullres,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorMetadataMode {
    #[default]
    Auto,
    Bt709,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingEncoderConfig {
    #[serde(skip_serializing_if = "is_default")]
    pub encoder: VideoEncoderKind,
    #[serde(skip_serializing_if = "is_default")]
    pub video_codec: VideoCodec,
    #[serde(skip_serializing_if = "is_default")]
    pub audio_codec: AudioCodec,
    #[serde(skip_serializing_if = "is_default_preset")]
    pub encoder_preset: String,
    #[serde(skip_serializing_if = "is_default")]
    pub rate_control: RateControlMode,
    #[serde(
        skip_serializing_if = "is_default_video_bitrate_kbps",
        deserialize_with = "encoder_number"
    )]
    pub video_bitrate_kbps: u32,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub max_bitrate_kbps: Option<u32>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub bufsize_kbps: Option<u32>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub crf_or_qp: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h264_profile: Option<H264Profile>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub b_frames: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nvenc_multipass: Option<NvencMultipass>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub nvenc_lookahead: Option<u8>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub nvenc_spatial_aq: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub nvenc_temporal_aq: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub color_metadata: ColorMetadataMode,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub output_width: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub output_height: Option<u32>,
    #[serde(
        skip_serializing_if = "is_default_audio_bitrate_kbps",
        deserialize_with = "encoder_number"
    )]
    pub audio_bitrate_kbps: u32,
    #[serde(
        skip_serializing_if = "is_default_keyframe_interval_secs",
        deserialize_with = "encoder_number"
    )]
    pub keyframe_interval_secs: u32,
}

impl Default for RecordingEncoderConfig {
    fn default() -> Self {
        Self {
            encoder: VideoEncoderKind::Auto,
            video_codec: VideoCodec::default(),
            audio_codec: AudioCodec::default(),
            encoder_preset: DEFAULT_ENCODER_PRESET.into(),
            rate_control: RateControlMode::Cbr,
            video_bitrate_kbps: DEFAULT_VIDEO_BITRATE_KBPS,
            max_bitrate_kbps: None,
            bufsize_kbps: None,
            crf_or_qp: None,
            h264_profile: None,
            b_frames: None,
            nvenc_multipass: None,
            nvenc_lookahead: None,
            nvenc_spatial_aq: false,
            nvenc_temporal_aq: false,
            color_metadata: ColorMetadataMode::Auto,
            output_width: None,
            output_height: None,
            audio_bitrate_kbps: DEFAULT_AUDIO_BITRATE_KBPS,
            keyframe_interval_secs: DEFAULT_KEYFRAME_INTERVAL_SECS,
        }
    }
}

impl RecordingEncoderConfig {
    pub fn sanitize(&mut self) {
        self.video_bitrate_kbps = self
            .video_bitrate_kbps
            .clamp(100, self.rate_control.target_limit());
        let min = self.rate_control.minimum_peak(self.video_bitrate_kbps);
        self.max_bitrate_kbps = self.max_bitrate_kbps.map(|p| p.clamp(min, 200_000));
        self.bufsize_kbps = self.bufsize_kbps.map(|b| b.clamp(100, 400_000));
        self.crf_or_qp = self.crf_or_qp.map(|q| q.min(51));
        self.b_frames = self.b_frames.map(|n| n.min(3));
        self.nvenc_lookahead = self.nvenc_lookahead.map(|n| n.min(32));
        (self.output_width, self.output_height) = match (self.output_width, self.output_height) {
            (Some(w), Some(h)) => {
                let (w, h) = clamp_canvas_size(w, h);
                (Some((w & !1).max(2)), Some((h & !1).max(2)))
            }
            _ => (None, None),
        };
        self.audio_bitrate_kbps = self.audio_bitrate_kbps.clamp(16, 2048);
        self.keyframe_interval_secs = self.keyframe_interval_secs.clamp(1, 10);
        self.encoder_preset.make_ascii_lowercase();
        if !ENCODER_PRESETS.contains(&self.encoder_preset.as_str()) {
            self.encoder_preset = DEFAULT_ENCODER_PRESET.into();
        }
    }

    fn apply(self, output: &mut OutputConfig) {
        output.encoder = self.encoder;
        output.video_codec = self.video_codec;
        output.audio_codec = self.audio_codec;
        output.encoder_preset = self.encoder_preset;
        output.rate_control = self.rate_control;
        output.video_bitrate_kbps = self.video_bitrate_kbps;
        output.max_bitrate_kbps = self.max_bitrate_kbps;
        output.bufsize_kbps = self.bufsize_kbps;
        output.crf_or_qp = self.crf_or_qp;
        output.h264_profile = self.h264_profile;
        output.b_frames = self.b_frames;
        output.nvenc_multipass = self.nvenc_multipass;
        output.nvenc_lookahead = self.nvenc_lookahead;
        output.nvenc_spatial_aq = self.nvenc_spatial_aq;
        output.nvenc_temporal_aq = self.nvenc_temporal_aq;
        output.color_metadata = self.color_metadata;
        output.output_width = self.output_width;
        output.output_height = self.output_height;
        output.audio_bitrate_kbps = self.audio_bitrate_kbps;
        output.keyframe_interval_secs = self.keyframe_interval_secs;
    }
}

impl From<&OutputConfig> for RecordingEncoderConfig {
    fn from(output: &OutputConfig) -> Self {
        Self {
            encoder: output.encoder,
            video_codec: output.video_codec,
            audio_codec: output.audio_codec,
            encoder_preset: output.encoder_preset.clone(),
            rate_control: output.rate_control,
            video_bitrate_kbps: output.video_bitrate_kbps,
            max_bitrate_kbps: output.max_bitrate_kbps,
            bufsize_kbps: output.bufsize_kbps,
            crf_or_qp: output.crf_or_qp,
            h264_profile: output.h264_profile,
            b_frames: output.b_frames,
            nvenc_multipass: output.nvenc_multipass,
            nvenc_lookahead: output.nvenc_lookahead,
            nvenc_spatial_aq: output.nvenc_spatial_aq,
            nvenc_temporal_aq: output.nvenc_temporal_aq,
            color_metadata: output.color_metadata,
            output_width: output.output_width,
            output_height: output.output_height,
            audio_bitrate_kbps: output.audio_bitrate_kbps,
            keyframe_interval_secs: output.keyframe_interval_secs,
        }
    }
}

impl std::fmt::Debug for OutputConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputConfig")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("fps", &self.fps)
            .field("encoder", &self.encoder)
            .field("rtmp_url", &self.rtmp_url.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OutputConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness_target_lufs: Option<f32>,
    #[serde(default, skip_serializing_if = "VideoCodec::is_default")]
    pub video_codec: VideoCodec,
    #[serde(default, skip_serializing_if = "AudioCodec::is_default")]
    pub audio_codec: AudioCodec,
    #[serde(
        default = "default_record_tracks",
        skip_serializing_if = "is_default_record_tracks"
    )]
    pub record_audio_tracks: u8,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "recording_profile"
    )]
    pub recording_encoder: Option<RecordingEncoderConfig>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub rate_control: RateControlMode,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub max_bitrate_kbps: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub bufsize_kbps: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub crf_or_qp: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h264_profile: Option<H264Profile>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub b_frames: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nvenc_multipass: Option<NvencMultipass>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub nvenc_lookahead: Option<u8>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub nvenc_spatial_aq: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub nvenc_temporal_aq: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub color_metadata: ColorMetadataMode,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub output_width: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub output_height: Option<u32>,
    #[serde(deserialize_with = "encoder_number")]
    pub video_bitrate_kbps: u32,
    #[serde(deserialize_with = "encoder_number")]
    pub audio_bitrate_kbps: u32,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub encoder: VideoEncoderKind,
    pub record_format: RecordFormat,
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_remux_mp4: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub split_minutes: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub split_size_mb: u32,
    pub encoder_preset: String,
    #[serde(deserialize_with = "encoder_number")]
    pub keyframe_interval_secs: u32,
    pub replay_buffer_seconds: u32,
    pub record_enabled: bool,
    pub stream_enabled: bool,
    pub record_path: String,
    #[serde(serialize_with = "serialize_single_url")]
    pub rtmp_url: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub enhanced_rtmp: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dynamic_bitrate: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_encoder_number"
    )]
    pub dynamic_bitrate_min_kbps: Option<u32>,
}

const DEFAULT_ENCODER_PRESET: &str = "veryfast";

pub const ENCODER_PRESETS: [&str; 14] = [
    "realtime_ultra",
    "ultrafast",
    "superfast",
    "low_latency",
    "veryfast",
    "faster",
    "balanced_stream",
    "fast",
    "medium",
    "high_quality",
    "slow",
    "slower",
    "veryslow",
    "archive_master",
];

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            video_codec: VideoCodec::default(),
            audio_codec: AudioCodec::default(),
            loudness_target_lufs: None,
            record_audio_tracks: default_record_tracks(),
            recording_encoder: None,
            width: DEFAULT_CANVAS_WIDTH,
            height: DEFAULT_CANVAS_HEIGHT,
            fps: DEFAULT_FPS,
            rate_control: RateControlMode::Cbr,
            max_bitrate_kbps: None,
            bufsize_kbps: None,
            crf_or_qp: None,
            h264_profile: None,
            b_frames: None,
            nvenc_multipass: None,
            nvenc_lookahead: None,
            nvenc_spatial_aq: false,
            nvenc_temporal_aq: false,
            color_metadata: ColorMetadataMode::Auto,
            output_width: None,
            output_height: None,
            video_bitrate_kbps: DEFAULT_VIDEO_BITRATE_KBPS,
            audio_bitrate_kbps: DEFAULT_AUDIO_BITRATE_KBPS,
            audio_sample_rate: 48_000,
            audio_channels: 2,
            encoder: VideoEncoderKind::Auto,
            record_format: RecordFormat::Mp4,
            auto_remux_mp4: false,
            split_minutes: 0,
            split_size_mb: 0,
            encoder_preset: DEFAULT_ENCODER_PRESET.into(),
            keyframe_interval_secs: DEFAULT_KEYFRAME_INTERVAL_SECS,
            replay_buffer_seconds: 30,
            record_enabled: false,
            stream_enabled: false,
            record_path: "recording.mp4".to_string(),
            rtmp_url: None,
            enhanced_rtmp: false,
            dynamic_bitrate: false,
            dynamic_bitrate_min_kbps: None,
        }
    }
}

pub fn sanitize_loudness_target(target: Option<f32>) -> Option<f32> {
    target
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(-24.0, -9.0))
}

impl OutputConfig {
    pub fn effective_recording_config(&self) -> Self {
        let mut output = self.clone();
        output.enhanced_rtmp = false;
        output.dynamic_bitrate = false;
        output.dynamic_bitrate_min_kbps = None;
        if let Some(profile) = output.recording_encoder.take() {
            profile.apply(&mut output);
        } else if self.record_format == RecordFormat::Webm
            && self.video_codec == VideoCodec::H264
            && self.audio_codec == AudioCodec::Aac
        {
            output.video_codec = VideoCodec::Vp9;
            output.audio_codec = AudioCodec::Opus;
        }
        output
    }

    pub fn sanitize(&mut self) {
        self.split_minutes = self.split_minutes.min(MAX_RECORD_SPLIT_MINUTES);
        self.split_size_mb = self.split_size_mb.min(MAX_RECORD_SPLIT_SIZE_MB);
        (self.width, self.height) = clamp_canvas_size(self.width, self.height);
        self.fps = self.fps.clamp(1, 240);
        self.loudness_target_lufs = sanitize_loudness_target(self.loudness_target_lufs);
        self.record_audio_tracks = (self.record_audio_tracks & 0x3f).max(1);
        self.replay_buffer_seconds = self.replay_buffer_seconds.clamp(5, 300);
        let mut stream = RecordingEncoderConfig::from(&*self);
        if let Some(value) = self.rtmp_url.as_deref().filter(|u| has_whip_scheme(u)) {
            self.rtmp_url = crate::whip::normalize(value, true);
        }
        stream.sanitize();
        stream.apply(self);
        if let Some(floor) = &mut self.dynamic_bitrate_min_kbps {
            *floor = (*floor).clamp(100, self.video_bitrate_kbps);
        }
        if let Some(recording) = &mut self.recording_encoder {
            recording.sanitize();
        }
        self.audio_sample_rate = self.audio_sample_rate.clamp(8_000, 192_000);
        self.audio_channels = self.audio_channels.clamp(1, 8);
    }
}

fn default_record_tracks() -> u8 {
    1
}

fn is_default_record_tracks(mask: &u8) -> bool {
    *mask == default_record_tracks()
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SmartZoomConfig {
    pub enabled: bool,
    pub scale: f32,
    pub focus_x: f32,
    pub focus_y: f32,
    pub smoothing: f32,
}

impl Default for SmartZoomConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            scale: 2.0,
            focus_x: 0.5,
            focus_y: 0.5,
            smoothing: 0.2,
        }
    }
}

impl SmartZoomConfig {
    pub fn sanitize(&mut self) {
        self.scale = finite_or(self.scale, 1.0).clamp(1.0, 3.0);
        self.focus_x = finite_or(self.focus_x, 0.5).clamp(0.0, 1.0);
        self.focus_y = finite_or(self.focus_y, 0.5).clamp(0.0, 1.0);
        self.smoothing = finite_or(self.smoothing, 0.2).clamp(0.05, 1.0);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct KeystrokeOverlayConfig {
    pub enabled: bool,
    pub position: String,
    pub font_size: u16,
    pub fade_ms: u32,
}

impl Default for KeystrokeOverlayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            position: "bottom_center".into(),
            font_size: 28,
            fade_ms: 1500,
        }
    }
}

impl KeystrokeOverlayConfig {
    pub fn sanitize(&mut self) {
        if !matches!(
            self.position.as_str(),
            "bottom_left" | "bottom_center" | "bottom_right"
        ) {
            self.position = Self::default().position;
        }
        self.font_size = self.font_size.clamp(14, 48);
        self.fade_ms = self.fade_ms.clamp(500, 5000);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AutoHighlightConfig {
    pub enabled: bool,
    pub audio_peak_db: f32,
    pub chat_rate_per_min: u32,
    pub cooldown_sec: u32,
}

impl Default for AutoHighlightConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            audio_peak_db: -6.0,
            chat_rate_per_min: 12,
            cooldown_sec: 30,
        }
    }
}

impl AutoHighlightConfig {
    pub fn sanitize(&mut self) {
        self.audio_peak_db = finite_or(self.audio_peak_db, -6.0).clamp(-30.0, 0.0);
        self.chat_rate_per_min = self.chat_rate_per_min.clamp(1, 300);
        self.cooldown_sec = self.cooldown_sec.clamp(5, 300);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PrivacyGuardConfig {
    pub enabled: bool,
    pub blur_notifications: bool,
    pub sensitive_window_keywords: Vec<String>,
    pub blur_strength: u8,
}

impl Default for PrivacyGuardConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            blur_notifications: true,
            sensitive_window_keywords: ["1Password", "Bitwarden", ".env", "Keychain", "Stripe", "AWS"]
                .into_iter()
                .map(String::from)
                .collect(),
            blur_strength: 24,
        }
    }
}

impl PrivacyGuardConfig {
    pub fn sanitize(&mut self) {
        self.blur_strength = self.blur_strength.clamp(4, 48);
        self.sensitive_window_keywords = self
            .sensitive_window_keywords
            .drain(..)
            .filter_map(|mut word| {
                word.retain(|c| !c.is_control());
                let mut clean: String = word.trim_start().chars().take(64).collect();
                clean.truncate(clean.trim_end().len());
                (!clean.is_empty()).then_some(clean)
            })
            .take(32)
            .collect();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SoundPadKind {
    Chime,
    Applause,
    Drumroll,
    Alert,
    File { path: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SoundPad {
    pub id: String,
    pub name: String,
    pub kind: SoundPadKind,
    pub gain_db: f32,
    pub routing: BusRouting,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MacroStep {
    SwitchSlide { slide_id: String },
    SetLayerVisible { layer_id: String, visible: bool },
    SetAudioMute { channel_id: String, muted: bool },
    PlaySound { pad_id: String },
    Delay { ms: u32 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StudioMacro {
    pub id: String,
    pub name: String,
    pub steps: Vec<MacroStep>,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleStyle {
    #[default]
    Classic,
    Outline,
    Youtube,
    Cinema,
}

impl SubtitleStyle {
    pub fn is_default(&self) -> bool {
        *self == Self::Classic
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Project {
    #[serde(default, skip_serializing_if = "SubtitleStyle::is_default")]
    pub subtitle_style: SubtitleStyle,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub soundboard: Vec<SoundPad>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub macros: Vec<StudioMacro>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream_targets: Vec<StreamTarget>,
    pub name: String,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub slides: Vec<Slide>,
    pub audio_sources: Vec<AudioSourceConfig>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub smart_zoom: SmartZoomConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub keystroke_overlay: KeystrokeOverlayConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub auto_highlight: AutoHighlightConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub privacy_guard: PrivacyGuardConfig,
    pub output: OutputConfig,
    pub dual_canvas: DualCanvasConfig,
    pub comments: Vec<CommentItem>,
    pub topics: Vec<TopicItem>,
    pub highlights: Vec<HighlightMarker>,
    pub subtitles: Vec<SubtitleEntry>,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            subtitle_style: SubtitleStyle::Classic,
            name: "Untitled".to_string(),
            canvas_width: DEFAULT_CANVAS_WIDTH,
            canvas_height: DEFAULT_CANVAS_HEIGHT,
            soundboard: Vec::new(),
            macros: Vec::new(),
            stream_targets: Vec::new(),
            slides: Vec::new(),
            audio_sources: Vec::new(),
            smart_zoom: SmartZoomConfig::default(),
            keystroke_overlay: KeystrokeOverlayConfig::default(),
            auto_highlight: AutoHighlightConfig::default(),
            privacy_guard: PrivacyGuardConfig::default(),
            output: OutputConfig::default(),
            dual_canvas: DualCanvasConfig::default(),
            comments: Vec::new(),
            topics: Vec::new(),
            highlights: Vec::new(),
            subtitles: Vec::new(),
        }
    }
}

impl Project {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    pub fn sanitize(&mut self) {
        if self.name.trim().is_empty() {
            self.name = "Untitled".to_string();
        }
        if self.canvas_width == 0 {
            self.canvas_width = DEFAULT_CANVAS_WIDTH;
        }
        if self.canvas_height == 0 {
            self.canvas_height = DEFAULT_CANVAS_HEIGHT;
        }
        (self.canvas_width, self.canvas_height) =
            clamp_canvas_size(self.canvas_width, self.canvas_height);
        for slide in &mut self.slides {
            slide.sanitize();
        }
        for source in &mut self.audio_sources {
            source.sanitize();
        }
        for subtitle in &mut self.subtitles {
            subtitle.sanitize();
        }
        self.sanitize_soundboard();
        self.smart_zoom.sanitize();
        self.keystroke_overlay.sanitize();
        self.auto_highlight.sanitize();
        self.privacy_guard.sanitize();
        self.output.sanitize();
        self.dual_canvas.sanitize();
    }

    pub fn sanitized(mut self) -> Self {
        self.sanitize();
        self
    }

    pub fn sanitize_soundboard(&mut self) {
        self.soundboard.truncate(32);
        for (index, pad) in self.soundboard.iter_mut().enumerate() {
            if pad.id.trim().is_empty() {
                pad.id = format!("pad-{}", index + 1);
            }
            if pad.name.trim().is_empty() {
                pad.name.clone_from(&pad.id);
            }
            pad.gain_db = finite_or(pad.gain_db, 0.0).clamp(-60.0, 12.0);
        }
        let mut ids = HashSet::new();
        self.stream_targets.retain(|t| valid_stream_target_id(&t.id) && ids.insert(t.id.clone()));
        self.stream_targets.truncate(MAX_STREAM_TARGETS);
        for target in &mut self.stream_targets {
            target.sanitize();
        }
        self.macros.truncate(32);
        for (index, item) in self.macros.iter_mut().enumerate() {
            if item.id.trim().is_empty() {
                item.id = format!("macro-{}", index + 1);
            }
            if item.name.trim().is_empty() {
                item.name.clone_from(&item.id);
            }
            item.steps.truncate(32);
            for step in &mut item.steps {
                if let MacroStep::Delay { ms } = step {
                    *ms = (*ms).min(10_000);
                }
            }
        }
    }

    pub fn slide(&self, id: &str) -> Option<&Slide> {
        self.slides.iter().find(|s| s.id == id)
    }

    pub fn slide_mut(&mut self, id: &str) -> Option<&mut Slide> {
        self.slides.iter_mut().find(|s| s.id == id)
    }

    pub fn to_json(&self) -> Result<String, CoreError> {
        if self.audio_sources.iter().all(|s| s.plugin_chain.is_empty()) {
            return Ok(serde_json::to_string_pretty(self)?);
        }
        let mut project = self.clone();
        for source in &mut project.audio_sources {
            sanitize_plugins(&mut source.plugin_chain);
        }
        let pretty = serde_json::to_string_pretty(&project)?;
        if project.audio_sources.iter().all(|s| s.plugin_chain.is_empty()) {
            return Ok(pretty);
        }
        // Distinguish the ordered slot records from the surrounding project
        // fields without changing field order or rewriting string contents.
        let mut out = String::with_capacity(pretty.len());
        let mut in_chain = false;
        for line in pretty.split_inclusive('\n') {
            let key = line.trim_start();
            if !in_chain && key.starts_with('"') {
                if let Some((name, value)) = line.split_once("\": ")
                    .filter(|(key, _)| !key.contains('\\'))
                {
                    out.push_str(name);
                    out.push_str("\" : ");
                    out.push_str(value);
                    in_chain = key.starts_with("\"plugin_chain\": [");
                    continue;
                }
            }
            if key.starts_with(']') {
                in_chain = false;
            }
            out.push_str(line);
        }
        Ok(out)
    }

    pub fn from_json(json: &str) -> Result<Self, CoreError> {
        let mut project: Self = serde_json::from_str(json)?;
        for layer in project.slides.iter().flat_map(|slide| &slide.layers) {
            layer.validate_filter_ids()?;
        }
        project.sanitize();
        Ok(project)
    }

    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), CoreError> {
        let json = self.to_json()?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn load_from_file(path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let json = fs::read_to_string(path)?;
        Self::from_json(&json)
    }
}

#[test]
fn source_defaults_and_sanitization() {
    let parse = |json| {
        let mut layer = Layer::new("id", "layer", serde_json::from_str(json).unwrap());
        layer.sanitize();
        layer.kind
    };
    assert_eq!(
        parse(r#"{"kind":"media"}"#),
        LayerKind::Media {
            path: String::new(),
            playing: true,
            looping: true,
            muted: false,
            volume: 1.0,
        }
    );
    assert!(matches!(
        parse(r#"{"kind":"media","path":"clip\n.mp4","volume":3}"#),
        LayerKind::Media { path, volume: 2.0, .. } if path == "clip.mp4"
    ));
    assert!(matches!(
        parse(r#"{"kind":"browser","url":"https://ex\tample.org"}"#),
        LayerKind::Browser { url, width: 1280, height: 720, fps: 30, .. } if url == "https://example.org"
    ));
    assert!(matches!(
        parse(r#"{"kind":"browser","width":0,"height":9999,"fps":80,"url":"file:///etc"}"#),
        LayerKind::Browser { url, width: 64, height: 3840, fps: 60, .. } if url.is_empty()
    ));
}

#[test]
fn guest_json_and_sanitization() {
    let mut kind: LayerKind = serde_json::from_str(
        r#"{"kind":"guest","room_id":"! /","guest_name":"A\nB","invite_url":"javascript:alert(1)"}"#,
    ).unwrap();
    kind.sanitize();
    assert_eq!(kind, LayerKind::Guest {
        room_id: "room".into(), guest_name: "AB".into(), invite_url: String::new(),
        audio_enabled: true, muted: false,
    });
    let json = serde_json::to_string(&kind).unwrap();
    assert_eq!(serde_json::from_str::<LayerKind>(&json).unwrap(), kind);
    if let LayerKind::Guest { room_id, guest_name, invite_url, .. } = &mut kind {
        *room_id = "a_-あ".repeat(30);
        *guest_name = "猫".repeat(81);
        *invite_url = "https://a\tb".into();
    }
    kind.sanitize();
    assert!(matches!(kind, LayerKind::Guest { room_id, guest_name, invite_url, .. }
        if room_id.len() == 64 && guest_name.chars().count() == 80 && invite_url == "https://ab"));
}

#[test]
fn widget_contract_and_limits() {
    for (duration, expected) in [(0, 1), (90000, 86400)] {
        let mut kind: LayerKind = serde_json::from_value(serde_json::json!({
            "kind": "widget", "duration_sec": duration, "elapsed_ms": 90000000
        })).unwrap();
        kind.sanitize();
        let value = serde_json::to_value(&kind).unwrap();
        assert_eq!(value["duration_sec"], expected);
        assert_eq!(value["elapsed_ms"], 86_400_000);
        assert_eq!(value["widget_kind"], "countdown");
        assert!(value.get("started_at_ms").is_none());
        assert_eq!(serde_json::from_value::<LayerKind>(value).unwrap(), kind);
    }
}

#[test]
fn widget_clock_boundaries() {
    use WidgetKind::*;
    assert_eq!(format_widget_clock(Countdown, 300, true, Some(1000), 0, 1999), "05:00");
    assert_eq!(format_widget_clock(Countdown, 1, true, Some(1000), 0, 2500), "00:00");
    assert_eq!(format_widget_clock(Countdown, 3601, false, None, 0, 0), "01:00:01");
    assert_eq!(format_widget_clock(Stopwatch, 1, false, Some(0), 61000, 90000), "01:01");
    assert_eq!(format_widget_clock(Stopwatch, 1, true, Some(2000), 1000, 0), "00:01");
    assert_eq!(format_widget_clock(Stopwatch, 1, true, Some(0), 1000, 3600000), "01:00:01");
}

#[test]
fn project_discards_object_plugin_format() {
    let mut project = Project::default();
    project
        .audio_sources
        .push(AudioSourceConfig::new("mic", "Mic"));
    let mut value = serde_json::to_value(project).unwrap();
    value["audio_sources"][0]["plugin_chain"] = serde_json::json!([
        {"id":"bad", "plugin_id":"mock.gain", "name":"Gain", "format":{"vst3":null}},
        {"id":"good", "plugin_id":"mock.gain", "format":"vst3"}
    ]);
    let loaded = Project::from_json(&value.to_string()).unwrap();
    let chain = &loaded.audio_sources[0].plugin_chain;
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].id, "good");
    let bad = &value["audio_sources"][0]["plugin_chain"][0];
    assert!(serde_json::from_value::<AudioPluginSlot>(bad.clone()).is_err());
}
