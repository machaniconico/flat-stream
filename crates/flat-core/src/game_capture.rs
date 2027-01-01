//! Versioned local capture protocol. No native handles are imported here.
#![forbid(unsafe_code)]
mod catalog;
pub use catalog::*;
mod details;
pub use details::*;
mod manifest;
mod rpc;
mod tone;
mod wire;
pub use manifest::*;
pub use rpc::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
pub use tone::*;
pub use wire::*;
use GameCaptureFrameError as FrameError;
use GameCaptureHelperPhase as Phase;
use GameCaptureHelperTarget as Target;
use GameCaptureRpcCall as Call;
use GameCaptureRpcError as Error;
use GameCaptureRpcFault as Fault;
use GameCaptureRpcResult as Reply;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(try_from = "String")]
pub enum GameCaptureMode {
    #[default]
    #[serde(rename = "auto")]
    Auto,
}
impl TryFrom<String> for GameCaptureMode {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "auto" => Ok(Self::Auto),
            _ => Err("invalid capture value"),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub enum GameCaptureState {
    #[serde(rename = "idle")]
    Idle,
    #[serde(rename = "starting")]
    Starting,
    #[serde(rename = "hook_active")]
    HookActive,
    #[serde(rename = "wgc_starting")]
    WgcStarting,
    #[serde(rename = "wgc_fallback")]
    WgcFallback,
    #[serde(rename = "unavailable")]
    Unavailable,
}
impl TryFrom<String> for GameCaptureState {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "idle" => Ok(Self::Idle),
            "starting" => Ok(Self::Starting),
            "hook_active" => Ok(Self::HookActive),
            "wgc_starting" => Ok(Self::WgcStarting),
            "wgc_fallback" => Ok(Self::WgcFallback),
            "unavailable" => Ok(Self::Unavailable),
            _ => Err("invalid capture value"),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub enum GameCaptureReason {
    #[serde(rename = "unsupported_platform")]
    UnsupportedPlatform,
    #[serde(rename = "wgc_unavailable")]
    WgcUnavailable,
    #[serde(rename = "anti_cheat_guard")]
    AntiCheatGuard,
    #[serde(rename = "unsigned_hook")]
    UnsignedHook,
    #[serde(rename = "hook_timeout")]
    HookTimeout,
    #[serde(rename = "hook_unavailable")]
    HookUnavailable,
    #[serde(rename = "process_exited")]
    ProcessExited,
}
impl TryFrom<String> for GameCaptureReason {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "unsupported_platform" => Ok(Self::UnsupportedPlatform),
            "wgc_unavailable" => Ok(Self::WgcUnavailable),
            "anti_cheat_guard" => Ok(Self::AntiCheatGuard),
            "unsigned_hook" => Ok(Self::UnsignedHook),
            "hook_timeout" => Ok(Self::HookTimeout),
            "hook_unavailable" => Ok(Self::HookUnavailable),
            "process_exited" => Ok(Self::ProcessExited),
            _ => Err("invalid capture value"),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub enum GamePixelFormat {
    #[serde(rename = "rgba8")]
    Rgba8,
    #[serde(rename = "bgra8")]
    Bgra8,
}
impl TryFrom<String> for GamePixelFormat {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "rgba8" => Ok(Self::Rgba8),
            "bgra8" => Ok(Self::Bgra8),
            _ => Err("invalid capture value"),
        }
    }
}
fn required_reason<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<GameCaptureReason>, D::Error> {
    Option::deserialize(d)
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GameCaptureCapability {
    pub available: bool,
    pub wgc_available: bool,
    pub hook_available: bool,
    pub default_mode: GameCaptureMode,
    #[serde(deserialize_with = "required_reason")]
    pub reason: Option<GameCaptureReason>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GameCaptureStatus {
    pub generation: u32,
    pub mode: GameCaptureMode,
    pub state: GameCaptureState,
    #[serde(deserialize_with = "required_reason")]
    pub reason: Option<GameCaptureReason>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GameCaptureStartRequest {
    pub slide_id: String,
    pub layer: crate::Layer,
    #[serde(default)]
    pub mode: GameCaptureMode,
}

pub const GAME_CAPTURE_WIRE_VERSION: u16 = 1;
pub const GAME_CAPTURE_RPC_MAX_LINE_BYTES: usize = 16_384;
pub const GAME_CAPTURE_RPC_MAX_DEPTH: usize = 16;
pub const GAME_CAPTURE_FRAME_HEADER_BYTES: usize = 56;
pub const GAME_CAPTURE_RING_SLOTS: usize = 3;
pub const GAME_CAPTURE_MAX_PAYLOAD_BYTES: u64 = 132_710_400;
pub const GAME_CAPTURE_FLAG_CPU_PAYLOAD: u32 = 1;
pub const GAME_CAPTURE_FLAG_DX11_HANDLE: u32 = 2;
pub const GAME_CAPTURE_MAX_RPC_ID: u32 = 2_147_483_647;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameCaptureRpcRequest {
    pub id: u32,
    pub call: GameCaptureRpcCall,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameCaptureRpcCall {
    Hello {
        protocol_version: u16,
    },
    AttachTarget {
        target: GameCaptureHelperTarget,
    },
    PublishSyntheticFrame {
        width: u32,
        height: u32,
        pixel_format: GamePixelFormat,
    },
    Status,
    Detach,
    Shutdown,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameCaptureHelperTarget {
    Synthetic,
    Window { source_spec: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum GameCaptureHelperPhase {
    Ready,
    Attached,
}
#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum GameCaptureRpcResult {
    Hello {
        synthetic: bool,
    },
    AttachTarget,
    PublishSyntheticFrame {
        frame_seq: u64,
    },
    Status {
        phase: GameCaptureHelperPhase,
        frame_seq: u64,
    },
    Detach,
    Shutdown,
}
#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub struct GameCaptureRpcReply {
    pub id: Option<u32>,
    pub result: Result<GameCaptureRpcResult, GameCaptureRpcError>,
}
#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub struct GameCaptureRpcFault {
    pub id: Option<u32>,
    pub error: GameCaptureRpcError,
}
#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum GameCaptureRpcError {
    ParseError,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    InvalidState,
    UnsignedHook,
    Transport,
    UnsupportedVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub struct GameCaptureFrameHeader {
    pub width: u32,
    pub height: u32,
    pub pixel_format: GamePixelFormat,
    pub frame_seq: u64,
    pub shared_handle: u64,
    pub flags: u32,
    pub data_offset: u32,
    pub stride_bytes: u32,
    pub payload_len: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum GameCaptureFrameError {
    HeaderLength,
    Magic,
    Version,
    Reserved,
    PixelFormat,
    Dimensions,
    Sequence,
    Flags,
    Handle,
    DataOffset,
    Stride,
    PayloadLength,
    FileLength,
    UnsupportedHandle,
}

pub fn is_game_capture_protected_process(name: &str) -> bool {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        base.strip_suffix(".exe").unwrap_or(&base),
        "easyanticheat"
            | "easyanticheat_eos"
            | "easyanticheat_launcher"
            | "beservice"
            | "beservice_x64"
            | "battleye"
            | "belservice"
            | "vgc"
            | "vgk"
            | "vanguard"
            | "riotvanguard"
            | "valorant"
            | "valorant-win64-shipping"
            | "fortnite"
            | "fortnitelauncher"
            | "fortniteclient-win64-shipping"
            | "fortniteclient-win64-shipping_eac"
            | "fortniteclient-win64-shipping_eac_eos"
            | "fortniteclient-win64-shipping_be"
            | "apex"
            | "r5apex"
            | "r5apex_dx12"
    )
}
const ERRORS: &[(Error, i32, &str)] = &[
    (Error::ParseError, -32700, "PARSE_ERROR"),
    (Error::InvalidRequest, -32600, "INVALID_REQUEST"),
    (Error::MethodNotFound, -32601, "METHOD_NOT_FOUND"),
    (Error::InvalidParams, -32602, "INVALID_PARAMS"),
    (Error::InvalidState, -32001, "INVALID_STATE"),
    (Error::UnsignedHook, -32002, "UNSIGNED_HOOK"),
    (Error::Transport, -32003, "TRANSPORT_ERROR"),
    (Error::UnsupportedVersion, -32004, "UNSUPPORTED_VERSION"),
];

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Invalid capture frame ({self:?})")
    }
}
impl std::error::Error for FrameError {}

impl GameCaptureFrameHeader {
    fn validated_len(&self) -> Result<u64, FrameError> {
        use FrameError::*;
        if !crate::canvas_size_supported(self.width, self.height) {
            return Err(Dimensions);
        }
        if self.frame_seq == 0 {
            return Err(Sequence);
        }
        let cpu = match self.flags {
            GAME_CAPTURE_FLAG_CPU_PAYLOAD => true,
            GAME_CAPTURE_FLAG_DX11_HANDLE => false,
            _ => return Err(Flags),
        };
        if cpu != (self.shared_handle == 0) {
            return Err(Handle);
        }
        if self.data_offset != if cpu { 56 } else { 0 } {
            return Err(DataOffset);
        }
        let tight = if cpu {
            u64::from(self.width).checked_mul(4).ok_or(Stride)?
        } else {
            0
        };
        let stride = u64::from(self.stride_bytes);
        let max = tight.checked_add(if cpu { 256 } else { 0 }).ok_or(Stride)?;
        if stride % 4 != 0 || !(tight..=max).contains(&stride) {
            return Err(Stride);
        }
        let height = u64::from(self.height);
        if stride.checked_mul(height) != Some(self.payload_len)
            || self.payload_len > GAME_CAPTURE_MAX_PAYLOAD_BYTES
        {
            return Err(PayloadLength);
        }
        let len = 56u64.checked_add(self.payload_len).ok_or(FileLength)?;
        usize::try_from(len).map_err(|_| FileLength)?;
        usize::try_from(tight.checked_mul(height).ok_or(FileLength)?).map_err(|_| FileLength)?;
        Ok(len)
    }
}
pub fn encode_game_capture_frame_header(
    h: &GameCaptureFrameHeader,
) -> Result<[u8; 56], FrameError> {
    h.validated_len()?;
    let mut b = [0; 56];
    b[..4].copy_from_slice(b"FSGC");
    b[4..6].copy_from_slice(&GAME_CAPTURE_WIRE_VERSION.to_le_bytes());
    let tag = match h.pixel_format {
        GamePixelFormat::Rgba8 => 1,
        GamePixelFormat::Bgra8 => 2,
    };
    for (i, n) in [
        (8, h.width),
        (12, h.height),
        (16, tag),
        (20, h.flags),
        (40, h.data_offset),
        (44, h.stride_bytes),
    ] {
        b[i..i + 4].copy_from_slice(&n.to_le_bytes())
    }
    for (i, n) in [
        (24, h.frame_seq),
        (32, h.shared_handle),
        (48, h.payload_len),
    ] {
        b[i..i + 8].copy_from_slice(&n.to_le_bytes())
    }
    Ok(b)
}
pub fn decode_game_capture_frame_header(
    bytes: &[u8],
    file_len: u64,
) -> Result<GameCaptureFrameHeader, FrameError> {
    use FrameError::*;
    let b: &[u8; 56] = bytes.try_into().map_err(|_| HeaderLength)?;
    if &b[..4] != b"FSGC" {
        return Err(Magic);
    }
    if b[4..6] != GAME_CAPTURE_WIRE_VERSION.to_le_bytes() {
        return Err(Version);
    }
    if b[6..8] != [0, 0] {
        return Err(Reserved);
    }
    let word = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let wide = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let pixel_format = match word(16) {
        1 => GamePixelFormat::Rgba8,
        2 => GamePixelFormat::Bgra8,
        _ => return Err(PixelFormat),
    };
    let h = GameCaptureFrameHeader {
        width: word(8),
        height: word(12),
        pixel_format,
        flags: word(20),
        frame_seq: wide(24),
        shared_handle: wide(32),
        data_offset: word(40),
        stride_bytes: word(44),
        payload_len: wide(48),
    };
    if h.validated_len()? != file_len {
        return Err(FileLength);
    }
    Ok(h)
}

// Walk the original bytes after syntax validation so even escaped duplicate keys
// are rejected, without allowing an early duplicate to mask a later syntax fault.
struct Unique;
use serde::de::{MapAccess, SeqAccess, Visitor};
impl<'a> Visitor<'a> for Unique {
    type Value = Self;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("unique object members")
    }
    fn visit_map<M: MapAccess<'a>>(self, mut m: M) -> Result<Self, M::Error> {
        let mut keys = std::collections::HashSet::new();
        while let Some(k) = m.next_key::<String>()? {
            if !keys.insert(k) {
                return Err(serde::de::Error::custom("duplicate"));
            }
            m.next_value::<Unique>()?;
        }
        Ok(self)
    }
    fn visit_seq<S: SeqAccess<'a>>(self, mut s: S) -> Result<Self, S::Error> {
        while s.next_element::<Unique>()?.is_some() {}
        Ok(self)
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
}
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Unique)
    }
}
impl From<Error> for Fault {
    fn from(error: Error) -> Self {
        Self { id: None, error }
    }
}
fn parse(line: &[u8]) -> Result<Value, Error> {
    use Error::*;
    let raw = line.strip_suffix(b"\n").ok_or(ParseError)?;
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    if raw.len() > GAME_CAPTURE_RPC_MAX_LINE_BYTES
        || raw.contains(&b'\n')
        || raw.contains(&b'\r')
        || std::str::from_utf8(raw)
            .map_err(|_| ParseError)?
            .starts_with('\u{feff}')
    {
        return Err(ParseError);
    }
    parse_unique(raw, GAME_CAPTURE_RPC_MAX_DEPTH)
}
fn parse_unique(raw: &[u8], limit: usize) -> Result<Value, Error> {
    use Error::*;
    let (mut quoted, mut escape, mut depth) = (false, false, 0usize);
    for &b in raw {
        match b {
            _ if escape => escape = false,
            b'\\' if quoted => escape = true,
            b'"' => quoted = !quoted,
            _ if quoted => (),
            b'{' | b'[' => {
                depth += 1;
                if depth > limit {
                    return Err(InvalidRequest);
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => (),
        }
    }
    let value = serde_json::from_slice(raw).map_err(|_| ParseError)?;
    serde_json::from_slice::<Unique>(raw).map_err(|_| InvalidRequest)?;
    Ok(value)
}
fn keys(v: &Value, names: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == names.len() && names.iter().all(|n| o.contains_key(*n)))
}
fn id(v: &Value) -> Result<u32, Error> {
    v.as_u64()
        .and_then(|i| u32::try_from(i).ok())
        .filter(|n| (1..=GAME_CAPTURE_MAX_RPC_ID).contains(n))
        .ok_or(Error::InvalidRequest)
}
pub fn canonical_game_window(s: &str) -> bool {
    s.strip_prefix("wgc:window:0x").is_some_and(|x| {
        (1..=8).contains(&x.len())
            && !x.starts_with('0')
            && x.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
fn params(method: &str, p: &Value) -> Result<Call, Error> {
    use Error::*;
    match method {
        "Hello" if keys(p, &["protocolVersion"]) => Ok(Call::Hello {
            protocol_version: p["protocolVersion"]
                .as_u64()
                .and_then(|x| x.try_into().ok())
                .ok_or(InvalidParams)?,
        }),
        "AttachTarget" if keys(p, &["target"]) && p["target"] == "synthetic" => {
            Ok(Call::AttachTarget {
                target: Target::Synthetic,
            })
        }
        "AttachTarget" if keys(p, &["target", "sourceSpec"]) && p["target"] == "window" => {
            let s = p["sourceSpec"]
                .as_str()
                .filter(|s| canonical_game_window(s))
                .ok_or(InvalidParams)?;
            Ok(Call::AttachTarget {
                target: Target::Window {
                    source_spec: s.into(),
                },
            })
        }
        "PublishSyntheticFrame" if keys(p, &["width", "height", "pixelFormat"]) => {
            let number = |k: &str| {
                p[k].as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(InvalidParams)
            };
            let (width, height) = (number("width")?, number("height")?);
            if !crate::canvas_size_supported(width, height) {
                return Err(InvalidParams);
            }
            Ok(Call::PublishSyntheticFrame {
                width,
                height,
                pixel_format: serde_json::from_value(p["pixelFormat"].clone())
                    .map_err(|_| InvalidParams)?,
            })
        }
        "Status" if keys(p, &[]) => Ok(Call::Status),
        "Detach" if keys(p, &[]) => Ok(Call::Detach),
        "Shutdown" if keys(p, &[]) => Ok(Call::Shutdown),
        "Hello" | "AttachTarget" | "PublishSyntheticFrame" | "Status" | "Detach" | "Shutdown" => {
            Err(InvalidParams)
        }
        _ => Err(MethodNotFound),
    }
}
fn envelope(
    line: &[u8],
    state: Option<(u32, Option<Phase>)>,
    publish: &str,
) -> Result<(u32, Value), Fault> {
    let v = parse(line)?;
    if !keys(&v, &["jsonrpc", "method", "id", "params"]) || v["jsonrpc"] != "2.0" {
        return Err(Error::InvalidRequest.into());
    }
    let method = v["method"].as_str().ok_or(Error::InvalidRequest)?;
    let id = id(&v["id"])?;
    let fault = |error| Fault {
        id: Some(id),
        error,
    };
    if let Some((prior, phase)) = state {
        if id <= prior || (method == "Hello") != phase.is_none() {
            return Err(fault(Error::InvalidRequest));
        }
        if (method == "AttachTarget" && phase == Some(Phase::Attached))
            || (method == publish && phase == Some(Phase::Ready))
        {
            return Err(fault(Error::InvalidState));
        }
    }
    Ok((id, v))
}
fn request(
    line: &[u8],
    state: Option<(u32, Option<Phase>)>,
) -> Result<GameCaptureRpcRequest, Fault> {
    let (id, v) = envelope(line, state, "PublishSyntheticFrame")?;
    let method = v["method"].as_str().ok_or(Error::InvalidRequest)?;
    let fault = |error| Fault {
        id: Some(id),
        error,
    };
    Ok(GameCaptureRpcRequest {
        id,
        call: params(method, &v["params"]).map_err(fault)?,
    })
}
pub fn decode_game_capture_request(line: &[u8]) -> Result<GameCaptureRpcRequest, Fault> {
    request(line, None)
}
pub fn decode_game_capture_helper_request(
    line: &[u8],
    prior_id: u32,
    phase: Option<Phase>,
) -> Result<GameCaptureRpcRequest, Fault> {
    request(line, Some((prior_id, phase)))
}
fn record(v: Value) -> Vec<u8> {
    let mut bytes = v.to_string().into_bytes();
    bytes.push(b'\n');
    bytes
}
pub fn encode_game_capture_request(r: &GameCaptureRpcRequest) -> Result<Vec<u8>, Error> {
    let (method, p) = match &r.call {
        Call::Hello { protocol_version } => ("Hello", json!({"protocolVersion":protocol_version})),
        Call::AttachTarget { target } => (
            "AttachTarget",
            match target {
                Target::Synthetic => json!({"target":"synthetic"}),
                Target::Window { source_spec } => {
                    json!({"target":"window","sourceSpec":source_spec})
                }
            },
        ),
        Call::PublishSyntheticFrame {
            width,
            height,
            pixel_format,
        } => (
            "PublishSyntheticFrame",
            json!({"width":width,"height":height,"pixelFormat":pixel_format}),
        ),
        Call::Status => ("Status", json!({})),
        Call::Detach => ("Detach", json!({})),
        Call::Shutdown => ("Shutdown", json!({})),
    };
    id(&json!(r.id))?;
    params(method, &p)?;
    Ok(record(
        json!({"jsonrpc":"2.0","id":r.id,"method":method,"params":p}),
    ))
}
fn result_body(r: Reply, v2: bool) -> Result<Value, Error> {
    Ok(match r {
        Reply::Hello { synthetic: true } if v2 => {
            json!({"protocolVersion":2,"transport":"file_ring_v2","slotCount":GAME_CAPTURE_RING_SLOTS,"synthetic":true})
        }
        Reply::Hello { synthetic } if !v2 => {
            json!({"protocolVersion":GAME_CAPTURE_WIRE_VERSION,"transport":"file_ring_v1","slotCount":GAME_CAPTURE_RING_SLOTS,"synthetic":synthetic})
        }
        Reply::PublishSyntheticFrame { frame_seq } if frame_seq > 0 => {
            json!({"frameSeq":frame_seq})
        }
        Reply::Status { phase, frame_seq } if phase == Phase::Attached || frame_seq == 0 => {
            json!({"phase":if phase==Phase::Ready{"ready"}else{"attached"},"frameSeq":frame_seq})
        }
        Reply::AttachTarget | Reply::Shutdown | Reply::Detach => json!({}),
        _ => return Err(Error::Transport),
    })
}
fn result(call: Option<&Call>, b: &Value, v2: bool) -> Option<Reply> {
    let r = match call {
        Some(Call::Hello { .. }) => Reply::Hello {
            synthetic: b["synthetic"].as_bool()?,
        },
        None | Some(Call::PublishSyntheticFrame { .. }) => Reply::PublishSyntheticFrame {
            frame_seq: b["frameSeq"].as_u64()?,
        },
        Some(Call::Status) => Reply::Status {
            phase: match b["phase"].as_str()? {
                "ready" => Phase::Ready,
                "attached" => Phase::Attached,
                _ => return None,
            },
            frame_seq: b["frameSeq"].as_u64()?,
        },
        Some(Call::AttachTarget { .. }) => Reply::AttachTarget,
        Some(Call::Shutdown) => Reply::Shutdown,
        Some(Call::Detach) => Reply::Detach,
    };
    (result_body(r, v2).ok()? == *b).then_some(r)
}
fn allows_null(error: Error) -> bool {
    matches!(error, Error::ParseError | Error::InvalidRequest)
}
pub fn encode_game_capture_reply(r: &GameCaptureRpcReply) -> Result<Vec<u8>, Error> {
    encode_reply(r, false)
}
fn encode_reply(r: &GameCaptureRpcReply, v2: bool) -> Result<Vec<u8>, Error> {
    if let Some(n) = r.id {
        id(&json!(n))?;
    } else if !r.result.is_err_and(allows_null) {
        return Err(Error::InvalidRequest);
    }
    Ok(record(match r.result {
        Ok(body) => json!({"jsonrpc":"2.0","id":r.id,"result":result_body(body,v2)?}),
        Err(e) => {
            let (_, code, message) = ERRORS.iter().find(|x| x.0 == e).ok_or(Error::Transport)?;
            json!({"jsonrpc":"2.0","id":r.id,"error":{"code":code,"message":message}})
        }
    }))
}
pub fn decode_game_capture_reply(
    line: &[u8],
    request: &GameCaptureRpcRequest,
) -> Result<GameCaptureRpcReply, Fault> {
    decode_reply(line, request.id, Some(&request.call), false)
}
fn decode_reply(
    line: &[u8],
    request_id: u32,
    call: Option<&Call>,
    v2: bool,
) -> Result<GameCaptureRpcReply, Fault> {
    let v = parse(line)?;
    let success = keys(&v, &["jsonrpc", "id", "result"]);
    if v["jsonrpc"] != "2.0" || (!success && !keys(&v, &["jsonrpc", "id", "error"])) {
        return Err(Error::InvalidRequest.into());
    }
    let id = if !success && v["id"].is_null() {
        None
    } else {
        Some(id(&v["id"])?)
    };
    let fault = Fault {
        id,
        error: Error::Transport,
    };
    if id.is_some_and(|n| n != request_id) {
        return Err(fault);
    }
    let result = if success {
        Ok(result(call, &v["result"], v2).ok_or(fault)?)
    } else {
        let b = &v["error"];
        let &(e, _, _) = ERRORS
            .iter()
            .find(|(_, c, m)| {
                keys(b, &["code", "message"]) && b["code"] == *c && b["message"] == *m
            })
            .ok_or(fault)?;
        if id.is_none() && !allows_null(e) {
            return Err(fault);
        }
        Err(e)
    };
    Ok(GameCaptureRpcReply { id, result })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_variants_are_strings_only() {
        assert!(serde_json::from_value::<GameCaptureMode>(json!({"auto":null})).is_err());
        assert!(serde_json::from_value::<GamePixelFormat>(json!({"rgba8":null})).is_err());
        assert!(serde_json::from_value::<GameCaptureState>(json!({"idle":null})).is_err());
        assert!(
            serde_json::from_value::<GameCaptureReason>(json!({"unsigned_hook":null})).is_err()
        );
    }
}
